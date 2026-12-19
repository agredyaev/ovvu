//! Bounded, separately approved reads of explicitly named project files.
use crate::providers::support::{open_at, random};
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    ffi::{CStr, CString},
    fs::{File, OpenOptions, Permissions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};

const READ_BYTES: usize = 8 * 1024;
const SEARCH_BYTES: usize = 64 * 1024;
const SEARCH_FILES: usize = 8;
const SEARCH_HITS: usize = 32;

fn unavailable() -> io::Error {
    io::Error::other("project file unavailable or outside read scope/budget")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReadFile<'a> {
    #[serde(borrow)]
    path: Cow<'a, str>,
    offset: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SearchFiles<'a> {
    #[serde(borrow)]
    paths: Vec<Cow<'a, str>>,
    #[serde(borrow)]
    query: Cow<'a, str>,
}

pub(crate) fn valid_path(path: &str) -> bool {
    path.len() <= 512
        && !path.chars().any(|c| c.is_control() || c == '\\')
        && path
            .split('/')
            .all(|c| !c.is_empty() && c != "." && c != "..")
}

impl ReadFile<'_> {
    pub(crate) fn valid(&self) -> bool {
        valid_path(&self.path)
    }
}

impl SearchFiles<'_> {
    pub(crate) fn valid(&self) -> bool {
        (1..=SEARCH_FILES).contains(&self.paths.len())
            && (1..=256).contains(&self.query.len())
            && !self.query.chars().any(char::is_control)
            && self
                .paths
                .iter()
                .enumerate()
                .all(|(i, path)| valid_path(path) && !self.paths[..i].contains(path))
    }
}

#[derive(Serialize)]
struct Hit<'a> {
    path: &'a str,
    line: usize,
}
#[derive(Serialize)]
struct Report<'a> {
    hits: Vec<Hit<'a>>,
    truncated: bool,
}

#[derive(Clone)]
pub(crate) struct Root {
    pub(crate) path: PathBuf,
    device: u64,
    inode: u64,
}

impl Root {
    pub(crate) fn new(path: PathBuf) -> io::Result<Self> {
        let path = path.canonicalize()?;
        let meta = std::fs::metadata(&path)?;
        if !meta.is_dir() || path.to_str().is_none() {
            return Err(unavailable());
        }
        Ok(Self {
            path,
            device: meta.dev(),
            inode: meta.ino(),
        })
    }

    fn open(&self) -> io::Result<File> {
        let root = open_root(&self.path)?;
        let meta = root.metadata()?;
        if meta.dev() != self.device || meta.ino() != self.inode {
            return Err(unavailable());
        }
        Ok(root)
    }

    pub(crate) fn test_directory(&self, path: &str) -> io::Result<(PathBuf, u64)> {
        let root = self.open()?;
        if path == "." {
            return Ok((self.path.clone(), self.inode));
        }
        let (parent, name) = parent_at(&root, self.device, path)?;
        let directory = open_at(
            parent.as_ref().unwrap_or(&root),
            &name,
            libc::O_RDONLY | libc::O_DIRECTORY,
        )?;
        let meta = directory.metadata()?;
        if meta.dev() != self.device {
            return Err(unavailable());
        }
        let resolved = self.path.join(path);
        if resolved.canonicalize()? != resolved {
            return Err(unavailable());
        }
        Ok((resolved, meta.ino()))
    }

    pub(crate) fn read(&self, request: &ReadFile<'_>) -> io::Result<impl Serialize> {
        #[derive(Serialize)]
        struct Page<'a> {
            path: &'a str,
            offset: u64,
            next_offset: Option<u64>,
            text: String,
        }

