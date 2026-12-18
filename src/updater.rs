//! Foreground installation of a verified native GitHub release asset.
use ring::digest::{Context, SHA256};
use serde::Deserialize;
use std::{
    env,
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use ureq::{Agent, Body, http::Uri};

const API: &str = "https://api.github.com";
const MAX_METADATA: u64 = 4 * 1024 * 1024;
const MAX_BINARY: u64 = 32 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Channel {
    Development(u32),
    Stable,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Version([u32; 3], Channel);

impl Version {
    fn parse(value: &str) -> Option<Self> {
        fn number(part: &str) -> Option<u32> {
            if part.len() > 1 && part.starts_with('0') || !part.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            part.parse().ok()
        }
        let (values, channel) = match value.split_once("-dev.") {
            Some((values, serial)) => (values, Channel::Development(number(serial)?)),
            None => (value, Channel::Stable),
        };
        let mut parts = values.split('.');
        let numbers = [
            number(parts.next()?)?,
            number(parts.next()?)?,
            number(parts.next()?)?,
        ];
        parts.next().is_none().then_some(Self(numbers, channel))
    }
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    id: u64,
    name: String,
    state: String,
    size: u64,
    digest: Option<String>,
}

fn error(message: &'static str) -> io::Error {
    io::Error::other(message)
}

fn valid_repository(value: &str) -> bool {
    value.split_once('/').is_some_and(|(owner, name)| {
        !owner.is_empty()
            && owner.len() <= 39
            && owner
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !matches!(name, "" | "." | "..")
            && name.len() <= 100
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    })
}

fn asset_name() -> io::Result<&'static str> {
    match (env::consts::OS, env::consts::ARCH) {
        ("macos", "aarch64") => Ok("ovvu-macos-aarch64"),
        ("macos", "x86_64") => Ok("ovvu-macos-x86_64"),
        ("linux", "aarch64") if cfg!(target_env = "gnu") => Ok("ovvu-linux-aarch64"),
        ("linux", "x86_64") if cfg!(target_env = "gnu") => Ok("ovvu-linux-x86_64"),
        _ => Err(error("no updater for this platform")),
    }
}

fn choose<'a>(
    releases: &'a [Release],
    current: Version,
    name: &str,
) -> Option<(&'a Release, &'a Asset)> {
    releases
        .iter()
        .filter_map(|release| {
            let version = Version::parse(release.tag_name.strip_prefix('v')?)?;
            if release.draft
                || version <= current
                || release.prerelease != (version.1 != Channel::Stable)
                || (current.1 == Channel::Stable && release.prerelease)
            {
                return None;
            }
            let asset = release.assets.iter().find(|asset| asset.name == name)?;
            Some((version, release, asset))
        })
        .max_by_key(|(version, _, _)| *version)
        .map(|(_, release, asset)| (release, asset))
}

fn checksum(asset: &Asset) -> io::Result<[u8; 32]> {
    let hex = asset
        .digest
        .as_deref()
        .and_then(|value| value.strip_prefix("sha256:"))
        .filter(|value| value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| error("release asset has no valid SHA-256 digest"))?;
    let mut result = [0; 32];
    for (index, byte) in result.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[2 * index..2 * index + 2], 16)
            .map_err(|_| error("invalid release digest"))?;
    }
    Ok(result)
}

fn request(
    agent: &Agent,
    url: &str,
    accept: &str,
    token: Option<&str>,
) -> io::Result<ureq::http::Response<Body>> {
    let mut req = agent
        .get(url)
        .header("Accept", accept)
        .header("User-Agent", "ovvu-update");
    if let Some(token) = token {
        req = req.header("Authorization", format!("Bearer {token}"));
    }
    req.call()
        .map_err(|_| error("GitHub update request failed"))
}

fn release_redirect(value: &str) -> bool {
    value.parse::<Uri>().is_ok_and(|uri| {
        uri.scheme_str() == Some("https")
            && uri.authority().is_some_and(|host| {
                matches!(
                    host.as_str(),
                    "release-assets.githubusercontent.com" | "objects.githubusercontent.com"
                )
            })
    })
}

