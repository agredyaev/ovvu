//! Explicitly configured local tools for a bounded agent turn. No arbitrary
//! paths, endpoints or executables in provider arguments. Only the trusted
//! application owner calls execute after exact journal-bound approval.
use crate::{
    catalog::{Catalog, EntryKind},
    mcp::Rpc,
    mcp_http::LoopbackHttp,
    provider_wire::Writer,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, value::RawValue};
use std::{collections::BTreeMap, io, path::PathBuf, time::Duration};

const MAX_RESULT: usize = 64 * 1024;
fn invalid(s: &'static str) -> io::Error {
    io::Error::other(s)
}
pub(crate) fn known(name: &str) -> bool {
    matches!(
        name,
        "skills_list" | "skills_load" | "mcp_tools_list" | "mcp_tool_call"
    )
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Skill<'a> {
    name: &'a str,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Invocation<'a> {
    name: &'a str,
    #[serde(borrow)]
    arguments: std::borrow::Cow<'a, str>,
}
enum Action<'a> {
    SkillsList,
    Skill(&'a str),
    McpList,
    McpCall(Invocation<'a>),
}
fn parse(action: &str) -> io::Result<Action<'_>> {
    if action.len() > 2048 {
        return Err(invalid("local action exceeds budget"));
    }
    let (name, args) = action
        .split_once(": ")
        .ok_or_else(|| invalid("invalid local action"))?;
    let bad = |_| invalid("invalid local tool arguments");
    match name {
        "skills_list" => {
            let _: Empty = serde_json::from_str(args).map_err(bad)?;
            Ok(Action::SkillsList)
        }
        "skills_load" => {
            let a: Skill<'_> = serde_json::from_str(args).map_err(bad)?;
            if !crate::skills::valid_name(a.name) {
                return Err(invalid("invalid skill name"));
            }
            Ok(Action::Skill(a.name))
        }
        "mcp_tools_list" => {
            let _: Empty = serde_json::from_str(args).map_err(bad)?;
            Ok(Action::McpList)
        }
        "mcp_tool_call" => {
            let a: Invocation<'_> = serde_json::from_str(args).map_err(bad)?;
            if a.name.len() > 128
                || !a.name.starts_with("local.")
                || !a
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
            {
                return Err(invalid("invalid qualified tool name"));
            }
            let _: Unique<Value> = serde_json::from_str(&a.arguments).map_err(bad)?;
            Ok(Action::McpCall(a))
        }
        _ => Err(invalid("unknown local tool")),
    }
}
pub(crate) fn validate_action(action: &str) -> io::Result<()> {
    parse(action).map(|_| ())
}

// Reject duplicate property keys. The admitted schema subset is flat,
// closed object arguments with optional primitive types and enums.
// Unimplemented JSON Schema semantics fail closed, not permissively.
struct Unique<T>(BTreeMap<String, T>);
impl<'de, T: Deserialize<'de>> Deserialize<'de> for Unique<T> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Visitor<T> {
            type Value = Unique<T>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("object with unique keys")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut out = BTreeMap::new();
                while let Some((key, value)) = map.next_entry()? {
                    if out.insert(key, value).is_some() {
                        return Err(serde::de::Error::custom("duplicate key"));
                    }
                }
                Ok(Unique(out))
            }
        }
        d.deserialize_map(Visitor(std::marker::PhantomData))
    }
}
impl<T> Default for Unique<T> {
    fn default() -> Self {
        Self(BTreeMap::new())
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ObjectSchema<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(default, borrow)]
    properties: Unique<ScalarSchema<'a>>,
    #[serde(default)]
    required: Vec<&'a str>,
    #[serde(default, rename = "additionalProperties")]
    additional: Option<bool>,
    #[serde(default, rename = "description")]
    _description: Option<String>,
    #[serde(default, rename = "title")]
    _title: Option<String>,
    #[serde(default, rename = "$schema")]
    _schema: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScalarSchema<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(default, rename = "enum")]
    values: Option<Vec<Value>>,
    #[serde(default, rename = "description")]
    _description: Option<String>,
    #[serde(default, rename = "title")]
    _title: Option<String>,
}
fn schema_check(schema: &str, arguments: &str) -> io::Result<()> {
    let schema: ObjectSchema<'_> =
        serde_json::from_str(schema).map_err(|_| invalid("unsupported MCP argument schema"))?;
    let args: Unique<Value> =
        serde_json::from_str(arguments).map_err(|_| invalid("invalid MCP argument object"))?;
    if schema.kind != "object"
        || schema.additional == Some(true)
        || schema
            .required
            .iter()
            .any(|key| !schema.properties.0.contains_key(*key) || !args.0.contains_key(*key))
    {
        return Err(invalid("unsupported or missing MCP arguments"));
    }
    for (name, rule) in &schema.properties.0 {
        if !matches!(
            rule.kind,
            "string" | "boolean" | "integer" | "number" | "null"
        ) {
            return Err(invalid("unsupported MCP argument type"));
        }
        if let Some(value) = args.0.get(name) {
            let valid = match rule.kind {
                "string" => value.is_string(),
                "boolean" => value.is_boolean(),
                "integer" => value.is_i64() || value.is_u64(),
                "number" => value.is_number(),
                "null" => value.is_null(),
                _ => false,
            };
            if !valid || rule.values.as_ref().is_some_and(|v| !v.contains(value)) {
                return Err(invalid("MCP arguments do not match schema"));
            }
        }
    }
    if args.0.keys().any(|k| !schema.properties.0.contains_key(k)) {
        return Err(invalid("unknown MCP argument"));
    }
    Ok(())
}
fn json(value: impl Serialize) -> io::Result<String> {
    let mut bytes = Vec::new();
    serde_json::to_writer(Writer(&mut bytes, MAX_RESULT), &value)
        .map_err(|_| invalid("local tool result exceeds budget"))?;
    String::from_utf8(bytes).map_err(io::Error::other)
}
fn unavailable() -> String {
    r#"{"error":"local tool unavailable or outside configured scope/budget"}"#.into()
}