        let root = self.open()?;
        let mut file = open_file(&root, self.device, &request.path)?;
        if request.offset > file.metadata()?.len() {
            return Err(unavailable());
        }
        file.seek(SeekFrom::Start(request.offset))?;
        let mut bytes = Vec::new();
        file.take((READ_BYTES + 1) as u64).read_to_end(&mut bytes)?;
        let more = bytes.len() > READ_BYTES;
        bytes.truncate(READ_BYTES);
        if let Err(e) = str::from_utf8(&bytes) {
            if !more || e.error_len().is_some() {
                return Err(unavailable());
            }
            bytes.truncate(e.valid_up_to());
        }
        let text = String::from_utf8(bytes).map_err(|_| unavailable())?;
        if text.contains('\0') {
            return Err(unavailable());
        }
        Ok(Page {
            path: &request.path,
            offset: request.offset,
            next_offset: more.then_some(request.offset + text.len() as u64),
            text,
        })
    }

    pub(crate) fn search<'a>(
        &self,
        request: &'a SearchFiles<'a>,
    ) -> io::Result<impl Serialize + use<'a>> {
        let root = self.open()?;
        let mut bytes = Vec::new();
        let mut hits = Vec::new();
        for path in &request.paths {
            bytes.clear();
            let file = open_file(&root, self.device, path)?;
            file.take((SEARCH_BYTES + 1) as u64)
                .read_to_end(&mut bytes)?;
            if bytes.len() > SEARCH_BYTES {
                return Err(unavailable());
            }
            let text = str::from_utf8(&bytes).map_err(|_| unavailable())?;
            if text.contains('\0') {
                return Err(unavailable());
            }
            for (i, line) in text.lines().enumerate() {
                if line.contains(request.query.as_ref()) {
                    if hits.len() == SEARCH_HITS {
                        return Ok(Report {
                            hits,
                            truncated: true,
                        });
                    }
                    hits.push(Hit { path, line: i + 1 });
                }
            }
        }
        Ok(Report {
            hits,
            truncated: false,
        })
    }
}

fn open_root(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
}

fn open_file(root: &File, device: u64, path: &str) -> io::Result<File> {
    let (parent, name) = parent_at(root, device, path)?;
    regular_at(parent.as_ref().unwrap_or(root), device, &name)
}

fn parent_at(root: &File, device: u64, path: &str) -> io::Result<(Option<File>, CString)> {
    if !valid_path(path) {
        return Err(unavailable());
    }
    let mut previous: Option<File> = None;
    let (parents, leaf) = path.rsplit_once('/').unwrap_or(("", path));
    for part in parents.split('/').filter(|part| !part.is_empty()) {
        let name = CString::new(part).map_err(|_| unavailable())?;
        let directory = open_at(
            previous.as_ref().unwrap_or(root),
            &name,
            libc::O_RDONLY | libc::O_DIRECTORY,
        )?;
        if directory.metadata()?.dev() != device {
            return Err(unavailable());
        }
        previous = Some(directory);
    }
    Ok((previous, CString::new(leaf).map_err(|_| unavailable())?))
}

fn regular_at(parent: &File, device: u64, name: &CStr) -> io::Result<File> {
    let file = open_at(parent, name, libc::O_RDONLY)?;
    let meta = file.metadata()?;
    if meta.is_file() && meta.nlink() == 1 && meta.dev() == device {
        Ok(file)
    } else {
        Err(unavailable())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EditFile<'a> {
    #[serde(borrow)]
    pub(crate) path: Cow<'a, str>,
    pub(crate) offset: usize,
    #[serde(borrow)]
    pub(crate) before: Cow<'a, str>,
    #[serde(borrow)]
    pub(crate) after: Cow<'a, str>,
}

impl EditFile<'_> {
    pub(crate) fn valid(&self) -> bool {
        valid_path(&self.path)
            && !self
                .path
                .split('/')
                .any(|part| part.eq_ignore_ascii_case(".git") || part.eq_ignore_ascii_case(".ovvu"))
            && !self.before.is_empty()
            && self.before != self.after
            && !self.before.contains('\0')
            && !self.after.contains('\0')
            && self.offset <= SEARCH_BYTES
    }

    fn replacement_end(&self, source: &[u8]) -> io::Result<usize> {
        let end = self
            .offset
            .checked_add(self.before.len())
            .ok_or_else(unavailable)?;
        if source.get(self.offset..end) != Some(self.before.as_bytes())
            || source.len() - self.before.len() + self.after.len() > SEARCH_BYTES
        {
            return Err(io::Error::other(
                "project edit does not match the file or exceeds budget",
            ));
        }
        Ok(end)
    }
}

