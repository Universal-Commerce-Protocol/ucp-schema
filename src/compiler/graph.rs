//! Conservative labeled-schema bisimulation, not logical implication.
use super::{error, link::Binder, source::NodeId, LinkError};
use serde_json::Value;
use std::collections::HashSet;

fn normalize(binder: &Binder<'_, '_>, mut node: NodeId) -> Result<NodeId, LinkError> {
    let mut seen = HashSet::new();
    loop {
        binder.check(node)?;
        let value = binder.store.value(node);
        let pure = value.as_object().is_some_and(|o| {
            o.contains_key("$ref")
                && o.keys().all(|k| {
                    matches!(
                        k.as_str(),
                        "$ref" | "$id" | "$anchor" | "$schema" | "$defs" | "definitions"
                    )
                })
        });
        if !pure {
            return Ok(node);
        }
        if !seen.insert(node) {
            return Err(error("unsupported reference-only cycle"));
        }
        node = binder.resolve(
            node,
            value["$ref"]
                .as_str()
                .ok_or_else(|| error("$ref must be a string"))?,
        )?;
    }
}
fn label(binder: &Binder<'_, '_>, node: NodeId) -> Result<(Value, Vec<String>), LinkError> {
    let original = binder.store.value(node);
    let mut paths: Vec<_> = binder
        .store
        .children(original)
        .into_iter()
        .filter(|p| !p.starts_with("/$defs/") && !p.starts_with("/definitions/"))
        .collect();
    paths.sort();

    let Some(orig_map) = original.as_object() else {
        return Ok((original.clone(), paths));
    };

    // Build a shallow label in O(local keys) without deep-cloning `$defs` or
    // child subschema trees while keeping exact Value::PartialEq semantics.
    let mut map = serde_json::Map::with_capacity(orig_map.len());
    for (k, v) in orig_map {
        if matches!(
            k.as_str(),
            "$id" | "$anchor" | "$schema" | "$defs" | "definitions"
        ) {
            continue;
        }
        if k == "$ref" {
            map.insert(k.clone(), Value::Null);
            continue;
        }
        if matches!(
            k.as_str(),
            "properties" | "patternProperties" | "dependentSchemas"
        ) {
            if let Some(entries) = v.as_object() {
                let skeleton = entries.keys().map(|ek| (ek.clone(), Value::Null)).collect();
                map.insert(k.clone(), Value::Object(skeleton));
                continue;
            }
        }
        if matches!(k.as_str(), "allOf" | "anyOf" | "oneOf" | "prefixItems") {
            if let Some(items) = v.as_array() {
                map.insert(k.clone(), Value::Array(vec![Value::Null; items.len()]));
                continue;
            }
        }
        if matches!(
            k.as_str(),
            "not"
                | "if"
                | "then"
                | "else"
                | "items"
                | "contains"
                | "additionalProperties"
                | "propertyNames"
                | "unevaluatedProperties"
                | "unevaluatedItems"
                | "contentSchema"
        ) {
            map.insert(k.clone(), Value::Null);
            continue;
        }
        map.insert(k.clone(), v.clone());
    }
    let mut value = Value::Object(map);
    for path in &paths {
        if let Some(slot) = value.pointer_mut(path) {
            *slot = Value::Null;
        } else {
            return Err(error(format!("missing label child {path}")));
        }
    }
    Ok((value, paths))
}
/// Reject any reachable cycle of direct `$ref` edges (`u -> $ref -> ... -> u`),
/// even when nodes along the cycle carry annotations (`description`, `title`)
/// or sibling keywords. Every JSON Schema `$ref` evaluates unconditionally at
/// the current instance location, so a direct `$ref` loop never makes instance
/// progress and diverges in validators.
fn ensure_no_unguarded_ref_cycles(binder: &Binder<'_, '_>, root: NodeId) -> Result<(), LinkError> {
    let mut visited_graph = HashSet::new();
    let mut verified_refs = HashSet::new();
    let mut queue = vec![root];
    while let Some(node) = queue.pop() {
        if !visited_graph.insert(node) {
            continue;
        }
        binder.check(node)?;
        let val = binder.store.value(node);
        if val.get("$ref").is_some() && !verified_refs.contains(&node) {
            let mut chain = Vec::new();
            let mut active = HashSet::new();
            let mut curr = node;
            while let Some(r_val) = binder.store.value(curr).get("$ref") {
                if verified_refs.contains(&curr) {
                    break;
                }
                if !active.insert(curr) {
                    return Err(error("unsupported reference-only cycle"));
                }
                chain.push(curr);
                let r = r_val
                    .as_str()
                    .ok_or_else(|| error("$ref must be a string"))?;
                curr = binder.resolve(curr, r)?;
                binder.check(curr)?;
            }
            verified_refs.extend(chain);
        }
        for path in binder.store.children(val) {
            if path.starts_with("/$defs/") || path.starts_with("/definitions/") {
                continue;
            }
            queue.push(binder.store.coordinate(node, &path)?);
        }
        if let Some(r_val) = val.get("$ref") {
            let r = r_val
                .as_str()
                .ok_or_else(|| error("$ref must be a string"))?;
            queue.push(binder.resolve(node, r)?);
        }
    }
    Ok(())
}

