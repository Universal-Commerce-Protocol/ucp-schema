//! Shared helpers for integration tests.

#![allow(dead_code)]

pub mod openapi;

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use tempfile::TempDir;
use ucp_schema::SchemaBaseConfig;

/// RAII temporary directory for schema, profile, and fixture test trees.
///
/// Automatically creates missing parent directories on write/copy and owns a
/// precomputed `<root>/schemas` path so [`Self::schema_base_config`] can borrow
/// without leaking memory.
pub struct TempSchemaDir {
    dir: TempDir,
    schemas: PathBuf,
}

impl TempSchemaDir {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("failed to create temporary test directory");
        let schemas = dir.path().join("schemas");
        Self { dir, schemas }
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    pub fn schemas_dir(&self) -> &Path {
        &self.schemas
    }

    pub fn join(&self, rel: impl AsRef<Path>) -> PathBuf {
        self.dir.path().join(rel)
    }

    pub fn write_str(&self, rel: impl AsRef<Path>, content: &str) -> PathBuf {
        let path = self.dir.path().join(rel);
        ensure_parent(&path);
        fs::write(&path, content).unwrap_or_else(|err| {
            panic!("failed to write '{}': {err}", path.display());
        });
        path
    }

    pub fn write_json(&self, rel: impl AsRef<Path>, value: &Value) -> PathBuf {
        let text = serde_json::to_string_pretty(value).expect("failed to serialize test JSON");
        self.write_str(rel, &text)
    }

    pub fn copy_from(&self, src: impl AsRef<Path>, dst_rel: impl AsRef<Path>) -> PathBuf {
        let src = src.as_ref();
        let dst = self.dir.path().join(dst_rel);
        ensure_parent(&dst);
        fs::copy(src, &dst).unwrap_or_else(|err| {
            panic!(
                "failed to copy '{}' to '{}': {err}",
                src.display(),
                dst.display()
            );
        });
        dst
    }

    pub fn schema_base_config<'a>(&'a self, remote_base: &'a str) -> SchemaBaseConfig<'a> {
        SchemaBaseConfig {
            local_base: Some(&self.schemas),
            remote_base: Some(remote_base),
        }
    }
}

impl Default for TempSchemaDir {
    fn default() -> Self {
        Self::new()
    }
}

fn ensure_parent(path: &Path) {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).unwrap_or_else(|err| {
                panic!("failed to create directory '{}': {err}", parent.display());
            });
        }
    }
}

/// Visits every schema object in `val`, skipping literal instance-data keywords
/// (`const`, `enum`, `default`, `examples`).
pub fn visit_schema_objects(val: &Value, f: &mut impl FnMut(&Map<String, Value>)) {
    match val {
        Value::Object(obj) => {
            f(obj);
            for (k, v) in obj {
                if !["const", "enum", "default", "examples"].contains(&k.as_str()) {
                    visit_schema_objects(v, f);
                }
            }
        }
        Value::Array(arr) => arr.iter().for_each(|v| visit_schema_objects(v, f)),
        _ => {}
    }
}

pub fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

pub fn fixture_compose_dir() -> PathBuf {
    fixture_dir().join("compose")
}

pub fn fixture_schemas_dir() -> PathBuf {
    fixture_compose_dir().join("schemas")
}

fn require_ucp_dir(test_name: &str, rel: &str) -> Option<PathBuf> {
    let candidate = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
    if candidate.exists() {
        return Some(candidate);
    }
    if std::env::var_os("UCP_REQUIRE_CORPUS").is_some() {
        panic!(
            "{test_name}: UCP_REQUIRE_CORPUS is set, but sibling '{rel}' checkout was not found"
        );
    }
    eprintln!("skipping {test_name}: sibling '{rel}' checkout not found");
    None
}

pub fn require_ucp_source_dir(test_name: &str) -> Option<PathBuf> {
    require_ucp_dir(test_name, "../ucp/source")
}

pub fn require_ucp_schemas_dir(test_name: &str) -> Option<PathBuf> {
    require_ucp_dir(test_name, "../ucp/source/schemas")
}

/// Asserts that `schema["properties"]` is an object containing every name in `names`.
#[track_caller]
pub fn assert_has_props(schema: &Value, ctx: &str, names: &[&str]) {
    let props = schema
        .get("properties")
        .and_then(Value::as_object)
        .unwrap_or_else(|| panic!("{ctx}: expected object 'properties', got {schema}"));
    for &name in names {
        assert!(
            props.contains_key(name),
            "{ctx}: expected property '{name}', present: {:?}",
            props.keys().collect::<Vec<_>>()
        );
    }
}

/// Asserts that `schema["properties"]` is an object and contains none of `names`.
///
/// Fails loudly if `"properties"` is absent or not an object so missing keys never
/// pass vacuously.
#[track_caller]
pub fn assert_lacks_props(schema: &Value, ctx: &str, names: &[&str]) {
    let props = schema
        .get("properties")
        .and_then(Value::as_object)
        .unwrap_or_else(|| panic!("{ctx}: expected object 'properties', got {schema}"));
    for &name in names {
        assert!(
            !props.contains_key(name),
            "{ctx}: expected property '{name}' to be absent, present: {:?}",
            props.keys().collect::<Vec<_>>()
        );
    }
}

/// Asserts that `schema["required"]` is an array containing every name in `names`.
#[track_caller]
pub fn assert_required(schema: &Value, ctx: &str, names: &[&str]) {
    let reqs = schema
        .get("required")
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("{ctx}: expected array 'required', got {schema}"));
    for &name in names {
        assert!(
            reqs.iter().any(|v| v.as_str() == Some(name)),
            "{ctx}: expected '{name}' in required, got {reqs:?}"
        );
    }
}

/// Asserts that `schema["required"]` is an array containing none of `names`.
///
/// Fails loudly if `"required"` is absent or not an array so missing arrays never
/// pass vacuously.
#[track_caller]
pub fn assert_not_required(schema: &Value, ctx: &str, names: &[&str]) {
    let reqs = schema
        .get("required")
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("{ctx}: expected array 'required', got {schema}"));
    for &name in names {
        assert!(
            !reqs.iter().any(|v| v.as_str() == Some(name)),
            "{ctx}: expected '{name}' not in required, got {reqs:?}"
        );
    }
}
