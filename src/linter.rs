//! Schema linting - static analysis of UCP schema files.
//!
//! Validates schema files for:
//! - JSON syntax errors
//! - Broken $ref references (file not found, anchor not found)
//! - Invalid ucp_* annotation values

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Map, Value};

use crate::loader::{collect_json_files, load_schema, INSTANCE_DATA_KEYWORDS};
use crate::types::{
    is_valid_schema_transition, is_valid_version, json_type_name, Visibility, UCP_ANNOTATIONS,
    VALID_OPERATIONS,
};

/// Severity level for diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
}

/// A single diagnostic message from linting.
#[derive(Debug, Clone, Serialize)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: String,
    pub file: PathBuf,
    /// JSON path to the issue (e.g., "/properties/id/ucp_request")
    pub path: String,
    pub message: String,
}

/// Result of linting a single file.
#[derive(Debug, Clone, Serialize)]
pub struct FileResult {
    pub file: PathBuf,
    pub status: FileStatus,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<Diagnostic>,
}

/// Status of a linted file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FileStatus {
    Ok,
    Error,
    Warning,
}

/// Result of linting a directory or set of files.
#[derive(Debug, Clone, Serialize)]
pub struct LintResult {
    pub path: PathBuf,
    pub files_checked: usize,
    pub passed: usize,
    pub failed: usize,
    pub errors: usize,
    pub warnings: usize,
    pub results: Vec<FileResult>,
}

impl LintResult {
    /// Returns true if all files passed (no errors).
    pub fn is_ok(&self) -> bool {
        self.errors == 0
    }
}

/// Lint a file or directory.
///
/// If path is a directory, recursively finds all .json files.
/// If `strict` is true, warnings are treated as errors.
/// Returns aggregated results for all files.
pub fn lint(path: &Path, strict: bool) -> LintResult {
    let files = collect_json_files(path);
    let mut results = Vec::new();
    let mut total_errors = 0;
    let mut total_warnings = 0;

    for file in &files {
        let file_result = lint_file(file, path);
        let file_errors = file_result
            .diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .count();
        let file_warnings = file_result
            .diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Warning)
            .count();

        total_errors += file_errors;
        total_warnings += file_warnings;
        results.push(file_result);
    }

    let failed = results
        .iter()
        .filter(|r| {
            if strict {
                r.status != FileStatus::Ok
            } else {
                r.status == FileStatus::Error
            }
        })
        .count();

    LintResult {
        path: path.to_path_buf(),
        files_checked: files.len(),
        passed: files.len() - failed,
        failed,
        errors: total_errors,
        warnings: total_warnings,
        results,
    }
}

/// Whether a document is an OpenAPI or OpenRPC service definition rather than a
/// JSON Schema. Both declare their version under a fixed root key (`openapi` /
/// `openrpc`), which is how their own specifications identify the document type.
fn is_service_definition(schema: &Value) -> bool {
    ["openapi", "openrpc"]
        .iter()
        .any(|key| schema.get(key).is_some_and(Value::is_string))
}

const SCHEMA_MAP_KEYWORDS: &[&str] = &[
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "dependentSchemas",
];

const EXAMPLE_SKIP_KEYWORDS: &[&str] = &["default", "const", "examples", "example", "enum"];

const HYGIENE_SKIP_KEYWORDS: &[&str] = &[
    "const",
    "enum",
    "default",
    "examples",
    "requires",
    "ucp_request",
    "ucp_response",
    "dependentRequired",
];

/// Redundant or hazardous sibling keywords alongside `$ref` that trigger W012.
/// Valid Draft 2020-12 narrowing siblings (e.g. `minimum`, `minProperties`,
/// `pattern`) and `x-*` extensions are intentionally allowed in authored schemas
/// and lowered by the compiler when targeting restricted profiles.
const REF_HAZARD_SIBLINGS: &[&str] = &["type", "default"];

/// Returns true when a property schema inside an `if` guard is a string `const`
/// or non-empty string `enum` discriminator (safe to suggest listing in `if.required`
/// without altering absent-key semantics for range or boolean-false guards).
fn is_string_discriminator(schema: &Value) -> bool {
    let Some(obj) = schema.as_object() else {
        return false;
    };
    if obj.get("const").is_some_and(Value::is_string) {
        return true;
    }
    obj.get("enum")
        .and_then(Value::as_array)
        .is_some_and(|arr| !arr.is_empty() && arr.iter().all(Value::is_string))
}

fn is_portable_property_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'_' | b'.' | b'-'))
}

const EXAMPLE_ROOT_URI: &str = "urn:ucp-schema:lint-root";

enum SchemaNode<'a> {
    Object(&'a Map<String, Value>),
    /// A key inside a schema map (`properties`, `$defs`, etc.), emitted before
    /// descending into its value even when that value is not a JSON object.
    MapMember(&'a str),
}

fn walk_schema(
    value: &Value,
    path: &str,
    skip_keywords: &[&str],
    visit: &mut impl FnMut(SchemaNode<'_>, &str),
) {
    match value {
        Value::Object(map) => {
            visit(SchemaNode::Object(map), path);
            for (key, child) in map {
                if skip_keywords.contains(&key.as_str()) {
                    continue;
                }
                let child_path = pointer_path(path, key);
                if SCHEMA_MAP_KEYWORDS.contains(&key.as_str()) {
                    // Values in schema maps are always schemas, even when their
                    // property names collide with instance-data keywords above.
                    if let Value::Object(schemas) = child {
                        for (name, schema) in schemas {
                            let schema_path = pointer_path(&child_path, name);
                            visit(SchemaNode::MapMember(name), &schema_path);
                            walk_schema(schema, &schema_path, skip_keywords, visit);
                        }
                    }
                } else {
                    walk_schema(child, &child_path, skip_keywords, visit);
                }
            }
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                let child_path = format!("{}/{}", path, i);
                walk_schema(item, &child_path, skip_keywords, visit);
            }
        }
        _ => {}
    }
}

fn walk_schema_objects(
    root: &Value,
    skip_keywords: &[&str],
    visit: &mut impl FnMut(&Map<String, Value>, &str),
) {
    walk_schema(root, "", skip_keywords, &mut |node, path| {
        if let SchemaNode::Object(map) = node {
            visit(map, path);
        }
    });
}

/// The unmodified root, registered under its own base URI, plus every local
/// document it references. `None` if a referenced document is not on disk.
fn build_cross_file_example_registry(
    root: &Value,
    file: &Path,
) -> Option<(jsonschema::Registry<'static>, String)> {
    let file_dir = file.parent().unwrap_or(Path::new("."));
    let resources = crate::loader::crawl_local_resources(root, file_dir).ok()?;
    let root_uri = match root.get("$id").and_then(Value::as_str) {
        Some(id) => id.trim_end_matches('#').to_string(),
        None => url::Url::from_file_path(file.canonicalize().ok()?)
            .ok()?
            .to_string(),
    };
    let mut registry = jsonschema::Registry::new()
        .add(&root_uri, jsonschema::Resource::from_contents(root.clone()))
        .ok()?;
    for (uri, doc) in resources {
        if uri != root_uri {
            registry = registry
                .add(&uri, jsonschema::Resource::from_contents(doc))
                .ok()?;
        }
    }
    Some((registry.prepare().ok()?, root_uri))
}

fn build_example_registry(root: &Value) -> Option<jsonschema::Registry<'static>> {
    let mut root = root.clone();
    if let Some(obj) = root.as_object_mut() {
        obj.insert(
            "$id".to_string(),
            Value::String(EXAMPLE_ROOT_URI.to_string()),
        );
    }
    jsonschema::Registry::new()
        .add(EXAMPLE_ROOT_URI, jsonschema::Resource::from_contents(root))
        .and_then(|registry| registry.prepare())
        .ok()
}

/// Whether a `#...` fragment resolves in `doc`: a percent-encoded JSON Pointer
/// (RFC 6901 in a URI fragment, RFC 3986) or a plain name declared by `$anchor`
/// or `$dynamicAnchor` in the document's own resource.
fn fragment_resolves(doc: &Value, fragment: &str) -> bool {
    let raw = fragment.strip_prefix('#').unwrap_or(fragment);
    if raw.is_empty() {
        return true;
    }
    // Only pointer fragments are percent-decoded; anchor names match verbatim.
    if raw.starts_with('/') {
        return percent_decode(raw).is_some_and(|decoded| doc.pointer(&decoded).is_some());
    }
    let mut found = false;
    let mut embedded: Vec<String> = Vec::new();
    walk_schema_objects(doc, INSTANCE_DATA_KEYWORDS, &mut |map, path| {
        if embedded.iter().any(|p| path.starts_with(p.as_str())) {
            return;
        }
        // A sub-schema with its own `$id` is a separate resource with its own anchors.
        if !path.is_empty() && map.get("$id").is_some_and(Value::is_string) {
            embedded.push(format!("{}/", path));
            return;
        }
        found |= ["$anchor", "$dynamicAnchor"]
            .iter()
            .any(|k| map.get(*k).and_then(Value::as_str) == Some(raw));
    });
    found
}

