//! Conservative positive abstraction; exact validation remains external.
use super::{error, LinkError, LinkedSchema};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;

/// A whole-region diagnostic covers every constraint below its pointer.
#[derive(Clone, Debug, Serialize)]
pub struct ProjectionDiagnostic {
    pub pointer: String,
    pub keyword: String,
    pub reason: String,
}
#[derive(Debug, Serialize)]
pub struct ToolCoreProjection {
    pub advertised: Value,
    pub diagnostics: Vec<ProjectionDiagnostic>,
}

const MAX_DEPTH: usize = 12;
const MAX_EXPANSIONS: usize = 100_000;
fn path(p: &str, k: &str) -> String {
    format!("{p}/{}", k.replace('~', "~0").replace('/', "~1"))
}
fn portable(k: &str) -> bool {
    let b = k.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b.iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// Project a checked static schema. Non-object roots and nonportable keys fail,
/// never narrow or rename. Depth/work exhaustion widens positive subtrees only.
pub fn project_tool_core(exact: &LinkedSchema) -> Result<ToolCoreProjection, LinkError> {
    let root = exact.as_value();
    preflight(root, "", 0)?;
    // Shape validation is independent of abstraction. No retrieval is possible
    // in a LinkedSchema; all references have already been bound locally.
    jsonschema::draft202012::options()
        .with_retriever(super::tool_core_check::Deny)
        .build(root)
        .map_err(|e| error(format!("tool-core input: {e}")))?;
    let mut proof_budget = MAX_EXPANSIONS;
    if !object_root(root, root, &mut BTreeSet::new(), 0, &mut proof_budget) {
        return Err(error(
            "tool-core /: root object semantics cannot be established within 128 depth / 100000 proof visits",
        ));
    }
    let mut ctx = Context {
        root,
        remaining: MAX_EXPANSIONS,
        diagnostics: Vec::new(),
    };
    let mut advertised = ctx.lower(root, "", 0);
    if advertised.get("anyOf").is_some() {
        advertised = ctx.hull(&advertised, "");
    }
    let obj = advertised
        .as_object_mut()
        .expect("abstraction is an object");
    if let Some(dialect) = root
        .get("$schema")
        .and_then(Value::as_str)
        .filter(|s| s.trim_end_matches('#') == "https://json-schema.org/draft/2020-12/schema")
    {
        obj.insert("$schema".into(), Value::String(dialect.to_owned()));
    }
    obj.insert("type".into(), json!("object"));
    obj.entry("properties").or_insert_with(|| json!({}));
    if obj.remove("enum").is_some() {
        ctx.diag(
            "",
            "*",
            "whole root region coverage: root literal constraint omitted",
        );
    }
    let errors = super::validate_tool_core(&advertised);
    if !errors.is_empty() {
        return Err(error(format!(
            "tool-core projection rejected: {}",
            errors.join("; ")
        )));
    }
    Ok(ToolCoreProjection {
        advertised,
        diagnostics: ctx.diagnostics,
    })
}

// A bounded sufficient object-only proof, not satisfiability solving. An
// intersection needs one object-only operand; every union branch must prove it.
fn object_root(
    node: &Value,
    root: &Value,
    visiting: &mut BTreeSet<String>,
    depth: usize,
    remaining: &mut usize,
) -> bool {
    if depth >= 128 || *remaining == 0 {
        return false;
    }
    *remaining -= 1;
    let admits_object = match node.get("type") {
        None => true,
        Some(Value::String(s)) => s == "object",
        Some(Value::Array(items)) => {
            items.iter().all(Value::is_string) && items.iter().any(|v| v.as_str() == Some("object"))
        }
        Some(_) => false,
    };
    if !admits_object {
        return false;
    }
    if node.get("type") == Some(&json!("object")) {
        return true;
    }
    if let Some(r) = node.get("$ref").and_then(Value::as_str) {
        if visiting.insert(r.into()) {
            let target = if r == "#" {
                Some(root)
            } else {
                root.pointer(&r[1..])
            };
            let proven =
                target.is_some_and(|s| object_root(s, root, visiting, depth + 1, remaining));
            visiting.remove(r);
            if proven {
                return true;
            }
        }
    }
    if node
        .get("allOf")
        .and_then(Value::as_array)
        .is_some_and(|a| {
            a.iter()
                .any(|s| object_root(s, root, visiting, depth + 1, remaining))
        })
    {
        return true;
    }
    ["anyOf", "oneOf"].iter().any(|k| {
        node.get(k).and_then(Value::as_array).is_some_and(|a| {
            !a.is_empty()
                && a.iter()
                    .all(|s| object_root(s, root, visiting, depth + 1, remaining))
        })
    })
}

fn preflight(node: &Value, p: &str, depth: usize) -> Result<(), LinkError> {
    if depth > 128 {
        return Err(error(format!(
            "tool-core {p}: input schema depth exceeds 128"
        )));
    }
    if let Some(props) = node.get("properties").and_then(Value::as_object) {
        for k in props.keys() {
            if !portable(k) {
                return Err(error(format!(
                    "tool-core {}: nonportable property name",
                    path(&path(p, "properties"), k)
                )));
            }
        }
    }
    if let Some(req) = node.get("required").and_then(Value::as_array) {
        for (i, item) in req.iter().enumerate() {
            if let Some(k) = item.as_str() {
                if !portable(k) {
                    return Err(error(format!(
                        "tool-core {}/{i}: nonportable required property name",
                        path(p, "required")
                    )));
                }
            }
        }
    }
    for child in super::source::child_paths(node) {
        let v = node
            .pointer(&child)
            .ok_or_else(|| error("invalid schema coordinate"))?;
        preflight(v, &format!("{p}{child}"), depth + 1)?;
    }
    Ok(())
}

struct Context<'a> {
    root: &'a Value,
    remaining: usize,
    diagnostics: Vec<ProjectionDiagnostic>,
}
impl Context<'_> {
    fn diag(&mut self, p: &str, k: &str, reason: &str) {
        self.diagnostics.push(ProjectionDiagnostic {
            pointer: p.into(),
            keyword: k.into(),
            reason: reason.into(),
        });
    }
    fn lower(&mut self, node: &Value, p: &str, depth: usize) -> Value {
        if depth >= MAX_DEPTH || self.remaining == 0 {
            self.diag(p, "*", "whole positive region unconstrained: depth 12 or 100000 expansion budget exhausted");
            return json!({});
        }
        self.remaining -= 1;
        let Some(obj) = node.as_object() else {
            self.diag(
                p,
                "*",
                "boolean schema widened to unconstrained positive region",
            );
            return json!({});
        };
        let mut out = Map::new();
        let mut const_conjunct: Option<Value> = None;
        for (k, v) in obj {
            match k.as_str() {
                "$schema" | "$defs" | "definitions" => {} // dialect/pool metadata; refs expand at use site
                "$ref" | "allOf" | "anyOf" | "oneOf" => {}
                "properties" => {
                    let mut props = Map::new();
                    for (name, sub) in v.as_object().expect("validated properties") {
                        props.insert(
                            name.clone(),
                            self.lower(sub, &path(&path(p, k), name), depth + 1),
                        );
                    }
                    out.insert(k.clone(), Value::Object(props));
                }
                // Omitting prefixItems changes items from a tail application
                // to an all-position application. Omit both in this local scope.
                "items" if obj.contains_key("prefixItems") => {
                    self.diag(&path(p, k), k, "tail items omitted with local prefixItems: retaining it would constrain formerly prefix positions");
                }
                "items" => {
                    out.insert(k.clone(), self.lower(v, &path(p, k), depth + 1));
                }
                "type" if v.is_array() => {}
                "const" if !v.is_array() && !v.is_object() => {
                    self.diag(
                        &path(p, k),
                        k,
                        "scalar const represented by typed singleton enum",
                    );
                    const_conjunct = Some(if v.is_null() {
                        json!({"type": "null"})
                    } else {
                        json!({"enum": [v]})
                    });
                }
                "enum"
                    if v.as_array().is_some_and(|a| {
                        !a.is_empty() && a.iter().all(|x| !x.is_object() && !x.is_array())
                    }) =>
                {
                    let arr = v.as_array().expect("checked array");
                    let explicit_non_null_type = obj
                        .get("type")
                        .and_then(Value::as_str)
                        .is_some_and(|t| t != "null");
                    let filtered: Vec<Value> = if explicit_non_null_type {
                        arr.iter().filter(|x| !x.is_null()).cloned().collect()
                    } else {
                        arr.clone()
                    };
                    if filtered.is_empty() {
                        self.diag(
                            &path(p, k),
                            k,
                            "unsatisfiable null-only enum under non-null type omitted",
                        );
                    } else if obj.get("type").is_none() && filtered.as_slice() == [Value::Null] {
                        out.insert("type".into(), json!("null"));
                    } else {
                        out.insert(k.clone(), Value::Array(filtered));
                    }
                }
                // Pattern matches are excluded from the local AP domain. Once
                // patterns are omitted, APfalse must not close those names.
                "additionalProperties"
                    if v == &json!(false) && obj.contains_key("patternProperties") =>
                {
                    self.diag(&path(p, k), k, "local additionalProperties:false omitted with patternProperties: retaining closure would reject formerly matched names");
                }
                "additionalProperties" if v.is_boolean() => {
                    out.insert(k.clone(), v.clone());
                }
                "minLength" | "maxLength" | "minItems" | "maxItems" => {
                    if v.as_u64().is_some() {
                        out.insert(k.clone(), v.clone());
                    } else if let Some(f) = v.as_f64().filter(|f| {
                        f.is_finite()
                            && *f >= 0.0
                            && f.fract() == 0.0
                            && *f < 18_446_744_073_709_551_616.0
                    }) {
                        let n = f as u64;
                        if (n as f64) == f {
                            out.insert(k.clone(), json!(n));
                        } else {
                            self.diag(
                                &path(p, k),
                                k,
                                "count bound not exactly representable as u64; omitted to avoid narrowing",
                            );
                        }
                    } else {
                        self.diag(
                            &path(p, k),
                            k,
                            "count bound exceeds u64 range; omitted to avoid narrowing",
                        );
                    }
                }
                "type" | "description" | "required" | "minimum" | "maximum"
                | "exclusiveMinimum" | "exclusiveMaximum" | "multipleOf" | "pattern" | "format" => {
                    out.insert(k.clone(), v.clone());
                }
                _ => {
                    self.diag(&path(p,k), k, "whole keyword region omitted; exact constraint/annotation retained only in paired exact schema");
                }
            }
        }
        // A required-only conjunct is meaningful for objects. Declaring a top
        // property introduces no restriction, unlike guessing its type.
        // `jsonschema` input validation already guarantees `required` is a
        // unique string array; use an O(1) set to preserve linear scaling.
        if let Some(req) = out.get("required").and_then(Value::as_array).cloned() {
            let mut seen = std::collections::HashSet::with_capacity(req.len());
            let deduped: Vec<Value> = req
                .into_iter()
                .filter(|k| k.as_str().is_some_and(|s| seen.insert(s.to_owned())))
                .collect();
            if deduped.is_empty() {
                out.remove("required");
            } else {
                let props = out
                    .entry("properties")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .unwrap();
                for k in &deduped {
                    props
                        .entry(k.as_str().unwrap())
                        .or_insert_with(|| json!({}));
                }
                out.insert("required".into(), Value::Array(deduped));
            }
        }
        let mut result = Value::Object(out);
        if let Some(conjunct) = const_conjunct {
            result = self.meet(conjunct, result, p);
        }
        if let Some(types) = obj.get("type").and_then(Value::as_array) {
            self.diag(
                &path(p, "type"),
                "type",
                "type array represented as positive union",
            );
            let mut branches: Vec<Value> = types.iter().map(|t| json!({"type":t})).collect();
            branches.sort_by_key(|b| b["type"] == "null");
            let u = self.union(branches, p);
            result = self.meet(result, u, p);
        }
        if let Some(r) = obj.get("$ref").and_then(Value::as_str) {
            self.diag(
                &path(p, "$ref"),
                "$ref",
                "local reference expanded under declared depth/work budgets",
            );
            let target = if r == "#" {
                self.root
            } else {
                self.root.pointer(&r[1..]).expect("linked ref")
            };
            let expanded = self.lower(target, if r == "#" { "" } else { &r[1..] }, depth + 1);
            result = self.meet(result, expanded, p);
        }
        if let Some(branches) = obj.get("allOf").and_then(Value::as_array) {
            self.diag(
                &path(p, "allOf"),
                "allOf",
                "positive conjuncts merged with conservative local intersection rules",
            );
            for (i, b) in branches.iter().enumerate() {
                let b = self.lower(b, &format!("{p}/allOf/{i}"), depth + 1);
                result = self.meet(result, b, p);
            }
        }
        for k in ["anyOf", "oneOf"] {
            if let Some(branches) = obj.get(k).and_then(Value::as_array) {
                if k == "oneOf" {
                    self.diag(
                        &path(p, k),
                        k,
                        "exact-one widened to positive union before branch abstraction",
                    );
                }
                let branches: Vec<_> = branches
                    .iter()
                    .enumerate()
                    .map(|(i, b)| self.lower(b, &format!("{p}/{k}/{i}"), depth + 1))
                    .collect();
                let u = self.union(branches, p);
                result = self.meet(result, u, p);
            }
        }
        // Conditional fields remain visible but untyped and optional. Never
        // independently weaken a child under a negated/conditional operator.
        // `then` and `else` hold subschemas directly; `dependentSchemas` is a
        // map from trigger property name to subschema.
        let mut exposed_coords = BTreeSet::new();
        for k in ["then", "else"] {
            if let Some(v) = obj.get(k) {
                self.expose(v, &mut result, &path(p, k), depth + 1, &mut exposed_coords);
            }
        }
        if let Some(deps) = obj.get("dependentSchemas").and_then(Value::as_object) {
            let deps_path = path(p, "dependentSchemas");
            for (trigger, dep_schema) in deps {
                self.expose(
                    dep_schema,
                    &mut result,
                    &path(&deps_path, trigger),
                    depth + 1,
                    &mut exposed_coords,
                );
            }
        }
        result
    }

    /// Canonicalize positive union branches to match `validate_tool_core`'s
    /// `[non_null_schema, {"type": "null"}]` contract. Every branch declaring
    /// `type: "null"` accepts a subset of `{null}`, so normalizing it to
    /// `{"type": "null"}` (with an explicit diagnostic whenever branch metadata
    /// or extra constraints are dropped) preserves inclusion while eliminating
    /// producer/checker predicate drift.
    fn union(&mut self, branches: Vec<Value>, p: &str) -> Value {
        let mut flat = Vec::with_capacity(branches.len());
        for b in branches {
            if b.as_object()
                .is_some_and(|o| o.len() == 1 && o.get("anyOf").is_some_and(Value::is_array))
            {
                flat.extend(b["anyOf"].as_array().unwrap().iter().cloned());
            } else if b.get("type").and_then(Value::as_str) != Some("null")
                && b.get("enum")
                    .and_then(Value::as_array)
                    .is_some_and(|a| a.contains(&Value::Null))
            {
                let has_non_null_type = b.get("type").is_some();
                let mut copy = b.clone();
                let obj = copy.as_object_mut().expect("enum branch object");
                let non_null_vals: Vec<Value> = obj
                    .remove("enum")
                    .and_then(|v| match v {
                        Value::Array(items) => {
                            Some(items.into_iter().filter(|x| !x.is_null()).collect())
                        }
                        _ => None,
                    })
                    .unwrap_or_default();
                if has_non_null_type {
                    if non_null_vals.is_empty() {
                        self.diag(
                            p,
                            "*",
                            "whole source scope coverage: unsatisfiable null-only enum under non-null type omitted",
                        );
                    } else {
                        obj.insert("enum".into(), Value::Array(non_null_vals));
                    }
                    flat.push(copy);
                } else if non_null_vals.is_empty() {
                    obj.insert("type".into(), json!("null"));
                    flat.push(copy);
                } else {
                    obj.insert("enum".into(), Value::Array(non_null_vals));
                    flat.push(copy);
                    flat.push(json!({"type": "null"}));
                }
            } else {
                flat.push(b);
            }
        }
        let mut seen = std::collections::HashSet::with_capacity(flat.len());
        let mut deduped = Vec::with_capacity(flat.len());
        for b in flat {
            if seen.insert(super::canonical_json_string(&b)) {
                deduped.push(b);
            }
        }
        let (nulls, nonnull): (Vec<_>, Vec<_>) = deduped
            .into_iter()
            .partition(|b| b.get("type").and_then(Value::as_str) == Some("null"));
        if nulls.is_empty() {
            return match nonnull.len() {
                0 => json!({}),
                1 => nonnull.into_iter().next().unwrap(),
                _ => json!({"anyOf": nonnull}),
            };
        }
        let bare_null = json!({"type": "null"});
        if nonnull.is_empty() {
            if nulls.len() == 1
                && nulls[0].as_object().is_some_and(|o| {
                    o.keys()
                        .all(|k| matches!(k.as_str(), "type" | "description"))
                })
            {
                return nulls.into_iter().next().unwrap();
            }
            if nulls.iter().any(|b| b != &bare_null) {
                self.diag(
                    p,
                    "*",
                    "null union branch metadata or constraint canonicalized to {type:null}",
                );
            }
            return bare_null;
        }
        if nulls.iter().any(|b| b != &bare_null) {
            self.diag(
                p,
                "*",
                "null union branch metadata or constraint canonicalized to {type:null}",
            );
        }
        let non_null = if nonnull.len() == 1 {
            nonnull.into_iter().next().unwrap()
        } else {
            json!({"anyOf": nonnull})
        };
        json!({"anyOf": [non_null, bare_null]})
    }

    // Annotation-only shape: properties/items whose descendants are likewise
    // top impose no acceptance restriction on any JSON value, even scalars.
    fn top_shape(&mut self, node: &Value, p: &str, depth: usize) -> Value {
        if depth >= MAX_DEPTH || self.remaining == 0 {
            self.diag(
                p,
                "*",
                "whole conditional shape unconstrained: declared depth/work budget exhausted",
            );
            return json!({});
        }
        self.remaining -= 1;
        let mut out = json!({});
        if let Some(d) = node.get("description") {
            out["description"] = d.clone();
        }
        if let Some(props) = node.get("properties").and_then(Value::as_object) {
            let props: Map<_, _> = props
                .iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        self.top_shape(v, &path(&path(p, "properties"), k), depth + 1),
                    )
                })
                .collect();
            out["properties"] = Value::Object(props);
        }
        if let Some(items) = node.get("items") {
            out["items"] = self.top_shape(items, &path(p, "items"), depth + 1);
        }
        out
    }

    fn expose(
        &mut self,
        node: &Value,
        out: &mut Value,
        p: &str,
        depth: usize,
        visited: &mut BTreeSet<String>,
    ) {
        if !visited.insert(p.to_owned()) {
            return;
        }
        if depth >= MAX_DEPTH || self.remaining == 0 {
            self.diag(
                p,
                "*",
                "whole conditional shape unconstrained: declared depth/work budget exhausted",
            );
            return;
        }
        self.remaining -= 1;
        if let Some(props) = node.get("properties").and_then(Value::as_object) {
            if out.get("anyOf").is_some() {
                self.diag(p,"properties","conditional fields unavailable beside isolated union; whole conditional remains unconstrained");
                return;
            }
            let target = out
                .as_object_mut()
                .unwrap()
                .entry("properties")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .unwrap();
            for (name, sub) in props {
                if !target.contains_key(name) {
                    let top = self.top_shape(sub, &path(&path(p, "properties"), name), depth + 1);
                    target.insert(name.clone(), top);
                    self.diag(&path(&path(p,"properties"),name), "*", "conditional-only field exposed as optional unconstrained value, including all descendants");
                }
            }
        }
        if let Some(r) = node.get("$ref").and_then(Value::as_str) {
            let (target, target_p) = if r == "#" {
                (self.root, "")
            } else {
                (self.root.pointer(&r[1..]).expect("linked ref"), &r[1..])
            };
            self.expose(target, out, target_p, depth + 1, visited);
        }
        for k in ["allOf", "anyOf", "oneOf"] {
            if let Some(branches) = node.get(k).and_then(Value::as_array) {
                for (i, b) in branches.iter().enumerate() {
                    self.expose(b, out, &format!("{p}/{k}/{i}"), depth + 1, visited);
                }
            }
        }
        for k in ["then", "else"] {
            if let Some(v) = node.get(k) {
                self.expose(v, out, &path(p, k), depth + 1, visited);
            }
        }
        if let Some(deps) = node.get("dependentSchemas").and_then(Value::as_object) {
            let deps_path = path(p, "dependentSchemas");
            for (trigger, dep_schema) in deps {
                self.expose(
                    dep_schema,
                    out,
                    &path(&deps_path, trigger),
                    depth + 1,
                    visited,
                );
            }
        }
    }

    // Intersection is contained in either operand. Only properties, required,
    // and items are merged; all other conflicts retain one complete constraint.
    // p stays at the existing source scope throughout recursive meets: projected
    // child paths may never have existed there (e.g. allOf/0/properties/v).
    // Without provenance, every meet loss explicitly covers that whole scope.
    fn meet(&mut self, mut a: Value, b: Value, p: &str) -> Value {
        if a.as_object().unwrap().is_empty() {
            return b;
        }
        if b.as_object().unwrap().is_empty() {
            return a;
        }
        if a.get("anyOf").is_some() || b.get("anyOf").is_some() {
            if a.as_object().unwrap().keys().all(|k| k == "description") {
                let mut b = b;
                b["description"] = a["description"].clone();
                return b;
            }
            if b.as_object().unwrap().keys().all(|k| k == "description") {
                a["description"] = b["description"].clone();
                return a;
            }
            if a.get("type") == Some(&json!("object")) && b.get("anyOf").is_some() {
                let b = self.hull(&b, p);
                return self.meet(a, b, p);
            }
            if b.get("type") == Some(&json!("object")) && a.get("anyOf").is_some() {
                let a = self.hull(&a, p);
                return self.meet(a, b, p);
            }
            // Keep non-union siblings when available; no distributive blowup.
            self.diag(
                p,
                "*",
                "intersection with isolated union: one whole conjunct region omitted",
            );
            return if a.get("anyOf").is_some() && b.get("anyOf").is_none() {
                b
            } else {
                a
            };
        }
        let target = a.as_object_mut().unwrap();
        for (k, v) in b.as_object().unwrap() {
            if let Some(old) = target.get_mut(k) {
                match k.as_str() {
                    "properties" => {
                        for (name,sub) in v.as_object().unwrap() {
                            let props = old.as_object_mut().unwrap();
                            if let Some(previous) = props.remove(name) {
                                props.insert(name.clone(), self.meet(previous,sub.clone(),p));
                            } else { props.insert(name.clone(),sub.clone()); }
                        }
                    }
                    "required" => {
                        let list = old.as_array_mut().unwrap();
                        let mut existing: std::collections::HashSet<String> = list
                            .iter()
                            .filter_map(|item| item.as_str().map(str::to_owned))
                            .collect();
                        for item in v.as_array().unwrap() {
                            if item.as_str().is_some_and(|s| existing.insert(s.to_owned())) {
                                list.push(item.clone());
                            }
                        }
                    }
                    "items" => { *old = self.meet(old.clone(),v.clone(),p); },
                    _ if old != v => self.diag(p,"*","whole source scope coverage: conflicting conjunct constraint/annotation omitted; retained operand contains the intersection"),
                    _ => {},
                }
            } else {
                target.insert(k.clone(), v.clone());
            }
        }
        self.reconcile_type_and_enum(&mut a, p);
        a
    }

    fn reconcile_type_and_enum(&mut self, node: &mut Value, p: &str) {
        let Some(obj) = node.as_object_mut() else {
            return;
        };
        let Some(type_str) = obj.get("type").and_then(Value::as_str).map(str::to_owned) else {
            return;
        };
        let Some(arr) = obj.get("enum").and_then(Value::as_array).cloned() else {
            return;
        };
        if type_str == "null" {
            let had_null = arr.contains(&Value::Null);
            obj.remove("enum");
            if !had_null {
                self.diag(
                    p,
                    "*",
                    "whole source scope coverage: unsatisfiable non-null enum under null type omitted",
                );
            }
        } else if arr.contains(&Value::Null) {
            let non_null: Vec<Value> = arr.into_iter().filter(|x| !x.is_null()).collect();
            if non_null.is_empty() {
                obj.remove("enum");
                self.diag(
                    p,
                    "*",
                    "whole source scope coverage: unsatisfiable null-only enum under non-null type omitted",
                );
            } else {
                obj.insert("enum".into(), Value::Array(non_null));
            }
        }
    }

    fn hull(&mut self, schema_union: &Value, p: &str) -> Value {
        self.diag(p,"*","whole source scope coverage: union widened to object hull; branch-only fields include unconstrained values where another branch is open");
        let branches: Vec<_> = schema_union["anyOf"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| {
                if b.get("anyOf").is_some() {
                    self.hull(b, p)
                } else {
                    b.clone()
                }
            })
            .collect();
        let mut names = BTreeSet::new();
        for b in &branches {
            if let Some(props) = b.get("properties").and_then(Value::as_object) {
                names.extend(props.keys().cloned());
            }
        }
        let mut props = Map::new();
        for name in names {
            let mut alternatives = Vec::new();
            for b in &branches {
                if let Some(s) = b.get("properties").and_then(|p| p.get(&name)) {
                    alternatives.push(s.clone());
                } else if b.get("additionalProperties") != Some(&json!(false)) {
                    alternatives.push(json!({}));
                }
            }
            alternatives.dedup();
            let s = if alternatives
                .iter()
                .any(|s| s.as_object().is_some_and(Map::is_empty))
            {
                json!({})
            } else if alternatives.len() == 1 {
                alternatives.remove(0)
            } else {
                self.union(alternatives, p)
            };
            props.insert(name, s);
        }
        let mut out = json!({"type":"object","properties":props});
        let required: Vec<_> = branches
            .first()
            .and_then(|b| b.get("required"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|k| {
                branches.iter().all(|b| {
                    b.get("required")
                        .and_then(Value::as_array)
                        .is_some_and(|r| r.contains(k))
                })
            })
            .cloned()
            .collect();
        if !required.is_empty() {
            out["required"] = json!(required);
        }
        if branches
            .iter()
            .all(|b| b.get("additionalProperties") == Some(&json!(false)))
        {
            out["additionalProperties"] = json!(false);
        }
        // Hull does not preserve branch scalar/array constraints or annotations.
        self.diag(p,"*","whole branch regions replaced by property union and required intersection; other branch constraints omitted");
        out
    }
}