pub struct LocalTools {
    skills: PathBuf,
    port: Option<u16>,
    // No endpoint connection before a separately approved discovery call.
    catalog: Catalog,
    rpc: Rpc,
    http: Option<LoopbackHttp>,
}
impl LocalTools {
    pub fn new(skills: PathBuf, port: Option<u16>) -> Self {
        Self {
            skills,
            port,
            catalog: Catalog::default(),
            rpc: Rpc::default(),
            http: None,
        }
    }
    /// A child inherits only the explicitly configured endpoint and skill
    /// root, not the parent's discovered catalog, receipts or permissions.
    pub fn fork(&self) -> Self {
        Self::new(self.skills.clone(), self.port)
    }

    pub fn role_root(&self) -> &std::path::Path {
        &self.skills
    }

    pub fn role_skill(&self, name: &str) -> io::Result<String> {
        let catalog = self.skill_catalog()?;
        if catalog.find(EntryKind::Skill, name).is_none() {
            return Err(invalid("unknown role skill"));
        }
        let mut content = String::new();
        crate::skills::load_bounded(
            &self.skills,
            name,
            &mut content,
            crate::runtime::MAX_ROLE_SKILL,
        )?;
        if content.trim().is_empty() {
            return Err(invalid("role skill is empty"));
        }
        Ok(content)
    }