/// Decode `%XX` escapes; `None` for a malformed escape or non-UTF-8 result.
fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = (*bytes.get(i + 1)? as char).to_digit(16)?;
            let lo = (*bytes.get(i + 2)? as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

struct LintContext<'a> {
    file: &'a Path,
    diagnostics: Vec<Diagnostic>,
}

impl<'a> LintContext<'a> {
    fn new(file: &'a Path) -> Self {
        Self {
            file,
            diagnostics: Vec::new(),
        }
    }

    fn push(
        &mut self,
        severity: Severity,
        code: &str,
        path: impl Into<String>,
        message: impl Into<String>,
    ) {
        self.diagnostics.push(Diagnostic {
            severity,
            code: code.to_string(),
            file: self.file.to_path_buf(),
            path: path.into(),
            message: message.into(),
        });
    }

    fn error(&mut self, code: &str, path: impl Into<String>, message: impl Into<String>) {
        self.push(Severity::Error, code, path, message);
    }

    fn warn(&mut self, code: &str, path: impl Into<String>, message: impl Into<String>) {
        self.push(Severity::Warning, code, path, message);
    }

    fn check_reserved_ucp_key(&mut self, key: &str, path: impl FnOnce() -> String) {
        if key.starts_with("ucp_") && !UCP_ANNOTATIONS.contains(&key) {
            self.warn(
                "W007",
                path(),
                format!(
                    "{} is not a UCP annotation and has no effect; the ucp_ prefix is reserved (known: {})",
                    key,
                    UCP_ANNOTATIONS.join(", ")
                ),
            );
        }
    }

    fn check_visibility(&mut self, value: &str, annotation_key: &str, path: impl Into<String>) {
        if Visibility::parse(value).is_none() {
            self.error(
                "E004",
                path,
                format!(
                    "invalid {} value \"{}\": expected omit, required, or optional",
                    annotation_key, value
                ),
            );
        }
    }

    fn finish(self, base_path: &Path) -> FileResult {
        let has_errors = self
            .diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error);
        let has_warnings = self
            .diagnostics
            .iter()
            .any(|d| d.severity == Severity::Warning);

        let status = if has_errors {
            FileStatus::Error
        } else if has_warnings {
            FileStatus::Warning
        } else {
            FileStatus::Ok
        };

