//! Discovery and lazy loading from one explicitly trusted, stable skills root.
//! Not a sandbox against hostile concurrent filesystem changes.
use crate::catalog::{Catalog, EntryKind};
use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Read},
    path::Path,
};

const MAX_SKILL_BYTES: usize = 256 * 1024;
const MAX_HEADER: usize = 16 * 1024;
const MAX_ROOT_ENTRIES: usize = 4096;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn open_skill(root: &Path, name: &str) -> io::Result<File> {
    if !valid_name(name) {
        return Err(invalid("invalid skill name"));
    }
    let dir = root.join(name);
    if !fs::symlink_metadata(&dir)?.file_type().is_dir() {
        return Err(invalid("skill directory is not a real directory"));
    }
    let path = dir.join("SKILL.md");
    if !fs::symlink_metadata(&path)?.file_type().is_file() {
        return Err(invalid("skill is not a regular file"));
    }
    let file = File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > MAX_SKILL_BYTES as u64 {
        return Err(invalid("invalid skill file size or type"));
    }
    Ok(file)
}

/// Load only when requested. No instruction cache or automatic execution.
pub(crate) fn load(root: &Path, name: &str, scratch: &mut String) -> io::Result<()> {
    load_bounded(root, name, scratch, MAX_SKILL_BYTES)
}

pub(crate) fn load_bounded(
    root: &Path,
    name: &str,
    scratch: &mut String,
    limit: usize,
) -> io::Result<()> {
    scratch.clear();
    let limit = limit.min(MAX_SKILL_BYTES);
    let result = (|| {
        let root = root.canonicalize()?;
        open_skill(&root, name)?
            .take((limit + 1) as u64)
            .read_to_string(scratch)?;
        if scratch.len() > limit {
            return Err(invalid("skill body exceeds budget"));
        }
        Ok(())
    })();
    if result.is_err() {
        scratch.clear();
    }
    result
}

// Deliberately small flat scalar subset, not a YAML implementation.
// Reject escapes, flow collections, tags, anchors, block and folded scalars.
fn scalar(value: &str) -> io::Result<&str> {
    let v = value.trim();
    let first = v
        .as_bytes()
        .first()
        .copied()
        .ok_or_else(|| invalid("empty metadata value"))?;
    let text = match first {
        b'\'' | b'"' => {
            if v.len() < 2 || v.as_bytes().last() != Some(&first) {
                return Err(invalid("unsupported quoted metadata"));
            }
            let inner = &v[1..v.len() - 1];
            if inner.as_bytes().contains(&first) || (first == b'"' && inner.contains('\\')) {
                return Err(invalid("unsupported metadata escape"));
            }
            inner
        }
        _ => {
            if b"-?:,[]{}#&*!|>%@".contains(&first)
                || first == 96
                || v.contains(": ")
                || v.contains(" #")
                || v.ends_with(':')
            {
                return Err(invalid("unsupported metadata scalar"));
            }
            v
        }
    };
    if text.trim().is_empty() || text.chars().any(char::is_control) {
        return Err(invalid("invalid metadata text"));
    }
    Ok(text)
}

/// Parse two required fields without an AST, map or owned field copies.
/// Other supported flat fields are validated then ignored.
fn metadata<'a>(header: &'a str, expected: &str) -> io::Result<&'a str> {
    let mut name = None;
    let mut description = None;
    let mut seen = 0u8;
    for line in header.lines().skip(1) {
        if line == "---" {
            break;
        }
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line
            .split_once(':')
            .ok_or_else(|| invalid("unsupported metadata line"))?;
        if !value.starts_with(' ') {
            return Err(invalid("metadata requires colon-space"));
        }
        let bit = match key {
            "name" => 1,
            "description" => 2,
            "license" => 4,
            "compatibility" => 8,
            "allowed-tools" => 16,
            _ => return Err(invalid("unsupported metadata field")),
        };
        if seen & bit != 0 {
            return Err(invalid("duplicate metadata field"));
        }
        seen |= bit;
        let value = scalar(value)?;
        match key {
            "name" => name = Some(value),
            "description" => description = Some(value),
            _ => {}
        }
    }
    if name != Some(expected) {
        return Err(invalid("skill name must match directory"));
    }
    let d = description.ok_or_else(|| invalid("missing skill description"))?;
    if d.chars().count() > 1024 {
        return Err(invalid("skill description exceeds budget"));
    }
    Ok(d)
}