#[derive(PartialEq, Eq)]
struct Version {
    inode: u64,
    mode: u32,
    group: u32,
    hash: [u8; 32],
}

fn file_version(file: &File, bytes: &mut Vec<u8>) -> io::Result<Version> {
    let meta = file.metadata()?;
    // The edit replaces one ordinary user-owned file. Reject special mode bits.
    if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o7000 != 0 {
        return Err(unavailable());
    }
    bytes.clear();
    file.take((SEARCH_BYTES + 1) as u64).read_to_end(bytes)?;
    if bytes.len() > SEARCH_BYTES || bytes.contains(&0) || str::from_utf8(bytes).is_err() {
        return Err(unavailable());
    }
    Ok(Version {
        inode: meta.ino(),
        mode: meta.mode() & 0o777,
        group: meta.gid(),
        hash: digest(&SHA256, bytes)
            .as_ref()
            .try_into()
            .expect("SHA256 width"),
    })
}

pub(crate) struct PendingEdit<'action> {
    root: Root,
    request: EditFile<'action>,
    version: Version,
    parent_inode: u64,
}

impl Root {
    pub(crate) fn prepare_edit<'action>(
        &self,
        request: EditFile<'action>,
    ) -> io::Result<PendingEdit<'action>> {
        let root = self.open()?;
        let (parent, name) = parent_at(&root, self.device, &request.path)?;
        let parent = parent.as_ref().unwrap_or(&root);
        let mut bytes = Vec::new();
        let version = file_version(&regular_at(parent, self.device, &name)?, &mut bytes)?;
        request.replacement_end(&bytes)?;
        Ok(PendingEdit {
            root: self.clone(),
            request,
            version,
            parent_inode: parent.metadata()?.ino(),
        })
    }
}

#[derive(Serialize)]
pub(crate) struct EditResult {
    status: &'static str,
}