        FileResult {
            file: self
                .file
                .strip_prefix(base_path)
                .unwrap_or(self.file)
                .to_path_buf(),
            status,
            diagnostics: self.diagnostics,
        }
    }

    /// Validate that every `examples` entry conforms to its enclosing (sub)schema.
    ///
    /// `examples` is an annotation that validators ignore, so a listed value that
    /// does not satisfy the schema is an authoring bug or a grammar regression
    /// (e.g., narrowing a `pattern` until a documented-valid value stops matching).
    /// This turns `examples` into an executable, drift-free conformance battery that
    /// lives next to the grammar it documents.
    ///
    /// A sub-schema is compiled with the root schema registered as a resource, so
    /// document-internal refs such as `#/$defs/x` still resolve from nested example
    /// sites. Local files the root references are registered alongside it, read
    /// from disk and never fetched, so refs to sibling files resolve too. If one is
    /// missing, only the root is registered. If the validator still cannot be
    /// compiled, the example is reported as
    /// W006 rather than passed over: the `$ref` checks confirm a reference
    /// *resolves*, which is a different question from whether the example was
    /// ever validated, and a schema whose refs are all healthy can still have
    /// every example silently unchecked.
    fn check_examples(&mut self, root: &Value, file: &Path) {
        let mut registry: Option<Option<(jsonschema::Registry<'static>, String)>> = None;

        walk_schema_objects(root, EXAMPLE_SKIP_KEYWORDS, &mut |map, path| {
            let Some(Value::Array(examples)) = map.get("examples") else {
                return;
            };

            let validator = registry
                .get_or_insert_with(|| {
                    build_cross_file_example_registry(root, file).or_else(|| {
                        build_example_registry(root).map(|r| (r, EXAMPLE_ROOT_URI.to_string()))
                    })
                })
                .as_ref()
                .and_then(|(reg, root_uri)| {
                    jsonschema::options()
                        .with_retriever(crate::validator::OfflineRetriever)
                        .should_validate_formats(true)
                        .with_registry(reg)
                        .build(&serde_json::json!({
                            "$ref": format!("{}#{}", root_uri, path)
                        }))
                        .ok()
                });

            match validator {
                Some(validator) => {
                    for (i, example) in examples.iter().enumerate() {
                        if !validator.is_valid(example) {
                            self.error(
                                "E008",
                                format!("{}/examples/{}", path, i),
                                format!(
                                    "example does not validate against its schema: {}",
                                    example
                                ),
                            );
                        }
                    }
                }
                None => {
                    self.warn(
                        "W006",
                        format!("{}/examples", path),
                        format!(
                            "{} example(s) not validated: schema could not be compiled with root context",
                            examples.len()
                        ),
                    );
                }
            }
        });
    }

    /// Recursively check $ref values in a schema.
    fn check_refs(&mut self, root: &Value, file_dir: &Path) {
        walk_schema_objects(root, INSTANCE_DATA_KEYWORDS, &mut |map, path| {
            if let Some(Value::String(ref_val)) = map.get("$ref") {
                self.check_single_ref(ref_val, file_dir, path, root);
            }
        });
    }

    /// Check a single $ref value.
    fn check_single_ref(&mut self, ref_val: &str, file_dir: &Path, path: &str, root: &Value) {
        // External URLs can't be validated locally - skip silently
        if ref_val.starts_with("http://") || ref_val.starts_with("https://") {
            return;
        }

        if ref_val.starts_with('#') {
            // Internal reference - check anchor resolves
            if !fragment_resolves(root, ref_val) {
                self.error("E003", path, format!("anchor not found: {}", ref_val));
            }
            return;
        }

        // File reference (possibly with anchor)
        let (file_part, fragment) = match ref_val.find('#') {
            Some(idx) => (&ref_val[..idx], Some(&ref_val[idx..])),
            None => (ref_val, None),
        };

        let ref_path = file_dir.join(file_part);
        if !ref_path.exists() {
            self.error("E002", path, format!("file not found: {}", file_part));
            return;
        }

        // If there's a fragment, check it resolves in the referenced file
        if let Some(frag) = fragment {
            if frag != "#" {
                match load_schema(&ref_path) {
                    Ok(ref_schema) => {
                        if !fragment_resolves(&ref_schema, frag) {
                            self.error(
                                "E003",
                                path,
                                format!("anchor not found in {}: {}", file_part, frag),
                            );
                        }
                    }
                    Err(_) => {
                        // If we can't load the ref'd file, that's already an error
                        // from a different check, so don't duplicate
                    }
                }
            }
        }
    }

    /// Recursively check ucp_* annotation values.
    fn check_annotations(&mut self, root: &Value) {
        walk_schema(
            root,
            "",
            INSTANCE_DATA_KEYWORDS,
            &mut |node, path| match node {
                SchemaNode::Object(map) => {
                    // Check all UCP annotations
                    for &annotation_key in UCP_ANNOTATIONS {
                        if let Some(annotation) = map.get(annotation_key) {
                            self.check_annotation_value(annotation, annotation_key, path);
                        }
                    }

                    // The `ucp_` prefix is reserved for UCP annotations in every key
                    // position, so membership of that small set is the whole rule: no
                    // need to work out whether this object is a schema, a definition map
                    // or an extension carrier. An unrecognized `ucp_` key is inert, and
                    // inert is indistinguishable from working by inspection, whether it
                    // is a misspelled annotation or a definition squatting the prefix.
                    for key in map.keys() {
                        self.check_reserved_ucp_key(key, || pointer_path(path, key));
                    }
                }
                SchemaNode::MapMember(name) => {
                    self.check_reserved_ucp_key(name, || path.to_string());
                }
            },
        );
    }

    /// Check a single ucp_* annotation value is valid.
    fn check_annotation_value(&mut self, annotation: &Value, key: &str, path: &str) {
        let annotation_path = pointer_path(path, key);

        match annotation {
            Value::String(s) => self.check_visibility(s, key, annotation_path),
            Value::Object(map) => {
                // Object form: { "create": "omit", "update": "required" }
                for (op, val) in map {
                    let op_path = pointer_path(&annotation_path, op);

                    // Handle shorthand transition key
                    if op == "transition" {
                        self.check_transition_object(val, key, &op_path);
                        continue;
                    }

                    // Warn on unknown operations
                    if !VALID_OPERATIONS.contains(&op.as_str()) {
                        self.warn(
                            "W003",
                            op_path.clone(),
                            format!(
                                "unknown operation \"{}\": expected {}",
                                op,
                                VALID_OPERATIONS.join(", ")
                            ),
                        );
                    }

                    // Check value is valid
                    if let Value::String(s) = val {
                        self.check_visibility(s, key, op_path);
                    } else if let Some(t) = val.as_object().and_then(|obj| obj.get("transition")) {
                        // Per-operation transition: { "update": { "transition": { ... } } }
                        self.check_transition_object(t, key, &op_path);
                    } else {
                        self.error(
                            "E005",
                            op_path,
                            format!(
                                "invalid {} value type: expected string or transition object, got {}",
                                key,
                                json_type_name(val)
                            ),
                        );
                    }
                }
            }
            other => {
                self.error(
                    "E005",
                    annotation_path,
                    format!(
                        "invalid {} type: expected string or object, got {}",
                        key,
                        json_type_name(other)
                    ),
                );
            }
        }
    }

    /// Validate a schema transition object { "from", "to", "description" }.
    fn check_transition_object(&mut self, value: &Value, key: &str, path: &str) {
        let Some(obj) = value.as_object() else {
            self.error(
                "E005",
                path,
                format!(
                    "invalid {} transition: expected object, got {}",
                    key,
                    json_type_name(value)
                ),
            );
            return;
        };

        let from = obj.get("from").and_then(|v| v.as_str()).unwrap_or("");
        let to = obj.get("to").and_then(|v| v.as_str()).unwrap_or("");
        let description = obj
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        if description.is_empty() {
            self.error(
                "E004",
                path,
                format!(
                    "invalid {} transition: missing required field \"description\"",
                    key
                ),
            );
        }

        if !is_valid_schema_transition(from, to) {
            self.error(
                "E004",
                path,
                format!(
                    "invalid {} schema transition: \"from\" ({}) and \"to\" ({}) must be distinct visibility values (omit, required, optional)",
                    key, from, to
                ),
            );
        }
    }

    /// Validate a `version_constraint` object at the given path.
    fn check_version_constraint(&mut self, value: &Value, path: &str) {
        let Some(obj) = value.as_object() else {
            self.error(
                "E006",
                path,
                format!(
                    "invalid version constraint: expected object, got {}",
                    json_type_name(value)
                ),
            );
            return;
        };

        // Warn about unknown keys (catch typos like "maxx")
        const KNOWN_CONSTRAINT_KEYS: &[&str] = &["min", "max"];
        for key in obj.keys() {
            if !KNOWN_CONSTRAINT_KEYS.contains(&key.as_str()) {
                self.warn(
                    "W005",
                    pointer_path(path, key),
                    format!(
                        "unknown key \"{}\" in version constraint: expected min, max",
                        key
                    ),
                );
            }
        }

        let Some(min) = obj.get("min").and_then(|v| v.as_str()) else {
            self.error(
                "E006",
                path,
                "version constraint missing required field \"min\"",
            );
            return;
        };

        if !is_valid_version(min) {
            self.error(
                "E006",
                format!("{}/min", path),
                format!("invalid version format \"{}\": expected YYYY-MM-DD", min),
            );
            return;
        }

        if let Some(max_val) = obj.get("max") {
            let Some(max) = max_val.as_str() else {
                self.error("E006", format!("{}/max", path), "\"max\" must be a string");
                return;
            };
            if !is_valid_version(max) {
                self.error(
                    "E006",
                    format!("{}/max", path),
                    format!("invalid version format \"{}\": expected YYYY-MM-DD", max),
                );
                return;
            }
            // Warn if min > max (likely authoring error)
            if min > max {
                self.warn(
                    "W004",
                    path,
                    format!("version constraint has min ({}) > max ({})", min, max),
                );
            }
        }
    }

    /// Validate the top-level `requires` field on an extension schema.
    ///
    /// Checks:
    /// - E006: Invalid structure (wrong types, bad version format)
    /// - E007: `requires.capabilities` key not found in `$defs`
    /// - W004: `min` > `max` in a version constraint
    fn check_requires(&mut self, schema: &Value) {
        let Some(requires) = schema.get("requires") else {
            return;
        };

        let requires_path = "/requires";

        let Some(obj) = requires.as_object() else {
            self.error(
                "E006",
                requires_path,
                format!(
                    "\"requires\" must be an object, got {}",
                    json_type_name(requires)
                ),
            );
            return;
        };

        // Warn about unknown keys (catch typos)
        const KNOWN_REQUIRES_KEYS: &[&str] = &["protocol", "capabilities"];
        for key in obj.keys() {
            if !KNOWN_REQUIRES_KEYS.contains(&key.as_str()) {
                self.warn(
                    "W005",
                    pointer_path(requires_path, key),
                    format!(
                        "unknown key \"{}\" in requires: expected protocol, capabilities",
                        key
                    ),
                );
            }
        }

        // Validate requires.protocol
        if let Some(protocol) = obj.get("protocol") {
            self.check_version_constraint(protocol, &format!("{}/protocol", requires_path));
        }

        // Validate requires.capabilities
        if let Some(caps) = obj.get("capabilities") {
            let caps_path = format!("{}/capabilities", requires_path);
            let Some(caps_obj) = caps.as_object() else {
                self.error(
                    "E006",
                    caps_path,
                    format!(
                        "\"requires.capabilities\" must be an object, got {}",
                        json_type_name(caps)
                    ),
                );
                return;
            };

            // Collect $defs keys for cross-reference check
            let defs_keys: HashSet<&str> = schema
                .get("$defs")
                .and_then(|d| d.as_object())
                .map(|d| d.keys().map(|k| k.as_str()).collect())
                .unwrap_or_default();

            for (cap_name, constraint) in caps_obj {
                let cap_path = pointer_path(&caps_path, cap_name);

                self.check_version_constraint(constraint, &cap_path);

                // Cross-reference: capability key must exist in $defs
                if !defs_keys.contains(cap_name.as_str()) {
                    self.error(
                        "E007",
                        cap_path,
                        format!(
                            "requires.capabilities key \"{}\" not found in $defs",
                            cap_name
                        ),
                    );
                }
            }
        }
    }

    /// Recursively check `if.properties` for string `const`/`enum` discriminators missing
    /// from the enclosing `required` list. Returns `true` if any discriminator exists in
    /// this subtree so parent `if.properties` objects also require their enclosing key.
    fn check_if_discriminator_required(
        &mut self,
        if_obj: &Map<String, Value>,
        loc: &str,
        prefix: &str,
    ) -> bool {
        let Some(if_props) = if_obj.get("properties").and_then(Value::as_object) else {
            return false;
        };
        if if_props.is_empty() {
            return false;
        }
        let req_set: HashSet<&str> = if_obj
            .get("required")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();

        let mut has_discriminator = false;
        let mut missing: Vec<String> = Vec::new();
        for (prop_name, prop_schema) in if_props {
            let full_name = if prefix.is_empty() {
                prop_name.clone()
            } else {
                format!("{prefix}.{prop_name}")
            };
            let direct_disc = is_string_discriminator(prop_schema);
            let nested_disc = prop_schema
                .as_object()
                .is_some_and(|sub| self.check_if_discriminator_required(sub, loc, &full_name));
            if direct_disc || nested_disc {
                has_discriminator = true;
                if !req_set.contains(prop_name.as_str()) {
                    missing.push(full_name);
                }
            }
        }
        if !missing.is_empty() {
            self.warn(
                "W008",
                loc,
                format!(
                    "`if` schema matches string discriminator(s) {:?} without listing them in `required` (vacuously matches objects where the discriminator is absent, e.g. on partial update schemas)",
                    missing
                ),
            );
        }
        has_discriminator
    }

    /// Source-authoring correctness, composability, portability, and hygiene checks (`W008`–`W012`):
    ///
    /// - W008 (Correctness): `if` with string `const`/`enum` discriminator missing matching `required`
    /// - W009 (Composability): `if`/`then` carrying an `else` branch (breaks 3P `allOf` extensions)
    /// - W010 (Portability): Property key outside `ucp-tool-core/v1` Rule 6 pattern `^[a-zA-Z_][a-zA-Z0-9_.-]{0,63}$`
    /// - W011 (Hygiene): Legacy Draft-07 `definitions` instead of Draft 2020-12 `$defs`
    /// - W012 (Hygiene): `$ref` carrying redundant `type` or `default` siblings
    fn check_authoring_hygiene(&mut self, root: &Value) {
        walk_schema_objects(root, HYGIENE_SKIP_KEYWORDS, &mut |obj, path| {
            let is_root = path.is_empty();
            let loc = if is_root { "/" } else { path };

            // W008 & W009: conditional `if`/`then`/`else` discipline
            if let Some(if_val) = obj.get("if") {
                if let Some(if_obj) = if_val.as_object() {
                    self.check_if_discriminator_required(if_obj, loc, "");
                }
                if obj.contains_key("else") {
                    self.warn(
                        "W009",
                        loc,
                        "`if`/`then` should avoid `else` (breaks third-party `allOf` extension composability when sibling overlays add new branches)",
                    );
                }
            }

            // W010: property key outside portable identifier rule
            if let Some(Value::Object(props)) = obj.get("properties") {
                let props_path = pointer_path(path, "properties");
                for name in props.keys() {
                    if !is_portable_property_key(name) {
                        self.warn(
                            "W010",
                            pointer_path(&props_path, name),
                            format!(
                                "property key \"{}\" violates portable identifier rule ^[a-zA-Z_][a-zA-Z0-9_.-]{{0,63}}$",
                                name
                            ),
                        );
                    }
                }
            }

            // W011: legacy Draft-07 `definitions`
            if obj.contains_key("definitions") {
                self.warn(
                    "W011",
                    pointer_path(path, "definitions"),
                    "use Draft 2020-12 `$defs` instead of legacy Draft-07 `definitions`",
                );
            }

            // W012: `$ref` with redundant `type` or `default` siblings
            if obj.contains_key("$ref") {
                let bad_siblings: Vec<&str> = REF_HAZARD_SIBLINGS
                    .iter()
                    .copied()
                    .filter(|k| obj.contains_key(*k))
                    .collect();
                if !bad_siblings.is_empty() {
                    self.warn(
                        "W012",
                        loc,
                        format!(
                            "`$ref` has redundant sibling keyword(s) {:?} (can conflict with or obscure the referenced schema)",
                            bad_siblings
                        ),
                    );
                }
            }
        });
    }
}

