//! Schema linting - static analysis of UCP schema files.
//!
//! Validates schema files for:
//! - JSON syntax errors
//! - Broken $ref references (file not found, anchor not found)
//! - Invalid ucp_* annotation values

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use crate::loader::{collect_json_files, load_schema, navigate_fragment, INSTANCE_DATA_KEYWORDS};
use crate::types::{
    is_valid_schema_transition, is_valid_version, json_type_name, VersionConstraint, Visibility,
    UCP_ANNOTATIONS, VALID_OPERATIONS,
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

/// Lint a single schema file.
pub fn lint_file(file: &Path, base_path: &Path) -> FileResult {
    let mut diagnostics = Vec::new();

    // Try to load the file (checks syntax)
    let schema = match load_schema(file) {
        Ok(s) => s,
        Err(e) => {
            diagnostics.push(Diagnostic {
                severity: Severity::Error,
                code: "E001".to_string(),
                file: file.to_path_buf(),
                path: "/".to_string(),
                message: format!("syntax error: {}", e),
            });
            return FileResult {
                file: file.strip_prefix(base_path).unwrap_or(file).to_path_buf(),
                status: FileStatus::Error,
                diagnostics,
            };
        }
    };

    // Check $refs
    let file_dir = file.parent().unwrap_or(Path::new("."));
    check_refs(&schema, file, file_dir, "", &schema, &mut diagnostics);

    // Check ucp_* annotations
    check_annotations(&schema, file, "", &mut diagnostics);

    // Check `requires` field (version constraints on extension schemas)
    check_requires(&schema, file, &mut diagnostics);

    // Check that `examples` entries validate against their own (sub)schema
    check_examples(&schema, &schema, file, "", &mut diagnostics);

    // Check compiler- and Platform-friendly authoring hygiene (W008–W013) on JSON Schemas
    if !is_service_definition(&schema) {
        check_authoring_hygiene(&schema, file, "", true, &mut diagnostics);
    }

    // Check for missing $id (warning). Service definitions are OpenAPI/OpenRPC
    // documents, not JSON Schemas: neither root object defines $id, so requiring
    // one would ask authors to add a key their own specification rejects.
    if schema.get("$id").is_none() && !is_service_definition(&schema) {
        diagnostics.push(Diagnostic {
            severity: Severity::Warning,
            code: "W002".to_string(),
            file: file.to_path_buf(),
            path: "/".to_string(),
            message: "schema missing $id field".to_string(),
        });
    }

    let has_errors = diagnostics.iter().any(|d| d.severity == Severity::Error);
    let has_warnings = diagnostics.iter().any(|d| d.severity == Severity::Warning);

    let status = if has_errors {
        FileStatus::Error
    } else if has_warnings {
        FileStatus::Warning
    } else {
        FileStatus::Ok
    };

    FileResult {
        file: file.strip_prefix(base_path).unwrap_or(file).to_path_buf(),
        status,
        diagnostics,
    }
}

fn pointer_path(path: &str, token: &str) -> String {
    let escaped = token.replace('~', "~0").replace('/', "~1");
    format!("{}/{}", path, escaped)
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
/// sites. If the validator still cannot be compiled, the example is reported as
/// W006 rather than passed over: the `$ref` checks confirm a reference
/// *resolves*, which is a different question from whether the example was
/// ever validated, and a schema whose refs are all healthy can still have
/// every example silently unchecked.
fn check_examples(
    value: &Value,
    root: &Value,
    file: &Path,
    path: &str,
    diagnostics: &mut Vec<Diagnostic>,
) {
    match value {
        Value::Object(map) => {
            if let Some(Value::Array(examples)) = map.get("examples") {
                const ROOT_URI: &str = "urn:ucp-schema:lint-root";
                let mut root = root.clone();
                if let Some(root) = root.as_object_mut() {
                    root.insert("$id".to_string(), Value::String(ROOT_URI.to_string()));
                }
                let validator = jsonschema::Registry::new()
                    .add(ROOT_URI, jsonschema::Resource::from_contents(root))
                    .and_then(|registry| registry.prepare())
                    .ok()
                    .and_then(|registry| {
                        jsonschema::options()
                            .should_validate_formats(true)
                            .with_registry(&registry)
                            .build(&serde_json::json!({
                                "$ref": format!("{}#{}", ROOT_URI, path)
                            }))
                            .ok()
                    });

                match validator {
                    Some(validator) => {
                        for (i, example) in examples.iter().enumerate() {
                            if !validator.is_valid(example) {
                                diagnostics.push(Diagnostic {
                                    severity: Severity::Error,
                                    code: "E008".to_string(),
                                    file: file.to_path_buf(),
                                    path: format!("{}/examples/{}", path, i),
                                    message: format!(
                                        "example does not validate against its schema: {}",
                                        example
                                    ),
                                });
                            }
                        }
                    }
                    None => {
                        diagnostics.push(Diagnostic {
                            severity: Severity::Warning,
                            code: "W006".to_string(),
                            file: file.to_path_buf(),
                            path: format!("{}/examples", path),
                            message: format!(
                                "{} example(s) not validated: schema could not be compiled with root context",
                                examples.len()
                            ),
                        });
                    }
                }
            }
            for (key, child) in map {
                // These keywords hold JSON instance data, not child schemas.
                if matches!(
                    key.as_str(),
                    "default" | "const" | "examples" | "example" | "enum"
                ) {
                    continue;
                }
                let child_path = pointer_path(path, key);
                if matches!(
                    key.as_str(),
                    "properties"
                        | "patternProperties"
                        | "$defs"
                        | "definitions"
                        | "dependentSchemas"
                ) {
                    // Values in schema maps are always schemas, even when their
                    // property names collide with instance-data keywords above.
                    if let Value::Object(schemas) = child {
                        for (name, schema) in schemas {
                            let schema_path = pointer_path(&child_path, name);
                            check_examples(schema, root, file, &schema_path, diagnostics);
                        }
                    }
                } else {
                    check_examples(child, root, file, &child_path, diagnostics);
                }
            }
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                let child_path = format!("{}/{}", path, i);
                check_examples(item, root, file, &child_path, diagnostics);
            }
        }
        _ => {}
    }
}

/// Recursively check $ref values in a schema.
fn check_refs(
    value: &Value,
    file: &Path,
    file_dir: &Path,
    path: &str,
    root: &Value,
    diagnostics: &mut Vec<Diagnostic>,
) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(ref_val)) = map.get("$ref") {
                check_single_ref(ref_val, file, file_dir, path, root, diagnostics);
            }

            for (key, val) in map {
                // These keywords hold JSON instance data, not child schemas.
                // A business payload field named `$ref` should not be resolved.
                if INSTANCE_DATA_KEYWORDS.contains(&key.as_str()) {
                    continue;
                }
                let child_path = pointer_path(path, key);
                if matches!(
                    key.as_str(),
                    "properties"
                        | "patternProperties"
                        | "$defs"
                        | "definitions"
                        | "dependentSchemas"
                ) {
                    // Values in schema maps are always schemas, even when their
                    // property names collide with instance-data keywords above.
                    if let Value::Object(schemas) = val {
                        for (name, schema) in schemas {
                            let schema_path = pointer_path(&child_path, name);
                            check_refs(schema, file, file_dir, &schema_path, root, diagnostics);
                        }
                    }
                } else {
                    check_refs(val, file, file_dir, &child_path, root, diagnostics);
                }
            }
        }
        Value::Array(arr) => {
            for (i, item) in arr.iter().enumerate() {
                let child_path = format!("{}/{}", path, i);
                check_refs(item, file, file_dir, &child_path, root, diagnostics);
            }
        }
        _ => {}
    }
}