fn read_header(file: File, scratch: &mut String) -> io::Result<()> {
    scratch.clear();
    // Bound physical reads too, including BufReader read-ahead.
    let mut input = BufReader::new(file.take(MAX_HEADER as u64));
    if input.read_line(scratch)? == 0 || !matches!(scratch.as_str(), "---\n" | "---\r\n") {
        return Err(invalid("missing skill frontmatter"));
    }
    loop {
        let offset = scratch.len();
        if input.read_line(scratch)? == 0 {
            return Err(invalid("missing or oversized frontmatter terminator"));
        }
        if matches!(&scratch[offset..], "---\n" | "---\r\n") {
            return Ok(());
        }
    }
}

pub(crate) fn discover(
    root: &Path,
    catalog: &mut Catalog,
    scratch: &mut String,
) -> io::Result<usize> {
    let root = root.canonicalize()?;
    let start = catalog.len();
    for (i, entry) in fs::read_dir(&root)?.enumerate() {
        if i >= MAX_ROOT_ENTRIES {
            return Err(invalid("skill directory scan budget exhausted"));
        }
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        } // no symlink directories
        let path = entry.path().join("SKILL.md");
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
            Ok(_) => {}
        }
        let os_name = entry.file_name();
        let name = os_name
            .to_str()
            .ok_or_else(|| invalid("non-UTF-8 skill name"))?;
        let file = open_skill(&root, name)?;
        read_header(file, scratch)?;
        let description = metadata(scratch, name)?;
        catalog
            .add_discovered(EntryKind::Skill, name, description, "")
            .map_err(io::Error::other)?;
    }
    Ok(catalog.len() - start)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };
    static NEXT: AtomicU64 = AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "ovvu-skill-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn skill(&self, name: &str, content: impl AsRef<[u8]>) {
            fs::create_dir_all(self.0.join(name)).unwrap();
            fs::write(self.0.join(name).join("SKILL.md"), content).unwrap();
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn lazy_read_reuses_caller_scratch_and_sees_file_changes() {
        let p = Temp::new();
        let mut c = Catalog::default();
        c.add(EntryKind::Skill, "dod", "DOD", "").unwrap();
        let mut scratch = String::new();
        assert!(c.load_skill(&p.0, "dod", &mut scratch).is_err());
        assert!(scratch.is_empty());
        p.skill("dod", "# DOD\nДанные");
        c.load_skill(&p.0, "dod", &mut scratch).unwrap();
        assert_eq!(scratch, "# DOD\nДанные");
        p.skill("dod", "updated");
        c.load_skill(&p.0, "dod", &mut scratch).unwrap();
        assert_eq!(scratch, "updated");
        assert!(c.load_skill(&p.0, "unknown", &mut scratch).is_err());
        assert!(scratch.is_empty());
    }

    #[test]
    fn rejects_traversal_and_ambiguous_names() {
        let p = Temp::new();
        p.skill("ok", "ok");
        let mut scratch = String::new();
        for name in [
            "..", "/ok", "./ok", "x/../ok", "x\\ok", "C:", "x:stream", "x.", "x\n", "-x", "x-",
            "x--y", "X", "x_y", "",
        ] {
            scratch.push_str("stale");
            assert!(load(&p.0, name, &mut scratch).is_err(), "{name:?}");
            assert!(scratch.is_empty());
        }
        load(&p.0, "ok", &mut scratch).unwrap();
        assert_eq!(scratch, "ok");
    }

    #[test]
    fn bounds_bytes_and_rejects_bad_utf8_and_nonfiles() {
        let p = Temp::new();
        let mut scratch = String::new();
        p.skill("ok", "x".repeat(MAX_SKILL_BYTES));
        load(&p.0, "ok", &mut scratch).unwrap();
        assert_eq!(scratch.len(), MAX_SKILL_BYTES);
        p.skill("ok", "x".repeat(MAX_SKILL_BYTES + 1));
        assert!(load(&p.0, "ok", &mut scratch).is_err());
        assert!(scratch.is_empty());
        p.skill("ok", [0xff]);
        assert!(load(&p.0, "ok", &mut scratch).is_err());
        assert!(scratch.is_empty());
        let path = p.0.join("ok/SKILL.md");
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(load(&p.0, "ok", &mut scratch).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinks_in_leaf_and_intermediate_directory() {
        use std::os::unix::fs::symlink;
        let p = Temp::new();
        let outside = Temp::new();
        outside.skill("ok", "outside");
        fs::create_dir(p.0.join("leaf")).unwrap();
        symlink(outside.0.join("ok/SKILL.md"), p.0.join("leaf/SKILL.md")).unwrap();
        symlink(outside.0.join("ok"), p.0.join("link")).unwrap();
        let mut scratch = String::new();
        for name in ["leaf", "link"] {
            assert!(load(&p.0, name, &mut scratch).is_err());
            assert!(scratch.is_empty());
        }
    }

    #[test]
    fn catalog_does_not_load_tool_as_skill() {
        let p = Temp::new();
        p.skill("test", "not authority");
        let mut c = Catalog::default();
        c.add(EntryKind::Tool, "test", "", "{}").unwrap();
        let mut scratch = String::from("stale");
        assert!(c.load_skill(&p.0, "test", &mut scratch).is_err());
        assert!(scratch.is_empty());
    }

    #[test]
    fn discovers_flat_metadata_without_loading_body_or_storing_path() {
        let p = Temp::new();
        let mut body =
            b"---\nname: dod\ndescription: \"Data: oriented design\"\nlicense: MIT\n---\n".to_vec();
        body.extend([0xff; 20]); // invalid body is not decoded at discovery
        p.skill("dod", body);
        p.skill(
            "review",
            "---\r\nname: review\r\ndescription: 'Review code'\r\n---\r\nBody",
        );
        fs::create_dir(p.0.join("not-a-skill")).unwrap();
        let mut c = Catalog::default();
        let mut scratch = String::new();
        assert_eq!(c.discover_skills(&p.0, &mut scratch).unwrap(), 2);
        let i = c.find(EntryKind::Skill, "dod").unwrap();
        assert_eq!(c.description(i), Some("Data: oriented design"));
        assert_eq!(c.detail(i), Some(""));
        assert!(scratch.is_empty());
        assert!(c.load_skill(&p.0, "dod", &mut scratch).is_err());
        c.load_skill(&p.0, "review", &mut scratch).unwrap();
        assert!(scratch.ends_with("Body"));
    }

    #[test]
    fn rejects_unsupported_or_malformed_metadata() {
        for header in [
            "---\nname: wrong\ndescription: text\n---\n",
            "---\nname: ok\nname: ok\ndescription: text\n---\n",
            "---\nname: ok\ndescription: >\n  text\n---\n",
            "---\nname: ok\ndescription: *alias\n---\n",
            "---\nname: ok\ndescription: text # comment\n---\n",
            "---\nname: ok\ndescription: \"escaped\\n\"\n---\n",
            "---\nname: ok\nmetadata:\n  x: y\n---\n",
            "---\nname: ok\n---\n",
        ] {
            assert!(metadata(header, "ok").is_err(), "{header:?}");
        }
    }

    #[test]
    fn discovery_failure_rolls_back_only_appended_rows() {
        let p = Temp::new();
        p.skill("good", "---\nname: good\ndescription: valid\n---\n");
        p.skill("bad", "---\nname: wrong\ndescription: invalid\n---\n");
        let mut c = Catalog::default();
        c.add(EntryKind::Tool, "keep", "Existing", "{}").unwrap();
        let mut scratch = String::new();
        assert!(c.discover_skills(&p.0, &mut scratch).is_err());
        assert_eq!(c.len(), 1);
        assert_eq!(c.detail(0), Some("{}"));
        assert!(scratch.is_empty());
        fs::remove_dir_all(p.0.join("bad")).unwrap();
        assert_eq!(c.discover_skills(&p.0, &mut scratch).unwrap(), 1);
        assert_eq!(c.len(), 2);
        assert_eq!(c.description(1), Some("valid"));
        assert!(c.discover_skills(&p.0, &mut scratch).is_err());
        assert_eq!(c.len(), 2);
    }

    #[test]
    fn header_budget_and_terminator_are_enforced() {
        let p = Temp::new();
        let mut scratch = String::new();
        let mut c = Catalog::default();
        for body in [
            "---\nname: ok\ndescription: text\n".to_owned(),
            format!(
                "---\nname: ok\ndescription: {}\n---\n",
                "x".repeat(MAX_HEADER)
            ),
            "---\nname: ok\ndescription: text\n---".to_owned(),
        ] {
            p.skill("ok", body);
            assert!(c.discover_skills(&p.0, &mut scratch).is_err());
            assert!(c.is_empty());
            assert!(scratch.is_empty());
        }
    }
}