    pub fn target(&self, action: &str) -> io::Result<String> {
        match parse(action)? {
            Action::SkillsList | Action::Skill(_) => Ok(self
                .skills
                .to_str()
                .ok_or_else(|| invalid("invalid skill root"))?
                .to_owned()),
            Action::McpList | Action::McpCall(_) => Ok(self
                .port
                .map(|p| format!("http://127.0.0.1:{p}/mcp (local)"))
                .unwrap_or_else(|| "MCP endpoint not configured".into())),
        }
    }
    fn skill_catalog(&self) -> io::Result<Catalog> {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(&self.skills)?;
        if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
            return Err(invalid("skills root must be private and owner controlled"));
        }
        let mut catalog = Catalog::default();
        catalog.discover_skills(&self.skills, &mut String::new())?;
        Ok(catalog)
    }
    fn skill_list(&self) -> io::Result<String> {
        let catalog = match self.skill_catalog() {
            Ok(c) => c,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok("[]".into()),
            Err(e) => return Err(e),
        };
        #[derive(Serialize)]
        struct Row<'a> {
            name: &'a str,
            description: &'a str,
        }
        let rows: Vec<_> = (0..catalog.len())
            .map(|i| Row {
                name: catalog.name(i).unwrap_or_default(),
                description: catalog.description(i).unwrap_or_default(),
            })
            .collect();
        json(rows)
    }
    fn skill(&self, name: &str) -> io::Result<String> {
        let catalog = self.skill_catalog()?;
        let mut content = String::new();
        catalog.load_skill(&self.skills, name, &mut content)?;
        #[derive(Serialize)]
        struct SkillResult<'a> {
            name: &'a str,
            instructions: &'a str,
        }
        json(SkillResult {
            name,
            instructions: &content,
        })
    }
    fn mcp_list(&mut self) -> io::Result<String> {
        let port = self
            .port
            .ok_or_else(|| invalid("MCP endpoint not configured"))?;
        let http = LoopbackHttp::new(port, Duration::from_secs(10))?;
        let mut catalog = Catalog::default();
        http.discover(&mut self.rpc, &mut catalog, "local")?;
        #[derive(Serialize)]
        struct Row<'a> {
            name: &'a str,
            description: &'a str,
            schema: &'a RawValue,
        }
        let rows = (0..catalog.len())
            .map(|i| {
                Ok(Row {
                    name: catalog.name(i).ok_or_else(|| invalid("invalid catalog"))?,
                    description: catalog.description(i).unwrap_or_default(),
                    schema: serde_json::from_str(catalog.detail(i).unwrap_or_default())
                        .map_err(|_| invalid("invalid schema"))?,
                })
            })
            .collect::<io::Result<Vec<_>>>()?;
        let result = json(rows)?;
        self.catalog = catalog;
        self.http = Some(http);
        Ok(result)
    }
    /// Known local read errors become bounded tool error results. A failed
    /// MCP invocation after dispatch returns Err, leaving the turn unresolved.
    pub fn execute(&mut self, action: &str) -> io::Result<String> {
        match parse(action)? {
            Action::SkillsList => Ok(self.skill_list().unwrap_or_else(|_| unavailable())),
            Action::Skill(name) => Ok(self.skill(name).unwrap_or_else(|_| unavailable())),
            Action::McpList => {
                if self.port.is_none() {
                    return Ok(r#"{"error":"MCP endpoint not configured; no project files accessible. Configure a trusted local server using ovvu mcp use <port>."}"#.into());
                }
                self.http = None;
                self.catalog = Catalog::default();
                Ok(self.mcp_list().unwrap_or_else(|_| unavailable()))
            }
            Action::McpCall(a) => {
                let Some(http) = &self.http else {
                    return Ok(unavailable());
                };
                let Some(i) = self.catalog.find(EntryKind::Tool, a.name) else {
                    return Ok(unavailable());
                };
                if schema_check(self.catalog.detail(i).unwrap_or_default(), &a.arguments).is_err() {
                    return Ok(unavailable());
                }
                let action = format!("{}: {}", a.name, a.arguments);
                let result = self
                    .rpc
                    .call(&self.catalog, "local", &action, |q, r| http.exchange(q, r))?;
                if result.len() > MAX_RESULT {
                    return Err(invalid("MCP result exceeds budget after dispatch"));
                }
                Ok(result.to_owned())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_local_validation_and_schema_subset() {
        let schema = r#"{"type":"object","properties":{"text":{"type":"string"},"count":{"type":"integer"}},"required":["text"],"additionalProperties":false}"#;
        assert!(schema_check(schema, r#"{"text":"hi","count":2}"#).is_ok());
        for args in [
            r#"{}"#,
            r#"{"text":2}"#,
            r#"{"text":"a","text":"b"}"#,
            r#"{"text":"a","x":1}"#,
            r#"{"text":"a","count":2.5}"#,
        ] {
            assert!(schema_check(schema, args).is_err(), "{args}");
        }
        assert!(
            schema_check(
                r#"{"type":"object","properties":{"x":{"type":"array"}}}"#,
                r#"{}"#
            )
            .is_err()
        );
        assert!(validate_action(r#"skills_load: {"name":"../escape"}"#).is_err());
        assert!(
            validate_action(r#"mcp_tool_call: {"name":"other.echo","arguments":"{}"}"#).is_err()
        );
        let mut local = LocalTools::new(std::path::Path::new("/no-such-ovvu-skills").into(), None);
        assert!(
            local
                .execute("mcp_tools_list: {}")
                .unwrap()
                .contains("error")
        );
        assert!(
            local
                .execute(r#"mcp_tool_call: {"name":"local.echo","arguments":"{}"}"#)
                .unwrap()
                .contains("error")
        );
    }
    #[test]
    fn selected_skill_snapshot() {
        use std::os::unix::fs::DirBuilderExt;
        let root = std::env::temp_dir().join(format!("ovvu-skill-scope-{}", std::process::id()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .unwrap();
        std::fs::create_dir(root.join("review")).unwrap();
        let body = "---\nname: review\ndescription: Review fixture\n---\nCheck the result.\n";
        std::fs::write(root.join("review/SKILL.md"), body).unwrap();
        let mut local = LocalTools::new(root.clone(), None);
        assert!(local.execute("skills_list: {}").unwrap().contains("review"));
        let result = local.execute(r#"skills_load: {"name":"review"}"#).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&result).unwrap()["instructions"],
            body
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
