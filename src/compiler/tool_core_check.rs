//! Positive profile checker, adapted from #117 tests/tool_schema_profile_test.rs.
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap};

pub(super) struct Deny;
impl jsonschema::Retrieve for Deny {
    fn retrieve(
        &self,
        uri: &jsonschema::Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Err(std::io::Error::other(format!("profile checker denies retrieval: {uri}")).into())
    }
}

const MAX_LOCAL_REF_OCCURRENCES: usize = 16;
const MAX_LOCAL_REF_CHAIN_DEPTH: usize = 2;
const MAX_SCHEMA_DEPTH: usize = 128;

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

fn valid_escape(token: &str) -> bool {
    let mut chars = token.chars();
    while let Some(c) = chars.next() {
        if c == '~' && !matches!(chars.next(), Some('0' | '1')) {
            return false;
        }
    }
    true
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

/// Decode a URI-fragment `#/$defs/<token>` reference: percent-decode the
/// fragment once, reject empty names (`#/$defs/`) and sub-property slashes,
/// verify RFC 6901 `~0`/`~1` escapes, and unescape the target `$defs` key.
fn parse_local_def_ref(r: &str) -> Option<String> {
    let raw_fragment = r.strip_prefix('#')?;
    let decoded_fragment = percent_encoding::percent_decode_str(raw_fragment)
        .decode_utf8()
        .ok()?;
    let token = decoded_fragment.strip_prefix("/$defs/")?;
    if token.is_empty() || token.contains('/') || !valid_escape(token) {
        return None;
    }
    Some(unescape_pointer_token(token))
}

fn is_direct_null_branch(branch: &Value, root_defs: Option<&Map<String, Value>>) -> bool {
    let mut cur = branch;
    let mut seen = BTreeSet::new();
    for _ in 0..=MAX_LOCAL_REF_CHAIN_DEPTH {
        if cur.get("type").and_then(Value::as_str) == Some("null")
            || cur
                .get("enum")
                .and_then(Value::as_array)
                .is_some_and(|a| a.contains(&Value::Null))
        {
            return true;
        }
        let Some(target_name) = cur
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(parse_local_def_ref)
        else {
            break;
        };
        if !seen.insert(target_name.clone()) {
            break;
        }
        let Some(next) = root_defs.and_then(|defs| defs.get(&target_name)) else {
            break;
        };
        cur = next;
    }
    false
}

/// Lint one JSON Schema against the `ucp-tool-core` baseline profile (including bounded
/// acyclic local `#/$defs/<escaped-name>` references). Returns a list of diagnostic strings;
/// empty means conformant.
pub fn validate_tool_core(schema: &Value) -> Vec<String> {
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
    let mut def_edges: HashMap<String, BTreeSet<String>> = HashMap::new();

    // Run bounded structural lint BEFORE graph traversal and `jsonschema::build`
    // so untrusted deep/forbidden subtrees or massive `$defs` chains cannot blow the stack.
    lint_node(
        schema,
        "",
        true,
        0,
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
    } else if let Some(defs) = root_defs {
        // Check acyclicity and max ref-chain depth across root `$defs` only
        // within the 16-reference budget (bounding DFS depth to <= 17 frames).
        let mut states: HashMap<String, DefVisit> = HashMap::new();
        for name in defs.keys() {
            check_def_graph(name, &def_edges, &mut states, &mut errors);
        }
    }

    if errors.is_empty() {
        if let Err(e) = jsonschema::draft202012::options()
            .with_retriever(Deny)
            .build(schema)
        {
            errors.push(format!("/: invalid keyword shape or schema: {e}"));
        }
    }

    errors
}

fn format_got(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(_) => "boolean".into(),
        Value::Number(_) => "number".into(),
        Value::String(s) => {
            let prefix: String = s.chars().take(64).collect();
            format!("{prefix:?}")
        }
        Value::Array(_) => "array".into(),
        Value::Object(_) => "object".into(),
    }
}

