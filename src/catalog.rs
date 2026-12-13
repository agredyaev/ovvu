//! Shared local metadata, not a permission grant or executable registry.
//! Catalog indices are valid only while borrowing this catalog.
use crate::columns::BytesColumn;

const MAX_ENTRIES: usize = 1024;
const MAX_NAME: usize = 128;
const MAX_DESCRIPTION: usize = 4096;
const MAX_DETAIL: usize = 64 * 1024;
const MAX_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryKind {
    Tool,
    Skill,
}

/// Names, descriptions, and schema bytes are independent columns.
/// Skill bodies are deliberately not loaded or stored here. The admitted
/// empty/nonempty detail invariant encodes Skill/Tool; no separate kind column.
#[derive(Default)]
pub struct Catalog {
    names: BytesColumn,
    descriptions: BytesColumn,
    details: BytesColumn,
}

impl Catalog {
    pub fn len(&self) -> usize {
        self.names.len()
    }
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// Build from trusted, already normalized metadata. Tool schemas are
    /// opaque UTF-8 here; JSON/schema validation belongs at the adapter.
    /// Skill details must be empty: the path is derived from the name.
    pub fn add(
        &mut self,
        kind: EntryKind,
        name: &str,
        description: &str,
        detail: &str,
    ) -> Result<usize, &'static str> {
        self.add_row(kind, name, description, detail, true)
    }

    // Only discovery transactions may defer uniqueness until their final
    // validation. No caller can observe these rows before commit/rollback.
    pub(crate) fn add_discovered(
        &mut self,
        kind: EntryKind,
        name: &str,
        description: &str,
        detail: &str,
    ) -> Result<usize, &'static str> {
        self.add_row(kind, name, description, detail, false)
    }

    fn add_row(
        &mut self,
        kind: EntryKind,
        name: &str,
        description: &str,
        detail: &str,
        unique: bool,
    ) -> Result<usize, &'static str> {
        if name.is_empty()
            || name.len() > MAX_NAME
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        {
            return Err("invalid catalog name");
        }
        if kind == EntryKind::Skill && (!crate::skills::valid_name(name) || !detail.is_empty()) {
            return Err("invalid skill name or redundant locator");
        }
        if description.len() > MAX_DESCRIPTION
            || (kind == EntryKind::Tool && detail.is_empty())
            || detail.len() > MAX_DETAIL
        {
            return Err("invalid catalog metadata size");
        }
        if self.len() >= MAX_ENTRIES {
            return Err("catalog entry budget exhausted");
        }
        let bytes = self.names.byte_len() + self.descriptions.byte_len() + self.details.byte_len();
        if bytes + name.len() + description.len() + detail.len() > MAX_BYTES {
            return Err("catalog byte budget exhausted");
        }
        if unique && self.find(kind, name).is_some() {
            return Err("duplicate catalog name");
        }
        // No column changes length unless all allocations can succeed.
        self.names.reserve(name.len())?;
        self.descriptions.reserve(description.len())?;
        self.details.reserve(detail.len())?;
        let i = self.len();
        self.names.push_reserved(name.as_bytes());
        self.descriptions.push_reserved(description.as_bytes());
        self.details.push_reserved(detail.as_bytes());
        Ok(i)
    }

    // Sort only temporary row IDs, never the canonical column order or
    // strings. Bounded 2 KiB stack scratch; O(n log n) comparisons instead
    // of a full linear lookup for every discovered row.
    pub(crate) fn validate_discovered(&self) -> Result<(), &'static str> {
        if self.len() < 2 {
            return Ok(());
        }
        let mut order = [0u16; MAX_ENTRIES];
        let order = &mut order[..self.len()];
        for (i, slot) in order.iter_mut().enumerate() {
            *slot = i as u16;
        }
        let key = |i: u16| {
            let i = usize::from(i);
            (
                self.details.empty_at(i).expect("aligned columns"),
                self.names.get(i).expect("aligned columns"),
            )
        };
        order.sort_unstable_by(|a, b| key(*a).cmp(&key(*b)));
        if order.windows(2).any(|p| key(p[0]) == key(p[1])) {
            return Err("duplicate catalog name");
        }
        Ok(())
    }

    pub fn kind(&self, index: usize) -> Option<EntryKind> {
        Some(if self.details.empty_at(index)? {
            EntryKind::Skill
        } else {
            EntryKind::Tool
        })
    }
    pub fn name(&self, index: usize) -> Option<&str> {
        std::str::from_utf8(self.names.get(index)?).ok()
    }
    pub fn description(&self, index: usize) -> Option<&str> {
        std::str::from_utf8(self.descriptions.get(index)?).ok()
    }
    pub fn detail(&self, index: usize) -> Option<&str> {
        std::str::from_utf8(self.details.get(index)?).ok()
    }
    pub fn find(&self, kind: EntryKind, name: &str) -> Option<usize> {
        let empty = kind == EntryKind::Skill;
        self.names
            .rows()
            .zip(self.details.empty_rows())
            .position(|(bytes, is_empty)| is_empty == empty && bytes == name.as_bytes())
    }

    /// Load one selected skill into caller-owned scratch, from a trusted root.
    /// No instruction is retained in the catalog or automatically transmitted.
    /// The caller must enforce trust scope and authorize the root.
    pub fn load_skill(
        &self,
        root: &std::path::Path,
        name: &str,
        scratch: &mut String,
    ) -> std::io::Result<()> {
        scratch.clear();
        self.find(EntryKind::Skill, name)
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "unknown skill"))?;
        crate::skills::load(root, name, scratch)
    }

    /// One explicitly authorized skills root per catalog. On error, discard
    /// only rows appended by this discovery call; existing tools are unchanged.
    pub fn discover_skills(
        &mut self,
        root: &std::path::Path,
        scratch: &mut String,
    ) -> std::io::Result<usize> {
        let start = self.len();
        let result = crate::skills::discover(root, self, scratch).and_then(|n| {
            self.validate_discovered()
                .map(|()| n)
                .map_err(std::io::Error::other)
        });
        scratch.clear();
        if result.is_err() {
            self.truncate(start);
        }
        result
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        self.names.truncate(len);
        self.descriptions.truncate(len);
        self.details.truncate(len);
    }

    /// Prototype normalized action envelope: exact qualified tool name,
    /// colon-space, opaque arguments. This resolves metadata only.
    /// No argument-schema validation, permission grant or execution.
    pub fn resolve_action<'a>(&self, action: &'a str) -> Option<(usize, &'a str)> {
        let (i, _, args) = self.resolve_named_action(action)?;
        Some((i, args))
    }

    // Only the first MAX_NAME + 1 bytes can contain a valid delimiter.
    // Colon is ASCII and forbidden inside admitted names, so this boundary
    // also preserves UTF-8 slicing and rejects every invalid prefix.
    pub(crate) fn resolve_named_action<'a>(
        &self,
        action: &'a str,
    ) -> Option<(usize, &'a str, &'a str)> {
        let colon = action
            .as_bytes()
            .iter()
            .take(MAX_NAME + 1)
            .position(|&b| b == b':')?;
        let (name, suffix) = action.split_at(colon);
        let args = suffix.strip_prefix(": ")?;
        Some((self.find(EntryKind::Tool, name)?, name, args))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_names_and_independent_columns() {
        let mut c = Catalog::default();
        assert!(c.is_empty());
        assert_eq!(c.add(EntryKind::Tool, "mock.echo", "Echo", "{}"), Ok(0));
        assert_eq!(c.add(EntryKind::Skill, "mock-echo", "", ""), Ok(1));
        assert_eq!(
            c.add(
                EntryKind::Tool,
                "mock.read",
                "Прочитать",
                "{\"type\":\"object\"}"
            ),
            Ok(2)
        );
        assert_eq!(c.len(), 3);
        assert_eq!(c.kind(1), Some(EntryKind::Skill));
        assert_eq!(c.name(2), Some("mock.read"));
        assert_eq!(c.description(1), Some(""));
        assert_eq!(c.description(2), Some("Прочитать"));
        assert_eq!(c.detail(1), Some(""));
        assert_eq!(c.find(EntryKind::Tool, "mock.echo"), Some(0));
        assert_eq!(c.find(EntryKind::Skill, "mock-echo"), Some(1));
        assert_eq!(c.find(EntryKind::Tool, "mock"), None);
        assert_eq!(c.name(3), None);
        assert_eq!(c.detail(usize::MAX), None);
    }

    #[test]
    fn rejected_rows_do_not_desynchronize_columns() {
        let mut c = Catalog::default();
        c.add(EntryKind::Tool, "mock.echo", "Echo", "{}").unwrap();
        for name in ["mock.echo", "", "mock.echo: x", "mock echo", "mock\nx"] {
            assert!(c.add(EntryKind::Tool, name, "", "{}").is_err());
        }
        assert!(c.add(EntryKind::Tool, "other", "", "").is_err());
        assert!(
            c.add(EntryKind::Tool, "other", "", &"x".repeat(MAX_DETAIL + 1))
                .is_err()
        );
        assert_eq!(c.len(), 1);
        assert_eq!(c.names.len(), 1);
        assert_eq!(c.descriptions.len(), 1);
        assert_eq!(c.details.len(), 1);
        assert_eq!(c.add(EntryKind::Skill, "other", "Other", ""), Ok(1));
        assert_eq!(c.detail(1), Some(""));
    }

    #[test]
    fn action_resolution_does_not_confuse_skills_or_prefixes() {
        let mut c = Catalog::default();
        c.add(EntryKind::Tool, "mock.echo", "", "{}").unwrap();
        c.add(EntryKind::Skill, "mock-skill", "", "").unwrap();
        assert_eq!(
            c.resolve_action("mock.echo: hello: world"),
            Some((0, "hello: world"))
        );
        for action in [
            "mock.echo",
            "mock.echo2: hello",
            " mock.echo: hello",
            "mock-skill: hello",
            "MOCK.echo: hello",
        ] {
            assert_eq!(c.resolve_action(action), None);
        }
    }

    #[test]
    fn discovery_validation_preserves_order_and_rejects_cross_batch_duplicates() {
        let mut c = Catalog::default();
        c.add(EntryKind::Tool, "z", "", "{}").unwrap();
        c.add_discovered(EntryKind::Skill, "z", "", "").unwrap();
        c.add_discovered(EntryKind::Tool, "a", "", "{}").unwrap();
        assert_eq!(c.validate_discovered(), Ok(()));
        assert_eq!(c.name(0), Some("z"));
        assert_eq!(c.kind(1), Some(EntryKind::Skill));
        assert_eq!(c.name(2), Some("a"));
        c.add_discovered(EntryKind::Tool, "z", "", "{}").unwrap();
        assert_eq!(c.validate_discovered(), Err("duplicate catalog name"));
        c.truncate(3);
        assert_eq!(c.validate_discovered(), Ok(()));
    }

    #[test]
    fn bounds_entries_and_payload_independently() {
        let mut c = Catalog::default();
        for i in 0..MAX_ENTRIES {
            c.add(EntryKind::Tool, &format!("t{i}"), "", "{}").unwrap();
        }
        assert!(c.add(EntryKind::Tool, "extra", "", "{}").is_err());
        assert_eq!(c.len(), MAX_ENTRIES);
        let mut c = Catalog::default();
        let detail = "x".repeat(MAX_DETAIL);
        for i in 0..127 {
            c.add(EntryKind::Tool, &format!("t{i}"), "", &detail)
                .unwrap();
        }
        assert!(c.add(EntryKind::Tool, "overflow", "", &detail).is_err());
        assert_eq!(c.len(), 127);
    }

    #[test]
    fn derived_kind_preserves_same_name_across_namespaces_and_rollback() {
        let mut c = Catalog::default();
        #[cfg(target_pointer_width = "64")]
        assert_eq!(std::mem::size_of::<Catalog>(), 144);
        assert_eq!(c.add(EntryKind::Skill, "echo", "", ""), Ok(0));
        assert_eq!(c.add(EntryKind::Tool, "echo", "", "{}"), Ok(1));
        assert_eq!(c.find(EntryKind::Skill, "echo"), Some(0));
        assert_eq!(c.find(EntryKind::Tool, "echo"), Some(1));
        assert_eq!(c.resolve_action("echo: {}"), Some((1, "{}")));
        assert!(c.add(EntryKind::Skill, "bad", "", "{}").is_err());
        assert!(c.add(EntryKind::Tool, "bad", "", "").is_err());
        assert_eq!(c.kind(2), None);
        assert_eq!(c.kind(usize::MAX), None);
        c.truncate(1);
        assert_eq!(c.find(EntryKind::Tool, "echo"), None);
        assert_eq!(c.kind(0), Some(EntryKind::Skill));
        assert_eq!(c.add(EntryKind::Tool, "echo", "", "{}"), Ok(1));
    }
}