/// Check a single $ref value.
fn check_single_ref(
    ref_val: &str,
    file: &Path,
    file_dir: &Path,
    path: &str,
    root: &Value,
    diagnostics: &mut Vec<Diagnostic>,
) {
    // External URLs can't be validated locally - skip silently
    if ref_val.starts_with("http://") || ref_val.starts_with("https://") {
        return;
    }

    if ref_val.starts_with('#') {
        // Internal reference - check anchor resolves
        if ref_val != "#" && navigate_fragment(root, ref_val).is_err() {
            diagnostics.push(Diagnostic {
                severity: Severity::Error,
                code: "E003".to_string(),
                file: file.to_path_buf(),
                path: path.to_string(),
                message: format!("anchor not found: {}", ref_val),
            });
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
        diagnostics.push(Diagnostic {
            severity: Severity::Error,
            code: "E002".to_string(),
            file: file.to_path_buf(),
            path: path.to_string(),
            message: format!("file not found: {}", file_part),
        });
        return;
    }

    // If there's a fragment, check it resolves in the referenced file
    if let Some(frag) = fragment {
        if frag != "#" {
            match load_schema(&ref_path) {
                Ok(ref_schema) => {
                    if navigate_fragment(&ref_schema, frag).is_err() {
                        diagnostics.push(Diagnostic {
                            severity: Severity::Error,
                            code: "E003".to_string(),
                            file: file.to_path_buf(),
                            path: path.to_string(),
                            message: format!("anchor not found in {}: {}", file_part, frag),
                        });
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
fn check_annotations(value: &Value, file: &Path, path: &str, diagnostics: &mut Vec<Diagnostic>) {
    if let Value::Object(map) = value {
        // Check all UCP annotations
        for &annotation_key in UCP_ANNOTATIONS {
            if let Some(annotation) = map.get(annotation_key) {
                check_annotation_value(annotation, annotation_key, file, path, diagnostics);
            }
        }

        // The `ucp_` prefix is reserved for UCP annotations in every key
        // position, so membership of that small set is the whole rule — no
        // need to work out whether this object is a schema, a definition map
        // or an extension carrier. An unrecognized `ucp_` key is inert, and
        // inert is indistinguishable from working by inspection, whether it
        // is a misspelled annotation or a definition squatting the prefix.
        for key in map.keys() {
            if key.starts_with("ucp_") && !UCP_ANNOTATIONS.contains(&key.as_str()) {
                diagnostics.push(Diagnostic {
                    severity: Severity::Warning,
                    code: "W007".to_string(),
                    file: file.to_path_buf(),
                    path: pointer_path(path, key),
                    message: format!(
                        "{} is not a UCP annotation and has no effect; the ucp_ prefix is reserved (known: {})",
                        key,
                        UCP_ANNOTATIONS.join(", ")
                    ),
                });
            }
        }

        // Recurse, but never into instance data: a `ucp_*` key inside a
        // `const`/`enum`/`default`/`examples` value is payload the schema
        // matches against, not an annotation to validate.
        for (key, val) in map {
            if INSTANCE_DATA_KEYWORDS.contains(&key.as_str()) {
                continue;
            }
            let child_path = pointer_path(path, key);
            if matches!(
                key.as_str(),
                "properties" | "patternProperties" | "$defs" | "definitions" | "dependentSchemas"
            ) {
                // Values in schema maps are always schemas, even when their
                // property names collide with instance-data keywords above.
                if let Value::Object(schemas) = val {
                    for (name, schema) in schemas {
                        let schema_path = pointer_path(&child_path, name);
                        if name.starts_with("ucp_") && !UCP_ANNOTATIONS.contains(&name.as_str()) {
                            diagnostics.push(Diagnostic {
                                severity: Severity::Warning,
                                code: "W007".to_string(),
                                file: file.to_path_buf(),
                                path: schema_path.clone(),
                                message: format!(
                                    "{} is not a UCP annotation and has no effect; the ucp_ prefix is reserved (known: {})",
                                    name,
                                    UCP_ANNOTATIONS.join(", ")
                                ),
                            });
                        }
                        check_annotations(schema, file, &schema_path, diagnostics);
                    }
                }
            } else {
                check_annotations(val, file, &child_path, diagnostics);
            }
        }
    } else if let Value::Array(arr) = value {
        for (i, item) in arr.iter().enumerate() {
            let child_path = format!("{}/{}", path, i);
            check_annotations(item, file, &child_path, diagnostics);
        }
    }
}

/// Check a single ucp_* annotation value is valid.
fn check_annotation_value(
    annotation: &Value,
    key: &str,
    file: &Path,
    path: &str,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let annotation_path = pointer_path(path, key);

    match annotation {
        Value::String(s) => {
            if Visibility::parse(s).is_none() {
                diagnostics.push(Diagnostic {
                    severity: Severity::Error,
                    code: "E004".to_string(),
                    file: file.to_path_buf(),
                    path: annotation_path,
                    message: format!(
                        "invalid {} value \"{}\": expected omit, required, or optional",
                        key, s
                    ),
                });
            }
        }
        Value::Object(map) => {
            // Object form: { "create": "omit", "update": "required" }
            for (op, val) in map {
                let op_path = pointer_path(&annotation_path, op);

                // Handle shorthand transition key
                if op == "transition" {
                    check_transition_object(val, key, file, &op_path, diagnostics);
                    continue;
                }

                // Warn on unknown operations
                if !VALID_OPERATIONS.contains(&op.as_str()) {
                    diagnostics.push(Diagnostic {
                        severity: Severity::Warning,
                        code: "W003".to_string(),
                        file: file.to_path_buf(),
                        path: op_path.clone(),
                        message: format!(
                            "unknown operation \"{}\": expected {}",
                            op,
                            VALID_OPERATIONS.join(", ")
                        ),
                    });
                }

                // Check value is valid
                match val {
                    Value::String(s) => {
                        if Visibility::parse(s).is_none() {
                            diagnostics.push(Diagnostic {
                                severity: Severity::Error,
                                code: "E004".to_string(),
                                file: file.to_path_buf(),
                                path: op_path,
                                message: format!(
                                    "invalid {} value \"{}\": expected omit, required, or optional",
                                    key, s
                                ),
                            });
                        }
                    }
                    Value::Object(obj) => {
                        // Per-operation transition: { "update": { "transition": { ... } } }
                        if let Some(t) = obj.get("transition") {
                            check_transition_object(t, key, file, &op_path, diagnostics);
                        } else {
                            diagnostics.push(Diagnostic {
                                severity: Severity::Error,
                                code: "E005".to_string(),
                                file: file.to_path_buf(),
                                path: op_path,
                                message: format!(
                                    "invalid {} value type: expected string or transition object, got {}",
                                    key,
                                    json_type_name(val)
                                ),
                            });
                        }
                    }
                    _ => {
                        diagnostics.push(Diagnostic {
                            severity: Severity::Error,
                            code: "E005".to_string(),
                            file: file.to_path_buf(),
                            path: op_path,
                            message: format!(
                                "invalid {} value type: expected string or transition object, got {}",
                                key,
                                json_type_name(val)
                            ),
                        });
                    }
                }
            }
        }
        other => {
            diagnostics.push(Diagnostic {
                severity: Severity::Error,
                code: "E005".to_string(),
                file: file.to_path_buf(),
                path: annotation_path,
                message: format!(
                    "invalid {} type: expected string or object, got {}",
                    key,
                    json_type_name(other)
                ),
            });
        }
    }
}

/// Validate a schema transition object { "from", "to", "description" }.
fn check_transition_object(
    value: &Value,
    key: &str,
    file: &Path,
    path: &str,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let Some(obj) = value.as_object() else {
        diagnostics.push(Diagnostic {
            severity: Severity::Error,
            code: "E005".to_string(),
            file: file.to_path_buf(),
            path: path.to_string(),
            message: format!(
                "invalid {} transition: expected object, got {}",
                key,
                json_type_name(value)
            ),
        });
        return;
    };

    let from = obj.get("from").and_then(|v| v.as_str()).unwrap_or("");
    let to = obj.get("to").and_then(|v| v.as_str()).unwrap_or("");
    let description = obj
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    if description.is_empty() {
        diagnostics.push(Diagnostic {
            severity: Severity::Error,
            code: "E004".to_string(),
            file: file.to_path_buf(),
            path: path.to_string(),
            message: format!(
                "invalid {} transition: missing required field \"description\"",
                key
            ),
        });
    }

    if !is_valid_schema_transition(from, to) {
        diagnostics.push(Diagnostic {
            severity: Severity::Error,
            code: "E004".to_string(),
            file: file.to_path_buf(),
            path: path.to_string(),
            message: format!(
                "invalid {} schema transition: \"from\" ({}) and \"to\" ({}) must be distinct visibility values (omit, required, optional)",
                key, from, to
            ),
        });
    }
}

/// Validate a `version_constraint` object at the given path.
/// Returns the parsed constraint on success for further checks.
fn check_version_constraint(
    value: &Value,
    file: &Path,
    path: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<VersionConstraint> {
    let obj = match value.as_object() {
        Some(o) => o,
        None => {
            diagnostics.push(Diagnostic {
                severity: Severity::Error,
                code: "E006".to_string(),
                file: file.to_path_buf(),
                path: path.to_string(),
                message: format!(
                    "invalid version constraint: expected object, got {}",
                    json_type_name(value)
                ),
            });
            return None;
        }
    };

    // Warn about unknown keys (catch typos like "maxx")
    const KNOWN_CONSTRAINT_KEYS: &[&str] = &["min", "max"];
    for key in obj.keys() {
        if !KNOWN_CONSTRAINT_KEYS.contains(&key.as_str()) {
            diagnostics.push(Diagnostic {
                severity: Severity::Warning,
                code: "W005".to_string(),
                file: file.to_path_buf(),
                path: pointer_path(path, key),
                message: format!(
                    "unknown key \"{}\" in version constraint: expected min, max",
                    key
                ),
            });
        }
    }

    let min = match obj.get("min").and_then(|v| v.as_str()) {
        Some(s) => s,
        None => {
            diagnostics.push(Diagnostic {
                severity: Severity::Error,
                code: "E006".to_string(),
                file: file.to_path_buf(),
                path: path.to_string(),
                message: "version constraint missing required field \"min\"".to_string(),
            });
            return None;
        }
    };

    if !is_valid_version(min) {
        diagnostics.push(Diagnostic {
            severity: Severity::Error,
            code: "E006".to_string(),
            file: file.to_path_buf(),
            path: format!("{}/min", path),
            message: format!("invalid version format \"{}\": expected YYYY-MM-DD", min),
        });
        return None;
    }

    let mut max_str = None;
    if let Some(max_val) = obj.get("max") {
        match max_val.as_str() {
            Some(s) => {
                if !is_valid_version(s) {
                    diagnostics.push(Diagnostic {
                        severity: Severity::Error,
                        code: "E006".to_string(),
                        file: file.to_path_buf(),
                        path: format!("{}/max", path),
                        message: format!("invalid version format \"{}\": expected YYYY-MM-DD", s),
                    });
                    return None;
                }
                max_str = Some(s.to_string());
            }
            None => {
                diagnostics.push(Diagnostic {
                    severity: Severity::Error,
                    code: "E006".to_string(),
                    file: file.to_path_buf(),
                    path: format!("{}/max", path),
                    message: "\"max\" must be a string".to_string(),
                });
                return None;
            }
        }
    }

    let vc = VersionConstraint {
        min: min.to_string(),
        max: max_str,
    };

    // Warn if min > max (likely authoring error)
    if let Some(ref max) = vc.max {
        if vc.min.as_str() > max.as_str() {
            diagnostics.push(Diagnostic {
                severity: Severity::Warning,
                code: "W004".to_string(),
                file: file.to_path_buf(),
                path: path.to_string(),
                message: format!("version constraint has min ({}) > max ({})", vc.min, max),
            });
        }
    }

    Some(vc)
}

/// Validate the top-level `requires` field on an extension schema.
///
/// Checks:
/// - E006: Invalid structure (wrong types, bad version format)
/// - E007: `requires.capabilities` key not found in `$defs`
/// - W004: `min` > `max` in a version constraint
fn check_requires(schema: &Value, file: &Path, diagnostics: &mut Vec<Diagnostic>) {
    let Some(requires) = schema.get("requires") else {
        return;
    };

    let requires_path = "/requires";

    let obj = match requires.as_object() {
        Some(o) => o,
        None => {
            diagnostics.push(Diagnostic {
                severity: Severity::Error,
                code: "E006".to_string(),
                file: file.to_path_buf(),
                path: requires_path.to_string(),
                message: format!(
                    "\"requires\" must be an object, got {}",
                    json_type_name(requires)
                ),
            });
            return;
        }
    };

    // Warn about unknown keys (catch typos)
    const KNOWN_REQUIRES_KEYS: &[&str] = &["protocol", "capabilities"];
    for key in obj.keys() {
        if !KNOWN_REQUIRES_KEYS.contains(&key.as_str()) {
            diagnostics.push(Diagnostic {
                severity: Severity::Warning,
                code: "W005".to_string(),
                file: file.to_path_buf(),
                path: pointer_path(requires_path, key),
                message: format!(
                    "unknown key \"{}\" in requires: expected protocol, capabilities",
                    key
                ),
            });
        }
    }

    // Validate requires.protocol
    if let Some(protocol) = obj.get("protocol") {
        check_version_constraint(
            protocol,
            file,
            &format!("{}/protocol", requires_path),
            diagnostics,
        );
    }

    // Validate requires.capabilities
    if let Some(caps) = obj.get("capabilities") {
        let caps_path = format!("{}/capabilities", requires_path);
        let caps_obj = match caps.as_object() {
            Some(o) => o,
            None => {
                diagnostics.push(Diagnostic {
                    severity: Severity::Error,
                    code: "E006".to_string(),
                    file: file.to_path_buf(),
                    path: caps_path,
                    message: format!(
                        "\"requires.capabilities\" must be an object, got {}",
                        json_type_name(caps)
                    ),
                });
                return;
            }
        };

        // Collect $defs keys for cross-reference check
        let defs_keys: std::collections::HashSet<&str> = schema
            .get("$defs")
            .and_then(|d| d.as_object())
            .map(|d| d.keys().map(|k| k.as_str()).collect())
            .unwrap_or_default();

        for (cap_name, constraint) in caps_obj {
            let cap_path = pointer_path(&caps_path, cap_name);

            check_version_constraint(constraint, file, &cap_path, diagnostics);

            // Cross-reference: capability key must exist in $defs
            if !defs_keys.contains(cap_name.as_str()) {
                diagnostics.push(Diagnostic {
                    severity: Severity::Error,
                    code: "E007".to_string(),
                    file: file.to_path_buf(),
                    path: cap_path,
                    message: format!(
                        "requires.capabilities key \"{}\" not found in $defs",
                        cap_name
                    ),
                });
            }
        }
    }
}

/// Safe non-validation sibling keys allowed alongside `$ref` without triggering W012.
const REF_ANNOTATION_SIBLINGS: &[&str] = &[
    "$ref",
    "description",
    "title",
    "$comment",
    "deprecated",
    "readOnly",
    "writeOnly",
    "examples",
    "ucp_request",
    "ucp_response",
    "name",
    "version",
];

/// Additional root-only metadata keys allowed on top-level `$ref` alias schema files.
const REF_ROOT_META_SIBLINGS: &[&str] = &["$schema", "$id", "$defs", "requires"];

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

/// Opinionated source-authoring hygiene checks (`W008`–`W013`) guiding UCP schema authors away
/// from Draft 2020-12 anti-patterns that break downstream compilers or LLM Platforms:
///
/// - W008: `if` with `properties` missing matching `required` (vacuously matches `{}` and blocks lowering)
/// - W009: `if`/`then` carrying an `else` branch (breaks 3P `allOf` extension composability)
/// - W010: Property key outside portable 64-char ASCII pattern `^[a-zA-Z_][a-zA-Z0-9_.-]{0,63}$`
/// - W011: Legacy Draft-07 `definitions` instead of Draft 2020-12 `$defs`
/// - W012: `$ref` carrying non-annotation validation/default siblings
/// - W013: `anyOf`/`oneOf` with sibling `properties` or `required`
fn check_authoring_hygiene(
    node: &Value,
    file: &Path,
    path: &str,
    is_root: bool,
    diagnostics: &mut Vec<Diagnostic>,
) {
    if let Value::Array(arr) = node {
        for (i, item) in arr.iter().enumerate() {
            let child_path = format!("{path}/{i}");
            check_authoring_hygiene(item, file, &child_path, false, diagnostics);
        }
        return;
    }
    let Some(obj) = node.as_object() else {
        return;
    };
    let loc = if path.is_empty() { "/" } else { path };

    // W008 & W009: conditional `if`/`then`/`else` discipline
    if let Some(if_val) = obj.get("if") {
        if let Some(if_obj) = if_val.as_object() {
            if let Some(if_props) = if_obj.get("properties").and_then(Value::as_object) {
                if !if_props.is_empty() {
                    let req_set: std::collections::HashSet<&str> = if_obj
                        .get("required")
                        .and_then(Value::as_array)
                        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                        .unwrap_or_default();
                    let missing: Vec<&str> = if_props
                        .keys()
                        .map(String::as_str)
                        .filter(|k| !req_set.contains(*k))
                        .collect();
                    if !missing.is_empty() {
                        diagnostics.push(Diagnostic {
                            severity: Severity::Warning,
                            code: "W008".to_string(),
                            file: file.to_path_buf(),
                            path: loc.to_string(),
                            message: format!(
                                "`if` schema constrains properties {:?} without listing them in `if.required` (vacuously matches absent keys and prevents compiler lowering)",
                                missing
                            ),
                        });
                    }
                }
            }
        }
        if obj.contains_key("else") {
            diagnostics.push(Diagnostic {
                severity: Severity::Warning,
                code: "W009".to_string(),
                file: file.to_path_buf(),
                path: loc.to_string(),
                message: "`if`/`then` should avoid `else` (breaks third-party `allOf` extension composability and complicates LLM host lowering)".to_string(),
            });
        }
    }

    // W011: legacy Draft-07 `definitions`
    if obj.contains_key("definitions") {
        diagnostics.push(Diagnostic {
            severity: Severity::Warning,
            code: "W011".to_string(),
            file: file.to_path_buf(),
            path: pointer_path(path, "definitions"),
            message: "use Draft 2020-12 `$defs` instead of legacy Draft-07 `definitions`"
                .to_string(),
        });
    }

    // W012: `$ref` with validation/default siblings
    if obj.contains_key("$ref") {
        let bad_siblings: Vec<&str> = obj
            .keys()
            .map(String::as_str)
            .filter(|k| {
                !(REF_ANNOTATION_SIBLINGS.contains(k)
                    || is_root && REF_ROOT_META_SIBLINGS.contains(k))
            })
            .collect();
        if !bad_siblings.is_empty() {
            diagnostics.push(Diagnostic {
                severity: Severity::Warning,
                code: "W012".to_string(),
                file: file.to_path_buf(),
                path: loc.to_string(),
                message: format!(
                    "`$ref` has non-annotation sibling keyword(s) {:?} that downstream adapters and OpenAPI tools often ignore or reject",
                    bad_siblings
                ),
            });
        }
    }

    // W013: `anyOf` / `oneOf` with sibling `properties` or `required`
    for comb in ["anyOf", "oneOf"] {
        if obj.contains_key(comb)
            && (obj.contains_key("properties") || obj.contains_key("required"))
        {
            diagnostics.push(Diagnostic {
                severity: Severity::Warning,
                code: "W013".to_string(),
                file: file.to_path_buf(),
                path: loc.to_string(),
                message: format!(
                    "`{comb}` co-located with sibling `properties`/`required` (causes silent field drops in Code Mode renderers and strict API rejections; wrap in `allOf` or isolate `{comb}`)"
                ),
            });
        }
    }

    // Default-open traversal matching `check_refs` / `src/loader.rs::for_each_schema_object_mut`
    // so capability container schemas (`$defs/<cap>/{platform_schema,business_schema,...}`)
    // and embedded-transport method schemas are covered without treating schema-map entry
    // names or instance data as schema keywords.
    for (key, val) in obj {
        if INSTANCE_DATA_KEYWORDS.contains(&key.as_str())
            || matches!(
                key.as_str(),
                "requires" | "ucp_request" | "ucp_response" | "dependentRequired"
            )
        {
            continue;
        }
        let child_path = pointer_path(path, key);
        if matches!(
            key.as_str(),
            "properties" | "patternProperties" | "$defs" | "definitions" | "dependentSchemas"
        ) {
            if let Value::Object(schemas) = val {
                for (name, schema) in schemas {
                    let schema_path = pointer_path(&child_path, name);
                    if key == "properties" && !is_portable_property_key(name) {
                        diagnostics.push(Diagnostic {
                            severity: Severity::Warning,
                            code: "W010".to_string(),
                            file: file.to_path_buf(),
                            path: schema_path.clone(),
                            message: format!(
                                "property key \"{}\" violates portable identifier rule ^[a-zA-Z_][a-zA-Z0-9_.-]{{0,63}}$",
                                name
                            ),
                        });
                    }
                    check_authoring_hygiene(schema, file, &schema_path, false, diagnostics);
                }
            }
        } else {
            check_authoring_hygiene(val, file, &child_path, false, diagnostics);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::{tempdir, NamedTempFile};

    // A sub-schema is compiled on its own, so a `$ref` to a sibling file or a
    // document-level `#/$defs/...` cannot resolve and its examples go
    // unchecked. Silence there reports a clean file while validating nothing,
    // so the gap is surfaced as W006. The nested cases are the ones that bite:
    // examples at the document root compile fine and are genuinely checked.
    // `ucp_` is the spec's prefix, not an extension point, so an
    // unrecognized one is inert — and inert reads exactly like working.
    // Position matters: a definition or property may legitimately be named
    // `ucp_agent`, and a `ucp_*` key inside instance data is payload.
    #[test]
    fn unrecognized_ucp_annotations_are_reported() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
                "$id": "https://example.test/unknown.json",
                "ucp_shared_request": true,
                "properties": {{ "a": {{ "type": "string" }} }}
            }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        let hit = result
            .diagnostics
            .iter()
            .find(|d| d.code == "W007")
            .unwrap_or_else(|| panic!("expected W007, got {:?}", result.diagnostics));
        assert_eq!(hit.severity, Severity::Warning);
        assert!(hit.message.contains("ucp_shared_request"));
    }

    // The prefix is reserved in every key position, so a definition or
    // property squatting it is reported too \u2014 `$defs/ucp_agent` exists in the
    // transports schema today. Deciding that from position instead would mean
    // enumerating name-keyed carriers, and those are open-ended
    // (`capabilities`, `methods`, `services`, `payment_handlers`, ...).
    #[test]
    fn the_ucp_prefix_is_reserved_in_every_key_position() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
                "$id": "https://example.test/reserved.json",
                "type": "object",
                "$defs": {{ "ucp_agent": {{ "type": "object" }} }},
                "methods": {{ "ucp_custom": {{ "title": "a method" }} }}
            }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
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
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
                "$id": "https://example.test/payload.json",
                "type": "object",
                "properties": {{
                    "template": {{ "const": {{ "ucp_request": 12345 }} }},
                    "choice": {{ "enum": [{{ "ucp_whatever": true }}] }}
                }}
            }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert!(
            result.diagnostics.is_empty(),
            "instance data is not schema keys: {:?}",
            result.diagnostics
        );
    }

    #[test]
    fn examples_behind_an_external_ref_are_reported_not_skipped() {
        let dir = tempdir().unwrap();
        std::fs::write(
            dir.path().join("amount.json"),
            r#"{"$id": "https://example.test/amount.json", "type": "integer"}"#,
        )
        .unwrap();
        let main = dir.path().join("main.json");
        std::fs::write(
            &main,
            r#"{
                "$id": "https://example.test/main.json",
                "properties": {
                    "price": {
                        "allOf": [{ "$ref": "amount.json" }],
                        "examples": ["not-an-integer"]
                    }
                }
            }"#,
        )
        .unwrap();

        let result = lint_file(&main, dir.path());
        assert_eq!(
            result.status,
            FileStatus::Warning,
            "unvalidated examples must not report a clean file: {:?}",
            result.diagnostics
        );
        assert!(
            result.diagnostics.iter().any(|d| d.code == "W006"),
            "expected W006, got {:?}",
            result.diagnostics
        );
    }

    #[test]
    fn examples_behind_a_nested_internal_ref_are_validated() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r##"{{
                "$id": "https://example.test/internal.json",
                "$defs": {{ "code": {{ "type": "string", "pattern": "^[A-Z]+$" }} }},
                "properties": {{
                    "kind": {{
                        "allOf": [{{ "$ref": "#/$defs/code" }}],
                        "examples": ["lowercase"]
                    }}
                }}
            }}"##
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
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
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
                "$id": "https://example.test/plain.json",
                "properties": {{
                    "amount": {{ "type": "integer", "examples": ["not-an-integer"] }}
                }}
            }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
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
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "$id": "https://example.com/test.json",
            "type": "object",
            "properties": {{
                "id": {{ "type": "string" }}
            }}
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert_eq!(result.status, FileStatus::Ok);
        assert!(result.diagnostics.is_empty());
    }

    #[test]
    fn lint_valid_examples_pass() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "$id": "https://example.com/rdn.json",
            "type": "string",
            "pattern": "^[a-z][a-z0-9]*(?:\\.[a-z0-9](?:[a-z0-9_-]*[a-z0-9_])?)+$",
            "examples": ["dev.ucp.shopping.checkout", "com.example-shop.checkout", "co.uk"]
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert!(
            !result.diagnostics.iter().any(|d| d.code == "E008"),
            "valid examples should not produce E008: {:?}",
            result.diagnostics
        );
    }

    #[test]
    fn lint_escapes_dynamic_json_pointer_tokens() {
        let dir = tempdir().unwrap();
        let schema_path = dir.path().join("schema.json");
        std::fs::write(
            &schema_path,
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
        )
        .unwrap();

        let result = lint_file(&schema_path, dir.path());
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

        let ref_path = dir.path().join("ref.json");
        std::fs::write(
            &ref_path,
            r#"{
                "$id": "https://example.com/ref.json",
                "properties": {
                    "ref/a~b": { "$ref": "missing.json" }
                }
            }"#,
        )
        .unwrap();

        let result = lint_file(&ref_path, dir.path());
        let diagnostic = result
            .diagnostics
            .iter()
            .find(|d| d.code == "E002")
            .unwrap_or_else(|| panic!("missing E002: {:?}", result.diagnostics));
        assert_eq!(diagnostic.path, "/properties/ref~1a~0b");
    }

    #[test]
    fn lint_does_not_check_examples_inside_instance_keywords() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "$id": "https://example.com/test.json",
            "type": "object",
            "default": {{ "type": "string", "examples": [123] }},
            "const": {{ "type": "string", "examples": [123] }},
            "examples": [{{ "type": "string", "examples": [123] }}],
            "example": {{ "type": "string", "examples": [123] }},
            "enum": [{{ "type": "string", "examples": [123] }}]
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert_eq!(result.status, FileStatus::Ok);
        assert!(
            !result.diagnostics.iter().any(|d| d.code == "E008"),
            "instance data should not produce E008: {:?}",
            result.diagnostics
        );
    }

    #[test]
    fn lint_property_names_that_collide_with_instance_keywords() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "$id": "https://example.com/test.json",
            "type": "object",
            "properties": {{
                "default": {{ "type": "string", "examples": [123] }},
                "const": {{ "type": "string", "examples": [123] }},
                "examples": {{ "type": "string", "examples": [123] }},
                "example": {{ "type": "string", "examples": [123] }},
                "enum": {{ "type": "string", "examples": [123] }}
            }},
            "dependentSchemas": {{
                "default": {{ "type": "string", "examples": [123] }}
            }}
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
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
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r##"{{
            "$id": "https://example.com/test.json",
            "type": "object",
            "properties": {{
                "default": {{
                    "$ref": "nonexistent_ref_target.json",
                    "ucp_unknown_prop_annotation": true
                }},
                "const": {{
                    "$ref": "#/missing_anchor",
                    "ucp_request": "invalid_operation_value"
                }}
            }},
            "$defs": {{
                "enum": {{
                    "$ref": "missing_defs_target.json"
                }}
            }}
        }}"##
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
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
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "$id": "https://example.com/rdn.json",
            "type": "string",
            "pattern": "^[a-z][a-z0-9]*(?:\\.[a-z0-9](?:[a-z0-9_-]*[a-z0-9_])?)+$",
            "examples": ["dev.ucp.shopping.checkout", "com.-INVALID"]
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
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
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r##"{{
            "$id": "https://example.com/root.json",
            "$defs": {{
                "positive": {{ "type": "integer", "minimum": 1 }}
            }},
            "properties": {{
                "value": {{
                    "$ref": "#/$defs/positive",
                    "examples": [0, 2]
                }}
            }}
        }}"##
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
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
        writeln!(file, "{{ not valid json }}").unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert_eq!(result.status, FileStatus::Error);
        assert_eq!(result.diagnostics.len(), 1);
        assert_eq!(result.diagnostics[0].code, "E001");
    }

    #[test]
    fn lint_broken_internal_ref() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r##"{{
            "$id": "https://example.com/test.json",
            "type": "object",
            "properties": {{
                "data": {{ "$ref": "#/$defs/missing" }}
            }}
        }}"##
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert_eq!(result.status, FileStatus::Error);
        assert!(result.diagnostics.iter().any(|d| d.code == "E003"));
    }

    #[test]
    fn lint_broken_file_ref() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "$id": "https://example.com/test.json",
            "properties": {{
                "data": {{ "$ref": "nonexistent.json" }}
            }}
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert_eq!(result.status, FileStatus::Error);
        assert!(result.diagnostics.iter().any(|d| d.code == "E002"));
    }

    #[test]
    fn lint_does_not_check_refs_inside_instance_keywords() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "$id": "https://example.com/test.json",
            "type": "object",
            "default": {{ "$ref": "business-id" }},
            "const": {{ "$ref": "business-id" }},
            "examples": [{{ "$ref": "business-id" }}],
            "enum": [{{ "$ref": "business-id" }}]
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert_eq!(result.status, FileStatus::Ok);
        assert!(
            !result.diagnostics.iter().any(|d| d.code == "E002"),
            "instance data should not produce E002: {:?}",
            result.diagnostics
        );
    }

    #[test]
    fn lint_invalid_ucp_request_value() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "$id": "https://example.com/test.json",
            "properties": {{
                "id": {{
                    "type": "string",
                    "ucp_request": "invalid_value"
                }}
            }}
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert_eq!(result.status, FileStatus::Error);
        assert!(result.diagnostics.iter().any(|d| d.code == "E004"));
    }

    #[test]
    fn lint_valid_ucp_annotations() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "$id": "https://example.com/test.json",
            "properties": {{
                "id": {{
                    "type": "string",
                    "ucp_request": {{
                        "create": "omit",
                        "update": "required"
                    }},
                    "ucp_response": "omit"
                }}
            }}
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert_eq!(result.status, FileStatus::Ok);
        assert!(result.diagnostics.is_empty());
    }

    #[test]
    fn lint_valid_schema_transition_object() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "$id": "https://example.com/test.json",
            "properties": {{
                "legacy_id": {{
                    "type": "string",
                    "ucp_request": {{
                        "update": {{
                            "transition": {{
                                "from": "required",
                                "to": "omit",
                                "description": "Will be removed in v2."
                            }}
                        }}
                    }}
                }}
            }}
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert_eq!(result.status, FileStatus::Ok);
        assert!(result.diagnostics.is_empty());
    }

    #[test]
    fn lint_invalid_schema_transition() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "$id": "https://example.com/test.json",
            "properties": {{
                "x": {{
                    "type": "string",
                    "ucp_request": {{
                        "transition": {{
                            "from": "required",
                            "to": "required",
                            "description": "from and to must be distinct"
                        }}
                    }}
                }}
            }}
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert_eq!(result.status, FileStatus::Error);
        assert!(result.diagnostics.iter().any(|d| d.code == "E004"));
    }

    #[test]
    fn lint_schema_transition_missing_description() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "$id": "https://example.com/test.json",
            "properties": {{
                "x": {{
                    "type": "string",
                    "ucp_request": {{
                        "transition": {{
                            "from": "required",
                            "to": "omit"
                        }}
                    }}
                }}
            }}
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert_eq!(result.status, FileStatus::Error);
        assert!(result
            .diagnostics
            .iter()
            .any(|d| d.code == "E004" && d.message.contains("description")));
    }

    #[test]
    fn lint_invalid_ucp_type() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "$id": "https://example.com/test.json",
            "properties": {{
                "id": {{
                    "type": "string",
                    "ucp_request": 123
                }}
            }}
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert_eq!(result.status, FileStatus::Error);
        assert!(result.diagnostics.iter().any(|d| d.code == "E005"));
    }

    #[test]
    fn lint_missing_id_warning() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "type": "object",
            "properties": {{}}
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert_eq!(result.status, FileStatus::Warning);
        assert!(result.diagnostics.iter().any(|d| d.code == "W002"));
    }

    #[test]
    fn lint_openapi_service_definition_skips_missing_id_warning() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "openapi": "3.1.0",
            "info": {{ "title": "Shopping", "version": "1.0.0" }},
            "paths": {{}}
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert_eq!(result.status, FileStatus::Ok);
        assert!(!result.diagnostics.iter().any(|d| d.code == "W002"));
    }

    #[test]
    fn lint_openrpc_service_definition_skips_missing_id_warning() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "openrpc": "1.3.2",
            "info": {{ "title": "Shopping", "version": "1.0.0" }},
            "methods": []
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert_eq!(result.status, FileStatus::Ok);
        assert!(!result.diagnostics.iter().any(|d| d.code == "W002"));
    }

    #[test]
    fn lint_non_string_openapi_property_still_warns() {
        // A JSON Schema describing an OpenAPI document has an `openapi`
        // property, but it is a subschema object, not a version string.
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "type": "object",
            "properties": {{ "openapi": {{ "type": "string" }} }}
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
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
        let dir = tempdir().unwrap();

        // Create referenced schema with $defs
        let ref_path = dir.path().join("types.json");
        std::fs::write(
            &ref_path,
            r#"{"$id": "https://example.com/types.json", "$defs": {"thing": {"type": "string"}}}"#,
        )
        .unwrap();

        // Create schema that references it
        let main_path = dir.path().join("main.json");
        std::fs::write(
            &main_path,
            r#"{"$id": "https://example.com/main.json", "properties": {"x": {"$ref": "types.json#/$defs/thing"}}}"#,
        )
        .unwrap();

        let result = lint_file(&main_path, dir.path());
        assert_eq!(result.status, FileStatus::Ok);
    }

    #[test]
    fn lint_valid_requires() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "$id": "https://example.com/loyalty.json",
            "requires": {{
                "protocol": {{ "min": "2026-01-23" }},
                "capabilities": {{
                    "dev.ucp.shopping.checkout": {{ "min": "2026-06-01" }}
                }}
            }},
            "$defs": {{
                "dev.ucp.shopping.checkout": {{ "type": "object" }}
            }}
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert_eq!(result.status, FileStatus::Ok);
        assert!(result.diagnostics.is_empty());
    }

    #[test]
    fn lint_requires_with_range() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "$id": "https://example.com/loyalty.json",
            "requires": {{
                "protocol": {{ "min": "2026-01-23", "max": "2026-09-01" }}
            }}
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert_eq!(result.status, FileStatus::Ok);
        assert!(result.diagnostics.is_empty());
    }

    #[test]
    fn lint_requires_not_object() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "$id": "https://example.com/test.json",
            "requires": "bad"
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert_eq!(result.status, FileStatus::Error);
        assert!(result.diagnostics.iter().any(|d| d.code == "E006"));
    }

    #[test]
    fn lint_requires_bad_version_format() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "$id": "https://example.com/test.json",
            "requires": {{
                "protocol": {{ "min": "not-a-date" }}
            }}
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert_eq!(result.status, FileStatus::Error);
        assert!(result.diagnostics.iter().any(|d| d.code == "E006"));
    }

    #[test]
    fn lint_requires_missing_min() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "$id": "https://example.com/test.json",
            "requires": {{
                "protocol": {{ "max": "2026-09-01" }}
            }}
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert_eq!(result.status, FileStatus::Error);
        assert!(result
            .diagnostics
            .iter()
            .any(|d| d.code == "E006" && d.message.contains("min")));
    }

    #[test]
    fn lint_requires_min_greater_than_max() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "$id": "https://example.com/test.json",
            "requires": {{
                "protocol": {{ "min": "2026-09-01", "max": "2026-01-23" }}
            }}
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert!(result.diagnostics.iter().any(|d| d.code == "W004"));
    }

    #[test]
    fn lint_requires_capability_not_in_defs() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "$id": "https://example.com/loyalty.json",
            "requires": {{
                "capabilities": {{
                    "dev.ucp.shopping.checkout": {{ "min": "2026-06-01" }}
                }}
            }},
            "$defs": {{
                "dev.ucp.shopping.order": {{ "type": "object" }}
            }}
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert_eq!(result.status, FileStatus::Error);
        assert!(result.diagnostics.iter().any(|d| d.code == "E007"));
    }

    #[test]
    fn lint_requires_capability_no_defs() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "$id": "https://example.com/test.json",
            "requires": {{
                "capabilities": {{
                    "dev.ucp.shopping.checkout": {{ "min": "2026-06-01" }}
                }}
            }}
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert_eq!(result.status, FileStatus::Error);
        assert!(result.diagnostics.iter().any(|d| d.code == "E007"));
    }

    #[test]
    fn lint_requires_unknown_key_in_requires() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "$id": "https://example.com/test.json",
            "requires": {{
                "proto_version": {{ "min": "2026-01-23" }}
            }}
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert!(result
            .diagnostics
            .iter()
            .any(|d| d.code == "W005" && d.message.contains("proto_version")));
    }

    #[test]
    fn lint_requires_unknown_key_in_constraint() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "$id": "https://example.com/test.json",
            "requires": {{
                "protocol": {{ "min": "2026-01-23", "maxx": "2026-09-01" }}
            }}
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert!(result
            .diagnostics
            .iter()
            .any(|d| d.code == "W005" && d.message.contains("maxx")));
    }

    #[test]
    fn lint_requires_empty_capabilities_ok() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "$id": "https://example.com/test.json",
            "requires": {{
                "capabilities": {{}}
            }}
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert_eq!(result.status, FileStatus::Ok);
    }

    #[test]
    fn lint_schema_without_requires_unchanged() {
        // Backwards compat: schemas without `requires` pass unchanged
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{
            "$id": "https://example.com/test.json",
            "type": "object",
            "properties": {{
                "id": {{ "type": "string" }}
            }}
        }}"#
        )
        .unwrap();

        let result = lint_file(file.path(), file.path().parent().unwrap());
        assert_eq!(result.status, FileStatus::Ok);
    }

    #[test]
    fn lint_broken_ref_anchor() {
        let dir = tempdir().unwrap();

        // Create referenced schema without the expected $def
        let ref_path = dir.path().join("types.json");
        std::fs::write(
            &ref_path,
            r#"{"$id": "https://example.com/types.json", "$defs": {}}"#,
        )
        .unwrap();

        // Create schema that references missing anchor
        let main_path = dir.path().join("main.json");
        std::fs::write(
            &main_path,
            r#"{"$id": "https://example.com/main.json", "properties": {"x": {"$ref": "types.json#/$defs/missing"}}}"#,
        )
        .unwrap();

        let result = lint_file(&main_path, dir.path());
        assert_eq!(result.status, FileStatus::Error);
        assert!(result.diagnostics.iter().any(|d| d.code == "E003"));
    }

    #[test]
    fn lint_examples_enforce_format_assertions() {
        let mut valid_file = NamedTempFile::new().unwrap();
        writeln!(
            valid_file,
            r#"{{"$id":"https://example.com/ok.json","properties":{{"endpoint":{{"type":"string","format":"uri","examples":["https://ucp.dev/ucp"]}}}}}}"#
        )
        .unwrap();
        assert_eq!(
            lint_file(valid_file.path(), valid_file.path().parent().unwrap()).status,
            FileStatus::Ok
        );

        let mut bad_file = NamedTempFile::new().unwrap();
        writeln!(
            bad_file,
            r#"{{"$id":"https://example.com/bad.json","properties":{{"endpoint":{{"type":"string","format":"uri","examples":["not a valid uri"]}}}}}}"#
        )
        .unwrap();
        let bad = lint_file(bad_file.path(), bad_file.path().parent().unwrap());
        assert_eq!(bad.status, FileStatus::Error);
        assert!(bad
            .diagnostics
            .iter()
            .any(|d| d.code == "E008" && d.path == "/properties/endpoint/examples/0"));
    }

    #[test]
    fn lint_authoring_hygiene_w008_to_w013() {
        let mut bad = NamedTempFile::new().unwrap();
        let overlong = "k".repeat(65);
        writeln!(
            bad,
            r##"{{
            "$id": "https://example.com/hygiene.json",
            "type": "object",
            "definitions": {{ "Old": {{ "type": "string" }} }},
            "$defs": {{ "Base": {{ "type": "string" }} }},
            "properties": {{
                "{overlong}": {{ "type": "string" }},
                "ref_with_type": {{ "$ref": "#/$defs/Base", "type": "string", "default": "x" }},
                "sibling_union": {{
                    "type": "object",
                    "properties": {{ "a": {{ "type": "string" }} }},
                    "anyOf": [{{ "required": ["a"] }}]
                }}
            }},
            "allOf": [
                {{
                    "if": {{ "properties": {{ "kind": {{ "const": "a" }} }} }},
                    "then": {{ "properties": {{ "x": {{ "type": "string" }} }} }},
                    "else": {{ "properties": {{ "y": {{ "type": "string" }} }} }}
                }}
            ]
        }}"##
        )
        .unwrap();

        let res = lint_file(bad.path(), bad.path().parent().unwrap());
        let codes: std::collections::BTreeSet<&str> =
            res.diagnostics.iter().map(|d| d.code.as_str()).collect();
        for expected in ["W008", "W009", "W010", "W011", "W012", "W013"] {
            assert!(
                codes.contains(expected),
                "expected {expected} in diagnostics: {:?}",
                res.diagnostics
            );
        }
    }

    #[test]
    fn lint_authoring_hygiene_clean_and_instance_data_no_false_positives() {
        let mut ok = NamedTempFile::new().unwrap();
        writeln!(
            ok,
            r##"{{
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/clean.json",
            "type": "object",
            "$defs": {{ "Code": {{ "type": "string" }} }},
            "properties": {{
                "idempotency-key": {{ "$ref": "#/$defs/Code", "description": "Use-site doc." }},
                "definitions": {{ "type": "string", "const": "ok" }},
                "else": {{ "type": "object", "default": {{ "definitions": 1, "anyOf": [] }} }}
            }},
            "allOf": [
                {{
                    "if": {{ "properties": {{ "kind": {{ "const": "a" }} }}, "required": ["kind"] }},
                    "then": {{ "properties": {{ "x": {{ "type": "string" }} }} }}
                }}
            ]
        }}"##
        )
        .unwrap();

        let res = lint_file(ok.path(), ok.path().parent().unwrap());
        assert_eq!(
            res.status,
            FileStatus::Ok,
            "unexpected diagnostics: {:?}",
            res.diagnostics
        );

        // Root $ref alias file with $schema/$id must not trigger W012.
        let dir = tempdir().unwrap();
        std::fs::write(
            dir.path().join("target.json"),
            r#"{"$id": "https://example.com/target.json", "type": "string"}"#,
        )
        .unwrap();
        let alias = dir.path().join("alias.json");
        std::fs::write(
            &alias,
            r#"{"$schema": "https://json-schema.org/draft/2020-12/schema", "$id": "https://example.com/alias.json", "$ref": "target.json"}"#,
        )
        .unwrap();
        let alias_res = lint_file(&alias, dir.path());
        assert_eq!(
            alias_res.status,
            FileStatus::Ok,
            "unexpected alias diagnostics: {:?}",
            alias_res.diagnostics
        );
    }

    #[test]
    fn lint_authoring_hygiene_descends_into_capability_containers() {
        let mut container = NamedTempFile::new().unwrap();
        writeln!(
            container,
            r##"{{
            "$id": "https://example.com/container.json",
            "$defs": {{
                "dev.example.cap": {{
                    "business_schema": {{
                        "type": "object",
                        "properties": {{ "a": {{ "type": "string" }} }},
                        "anyOf": [{{ "required": ["a"] }}]
                    }},
                    "platform_schema": {{
                        "allOf": [{{
                            "if": {{ "properties": {{ "mode": {{ "const": "x" }} }} }},
                            "then": {{ "properties": {{ "v": {{ "type": "string" }} }} }}
                        }}]
                    }}
                }}
            }}
        }}"##
        )
        .unwrap();

        let res = lint_file(container.path(), container.path().parent().unwrap());
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.code == "W013" && d.path.contains("business_schema")),
            "expected W013 inside business_schema container: {:?}",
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
}