fn asset_response(
    agent: &Agent,
    repository: &str,
    asset: &Asset,
    token: Option<&str>,
) -> io::Result<ureq::http::Response<Body>> {
    let url = format!("{API}/repos/{repository}/releases/assets/{}", asset.id);
    let response = request(agent, &url, "application/octet-stream", token)?;
    match response.status().as_u16() {
        200 => Ok(response),
        302 => {
            let target = response
                .headers()
                .get("location")
                .and_then(|value| value.to_str().ok())
                .filter(|value| release_redirect(value))
                .ok_or_else(|| error("invalid GitHub release redirect"))?;
            let download = request(agent, target, "application/octet-stream", None)?;
            if download.status().is_success() {
                Ok(download)
            } else {
                Err(error("GitHub release download failed"))
            }
        }
        _ => Err(error("GitHub did not return the release asset")),
    }
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn same_file(a: &Metadata, b: &Metadata) -> bool {
    b.is_file() && a.dev() == b.dev() && a.ino() == b.ino() && b.nlink() == 1
}

fn install(
    executable: &Path,
    mut payload: impl Read,
    size: u64,
    expected: &[u8; 32],
) -> io::Result<()> {
    let directory = executable
        .parent()
        .ok_or_else(|| error("installed binary has no parent directory"))?;
    let original = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(executable)?;
    let identity = original.metadata()?;
    // SAFETY: geteuid has no arguments and the file owns a valid descriptor for flock.
    if !identity.is_file()
        || identity.uid() != unsafe { libc::geteuid() }
        || identity.nlink() != 1
        || identity.mode() & 0o100 == 0
    {
        return Err(error(
            "update requires an executable owned by the current user",
        ));
    }
    if unsafe { libc::flock(original.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(error("another update holds the executable lock"));
    }
    let dir = File::open(directory)?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let scratch_path = directory.join(format!(".ovvu-update-{}-{nonce}", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&scratch_path)?;
    let scratch = Scratch(scratch_path);
    {
        let mut digest = Context::new(&SHA256);
        let mut buffer = [0; 16 * 1024];
        let mut received = 0u64;
        loop {
            let count = payload.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            received += count as u64;
            if received > size {
                return Err(error("release asset exceeds its declared size"));
            }
            digest.update(&buffer[..count]);
            file.write_all(&buffer[..count])?;
        }
        if received != size || digest.finish().as_ref() != expected {
            return Err(error("release asset size or SHA-256 mismatch"));
        }
    }
    file.set_permissions(fs::Permissions::from_mode(identity.mode() & 0o777))?;
    file.sync_all()?;
    if !same_file(&identity, &fs::symlink_metadata(executable)?) {
        return Err(error("installed executable changed during update"));
    }
    fs::rename(&scratch.0, executable)?;
    dir.sync_all()
        .map_err(|_| error("binary replaced, but directory sync failed"))
}

pub(super) fn run(mut args: impl Iterator<Item = String>) -> io::Result<()> {
    let repository = match (args.next(), args.next(), args.next()) {
        (None, None, None) => option_env!("OVVU_UPDATE_REPOSITORY").map(str::to_owned),
        (Some(flag), Some(value), None) if flag == "--repo" => Some(value),
        _ => return Err(error("usage: ovvu update [--repo OWNER/REPO]")),
    }
    .filter(|value| valid_repository(value))
    .ok_or_else(|| error("specify the trusted release repository with --repo OWNER/REPO"))?;
    let token = env::var("OVVU_UPDATE_TOKEN").ok();
    let token = token.as_deref().filter(|value| !value.is_empty());
    let name = asset_name()?;
    let current = Version::parse(env!("CARGO_PKG_VERSION"))
        .ok_or_else(|| error("unsupported version format"))?;
    let agent: Agent = Agent::config_builder()
        .https_only(true)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .into();
    let mut response = request(
        &agent,
        &format!("{API}/repos/{repository}/releases?per_page=100"),
        "application/vnd.github+json",
        token,
    )?;
    if response.status().as_u16() != 200 {
        return Err(error(
            "cannot read repository releases; check the repository and GitHub access",
        ));
    }
    let mut list = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(MAX_METADATA + 1)
        .read_to_end(&mut list)?;
    if list.len() as u64 > MAX_METADATA {
        return Err(error("GitHub release list exceeds metadata budget"));
    }
    let releases: Vec<Release> =
        serde_json::from_slice(&list).map_err(|_| error("invalid GitHub release metadata"))?;
    let Some((release, asset)) = choose(&releases, current, name) else {
        println!("No newer compatible OVVU release.");
        return Ok(());
    };
    if asset.state != "uploaded"
        || asset.id == 0
        || !(1..=MAX_BINARY).contains(&asset.size)
        || release
            .assets
            .iter()
            .filter(|candidate| candidate.name == name)
            .count()
            != 1
    {
        return Err(error("invalid or ambiguous native release asset"));
    }
    let expected = checksum(asset)?;
    let mut download = asset_response(&agent, &repository, asset, token)?;
    install(
        &env::current_exe()?,
        download.body_mut().as_reader(),
        asset.size,
        &expected,
    )?;
    println!(
        "Updated OVVU to {}. Start ovvu again to use it.",
        release.tag_name
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_selection_respects_version_platform_and_channel() {
        let name = "ovvu-macos-aarch64";
        let fixture = |tag: &str, draft, prerelease, name: &str| Release {
            tag_name: tag.into(),
            draft,
            prerelease,
            assets: vec![Asset {
                id: 1,
                name: name.into(),
                state: "uploaded".into(),
                size: 1,
                digest: None,
            }],
        };
        let releases = [
            fixture("v0.1.0-dev.10", false, true, name),
            fixture("v0.1.0-dev.2", false, true, name),
            fixture("v0.2.0", true, false, name),
            fixture("v0.3.0", false, false, "ovvu-linux-x86_64"),
        ];
        assert_eq!(
            choose(&releases, Version::parse("0.1.0-dev.2").unwrap(), name)
                .unwrap()
                .0
                .tag_name,
            "v0.1.0-dev.10"
        );
        assert!(choose(&releases, Version::parse("0.1.0").unwrap(), name).is_none());
        assert!(valid_repository("owner/ovvu"));
        assert!(!valid_repository("owner/../ovvu"));
        assert!(!release_redirect(
            "https://release-assets.githubusercontent.com.evil.example/a"
        ));
        assert!(!release_redirect(
            "https://evil@release-assets.githubusercontent.com/a"
        ));
    }

    #[test]
    fn atomic_install_preserves_executable_on_digest_or_length_failure() {
        let dir = env::temp_dir().join(format!(
            "ovvu-update-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let executable = dir.join("ovvu");
        fs::write(&executable, b"current").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o751)).unwrap();
        let payload = b"next";
        let expected = ring::digest::digest(&SHA256, payload)
            .as_ref()
            .try_into()
            .unwrap();
        assert!(install(&executable, &b"wrong"[..], 5, &expected).is_err());
        assert!(install(&executable, &payload[..], 3, &expected).is_err());
        assert_eq!(fs::read(&executable).unwrap(), b"current");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        install(&executable, &payload[..], 4, &expected).unwrap();
        assert_eq!(fs::read(&executable).unwrap(), payload);
        assert_eq!(fs::metadata(&executable).unwrap().mode() & 0o777, 0o751);
        fs::remove_dir_all(dir).unwrap();
    }
}
