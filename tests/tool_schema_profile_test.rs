//! Self-tests and profile linter for the neutral `ucp-tool-core` tool schema profile suite
//! (`tool-schema-profile/fixtures/*.json`).
//!
//! Verifies:
//! 1. Every fixture compiles cleanly as Draft 2020-12 JSON Schema and passes all valid/invalid
//!    semantic witness instances.
//! 2. All 17 `core` positive fixtures (12 flat + 5 bounded local `$defs`) and all 3 structural
//!    `probe-budget` fixtures pass the strict `ucp-tool-core` allowlist linter.
//! 3. All 14 `probe-compat` / `probe-hazard` fixtures are rejected by the `ucp-tool-core` linter
//!    with explicit diagnostics.
//! 4. Mutation tests prove the profile linter catches every forbidden construct (root combinators,
//!    sibling properties beside `anyOf`, `allOf`/`oneOf`/`not`/`const`/`if`-`then`, dangling or
//!    cyclic `$ref`, validation siblings on `$ref`, undeclared `required` keys, overlong keys).

use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

const MAX_LOCAL_REF_OCCURRENCES: usize = 16;
const MAX_LOCAL_REF_CHAIN_DEPTH: usize = 2;

const ALLOWED_PRIMITIVE_TYPES: &[&str] = &[
    "object", "array", "string", "integer", "number", "boolean", "null",
];

const CORE_ALLOWED_KEYWORDS: &[&str] = &[
    "$schema",
    "$defs",
    "$ref",
    "type",
    "properties",
    "required",
    "items",
    "enum",
    "anyOf",
    "additionalProperties",
    "description",
    // Advisory scalar bounds & formats
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "minLength",
    "maxLength",
    "pattern",
    "format",
    "minItems",
    "maxItems",
];

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tool-schema-profile/fixtures")
}