pub(crate) fn equivalent(
    a: &Binder<'_, '_>,
    x: NodeId,
    b: &Binder<'_, '_>,
    y: NodeId,
) -> Result<bool, LinkError> {
    ensure_no_unguarded_ref_cycles(a, x)?;
    ensure_no_unguarded_ref_cycles(b, y)?;
    let mut pending = vec![(x, y)];
    let mut seen = HashSet::new();
    while let Some((x, y)) = pending.pop() {
        let x = normalize(a, x)?;
        let y = normalize(b, y)?;
        if !seen.insert((x, y)) {
            continue;
        }
        let (lx, px) = label(a, x)?;
        let (ly, py) = label(b, y)?;
        if lx != ly || px != py {
            return Ok(false);
        }
        for path in px {
            pending.push((a.store.coordinate(x, &path)?, b.store.coordinate(y, &path)?));
        }
        if let Some(r) = a.store.value(x).get("$ref") {
            let s = b.store.value(y)["$ref"]
                .as_str()
                .ok_or_else(|| error("$ref must be a string"))?;
            pending.push((
                a.resolve(x, r.as_str().ok_or_else(|| error("$ref must be a string"))?)?,
                b.resolve(y, s)?,
            ));
        }
    }
    Ok(true)
}

/// Gate standalone exact schema transformations (`compact_schema`, `compact_mcp_schema`)
/// against their input graph using two independent closed stores so root `$id`
/// declarations on `before` cannot collide with `after`.
pub(crate) fn verify_equivalent_values(
    before: &Value,
    after: &Value,
    context: &str,
) -> Result<(), LinkError> {
    const BASE: &str = "https://ucp-schema.invalid/export/root.json";
    let mut left = super::SourceStoreBuilder::new();
    let left_id = left.add_document("<before>", before.clone());
    left.register_schema(left_id, "", BASE);
    let left = left.build()?;

    let mut right = super::SourceStoreBuilder::new();
    let right_id = right.add_document("<after>", after.clone());
    right.register_schema(right_id, "", BASE);
    let right = right.build()?;

    let matches = super::link::bind(&left, |lb| {
        super::link::bind(&right, |rb| {
            equivalent(
                lb,
                left.select(left_id, "")?.node,
                rb,
                right.select(right_id, "")?.node,
            )
        })
    })?;
    if !matches {
        return Err(error(format!(
            "{context}: emitted schema failed structural graph-equivalence check"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::{link::bind, SourceStoreBuilder};
    use serde_json::json;
    fn compare(a: Value, b: Value) -> Result<bool, LinkError> {
        let mut builder = SourceStoreBuilder::new();
        let x = builder.add_document("same.json", a);
        let y = builder.add_document("same.json", b);
        builder.register_schema(x, "", "urn:test:a");
        builder.register_schema(y, "", "urn:test:b");
        let store = builder.build()?;
        bind(&store, |binder| {
            equivalent(
                binder,
                store.select(x, "")?.node,
                binder,
                store.select(y, "")?.node,
            )
        })
    }
    #[test]
    fn named_multi_root_recursion() {
        let mut builder = SourceStoreBuilder::new();
        let id = builder.add_document(
            "operation",
            json!({"type":"object","properties":{"next":{"$ref":"#"}}}),
        );
        builder.register_schema(id, "", "urn:test:operation");
        let store = builder.build().unwrap();
        let output = bind(&store, |binder| {
            crate::compiler::link::link_roots(
                binder,
                crate::compiler::link::LinkLayout {
                    entries: &[("Complete".into(), store.select(id, "")?.node)],
                    external: std::collections::HashMap::new(),
                },
            )
        })
        .unwrap();
        assert_eq!(
            output["$defs"]["Complete"]["properties"]["next"]["$ref"],
            "#/$defs/Complete"
        );
    }
    #[test]
    fn operation_entry_cannot_collide_with_generated_definition() {
        let mut builder = SourceStoreBuilder::new();
        let id = builder.add_document(
            "d0.json",
            json!({"properties":{"x":{"$ref":"#/$defs/d0"}},"$defs":{"d0":{"type":"integer"}}}),
        );
        builder.register_schema(id, "", "urn:test:collision");
        let store = builder.build().unwrap();
        let output = bind(&store, |binder| {
            crate::compiler::link::link_roots(
                binder,
                crate::compiler::link::LinkLayout {
                    entries: &[("d0".into(), store.select(id, "")?.node)],
                    external: std::collections::HashMap::new(),
                },
            )
        })
        .unwrap();
        assert_eq!(
            output["$defs"]["d0"]["properties"]["x"]["$ref"],
            "#/$defs/d1"
        );
        assert_eq!(output["$defs"]["d1"]["type"], "integer");
    }
    #[test]
    fn bound_recursive_alpha_graph_and_pure_indirection() {
        assert!(compare(json!({"type":"object","properties":{"next":{"$ref":"#"}}}),json!({"$ref":"#/$defs/renamed","$defs":{"renamed":{"type":"object","properties":{"next":{"$ref":"#/$defs/renamed"}}}}})).unwrap());
        assert!(!compare(
            json!({"$ref":"#/$defs/a","minProperties":1,"$defs":{"a":{"type":"object"}}}),
            json!({"type":"object","minProperties":1})
        )
        .unwrap());
        assert!(compare(json!({"$ref":"#"}), json!({"$ref":"#"})).is_err());
    }
    #[test]
    fn annotations_applicator_positions_and_evaluation_labels_are_not_equivalence() {
        for (a, b) in [
            (
                json!({"allOf":[{"properties":{"x":true}}],"unevaluatedProperties":false}),
                json!({"allOf":[true],"unevaluatedProperties":false}),
            ),
            (
                json!({"allOf":[{"type":"string"}]}),
                json!({"type":"string"}),
            ),
            (json!({"additionalProperties":true}), json!({})),
            (
                json!({"description":"one","type":"string"}),
                json!({"description":"two","type":"string"}),
            ),
            (
                json!({"$defs":{"x":{"type":"string"}},"properties":{"v":{"$ref":"#/$defs/x"}}}),
                json!({"$defs":{"x":{"type":"integer"}},"properties":{"v":{"$ref":"#/$defs/x"}}}),
            ),
        ] {
            assert!(!compare(a, b).unwrap());
        }
        // Key insertion order under `serde_json` `preserve_order` must not cause
        // false negatives in `graph::equivalent`.
        let ordered_ab: Value = serde_json::from_str(
            r#"{"type":"object","properties":{"a":{"type":"string"},"b":{"type":"integer"}},"dependentSchemas":{"x":{"type":"object"},"y":{"type":"object"}}}"#,
        )
        .unwrap();
        let ordered_ba: Value = serde_json::from_str(
            r#"{"dependentSchemas":{"y":{"type":"object"},"x":{"type":"object"}},"properties":{"b":{"type":"integer"},"a":{"type":"string"}},"type":"object"}"#,
        )
        .unwrap();
        assert!(compare(ordered_ab, ordered_ba).unwrap());
    }
}
