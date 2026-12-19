//! Shared provider primitives. No provider URLs, account claims, entitlement,
//! Runtime or Journal ownership. Callers bind their own authority and scope.
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
#[cfg(feature = "chatgpt-plan")]
use jsonwebtoken::{Algorithm, DecodingKey};
use ring::rand::{SecureRandom, SystemRandom};
use std::{
    ffi::{CStr, CString},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        io::{AsRawFd, FromRawFd},
    },
    path::Path,
    time::Duration,
};
const MAX: usize = crate::journal::MAX_PAYLOAD;
fn error(s: &'static str) -> io::Error {
    io::Error::other(s)
}

#[cfg(any(feature = "chatgpt-plan", feature = "copilot-direct"))]
pub(crate) fn now() -> io::Result<u64> {
    Ok(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| error("invalid system clock"))?
        .as_secs())
}
pub(crate) fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut b = [0; N];
    SystemRandom::new()
        .fill(&mut b)
        .map_err(|_| error("OS randomness unavailable"))?;
    Ok(b)
}
pub(crate) fn opaque() -> io::Result<String> {
    Ok(URL_SAFE_NO_PAD.encode(random::<32>()?))
}
fn private(meta: &fs::Metadata, dir: bool) -> bool {
    (if dir {
        meta.is_dir()
    } else {
        meta.is_file() && meta.nlink() == 1
    }) && meta.uid() == unsafe { libc::geteuid() }
        && meta.permissions().mode() & 0o077 == 0
}
/// Private, exclusively locked profile. All file operations are relative to
/// the opened directory, never a later resolution of the original path.
pub(crate) struct Local {
    dir: File,
    lock: File,
}
fn name_only(name: &CStr) -> io::Result<()> {
    let b = name.to_bytes();
    if b.is_empty() || b == b"." || b == b".." || b.contains(&b'/') {
        return Err(error("invalid profile filename"));
    }
    Ok(())
}
pub(crate) fn open_at(dir: &File, name: &CStr, flags: i32) -> io::Result<File> {
    name_only(name)?;
    // SAFETY: dir is open, name is NUL-terminated, mode is supplied for O_CREAT.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            0o600 as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a new owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}
impl Local {
    pub(crate) fn open(path: &Path, create: bool) -> io::Result<Self> {
        // Remove trailing separators/dot before O_NOFOLLOW checks the leaf.
        let path = path.components().as_path();
        if create {
            match fs::DirBuilder::new().mode(0o700).create(path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)?;
        if !private(&dir.metadata()?, true) {
            return Err(error(
                "profile directory must be private and owner-controlled",
            ));
        }
        let lock = open_at(&dir, c"lock", libc::O_RDWR | libc::O_CREAT)?;
        if !private(&lock.metadata()?, false) {
            return Err(error("invalid profile lock"));
        }
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(error("profile is already in use"));
        }
        let local = Self { dir, lock };
        local.check()?;
        Ok(local)
    }
    // Verify that the held lock still names the same file in this directory.
    // Same-UID malicious mutation is outside this owner-only boundary.
    pub(crate) fn check(&self) -> io::Result<()> {
        let dir = self.dir.metadata()?;
        let held = self.lock.metadata()?;
        let mut named = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: the directory is owned, the name is NUL-terminated, and
        // fstatat initializes the output on success without following symlinks.
        if unsafe {
            libc::fstatat(
                self.dir.as_raw_fd(),
                c"lock".as_ptr(),
                named.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        let named = unsafe { named.assume_init() };
        // dev_t and ino_t have platform-dependent widths.
        #[allow(clippy::unnecessary_cast)]
        let same = (held.dev(), held.ino()) == (named.st_dev as u64, named.st_ino as u64);
        if !private(&dir, true) || !private(&held, false) || !same {
            return Err(error("profile lock or directory changed"));
        }
        Ok(())
    }
    pub(crate) fn read(&self, name: &CStr) -> io::Result<Option<Vec<u8>>> {
        self.check()?;
        let file = match open_at(&self.dir, name, libc::O_RDONLY) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        if !private(&file.metadata()?, false) {
            return Err(error("credential file must be owner-only"));
        }
        let mut bytes = Vec::new();
        file.take((MAX + 1) as u64).read_to_end(&mut bytes)?;
        if bytes.len() > MAX {
            return Err(error("profile file exceeds budget"));
        }
        Ok(Some(bytes))
    }
    pub(crate) fn write(&self, name: &CStr, bytes: &[u8]) -> io::Result<()> {
        name_only(name)?;
        if name == c"lock" || bytes.len() > MAX {
            return Err(error("invalid profile write or budget exceeded"));
        }
        self.check()?;
        let temp = CString::new(format!(".tmp-{}", opaque()?)).expect("ASCII random filename");
        let mut f = open_at(
            &self.dir,
            &temp,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
        )?;
        let result = (|| {
            f.write_all(bytes)?;
            f.sync_all()?;
            self.check()?;
            // Reject existing unsafe destinations; never follow a symlink.
            match open_at(&self.dir, name, libc::O_RDONLY) {
                Ok(existing) if private(&existing.metadata()?, false) => {}
                Ok(_) => return Err(error("invalid profile destination")),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            // SAFETY: both names are valid single components in the owned dir.
            if unsafe {
                libc::renameat(
                    self.dir.as_raw_fd(),
                    temp.as_ptr(),
                    self.dir.as_raw_fd(),
                    name.as_ptr(),
                )
            } != 0
            {
                return Err(io::Error::last_os_error());
            }
            self.dir.sync_all()
        })();
        if result.is_err() {
            // SAFETY: remove only the temporary name we successfully created.
            unsafe { libc::unlinkat(self.dir.as_raw_fd(), temp.as_ptr(), 0) };
        }
        result
    }
}

pub(crate) fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .max_idle_connections(1)
        .timeout_global(Some(Duration::from_secs(120)))
        .build()
        .into()
}
pub(crate) fn body(mut r: ureq::http::Response<ureq::Body>) -> io::Result<Vec<u8>> {
    if r.status().as_u16() != 200 {
        return Err(io::Error::other(format!(
            "HTTPS HTTP {}",
            r.status().as_u16()
        )));
    }
    let mut b = Vec::new();
    r.body_mut()
        .as_reader()
        .take((MAX + 1) as u64)
        .read_to_end(&mut b)?;
    if b.len() > MAX {
        return Err(error("HTTPS body exceeds budget"));
    }
    Ok(b)
}
// Use the JWT library's parser and claims validation unchanged. Only public
// signature verification is delegated to the ring backend already used by TLS.
#[cfg(feature = "chatgpt-plan")]
enum RingVerifier {
    Rsa { n: Vec<u8>, e: Vec<u8> },
    Ec([u8; 65]),
}
#[cfg(feature = "chatgpt-plan")]
impl signature::Verifier<Vec<u8>> for RingVerifier {
    fn verify(&self, message: &[u8], sig: &Vec<u8>) -> Result<(), signature::Error> {
        use ring::signature as rs;
        match self {
            Self::Rsa { n, e } => rs::RsaPublicKeyComponents {
                n: n.as_slice(),
                e: e.as_slice(),
            }
            .verify(&rs::RSA_PKCS1_2048_8192_SHA256, message, sig),
            Self::Ec(point) => {
                rs::UnparsedPublicKey::new(&rs::ECDSA_P256_SHA256_FIXED, point).verify(message, sig)
            }
        }
        .map_err(|_| signature::Error::new())
    }
}
#[cfg(feature = "chatgpt-plan")]
impl jsonwebtoken::crypto::JwtVerifier for RingVerifier {
    fn algorithm(&self) -> Algorithm {
        match self {
            Self::Rsa { .. } => Algorithm::RS256,
            Self::Ec(_) => Algorithm::ES256,
        }
    }
}
#[cfg(feature = "chatgpt-plan")]
fn ring_verifier(
    alg: &Algorithm,
    key: &DecodingKey,
) -> jsonwebtoken::errors::Result<Box<dyn jsonwebtoken::crypto::JwtVerifier>> {
    use jsonwebtoken::{DecodingKeyKind, errors::ErrorKind};
    if alg.family() != key.family() {
        return Err(ErrorKind::InvalidAlgorithm.into());
    }
    let verifier = match (alg, key.kind()) {
        (Algorithm::RS256, DecodingKeyKind::RsaModulusExponent { n, e }) => RingVerifier::Rsa {
            n: n.clone(),
            e: e.clone(),
        },
        (Algorithm::ES256, DecodingKeyKind::SecretOrDer(point)) => RingVerifier::Ec(
            point
                .as_slice()
                .try_into()
                .map_err(|_| ErrorKind::InvalidEcdsaKey)?,
        ),
        _ => return Err(ErrorKind::InvalidAlgorithm.into()),
    };
    Ok(Box::new(verifier))
}
#[cfg(feature = "chatgpt-plan")]
pub(crate) fn jwt_backend() -> io::Result<()> {
    use jsonwebtoken::{
        crypto::{CryptoProvider, KeyUtils},
        errors::ErrorKind,
    };
    // This application consumes public JWKS; it never signs tokens, derives
    // public components from private keys, or computes JWK thumbprints.
    static PROVIDER: CryptoProvider = CryptoProvider {
        signer_factory: |_, _| Err(ErrorKind::UnsupportedAlgorithm.into()),
        verifier_factory: ring_verifier,
        key_utils: KeyUtils {
            rsa_pub_components_from_private_key: |_| Err(ErrorKind::UnsupportedAlgorithm.into()),
            rsa_pub_components_from_public_key: |_| Err(ErrorKind::UnsupportedAlgorithm.into()),
            ec_pub_components_from_private_key: |_, _| Err(ErrorKind::UnsupportedAlgorithm.into()),
            ed_pub_components_from_private_key: |_, _| Err(ErrorKind::UnsupportedAlgorithm.into()),
            compute_digest: |_, _| Err(ErrorKind::UnsupportedAlgorithm.into()),
        },
    };
    let _ = PROVIDER.install_default();
    if CryptoProvider::try_get_default().is_some_and(|p| std::ptr::eq(p, &PROVIDER)) {
        Ok(())
    } else {
        Err(error("unexpected JWT crypto provider"))
    }
}