impl PendingEdit<'_> {
    pub(crate) fn apply(self) -> io::Result<EditResult> {
        let stale = || {
            Ok(EditResult {
                status: "stale; request a fresh edit",
            })
        };
        let root = self.root.open()?;
        let (parent, name) = parent_at(&root, self.root.device, &self.request.path)?;
        let parent = parent.as_ref().unwrap_or(&root);
        if parent.metadata()?.ino() != self.parent_inode {
            return stale();
        }
        // The owned directory descriptor holds the advisory lock through sync.
        // SAFETY: parent is an open directory descriptor.
        if unsafe { libc::flock(parent.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut bytes = Vec::new();
        let version = |directory: &File, bytes: &mut Vec<u8>| {
            file_version(&regular_at(directory, self.root.device, &name)?, bytes)
        };
        let source = regular_at(parent, self.root.device, &name)?;
        if file_version(&source, &mut bytes)? != self.version {
            return stale();
        }
        let end = self.request.replacement_end(&bytes)?;
        let temp_name = CString::new(format!(
            ".ovvu-edit-{:032x}",
            u128::from_ne_bytes(random()?)
        ))
        .expect("ASCII temporary name");
        let mut file = open_at(
            parent,
            &temp_name,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
        )?;
        let mut renamed = false;
        let result = (|| {
            if file.metadata()?.gid() != self.version.group {
                return Err(unavailable());
            }
            file.write_all(&bytes[..self.request.offset])?;
            file.write_all(self.request.after.as_bytes())?;
            file.write_all(&bytes[end..])?;
            copy_edit_metadata(&source, &file)?;
            file.set_permissions(Permissions::from_mode(self.version.mode))?;
            file.sync_all()?;

            // Re-resolve the approved path and recheck all bytes immediately before rename.
            let root = self.root.open()?;
            let (current, _) = parent_at(&root, self.root.device, &self.request.path)?;
            let current = current.as_ref().unwrap_or(&root);
            if current.metadata()?.ino() != self.parent_inode
                || version(current, &mut bytes)? != self.version
            {
                return stale();
            }
            // SAFETY: both names are validated components of the held directory.
            if unsafe {
                libc::renameat(
                    parent.as_raw_fd(),
                    temp_name.as_ptr(),
                    parent.as_raw_fd(),
                    name.as_ptr(),
                )
            } != 0
            {
                return Err(io::Error::last_os_error());
            }
            renamed = true;
            parent.sync_all()?;
            Ok(EditResult { status: "applied" })
        })();
        if !renamed {
            // SAFETY: remove only the temporary name created by this invocation.
            if unsafe { libc::unlinkat(parent.as_raw_fd(), temp_name.as_ptr(), 0) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        result
    }
}

#[cfg(target_os = "macos")]
fn copy_edit_metadata(source: &File, destination: &File) -> io::Result<()> {
    // SAFETY: both descriptors remain open and a null copy state is supported.
    let result = unsafe {
        libc::fcopyfile(
            source.as_raw_fd(),
            destination.as_raw_fd(),
            std::ptr::null_mut(),
            libc::COPYFILE_ACL | libc::COPYFILE_XATTR,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "linux")]
fn copy_edit_metadata(source: &File, destination: &File) -> io::Result<()> {
    for file in [source, destination] {
        // SAFETY: an open descriptor and null buffer request the names' size.
        match unsafe { libc::flistxattr(file.as_raw_fd(), std::ptr::null_mut(), 0) } {
            0 => {}
            size if size > 0 => return Err(unavailable()),
            _ => return Err(io::Error::last_os_error()),
        }
    }
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn copy_edit_metadata(_: &File, _: &File) -> io::Result<()> {
    Err(unavailable())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, hint::black_box, time::Instant};

    #[test]
    #[ignore = "matched project search A/B against eager whole-corpus oracle"]
    fn project_search_ab() {
        let path =
            std::env::temp_dir().join(format!("ovvu-project-search-ab-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        struct Remove(PathBuf);
        impl Drop for Remove {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Remove(path.clone());
        let root = Root::new(path.clone()).unwrap();
        let request = SearchFiles {
            paths: (0..SEARCH_FILES)
                .map(|i| format!("source-{i}").into())
                .collect(),
            query: "needle".into(),
        };
        let body = format!("{}needle\n", "variable = value\n".repeat(3000));
        for file in &request.paths {
            fs::write(path.join(file.as_ref()), &body).unwrap();
        }

        let eager = || {
            let dir = root.open().unwrap();
            let files: Vec<_> = request
                .paths
                .iter()
                .map(|name| {
                    let mut bytes = String::new();
                    open_file(&dir, root.device, name)
                        .unwrap()
                        .take((SEARCH_BYTES + 1) as u64)
                        .read_to_string(&mut bytes)
                        .unwrap();
                    assert!(bytes.len() <= SEARCH_BYTES && !bytes.contains('\0'));
                    bytes
                })
                .collect();
            let hits: Vec<_> = files
                .iter()
                .zip(&request.paths)
                .flat_map(|(source, path)| {
                    source
                        .lines()
                        .enumerate()
                        .filter(|(_, text)| text.contains("needle"))
                        .map(|(line, _)| Hit {
                            line: line + 1,
                            path,
                        })
                })
                .collect();
            serde_json::to_value(Report {
                hits,
                truncated: false,
            })
            .unwrap()
        };
        let bounded = || serde_json::to_value(root.search(&request).unwrap()).unwrap();
        let expected = eager();
        assert_eq!(bounded(), expected);

        let mut elapsed = [Vec::new(), Vec::new()];
        for round in 0..53 {
            for arm in [round % 2, 1 - round % 2] {
                let start = Instant::now();
                for _ in 0..16 {
                    let result = if arm == 0 { eager() } else { bounded() };
                    assert_eq!(black_box(result), expected);
                }
                if round >= 2 {
                    elapsed[arm].push(start.elapsed().as_nanos() / 16);
                }
            }
        }
        for (arm, samples) in ["eager", "bounded"].into_iter().zip(&mut elapsed) {
            println!("{arm} raw_batch_mean_ns={samples:?}");
            samples.sort_unstable();
            println!(
                "{arm} p50_ns={} p95_ns={} batches={}",
                samples[25],
                samples[48],
                samples.len()
            );
        }
    }
}