/// Lint a single schema file.
pub fn lint_file(file: &Path, base_path: &Path) -> FileResult {
    let mut ctx = LintContext::new(file);

    // Try to load the file (checks syntax)
    let schema = match load_schema(file) {
        Ok(s) => s,
        Err(e) => {
            ctx.error("E001", "/", format!("syntax error: {}", e));
            return ctx.finish(base_path);
        }
    };

    // Check $refs
    let file_dir = file.parent().unwrap_or(Path::new("."));
    ctx.check_refs(&schema, file_dir);

    // Check ucp_* annotations
    ctx.check_annotations(&schema);

    // Check `requires` field (version constraints on extension schemas)
    ctx.check_requires(&schema);

    // Check that `examples` entries validate against their own (sub)schema
    ctx.check_examples(&schema, file);

    // Check source-authoring correctness, composability, portability, and hygiene rules (W008–W012) on JSON Schemas
    if !is_service_definition(&schema) {
        ctx.check_authoring_hygiene(&schema);
    }

    // Check for missing $id (warning). Service definitions are OpenAPI/OpenRPC
    // documents, not JSON Schemas: neither root object defines $id, so requiring
    // one would ask authors to add a key their own specification rejects.
    if schema.get("$id").is_none() && !is_service_definition(&schema) {
        ctx.warn("W002", "/", "schema missing $id field");
    }

    ctx.finish(base_path)
}