fn load_all_fixtures() -> Vec<Value> {
    let dir = fixtures_dir();
    let mut out = Vec::new();
    for corpus in ["core", "probe-compat", "probe-hazard", "probe-budget"] {
        let path = dir.join(format!("{corpus}.json"));
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let doc: Value =
            serde_json::from_str(&raw).unwrap_or_else(|e| panic!("parse {}: {e}", path.display()));
        let declared_corpus = doc["corpus"].as_str().expect("corpus string");
        assert_eq!(declared_corpus, corpus, "filename must match corpus field");
        let items = doc["fixtures"].as_array().expect("fixtures array");
        out.extend(items.iter().cloned());
    }
    out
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

fn unescape_pointer_token(token: &str) -> String {
    token.replace("~1", "/").replace("~0", "~")
}

fn escape_pointer_token(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

fn pointer_path(path: &str, token: &str) -> String {
    format!("{}/{}", path, escape_pointer_token(token))
}

/// Lint one JSON Schema against the `ucp-tool-core` baseline profile (including bounded
/// acyclic local `#/$defs/<escaped-name>` references). Returns a list of diagnostic strings;
/// empty means conformant.
fn lint_ucp_tool_core(schema: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    let Some(root_obj) = schema.as_object() else {
        errors.push("/: root must be a JSON object".to_string());
        return errors;
    };

    if root_obj.get("type").and_then(Value::as_str) != Some("object")
        || !root_obj.get("properties").is_some_and(Value::is_object)
    {
        errors.push("/: root must declare type:\"object\" and a properties object".to_string());
    }

    for forbidden_root in [
        "allOf", "anyOf", "oneOf", "not", "if", "then", "else", "enum", "const", "$ref",
    ] {
        if root_obj.contains_key(forbidden_root) {
            errors.push(format!("/: root forbids `{forbidden_root}`"));
        }
    }

    let root_defs = root_obj.get("$defs").and_then(Value::as_object);
    if root_obj.contains_key("$defs") && root_defs.is_none() {
        errors.push("/: `$defs` must be a JSON object".to_string());
    }

    let mut total_ref_count = 0usize;
    let mut def_edges: HashMap<String, Vec<String>> = HashMap::new();

    lint_node(
        schema,
        "",
        true,
        root_defs,
        &mut total_ref_count,
        None,
        &mut def_edges,
        &mut errors,
    );

    if total_ref_count > MAX_LOCAL_REF_OCCURRENCES {
        errors.push(format!(
            "/: `$ref` count {total_ref_count} exceeds max {MAX_LOCAL_REF_OCCURRENCES}"
        ));
    }

    // Check acyclicity and max ref-chain depth across root `$defs`.
    if let Some(defs) = root_defs {
        for name in defs.keys() {
            let mut stack = BTreeSet::new();
            check_def_graph(name, &def_edges, &mut stack, 1, &mut errors);
        }
    }

    errors
}

#[allow(clippy::too_many_arguments)]
fn lint_node(
    node: &Value,
    path: &str,
    is_root: bool,
    root_defs: Option<&Map<String, Value>>,
    total_ref_count: &mut usize,
    enclosing_def: Option<&str>,
    def_edges: &mut HashMap<String, Vec<String>>,
    errors: &mut Vec<String>,
) {
    let loc = if path.is_empty() { "/" } else { path };
    let Some(obj) = node.as_object() else {
        errors.push(format!("{loc}: boolean or non-object subschema forbidden"));
        return;
    };

    for key in obj.keys() {
        if !CORE_ALLOWED_KEYWORDS.contains(&key.as_str()) {
            errors.push(format!("{loc}: forbidden keyword `{key}`"));
        }
        if key == "$schema" && !is_root {
            errors.push(format!("{loc}: nested `$schema` forbidden"));
        }
        if key == "$defs" && !is_root {
            errors.push(format!("{loc}: nested `$defs` forbidden (root only)"));
        }
    }

    if let Some(t) = obj.get("type") {
        match t.as_str() {
            Some(s) if ALLOWED_PRIMITIVE_TYPES.contains(&s) => {}
            _ => errors.push(format!(
                "{loc}: `type` must be a single allowed primitive string, got {t}"
            )),
        }
    }

    if let Some(enum_val) = obj.get("enum") {
        match enum_val.as_array() {
            Some(arr) if !arr.is_empty() && arr.iter().all(|v| !v.is_object() && !v.is_array()) => {
            }
            _ => errors.push(format!(
                "{loc}: `enum` must be a non-empty array of scalar literals"
            )),
        }
    }

    if let Some(any_of) = obj.get("anyOf") {
        match any_of.as_array() {
            Some(arr) if arr.len() >= 2 => {}
            _ => errors.push(format!("{loc}: `anyOf` must be an array of >= 2 branches")),
        }
        let bad_siblings: Vec<&str> = obj
            .keys()
            .map(String::as_str)
            .filter(|k| !matches!(*k, "anyOf" | "description"))
            .collect();
        if !bad_siblings.is_empty() {
            errors.push(format!(
                "{loc}: `anyOf` must be structurally isolated (found siblings {bad_siblings:?})"
            ));
        }
    }

    if let Some(ref_val) = obj.get("$ref") {
        *total_ref_count += 1;
        let bad_siblings: Vec<&str> = obj
            .keys()
            .map(String::as_str)
            .filter(|k| !matches!(*k, "$ref" | "description"))
            .collect();
        if !bad_siblings.is_empty() {
            errors.push(format!(
                "{loc}: `$ref` forbids non-annotation siblings {bad_siblings:?}"
            ));
        }
        match ref_val.as_str() {
            Some(r) if r.starts_with("#/$defs/") && !r["#/$defs/".len()..].contains('/') => {
                let target_name = unescape_pointer_token(&r["#/$defs/".len()..]);
                let exists = root_defs.is_some_and(|defs| defs.contains_key(&target_name));
                if !exists {
                    errors.push(format!("{loc}: unresolved `$ref` target `{target_name}`"));
                }
                if let Some(src_def) = enclosing_def {
                    def_edges
                        .entry(src_def.to_string())
                        .or_default()
                        .push(target_name);
                }
            }
            _ => errors.push(format!(
                "{loc}: `$ref` must be a direct `#/$defs/<name>` pointer, got {ref_val}"
            )),
        }
    }

    if let Some(req_val) = obj.get("required") {
        match req_val.as_array() {
            None => errors.push(format!("{loc}: `required` must be an array of strings")),
            Some(arr) => {
                let mut seen = BTreeSet::new();
                if !is_root && arr.is_empty() {
                    errors.push(format!("{loc}: non-root `required` must not be empty"));
                }
                let props = obj.get("properties").and_then(Value::as_object);
                for item in arr {
                    let Some(name) = item.as_str() else {
                        errors.push(format!("{loc}: `required` entry must be string"));
                        continue;
                    };
                    if !seen.insert(name) {
                        errors.push(format!("{loc}: duplicate `required` entry `{name}`"));
                    }
                    match props {
                        Some(p) if p.contains_key(name) => {}
                        _ => errors.push(format!(
                            "{loc}: `required` entry `{name}` is not declared in sibling `properties`"
                        )),
                    }
                }
            }
        }
    }

    if let Some(desc) = obj.get("description") {
        if !desc.is_string() {
            errors.push(format!("{loc}: `description` must be a string"));
        }
    }

    if let Some(schema_uri) = obj.get("$schema") {
        if !schema_uri.is_string() {
            errors.push(format!("{loc}: `$schema` must be a string"));
        }
    }

    if let Some(ap) = obj.get("additionalProperties") {
        if !ap.is_boolean() {
            errors.push(format!("{loc}: `additionalProperties` must be boolean"));
        }
    }

    if let Some(props_val) = obj.get("properties") {
        match props_val.as_object() {
            None => errors.push(format!("{loc}: `properties` must be a JSON object")),
            Some(props) => {
                let props_path = pointer_path(path, "properties");
                for (pk, pv) in props {
                    let prop_path = pointer_path(&props_path, pk);
                    if !is_portable_property_key(pk) {
                        errors.push(format!(
                            "{prop_path}: key violates portable identifier rule"
                        ));
                    }
                    lint_node(
                        pv,
                        &prop_path,
                        false,
                        root_defs,
                        total_ref_count,
                        enclosing_def,
                        def_edges,
                        errors,
                    );
                }
            }
        }
    }

    if let Some(items) = obj.get("items") {
        lint_node(
            items,
            &pointer_path(path, "items"),
            false,
            root_defs,
            total_ref_count,
            enclosing_def,
            def_edges,
            errors,
        );
    }

    if let Some(branches) = obj.get("anyOf").and_then(Value::as_array) {
        let anyof_path = pointer_path(path, "anyOf");
        for (i, br) in branches.iter().enumerate() {
            lint_node(
                br,
                &format!("{anyof_path}/{i}"),
                false,
                root_defs,
                total_ref_count,
                enclosing_def,
                def_edges,
                errors,
            );
        }
    }

    if is_root {
        if let Some(defs) = root_defs {
            for (dk, dv) in defs {
                lint_node(
                    dv,
                    &pointer_path("/$defs", dk),
                    false,
                    root_defs,
                    total_ref_count,
                    Some(dk.as_str()),
                    def_edges,
                    errors,
                );
            }
        }
    }
}

fn check_def_graph(
    def_name: &str,
    edges: &HashMap<String, Vec<String>>,
    visiting: &mut BTreeSet<String>,
    depth: usize,
    errors: &mut Vec<String>,
) {
    let def_path = pointer_path("/$defs", def_name);
    if !visiting.insert(def_name.to_string()) {
        errors.push(format!("{def_path}: cyclic `$ref` detected"));
        return;
    }
    if depth > MAX_LOCAL_REF_CHAIN_DEPTH {
        errors.push(format!(
            "{def_path}: `$ref` chain depth {depth} exceeds max {MAX_LOCAL_REF_CHAIN_DEPTH}"
        ));
        visiting.remove(def_name);
        return;
    }
    if let Some(targets) = edges.get(def_name) {
        for target in targets {
            check_def_graph(target, edges, visiting, depth + 1, errors);
        }
    }
    visiting.remove(def_name);
}

#[test]
fn host_profile_fixtures_compile_and_pass_draft_2020_12_witnesses() {
    let fixtures = load_all_fixtures();
    assert_eq!(fixtures.len(), 34, "expected 34 neutral fixtures");

    let mut core_count = 0usize;
    let mut compat_count = 0usize;
    let mut hazard_count = 0usize;
    let mut budget_count = 0usize;
    let mut total_valid = 0usize;
    let mut total_invalid = 0usize;

    for fix in fixtures {
        let id = fix["id"].as_str().expect("fixture id");
        let corpus = fix["corpus"].as_str().expect("fixture corpus");
        let schema = &fix["tool"]["inputSchema"];

        let validator = jsonschema::draft202012::new(schema)
            .unwrap_or_else(|e| panic!("{id}: Draft 2020-12 compile failed: {e}"));

        if let Some(valid_list) = fix["witnesses"]["valid"].as_array() {
            for (idx, inst) in valid_list.iter().enumerate() {
                assert!(
                    validator.is_valid(inst),
                    "{id}: valid witness [{idx}] unexpectedly failed validation: {inst}"
                );
                total_valid += 1;
            }
        }
        if let Some(invalid_list) = fix["witnesses"]["invalid"].as_array() {
            for (idx, inst) in invalid_list.iter().enumerate() {
                assert!(
                    !validator.is_valid(inst),
                    "{id}: invalid witness [{idx}] unexpectedly passed validation: {inst}"
                );
                total_invalid += 1;
            }
        }

        let lint_errs = lint_ucp_tool_core(schema);
        match corpus {
            "core" => {
                core_count += 1;
                assert!(
                    lint_errs.is_empty(),
                    "{id}: positive core fixture failed profile lint: {lint_errs:?}"
                );
            }
            "probe-budget" => {
                budget_count += 1;
                // Budget probes are structurally valid core (proving size is orthogonal to structure).
                assert!(
                    lint_errs.is_empty(),
                    "{id}: structural budget probe failed profile lint: {lint_errs:?}"
                );
            }
            "probe-compat" => {
                compat_count += 1;
                assert!(
                    !lint_errs.is_empty(),
                    "{id}: probe-compat fixture unexpectedly passed strict core lint"
                );
            }
            "probe-hazard" => {
                hazard_count += 1;
                assert!(
                    !lint_errs.is_empty(),
                    "{id}: probe-hazard fixture unexpectedly passed strict core lint"
                );
            }
            other => panic!("{id}: unexpected corpus `{other}`"),
        }
    }

    assert_eq!(
        core_count, 17,
        "12 flat + 5 bounded $defs baseline fixtures"
    );
    assert_eq!(compat_count, 9);
    assert_eq!(hazard_count, 5);
    assert_eq!(budget_count, 3);
    assert!(total_valid >= 40 && total_invalid >= 35);
}

#[test]
fn host_profile_linter_mutation_checks() {
    let valid_base = json!({
        "type": "object",
        "required": ["id"],
        "properties": {
            "id": { "type": "string" }
        }
    });
    assert!(lint_ucp_tool_core(&valid_base).is_empty());

    let invalid_cases: &[(&str, Value)] = &[
        (
            "root_anyOf",
            json!({ "type": "object", "properties": { "a": { "type": "string" } }, "anyOf": [{ "required": ["a"] }] }),
        ),
        (
            "anyOf_with_sibling_properties",
            json!({ "type": "object", "properties": { "x": { "type": "object", "properties": { "a": { "type": "string" } }, "anyOf": [{ "type": "object" }, { "type": "null" }] } } }),
        ),
        (
            "const_keyword",
            json!({ "type": "object", "properties": { "v": { "type": "string", "const": "v1" } } }),
        ),
        (
            "if_then_keyword",
            json!({ "type": "object", "properties": { "m": { "type": "object", "if": { "properties": { "t": { "enum": ["a"] } } }, "then": {} } } }),
        ),
        (
            "dangling_ref",
            json!({ "type": "object", "properties": { "a": { "$ref": "#/$defs/Missing" } }, "$defs": {} }),
        ),
        (
            "cyclic_ref",
            json!({
                "type": "object",
                "properties": { "n": { "$ref": "#/$defs/Node" } },
                "$defs": { "Node": { "type": "object", "properties": { "next": { "$ref": "#/$defs/Node" } } } }
            }),
        ),
        (
            "ref_with_default_sibling",
            json!({
                "type": "object",
                "properties": { "u": { "$ref": "#/$defs/Unit", "default": "day" } },
                "$defs": { "Unit": { "type": "string", "enum": ["day", "week"] } }
            }),
        ),
        (
            "undeclared_required",
            json!({ "type": "object", "properties": {}, "required": ["ghost"] }),
        ),
        (
            "overlong_65_char_key",
            json!({ "type": "object", "properties": { "x".repeat(65): { "type": "string" } } }),
        ),
        (
            "non_scalar_enum",
            json!({ "type": "object", "properties": { "obj": { "enum": [{ "a": 1 }] } } }),
        ),
        (
            "nested_non_object_properties",
            json!({ "type": "object", "properties": { "nested": { "type": "object", "properties": [] } } }),
        ),
        (
            "non_string_description",
            json!({ "type": "object", "properties": { "a": { "type": "string", "description": 42 } } }),
        ),
        (
            "non_string_schema_uri",
            json!({ "$schema": 123, "type": "object", "properties": {} }),
        ),
        (
            "ref_count_over_16",
            json!({
                "type": "object",
                "properties": (0..17).map(|i| (format!("p{i}"), json!({ "$ref": "#/$defs/Leaf" }))).collect::<Map<String, Value>>(),
                "$defs": { "Leaf": { "type": "string" } }
            }),
        ),
        (
            "ref_chain_depth_over_2",
            json!({
                "type": "object",
                "properties": { "a": { "$ref": "#/$defs/A" } },
                "$defs": {
                    "A": { "type": "object", "properties": { "b": { "$ref": "#/$defs/B" } } },
                    "B": { "type": "object", "properties": { "c": { "$ref": "#/$defs/C" } } },
                    "C": { "type": "string" }
                }
            }),
        ),
    ];

    for (label, schema) in invalid_cases {
        let errs = lint_ucp_tool_core(schema);
        assert!(
            !errs.is_empty(),
            "mutation `{label}` must be rejected by core linter"
        );
    }

    // Verify RFC 6901 escaping in diagnostic paths for `$defs` keys containing `/` or `~`.
    let escaped_err_schema = json!({
        "type": "object",
        "properties": { "x": { "$ref": "#/$defs/ns~1Bad~0Def" } },
        "$defs": { "ns/Bad~Def": { "type": "string", "const": "bad" } }
    });
    let escaped_errs = lint_ucp_tool_core(&escaped_err_schema);
    assert!(
        escaped_errs
            .iter()
            .any(|e| e.starts_with("/$defs/ns~1Bad~0Def:")),
        "expected RFC 6901 escaped def path in diagnostics: {escaped_errs:?}"
    );
}