#[allow(clippy::too_many_arguments)]
fn lint_node(
    node: &Value,
    path: &str,
    is_root: bool,
    depth: usize,
    root_defs: Option<&Map<String, Value>>,
    total_ref_count: &mut usize,
    enclosing_def: Option<&str>,
    def_edges: &mut HashMap<String, BTreeSet<String>>,
    errors: &mut Vec<String>,
) {
    let loc = if path.is_empty() { "/" } else { path };
    if depth > MAX_SCHEMA_DEPTH {
        errors.push(format!(
            "{loc}: schema depth exceeds max {MAX_SCHEMA_DEPTH}"
        ));
        return;
    }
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
                "{loc}: `type` must be a single allowed primitive string, got {}",
                format_got(t)
            )),
        }
    }

    for key in [
        "minimum",
        "maximum",
        "exclusiveMinimum",
        "exclusiveMaximum",
        "multipleOf",
    ] {
        if let Some(v) = obj.get(key) {
            if !v.is_number() || (key == "multipleOf" && v.as_f64().is_none_or(|n| n <= 0.0)) {
                errors.push(format!(
                    "{loc}: `{key}` must be numeric (multipleOf positive)"
                ));
            }
        }
    }
    for key in ["minLength", "maxLength", "minItems", "maxItems"] {
        if obj.get(key).is_some_and(|v| v.as_u64().is_none()) {
            errors.push(format!("{loc}: `{key}` must be a nonnegative integer"));
        }
    }
    for key in ["pattern", "format"] {
        if obj.get(key).is_some_and(|v| !v.is_string()) {
            errors.push(format!("{loc}: `{key}` must be a string"));
        }
    }
    if obj.get("$schema").is_some_and(|v| {
        v.as_str().map(|s| s.trim_end_matches('#'))
            != Some("https://json-schema.org/draft/2020-12/schema")
    }) {
        errors.push(format!("{loc}: unsupported dialect"));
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
        if let Some(branches) = any_of.as_array() {
            if branches.iter().any(|b| is_direct_null_branch(b, root_defs)) {
                let canonical = branches.len() == 2
                    && !is_direct_null_branch(&branches[0], root_defs)
                    && branches[1]
                        .as_object()
                        .is_some_and(|o| o.len() == 1 && o.get("type") == Some(&json!("null")));
                if !canonical {
                    errors.push(format!(
                        "{loc}: nullable union must be [non-null schema, {{\"type\": \"null\"}}]"
                    ));
                }
            }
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
        match ref_val.as_str().and_then(parse_local_def_ref) {
            Some(target_name) => {
                let exists = root_defs.is_some_and(|defs| defs.contains_key(&target_name));
                if !exists {
                    errors.push(format!("{loc}: unresolved `$ref` target `{target_name}`"));
                }
                if let Some(src_def) = enclosing_def {
                    def_edges
                        .entry(src_def.to_string())
                        .or_default()
                        .insert(target_name);
                }
            }
            None => errors.push(format!(
                "{loc}: `$ref` must be a direct `#/$defs/<name>` pointer, got {}",
                format_got(ref_val)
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
                        depth + 1,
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
            depth + 1,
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
                depth + 1,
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
                if dk.is_empty() {
                    errors.push("/$defs: empty `$defs` key forbidden".to_string());
                }
                lint_node(
                    dv,
                    &pointer_path("/$defs", dk),
                    false,
                    depth + 1,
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

#[derive(Clone, Copy)]
enum DefVisit {
    Visiting,
    Done(Option<usize>),
}

fn check_def_graph(
    def_name: &str,
    edges: &HashMap<String, BTreeSet<String>>,
    states: &mut HashMap<String, DefVisit>,
    errors: &mut Vec<String>,
) -> Option<usize> {
    let def_path = pointer_path("/$defs", def_name);
    match states.get(def_name).copied() {
        Some(DefVisit::Visiting) => {
            errors.push(format!("{def_path}: cyclic `$ref` detected"));
            return None;
        }
        Some(DefVisit::Done(res)) => return res,
        None => {}
    }
    states.insert(def_name.to_string(), DefVisit::Visiting);
    let mut max_child = 0usize;
    let mut has_cycle = false;
    if let Some(targets) = edges.get(def_name) {
        for target in targets {
            match check_def_graph(target, edges, states, errors) {
                Some(d) => max_child = max_child.max(d),
                None => has_cycle = true,
            }
        }
    }
    let result = if has_cycle {
        None
    } else {
        let chain_len = 1 + max_child;
        if chain_len > MAX_LOCAL_REF_CHAIN_DEPTH {
            errors.push(format!(
                "{def_path}: `$ref` chain depth {chain_len} exceeds max {MAX_LOCAL_REF_CHAIN_DEPTH}"
            ));
        }
        Some(chain_len)
    };
    states.insert(def_name.to_string(), DefVisit::Done(result));
    result
}