fn pointer_path(path: &str, token: &str) -> String {
    let escaped = token.replace('~', "~0").replace('/', "~1");
    format!("{}/{}", path, escaped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::{tempdir, NamedTempFile};

    fn lint_json(json: &str) -> FileResult {
        serde_json::from_str::<Value>(json).expect("test fixture must be valid JSON");
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(json.as_bytes()).unwrap();
        lint_file(file.path(), file.path().parent().unwrap())
    }

    fn lint_temp_files(files: &[(&str, &str)], target: &str) -> FileResult {
        let dir = tempdir().unwrap();
        for (name, content) in files {
            serde_json::from_str::<Value>(content)
                .unwrap_or_else(|e| panic!("test fixture {name} must be valid JSON: {e}"));
            std::fs::write(dir.path().join(name), content).unwrap();
        }
        lint_file(&dir.path().join(target), dir.path())
    }

    // `ucp_` is the spec's prefix, not an extension point, so an
    // unrecognized one is inert, and inert reads exactly like working.
    // Position matters: a definition or property may legitimately be named
    // `ucp_agent`, and a `ucp_*` key inside instance data is payload.
    #[test]
    fn unrecognized_ucp_annotations_are_reported() {
        let result = lint_json(
            r#"{
                "$id": "https://example.test/unknown.json",
                "ucp_shared_request": true,
                "properties": { "a": { "type": "string" } }
            }"#,
        );
        let hit = result
            .diagnostics
            .iter()
            .find(|d| d.code == "W007")
            .unwrap_or_else(|| panic!("expected W007, got {:?}", result.diagnostics));
        assert_eq!(hit.severity, Severity::Warning);
        assert!(hit.message.contains("ucp_shared_request"));
    }

    // The prefix is reserved in every key position, so a definition or
    // property squatting it is reported too (`$defs/ucp_agent` exists in the
    // transports schema today). Deciding that from position instead would mean
    // enumerating name-keyed carriers, and those are open-ended
    // (`capabilities`, `methods`, `services`, `payment_handlers`, ...).
    #[test]
    fn the_ucp_prefix_is_reserved_in_every_key_position() {
        let result = lint_json(
            r#"{
                "$id": "https://example.test/reserved.json",
                "type": "object",
                "$defs": { "ucp_agent": { "type": "object" } },
                "methods": { "ucp_custom": { "title": "a method" } }
            }"#,
        );
        let hits: Vec<_> = result
            .diagnostics
            .iter()
            .filter(|d| d.code == "W007")
            .collect();
        assert_eq!(hits.len(), 2, "expected both, got {:?}", result.diagnostics);
        assert!(hits.iter().all(|d| d.severity == Severity::Warning));
    }

    // Instance data is the exception, and not because of where it sits: a
    // `ucp_*` key inside `const`/`enum`/`default`/`examples` is a value the
    // schema matches against, not a key in the schema at all. Reported as
    // E005 before this traversal skipped it.
    #[test]
    fn ucp_keys_inside_instance_data_are_payload() {
        let result = lint_json(
            r#"{
                "$id": "https://example.test/payload.json",
                "type": "object",
                "properties": {
                    "template": { "const": { "ucp_request": 12345 } },
                    "choice": { "enum": [{ "ucp_whatever": true }] }
                }
            }"#,
        );
        assert!(
            result.diagnostics.is_empty(),
            "instance data is not schema keys: {:?}",
            result.diagnostics
        );
    }

    #[test]
    fn schema_map_w007_emits_before_descending_and_on_non_objects() {
        let result = lint_json(
            r#"{
                "$id": "https://example.test/order.json",
                "type": "object",
                "properties": {
                    "ucp_nested": { "ucp_inner": true },
                    "ucp_bool": true
                }
            }"#,
        );
        let w007_paths: Vec<_> = result
            .diagnostics
            .iter()
            .filter(|d| d.code == "W007")
            .map(|d| d.path.as_str())
            .collect();
        assert_eq!(
            w007_paths,
            vec![
                "/properties/ucp_nested",
                "/properties/ucp_nested/ucp_inner",
                "/properties/ucp_bool",
            ]
        );
    }

    #[test]
    fn malformed_non_object_schema_map_is_skipped() {
        let result = lint_json(
            r#"{
                "$id": "https://example.test/malformed.json",
                "properties": [{ "$ref": "missing.json", "ucp_bad": true, "examples": [123] }]
            }"#,
        );
        assert_eq!(result.status, FileStatus::Ok);
        assert!(result.diagnostics.is_empty());
    }

    // Local sibling files are loaded into the example registry, so an example
    // behind a cross-file `$ref` is checked like any other.
    #[test]
    fn invalid_example_behind_a_cross_file_ref_is_an_error() {
        let result = lint_temp_files(
            &[
                (
                    "amount.json",
                    r#"{"$id": "https://example.test/amount.json", "type": "integer"}"#,
                ),
                (
                    "main.json",
                    r#"{
                        "$id": "https://example.test/main.json",
                        "properties": {
                            "price": {
                                "allOf": [{ "$ref": "amount.json" }],
                                "examples": ["not-an-integer"]
                            }
                        }
                    }"#,
                ),
            ],
            "main.json",
        );
        let codes_and_paths: Vec<_> = result
            .diagnostics
            .iter()
            .map(|d| (d.code.as_str(), d.path.as_str()))
            .collect();
        assert_eq!(
            codes_and_paths,
            vec![("E008", "/properties/price/examples/0")],
            "expected only E008, got {:?}",
            result.diagnostics
        );
    }

    #[test]
    fn valid_example_behind_a_cross_file_ref_passes() {
        let dir = tempdir().unwrap();
        std::fs::create_dir(dir.path().join("types")).unwrap();
        std::fs::write(
            dir.path().join("defs.json"),
            r#"{"$id": "https://example.test/defs.json",
                "$defs": {"code": {"type": "string", "pattern": "^[A-Z]{3}$"}}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("types/main.json"),
            r#"{
                "$id": "https://example.test/types/main.json",
                "allOf": [{ "$ref": "../defs.json" }],
                "properties": {
                    "currency": {
                        "allOf": [{ "$ref": "../defs.json#/$defs/code" }],
                        "examples": ["USD", "EUR"]
                    }
                }
            }"#,
        )
        .unwrap();
        let result = lint_file(&dir.path().join("types/main.json"), dir.path());
        assert_eq!(result.status, FileStatus::Ok, "{:?}", result.diagnostics);
        assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    }

    // When a referenced local file cannot be loaded (here, a missing one), the examples stay
    // unchecked and W006 says so instead of reporting a clean file.
    #[test]
    fn examples_behind_an_unresolvable_ref_are_reported_not_skipped() {
        let result = lint_temp_files(
            &[(
                "main.json",
                r#"{
                    "$id": "https://example.test/main.json",
                    "properties": {
                        "price": {
                            "allOf": [{ "$ref": "missing.json" }],
                            "examples": ["not-an-integer"]
                        }
                    }
                }"#,
            )],
            "main.json",
        );
        assert!(
            result.diagnostics.iter().any(|d| d.code == "W006"),
            "expected W006, got {:?}",
            result.diagnostics
        );
        assert!(
            !result.diagnostics.iter().any(|d| d.code == "E008"),
            "unchecked examples must not be reported as invalid: {:?}",
            result.diagnostics
        );
    }

    // The root is registered as written, so a single-branch `allOf` keeps its
    // pointer and the example inside it is still checked.
    #[test]
    fn invalid_example_inside_a_single_branch_all_of_is_an_error() {
        let result = lint_json(
            r#"{
                "$id": "https://example.test/single-allof.json",
                "properties": {
                    "count": {
                        "allOf": [{ "type": "integer", "examples": ["not-an-integer"] }]
                    }
                }
            }"#,
        );
        let codes_and_paths: Vec<_> = result
            .diagnostics
            .iter()
            .map(|d| (d.code.as_str(), d.path.as_str()))
            .collect();
        assert_eq!(
            codes_and_paths,
            vec![("E008", "/properties/count/allOf/0/examples/0")],
            "{:?}",
            result.diagnostics
        );
    }

    // Lint is offline: neither an explicit http(s) `$ref` nor a missing sibling
    // under an http(s) `$id` may be fetched, so both stay W006.
    #[cfg(feature = "remote")]
    #[test]
    fn examples_never_fetch_remote_schemas() {
        let mut server = mockito::Server::new();
        let mocks: Vec<_> = ["/remote.json", "/missing.json"]
            .iter()
            .map(|path| {
                server
                    .mock("GET", *path)
                    .with_header("content-type", "application/json")
                    .with_body(r#"{"type":"string"}"#)
                    .expect(0)
                    .create()
            })
            .collect();
        for (id, reference) in [
            (
                "https://example.test/explicit.json".to_string(),
                format!("{}/remote.json", server.url()),
            ),
            (
                format!("{}/main.json", server.url()),
                "missing.json".to_string(),
            ),
        ] {
            let schema = serde_json::json!({
                "$id": id,
                "properties": {
                    "p": { "allOf": [{ "$ref": reference }], "examples": ["x"] }
                }
            });
            let result = lint_json(&schema.to_string());
            assert!(
                result.diagnostics.iter().any(|d| d.code == "W006"),
                "expected W006 for {reference}, got {:?}",
                result.diagnostics
            );
        }
        for mock in mocks {
            mock.assert();
        }
    }

    #[test]
    fn examples_behind_a_nested_internal_ref_are_validated() {
        let result = lint_json(
            r##"{
                "$id": "https://example.test/internal.json",
                "$defs": { "code": { "type": "string", "pattern": "^[A-Z]+$" } },
                "properties": {
                    "kind": {
                        "allOf": [{ "$ref": "#/$defs/code" }],
                        "examples": ["lowercase"]
                    }
                }
            }"##,
        );
        assert_eq!(result.status, FileStatus::Error);
        let e008: Vec<_> = result
            .diagnostics
            .iter()
            .filter(|d| d.code == "E008")
            .collect();
        assert_eq!(e008.len(), 1, "expected lowercase to fail: {e008:?}");
        assert_eq!(e008[0].path, "/properties/kind/examples/0");
    }

    // Self-contained sub-schemas still compile, so their examples are checked
    // as errors rather than excused as warnings.
    #[test]
    fn self_contained_examples_are_still_validated() {
        let result = lint_json(
            r#"{
                "$id": "https://example.test/plain.json",
                "properties": {
                    "amount": { "type": "integer", "examples": ["not-an-integer"] }
                }
            }"#,
        );
        assert_eq!(result.status, FileStatus::Error);
        assert!(result.diagnostics.iter().any(|d| d.code == "E008"));
        assert!(
            !result.diagnostics.iter().any(|d| d.code == "W006"),
            "a compilable schema must not warn: {:?}",
            result.diagnostics
        );
    }

    #[test]
    fn lint_valid_schema() {
        let result = lint_json(
            r#"{
                "$id": "https://example.com/test.json",
                "type": "object",
                "properties": {
                    "id": { "type": "string" }
                }
            }"#,
        );
        assert_eq!(result.status, FileStatus::Ok);
        assert!(result.diagnostics.is_empty());
    }

    #[test]
    fn lint_valid_examples_pass() {
        let result = lint_json(
            r#"{
                "$id": "https://example.com/rdn.json",
                "type": "string",
                "pattern": "^[a-z][a-z0-9]*(?:\\.[a-z0-9](?:[a-z0-9_-]*[a-z0-9_])?)+$",
                "examples": ["dev.ucp.shopping.checkout", "com.example-shop.checkout", "co.uk"]
            }"#,
        );
        assert!(
            !result.diagnostics.iter().any(|d| d.code == "E008"),
            "valid examples should not produce E008: {:?}",
            result.diagnostics
        );
    }

    #[test]
    fn lint_escapes_dynamic_json_pointer_tokens() {
        let result = lint_json(
            r#"{
                "$id": "https://example.com/test.json",
                "type": "object",
                "properties": {
                    "a/b~c": {
                        "type": "string",
                        "ucp_request": "invalid",
                        "ucp_bad/key~name": "omit",
                        "examples": [123]
                    }
                }
            }"#,
        );
        for (code, expected_path) in [
            ("E004", "/properties/a~1b~0c/ucp_request"),
            ("W007", "/properties/a~1b~0c/ucp_bad~1key~0name"),
            ("E008", "/properties/a~1b~0c/examples/0"),
        ] {
            let diagnostic = result
                .diagnostics
                .iter()
                .find(|d| d.code == code)
                .unwrap_or_else(|| panic!("missing {code}: {:?}", result.diagnostics));
            assert_eq!(diagnostic.path, expected_path);
        }

        let result = lint_temp_files(
            &[(
                "ref.json",
                r#"{
                    "$id": "https://example.com/ref.json",
                    "properties": {
                        "ref/a~b": { "$ref": "missing.json" }
                    }
                }"#,
            )],
            "ref.json",
        );
        let diagnostic = result
            .diagnostics
            .iter()
            .find(|d| d.code == "E002")
            .unwrap_or_else(|| panic!("missing E002: {:?}", result.diagnostics));
        assert_eq!(diagnostic.path, "/properties/ref~1a~0b");
    }

    #[test]
    fn lint_does_not_check_examples_inside_instance_keywords() {
        let result = lint_json(
            r#"{
                "$id": "https://example.com/test.json",
                "type": "object",
                "default": { "type": "string", "examples": [123] },
                "const": { "type": "string", "examples": [123] },
                "examples": [{ "type": "string", "examples": [123] }],
                "example": { "type": "string", "examples": [123] },
                "enum": [{ "type": "string", "examples": [123] }]
            }"#,
        );
        assert_eq!(result.status, FileStatus::Ok);
        assert!(
            !result.diagnostics.iter().any(|d| d.code == "E008"),
            "instance data should not produce E008: {:?}",
            result.diagnostics
        );
    }

    #[test]
    fn lint_property_names_that_collide_with_instance_keywords() {
        let result = lint_json(
            r#"{
                "$id": "https://example.com/test.json",
                "type": "object",
                "properties": {
                    "default": { "type": "string", "examples": [123] },
                    "const": { "type": "string", "examples": [123] },
                    "examples": { "type": "string", "examples": [123] },
                    "example": { "type": "string", "examples": [123] },
                    "enum": { "type": "string", "examples": [123] }
                },
                "dependentSchemas": {
                    "default": { "type": "string", "examples": [123] }
                }
            }"#,
        );
        let paths: Vec<_> = result
            .diagnostics
            .iter()
            .filter(|d| d.code == "E008")
            .map(|d| d.path.as_str())
            .collect();
        assert_eq!(
            paths,
            vec![
                "/properties/default/examples/0",
                "/properties/const/examples/0",
                "/properties/examples/examples/0",
                "/properties/example/examples/0",
                "/properties/enum/examples/0",
                "/dependentSchemas/default/examples/0",
            ]
        );
    }

    #[test]
    fn lint_property_names_that_collide_with_instance_keywords_checks_refs_and_annotations() {
        let result = lint_json(
            r##"{
                "$id": "https://example.com/test.json",
                "type": "object",
                "properties": {
                    "default": {
                        "$ref": "nonexistent_ref_target.json",
                        "ucp_unknown_prop_annotation": true
                    },
                    "const": {
                        "$ref": "#/missing_anchor",
                        "ucp_request": "invalid_operation_value"
                    }
                },
                "$defs": {
                    "enum": {
                        "$ref": "missing_defs_target.json"
                    }
                }
            }"##,
        );
        let codes_and_paths: Vec<_> = result
            .diagnostics
            .iter()
            .map(|d| (d.code.as_str(), d.path.as_str()))
            .collect();

        assert!(
            codes_and_paths.contains(&("E002", "/properties/default")),
            "missing E002 for properties/default: {:?}",
            codes_and_paths
        );
        assert!(
            codes_and_paths.contains(&("W007", "/properties/default/ucp_unknown_prop_annotation")),
            "missing W007 for properties/default/ucp_unknown_prop_annotation: {:?}",
            codes_and_paths
        );
        assert!(
            codes_and_paths.contains(&("E003", "/properties/const")),
            "missing E003 for properties/const: {:?}",
            codes_and_paths
        );
        assert!(
            codes_and_paths.contains(&("E004", "/properties/const/ucp_request")),
            "missing E004 for properties/const/ucp_request: {:?}",
            codes_and_paths
        );
        assert!(
            codes_and_paths.contains(&("E002", "/$defs/enum")),
            "missing E002 for $defs/enum: {:?}",
            codes_and_paths
        );
    }

    #[test]
    fn lint_invalid_example_fails() {
        // A documented-valid example that no longer matches the pattern (e.g.,
        // after a grammar regression) MUST be flagged.
        let result = lint_json(
            r#"{
                "$id": "https://example.com/rdn.json",
                "type": "string",
                "pattern": "^[a-z][a-z0-9]*(?:\\.[a-z0-9](?:[a-z0-9_-]*[a-z0-9_])?)+$",
                "examples": ["dev.ucp.shopping.checkout", "com.-INVALID"]
            }"#,
        );
        assert_eq!(result.status, FileStatus::Error);
        let e008: Vec<_> = result
            .diagnostics
            .iter()
            .filter(|d| d.code == "E008")
            .collect();
        assert_eq!(
            e008.len(),
            1,
            "expected one E008, got {:?}",
            result.diagnostics
        );
        assert_eq!(e008[0].path, "/examples/1");
    }

    #[test]
    fn lint_referenced_examples_use_root_schema() {
        let result = lint_json(
            r##"{
                "$id": "https://example.com/root.json",
                "$defs": {
                    "positive": { "type": "integer", "minimum": 1 }
                },
                "properties": {
                    "value": {
                        "$ref": "#/$defs/positive",
                        "examples": [0, 2]
                    }
                }
            }"##,
        );
        assert_eq!(result.status, FileStatus::Error);
        let e008: Vec<_> = result
            .diagnostics
            .iter()
            .filter(|d| d.code == "E008")
            .collect();
        assert_eq!(e008.len(), 1, "expected only 0 to fail: {e008:?}");
        assert_eq!(e008[0].path, "/properties/value/examples/0");
    }

    #[test]
    fn lint_invalid_json_syntax() {
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(b"{ not valid json }").unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert_eq!(result.status, FileStatus::Error);
        assert_eq!(result.diagnostics.len(), 1);
        assert_eq!(result.diagnostics[0].code, "E001");
    }

    #[test]
    fn lint_broken_internal_ref() {
        let result = lint_json(
            r##"{
                "$id": "https://example.com/test.json",
                "type": "object",
                "properties": {
                    "data": { "$ref": "#/$defs/missing" }
                }
            }"##,
        );
        assert_eq!(result.status, FileStatus::Error);
        assert!(result.diagnostics.iter().any(|d| d.code == "E003"));
    }

    #[test]
    fn lint_broken_file_ref() {
        let result = lint_json(
            r#"{
                "$id": "https://example.com/test.json",
                "properties": {
                    "data": { "$ref": "nonexistent.json" }
                }
            }"#,
        );
        assert_eq!(result.status, FileStatus::Error);
        assert!(result.diagnostics.iter().any(|d| d.code == "E002"));
    }

    #[test]
    fn lint_does_not_check_refs_inside_instance_keywords() {
        let result = lint_json(
            r#"{
                "$id": "https://example.com/test.json",
                "type": "object",
                "default": { "$ref": "business-id" },
                "const": { "$ref": "business-id" },
                "examples": [{ "$ref": "business-id" }],
                "enum": [{ "$ref": "business-id" }]
            }"#,
        );
        assert_eq!(result.status, FileStatus::Ok);
        assert!(
            !result.diagnostics.iter().any(|d| d.code == "E002"),
            "instance data should not produce E002: {:?}",
            result.diagnostics
        );
    }

    #[test]
    fn lint_invalid_ucp_request_value() {
        let result = lint_json(
            r#"{
                "$id": "https://example.com/test.json",
                "properties": {
                    "id": {
                        "type": "string",
                        "ucp_request": "invalid_value"
                    }
                }
            }"#,
        );
        assert_eq!(result.status, FileStatus::Error);
        assert!(result.diagnostics.iter().any(|d| d.code == "E004"));
    }

    #[test]
    fn lint_valid_ucp_annotations() {
        let result = lint_json(
            r#"{
                "$id": "https://example.com/test.json",
                "properties": {
                    "id": {
                        "type": "string",
                        "ucp_request": {
                            "create": "omit",
                            "update": "required"
                        },
                        "ucp_response": "omit"
                    }
                }
            }"#,
        );
        assert_eq!(result.status, FileStatus::Ok);
        assert!(result.diagnostics.is_empty());
    }

    #[test]
    fn lint_valid_schema_transition_object() {
        let result = lint_json(
            r#"{
                "$id": "https://example.com/test.json",
                "properties": {
                    "legacy_id": {
                        "type": "string",
                        "ucp_request": {
                            "update": {
                                "transition": {
                                    "from": "required",
                                    "to": "omit",
                                    "description": "Will be removed in v2."
                                }
                            }
                        }
                    }
                }
            }"#,
        );
        assert_eq!(result.status, FileStatus::Ok);
        assert!(result.diagnostics.is_empty());
    }

    #[test]
    fn lint_invalid_schema_transition() {
        let result = lint_json(
            r#"{
                "$id": "https://example.com/test.json",
                "properties": {
                    "x": {
                        "type": "string",
                        "ucp_request": {
                            "transition": {
                                "from": "required",
                                "to": "required",
                                "description": "from and to must be distinct"
                            }
                        }
                    }
                }
            }"#,
        );
        assert_eq!(result.status, FileStatus::Error);
        assert!(result.diagnostics.iter().any(|d| d.code == "E004"));
    }

    #[test]
    fn lint_schema_transition_missing_description() {
        let result = lint_json(
            r#"{
                "$id": "https://example.com/test.json",
                "properties": {
                    "x": {
                        "type": "string",
                        "ucp_request": {
                            "transition": {
                                "from": "required",
                                "to": "omit"
                            }
                        }
                    }
                }
            }"#,
        );
        assert_eq!(result.status, FileStatus::Error);
        assert!(result
            .diagnostics
            .iter()
            .any(|d| d.code == "E004" && d.message.contains("description")));
    }

    #[test]
    fn lint_invalid_ucp_type() {
        let result = lint_json(
            r#"{
                "$id": "https://example.com/test.json",
                "properties": {
                    "id": {
                        "type": "string",
                        "ucp_request": 123
                    }
                }
            }"#,
        );
        assert_eq!(result.status, FileStatus::Error);
        assert!(result.diagnostics.iter().any(|d| d.code == "E005"));
    }

    #[test]
    fn lint_missing_id_warning() {
        let result = lint_json(
            r#"{
                "type": "object",
                "properties": {}
            }"#,
        );
        assert_eq!(result.status, FileStatus::Warning);
        assert!(result.diagnostics.iter().any(|d| d.code == "W002"));
    }

    #[test]
    fn lint_openapi_service_definition_skips_missing_id_warning() {
        let result = lint_json(
            r#"{
                "openapi": "3.1.0",
                "info": { "title": "Shopping", "version": "1.0.0" },
                "paths": {}
            }"#,
        );
        assert_eq!(result.status, FileStatus::Ok);
        assert!(!result.diagnostics.iter().any(|d| d.code == "W002"));
    }

    #[test]
    fn lint_openrpc_service_definition_skips_missing_id_warning() {
        let result = lint_json(
            r#"{
                "openrpc": "1.3.2",
                "info": { "title": "Shopping", "version": "1.0.0" },
                "methods": []
            }"#,
        );
        assert_eq!(result.status, FileStatus::Ok);
        assert!(!result.diagnostics.iter().any(|d| d.code == "W002"));
    }

    #[test]
    fn lint_non_string_openapi_property_still_warns() {
        // A JSON Schema describing an OpenAPI document has an `openapi`
        // property, but it is a subschema object, not a version string.
        let result = lint_json(
            r#"{
                "type": "object",
                "properties": { "openapi": { "type": "string" } }
            }"#,
        );
        assert_eq!(result.status, FileStatus::Warning);
        assert!(result.diagnostics.iter().any(|d| d.code == "W002"));
    }

    #[test]
    fn lint_directory() {
        let dir = tempdir().unwrap();

        // Create valid schema
        let valid_path = dir.path().join("valid.json");
        std::fs::write(
            &valid_path,
            r#"{"$id": "https://example.com/valid.json", "type": "object"}"#,
        )
        .unwrap();

        // Create invalid schema
        let invalid_path = dir.path().join("invalid.json");
        std::fs::write(&invalid_path, "{ not json }").unwrap();

        let result = lint(dir.path(), false);
        assert_eq!(result.files_checked, 2);
        assert_eq!(result.passed, 1);
        assert_eq!(result.failed, 1);
        assert!(!result.is_ok());
    }

    #[test]
    fn lint_strict_mode() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("test.json");
        // Schema with warning only (missing $id)
        std::fs::write(&file_path, r#"{"type": "object"}"#).unwrap();

        // Non-strict: warnings don't cause failure
        let result = lint(&file_path, false);
        assert_eq!(result.files_checked, 1);
        assert_eq!(result.passed, 1);
        assert_eq!(result.failed, 0);

        // Strict: warnings cause failure
        let result = lint(&file_path, true);
        assert_eq!(result.files_checked, 1);
        assert_eq!(result.passed, 0);
        assert_eq!(result.failed, 1);
    }

    #[test]
    fn lint_valid_ref_with_anchor() {
        let result = lint_temp_files(
            &[
                (
                    "types.json",
                    r#"{"$id": "https://example.com/types.json", "$defs": {"thing": {"type": "string"}}}"#,
                ),
                (
                    "main.json",
                    r#"{"$id": "https://example.com/main.json", "properties": {"x": {"$ref": "types.json#/$defs/thing"}}}"#,
                ),
            ],
            "main.json",
        );
        assert_eq!(result.status, FileStatus::Ok);
    }

    #[test]
    fn lint_valid_requires() {
        let result = lint_json(
            r#"{
                "$id": "https://example.com/loyalty.json",
                "requires": {
                    "protocol": { "min": "2026-01-23" },
                    "capabilities": {
                        "dev.ucp.shopping.checkout": { "min": "2026-06-01" }
                    }
                },
                "$defs": {
                    "dev.ucp.shopping.checkout": { "type": "object" }
                }
            }"#,
        );
        assert_eq!(result.status, FileStatus::Ok);
        assert!(result.diagnostics.is_empty());
    }

    #[test]
    fn lint_requires_with_range() {
        let result = lint_json(
            r#"{
                "$id": "https://example.com/loyalty.json",
                "requires": {
                    "protocol": { "min": "2026-01-23", "max": "2026-09-01" }
                }
            }"#,
        );
        assert_eq!(result.status, FileStatus::Ok);
        assert!(result.diagnostics.is_empty());
    }

    #[test]
    fn lint_requires_not_object() {
        let result = lint_json(
            r#"{
                "$id": "https://example.com/test.json",
                "requires": "bad"
            }"#,
        );
        assert_eq!(result.status, FileStatus::Error);
        assert!(result.diagnostics.iter().any(|d| d.code == "E006"));
    }

    #[test]
    fn lint_requires_bad_version_format() {
        let result = lint_json(
            r#"{
                "$id": "https://example.com/test.json",
                "requires": {
                    "protocol": { "min": "not-a-date" }
                }
            }"#,
        );
        assert_eq!(result.status, FileStatus::Error);
        assert!(result.diagnostics.iter().any(|d| d.code == "E006"));
    }

    #[test]
    fn lint_requires_missing_min() {
        let result = lint_json(
            r#"{
                "$id": "https://example.com/test.json",
                "requires": {
                    "protocol": { "max": "2026-09-01" }
                }
            }"#,
        );
        assert_eq!(result.status, FileStatus::Error);
        assert!(result
            .diagnostics
            .iter()
            .any(|d| d.code == "E006" && d.message.contains("min")));
    }

    #[test]
    fn lint_requires_min_greater_than_max() {
        let result = lint_json(
            r#"{
                "$id": "https://example.com/test.json",
                "requires": {
                    "protocol": { "min": "2026-09-01", "max": "2026-01-23" }
                }
            }"#,
        );
        assert!(result.diagnostics.iter().any(|d| d.code == "W004"));
    }

    #[test]
    fn lint_requires_capability_not_in_defs() {
        let result = lint_json(
            r#"{
                "$id": "https://example.com/loyalty.json",
                "requires": {
                    "capabilities": {
                        "dev.ucp.shopping.checkout": { "min": "2026-06-01" }
                    }
                },
                "$defs": {
                    "dev.ucp.shopping.order": { "type": "object" }
                }
            }"#,
        );
        assert_eq!(result.status, FileStatus::Error);
        assert!(result.diagnostics.iter().any(|d| d.code == "E007"));
    }

    #[test]
    fn lint_requires_capability_no_defs() {
        let result = lint_json(
            r#"{
                "$id": "https://example.com/test.json",
                "requires": {
                    "capabilities": {
                        "dev.ucp.shopping.checkout": { "min": "2026-06-01" }
                    }
                }
            }"#,
        );
        assert_eq!(result.status, FileStatus::Error);
        assert!(result.diagnostics.iter().any(|d| d.code == "E007"));
    }

    #[test]
    fn lint_requires_unknown_key_in_requires() {
        let result = lint_json(
            r#"{
                "$id": "https://example.com/test.json",
                "requires": {
                    "proto_version": { "min": "2026-01-23" }
                }
            }"#,
        );
        assert!(result
            .diagnostics
            .iter()
            .any(|d| d.code == "W005" && d.message.contains("proto_version")));
    }

    #[test]
    fn lint_requires_unknown_key_in_constraint() {
        let result = lint_json(
            r#"{
                "$id": "https://example.com/test.json",
                "requires": {
                    "protocol": { "min": "2026-01-23", "maxx": "2026-09-01" }
                }
            }"#,
        );
        assert!(result
            .diagnostics
            .iter()
            .any(|d| d.code == "W005" && d.message.contains("maxx")));
    }

    #[test]
    fn lint_requires_empty_capabilities_ok() {
        let result = lint_json(
            r#"{
                "$id": "https://example.com/test.json",
                "requires": {
                    "capabilities": {}
                }
            }"#,
        );
        assert_eq!(result.status, FileStatus::Ok);
    }

    #[test]
    fn lint_schema_without_requires_unchanged() {
        // Backwards compat: schemas without `requires` pass unchanged
        let result = lint_json(
            r#"{
                "$id": "https://example.com/test.json",
                "type": "object",
                "properties": {
                    "id": { "type": "string" }
                }
            }"#,
        );
        assert_eq!(result.status, FileStatus::Ok);
    }

    #[test]
    fn lint_broken_ref_anchor() {
        let result = lint_temp_files(
            &[
                (
                    "types.json",
                    r#"{"$id": "https://example.com/types.json", "$defs": {}}"#,
                ),
                (
                    "main.json",
                    r#"{"$id": "https://example.com/main.json", "properties": {"x": {"$ref": "types.json#/$defs/missing"}}}"#,
                ),
            ],
            "main.json",
        );
        assert_eq!(result.status, FileStatus::Error);
        assert!(result.diagnostics.iter().any(|d| d.code == "E003"));
    }

    #[test]
    fn lint_examples_enforce_format_assertions() {
        let valid = lint_json(
            r#"{"$id":"https://example.com/ok.json","properties":{"endpoint":{"type":"string","format":"uri","examples":["https://ucp.dev/ucp"]}}}"#,
        );
        assert_eq!(valid.status, FileStatus::Ok);

        let bad = lint_json(
            r#"{"$id":"https://example.com/bad.json","properties":{"endpoint":{"type":"string","format":"uri","examples":["not a valid uri"]}}}"#,
        );
        assert_eq!(bad.status, FileStatus::Error);
        assert!(bad
            .diagnostics
            .iter()
            .any(|d| d.code == "E008" && d.path == "/properties/endpoint/examples/0"));
    }

    #[test]
    fn lint_allows_cancel_operation_and_warns_on_unknown() {
        let mut valid_file = NamedTempFile::new().unwrap();
        writeln!(
            valid_file,
            r#"{{
                "$id": "https://example.com/ok.json",
                "properties": {{
                    "note": {{
                        "type": "string",
                        "ucp_request": {{
                            "create": "optional",
                            "read": "omit",
                            "update": "optional",
                            "complete": "omit",
                            "cancel": "omit"
                        }},
                        "ucp_response": {{
                            "create": "optional",
                            "read": "optional",
                            "update": "optional",
                            "complete": "optional",
                            "cancel": "omit"
                        }}
                    }}
                }}
            }}"#
        )
        .unwrap();
        let ok = lint_file(valid_file.path(), valid_file.path().parent().unwrap());
        assert_eq!(ok.status, FileStatus::Ok, "{:?}", ok.diagnostics);
        assert!(ok.diagnostics.is_empty(), "{:?}", ok.diagnostics);

        let mut unknown_file = NamedTempFile::new().unwrap();
        writeln!(
            unknown_file,
            r#"{{
                "$id": "https://example.com/warn.json",
                "properties": {{
                    "note": {{
                        "type": "string",
                        "ucp_request": {{ "delete": "omit" }}
                    }}
                }}
            }}"#
        )
        .unwrap();
        let warn = lint_file(unknown_file.path(), unknown_file.path().parent().unwrap());
        assert_eq!(warn.status, FileStatus::Warning, "{:?}", warn.diagnostics);
        assert!(
            warn.diagnostics.iter().any(|d| d.code == "W003"
                && d.path == "/properties/note/ucp_request/delete"
                && d.message.contains("cancel")),
            "{:?}",
            warn.diagnostics
        );
    }

    // Draft 2020-12 fragments: plain-name anchors and percent-encoded pointers
    // resolve, in the same file and in a sibling file; missing ones are E003.
    #[test]
    fn anchor_and_percent_encoded_refs_resolve() {
        let result = lint_temp_files(
            &[
                (
                    "b.json",
                    r#"{"$id": "https://example.test/b.json",
                        "$defs": {"c": {"$anchor": "cents", "type": "integer"}}}"#,
                ),
                (
                    "a.json",
                    r##"{
                        "$id": "https://example.test/a.json",
                        "$defs": {
                            "money": {"$anchor": "money", "type": "integer"},
                            "sp ace": {"type": "string"},
                            "100%": {"type": "string"},
                            "odd": {"$id": 5, "$anchor": "five", "type": "integer"}
                        },
                        "properties": {
                            "p": {"$ref": "#money"},
                            "q": {"$ref": "#/$defs/sp%20ace"},
                            "r": {"$ref": "b.json#cents"},
                            "s": {"$ref": "#/$defs/100%25"},
                            "t": {"$ref": "#five"}
                        }
                    }"##,
                ),
            ],
            "a.json",
        );
        assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    }

    #[test]
    fn missing_anchors_and_bad_escapes_are_still_errors() {
        let result = lint_temp_files(
            &[
                (
                    "b.json",
                    r#"{"$id": "https://example.test/b.json", "type": "integer"}"#,
                ),
                (
                    "a.json",
                    r##"{
                        "$id": "https://example.test/a.json",
                        "$defs": {
                            "nested": {
                                "$id": "https://example.test/nested.json",
                                "$anchor": "inner"
                            },
                            "sp ace": {"type": "string"},
                            "money": {"$anchor": "money", "type": "integer"},
                            "\n": {"type": "integer"}
                        },
                        "properties": {
                            "p": {"$ref": "#nomatch"},
                            "q": {"$ref": "#/$defs/sp%2"},
                            "r": {"$ref": "b.json#cents"},
                            "s": {"$ref": "#inner"},
                            "t": {"$ref": "#/$defs/sp%2520ace"},
                            "u": {"$ref": "#%2F$defs/money"},
                            "v": {"$ref": "#%6doney"},
                            "w": {"$ref": "#/$defs/%+a"}
                        }
                    }"##,
                ),
            ],
            "a.json",
        );
        let paths: Vec<_> = result
            .diagnostics
            .iter()
            .filter(|d| d.code == "E003")
            .map(|d| d.path.as_str())
            .collect();
        assert_eq!(
            paths,
            vec![
                "/properties/p",
                "/properties/q",
                "/properties/r",
                "/properties/s",
                "/properties/t",
                "/properties/u",
                "/properties/v",
                "/properties/w"
            ],
            "{:?}",
            result.diagnostics
        );
    }

    #[test]
    fn lint_authoring_hygiene_w008_to_w012() {
        let overlong = "k".repeat(65);
        let res = lint_json(&format!(
            r##"{{
            "$id": "https://example.com/hygiene.json",
            "type": "object",
            "definitions": {{ "Old": {{ "type": "string" }} }},
            "$defs": {{ "Base": {{ "type": "string" }} }},
            "properties": {{
                "{overlong}": {{ "type": "string" }},
                "ref_with_type": {{ "$ref": "#/$defs/Base", "type": "string", "default": "x" }}
            }},
            "allOf": [
                {{
                    "if": {{ "properties": {{ "kind": {{ "const": "a" }} }} }},
                    "then": {{ "properties": {{ "x": {{ "type": "string" }} }} }},
                    "else": {{ "properties": {{ "y": {{ "type": "string" }} }} }}
                }},
                {{
                    "if": {{
                        "properties": {{
                            "eligibility": {{
                                "properties": {{ "type": {{ "enum": ["member"] }} }}
                            }}
                        }}
                    }},
                    "then": {{ "properties": {{ "tier": {{ "type": "string" }} }} }}
                }}
            ]
        }}"##
        ));
        let codes: std::collections::BTreeSet<&str> =
            res.diagnostics.iter().map(|d| d.code.as_str()).collect();
        for expected in ["W008", "W009", "W010", "W011", "W012"] {
            assert!(
                codes.contains(expected),
                "expected {expected} in diagnostics: {:?}",
                res.diagnostics
            );
        }
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.code == "W008" && d.message.contains("eligibility.type")),
            "expected nested discriminator W008: {:?}",
            res.diagnostics
        );
    }

    #[test]
    fn lint_authoring_hygiene_clean_and_instance_data_no_false_positives() {
        let res = lint_json(
            r##"{
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/clean.json",
            "type": "object",
            "$defs": {
                "Code": { "type": "string" },
                "Amount": { "type": "integer" },
                "Filter": { "type": "object" }
            },
            "properties": {
                "idempotency-key": { "$ref": "#/$defs/Code", "description": "Use-site doc.", "x-custom": true },
                "fee": { "$ref": "#/$defs/Amount", "minimum": 0 },
                "filter": { "$ref": "#/$defs/Filter", "minProperties": 1 },
                "definitions": { "type": "string", "const": "ok" },
                "else": { "type": "object", "default": { "definitions": 1, "anyOf": [] } },
                "co_located_union": {
                    "type": "object",
                    "properties": { "a": { "type": "string" }, "b": { "type": "string" } },
                    "anyOf": [{ "required": ["a"] }, { "required": ["b"] }]
                }
            },
            "allOf": [
                {
                    "if": { "properties": { "kind": { "const": "a" } }, "required": ["kind"] },
                    "then": { "properties": { "x": { "type": "string" } } }
                },
                {
                    "if": {
                        "properties": {
                            "eligibility": {
                                "properties": { "type": { "enum": ["member"] } },
                                "required": ["type"]
                            }
                        },
                        "required": ["eligibility"]
                    },
                    "then": { "properties": { "tier": { "type": "string" } } }
                },
                {
                    "if": { "properties": { "amount": { "minimum": 100 }, "enabled": { "const": false } } },
                    "then": { "properties": { "note": { "type": "string" } } }
                }
            ]
        }"##,
        );
        assert_eq!(
            res.status,
            FileStatus::Ok,
            "unexpected diagnostics: {:?}",
            res.diagnostics
        );

        // Root $ref alias file with $schema/$id must not trigger W012.
        let alias_res = lint_temp_files(
            &[
                (
                    "target.json",
                    r#"{"$id": "https://example.com/target.json", "type": "string"}"#,
                ),
                (
                    "alias.json",
                    r#"{"$schema": "https://json-schema.org/draft/2020-12/schema", "$id": "https://example.com/alias.json", "$ref": "target.json"}"#,
                ),
            ],
            "alias.json",
        );
        assert_eq!(
            alias_res.status,
            FileStatus::Ok,
            "unexpected alias diagnostics: {:?}",
            alias_res.diagnostics
        );
    }

    #[test]
    fn lint_authoring_hygiene_descends_into_capability_containers() {
        let res = lint_json(
            r##"{
            "$id": "https://example.com/container.json",
            "$defs": {
                "Base": { "type": "string" },
                "dev.example.cap": {
                    "business_schema": {
                        "type": "object",
                        "properties": { "a": { "$ref": "#/$defs/Base", "type": "string" } }
                    },
                    "platform_schema": {
                        "allOf": [{
                            "if": { "properties": { "mode": { "const": "x" } } },
                            "then": { "properties": { "v": { "type": "string" } } }
                        }]
                    }
                }
            }
        }"##,
        );
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.code == "W012" && d.path.contains("business_schema")),
            "expected W012 inside business_schema container: {:?}",
            res.diagnostics
        );
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.code == "W008" && d.path.contains("platform_schema")),
            "expected W008 inside platform_schema container: {:?}",
            res.diagnostics
        );
    }
}
