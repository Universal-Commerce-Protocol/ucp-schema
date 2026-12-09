use serde_json::{json, Value};
use ucp_schema::{compact_mcp_schema, CompactOptions};

fn assert_validation_equivalent(raw: &Value, compacted: &Value, vectors: &[Value]) {
    let v_raw = jsonschema::draft202012::options()
        .should_validate_formats(true)
        .build(raw)
        .expect("raw schema compiles");
    let v_cmp = jsonschema::draft202012::options()
        .should_validate_formats(true)
        .build(compacted)
        .expect("compacted schema compiles");
    for (i, payload) in vectors.iter().enumerate() {
        assert_eq!(
            v_raw.is_valid(payload),
            v_cmp.is_valid(payload),
            "validation mismatch on vector #{i}: {payload}"
        );
    }
}

fn assert_zero_host_hazards(schema: &Value, max_refs: usize) {
    let mut ref_count = 0usize;
    check_hazards_rec(schema, true, &mut ref_count);
    assert!(
        ref_count <= max_refs,
        "ref_count {ref_count} exceeded cap {max_refs}"
    );
}

fn check_hazards_rec(val: &Value, is_root: bool, ref_count: &mut usize) {
    match val {
        Value::Object(obj) => {
            if !is_root {
                assert!(
                    !obj.contains_key("$schema"),
                    "non-root $schema leaked: {obj:?}"
                );
            }
            if obj.get("$ref").is_some() {
                *ref_count += 1;
            }
            let has_own_props = obj
                .get("properties")
                .and_then(Value::as_object)
                .is_some_and(|p| !p.is_empty())
                || obj
                    .get("required")
                    .and_then(Value::as_array)
                    .is_some_and(|r| !r.is_empty());
            let has_comp =
                obj.contains_key("allOf") || obj.contains_key("anyOf") || obj.contains_key("oneOf");
            assert!(
                !(has_own_props && has_comp),
                "sibling properties/required beside composition hazard: {obj:?}"
            );
            if let Some(Value::Array(all_of)) = obj.get("allOf") {
                let mut seen = std::collections::BTreeSet::new();
                for member in all_of {
                    let key = serde_json::to_string(member).unwrap();
                    assert!(seen.insert(key), "duplicate allOf member: {member}");
                }
            }
            for (k, v) in obj {
                if matches!(k.as_str(), "const" | "enum" | "examples" | "default") {
                    continue;
                }
                if matches!(k.as_str(), "properties" | "$defs" | "patternProperties") {
                    if let Some(map) = v.as_object() {
                        for sub in map.values() {
                            check_hazards_rec(sub, false, ref_count);
                        }
                    }
                } else {
                    check_hazards_rec(v, false, ref_count);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                check_hazards_rec(item, false, ref_count);
            }
        }
        _ => {}
    }
}

#[test]
fn compact_inlines_trivial_and_single_use_defs_and_merges_duplicate_allof() {
    let raw = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://example.org/test.json",
        "title": "Outer",
        "type": "object",
        "additionalProperties": true,
        "$defs": {
            "TinyStr": { "$schema": "https://json-schema.org/draft/2020-12/schema", "type": "string" },
            "SingleUse": {
                "title": "Single",
                "type": "object",
                "additionalProperties": true,
                "required": ["code"],
                "properties": {
                    "code": { "$ref": "#/$defs/TinyStr" }
                }
            },
            "SharedFrag": {
                "type": "object",
                "properties": { "tag": { "type": "string", "minLength": 1 } }
            },
            "Unused": { "type": "number" }
        },
        "properties": {
            "a": { "$ref": "#/$defs/TinyStr", "description": "A value" },
            "b": { "$ref": "#/$defs/TinyStr" },
            "single": { "$ref": "#/$defs/SingleUse" },
            "composed": {
                "allOf": [
                    { "$ref": "#/$defs/SharedFrag" },
                    { "$ref": "#/$defs/SharedFrag" },
                    { "type": "object", "properties": { "count": { "type": "integer", "minimum": 0 } }, "required": ["count"] },
                    { "type": "object" }
                ]
            }
        },
        "required": ["a"]
    });

    let compacted = compact_mcp_schema(&raw, &CompactOptions::default()).unwrap();
    assert_zero_host_hazards(&compacted, 24);
    assert!(compacted.get("$defs").is_none());
    assert!(compacted.get("title").is_none());
    assert!(compacted.get("$schema").is_none());
    assert!(compacted.get("additionalProperties").is_none());
    assert_eq!(compacted["properties"]["a"]["description"], "A value");
    assert_eq!(compacted["properties"]["a"]["type"], "string");
    assert!(compacted["properties"]["composed"].get("allOf").is_none());
    assert_eq!(
        compacted["properties"]["composed"]["properties"]["tag"]["type"],
        "string"
    );
    assert_eq!(
        compacted["properties"]["composed"]["properties"]["count"]["type"],
        "integer"
    );

    assert_validation_equivalent(
        &raw,
        &compacted,
        &[
            json!({ "a": "ok" }),
            json!({ "a": 123 }),
            json!({}),
            json!({ "a": "ok", "single": { "code": "X" } }),
            json!({ "a": "ok", "single": {} }),
            json!({ "a": "ok", "composed": { "tag": "t", "count": 2 } }),
            json!({ "a": "ok", "composed": { "tag": "", "count": 2 } }),
            json!({ "a": "ok", "composed": { "tag": "t" } }),
            json!({ "a": "ok", "composed": { "tag": "t", "count": -1 } }),
        ],
    );
}

#[test]
fn compact_hoists_siblings_off_anyof_and_fails_closed_on_closed_compositions() {
    let open = json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" }
        },
        "required": ["id"],
        "anyOf": [
            { "required": ["email"], "properties": { "email": { "type": "string" } } },
            { "required": ["phone"], "properties": { "phone": { "type": "string" } } }
        ]
    });

    let compacted = compact_mcp_schema(&open, &CompactOptions::default()).unwrap();
    assert_zero_host_hazards(&compacted, 24);
    assert!(compacted.get("properties").is_none());
    assert!(compacted.get("allOf").is_some());
    assert_validation_equivalent(
        &open,
        &compacted,
        &[
            json!({ "id": "1", "email": "a@b.com" }),
            json!({ "id": "1", "phone": "555" }),
            json!({ "id": "1" }),
            json!({ "email": "a@b.com" }),
            json!({ "id": "1", "email": 123 }),
        ],
    );

    // Closed additionalProperties: false beside composition must fail closed.
    let closed_ap = json!({
        "type": "object",
        "additionalProperties": false,
        "properties": { "id": { "type": "string" } },
        "anyOf": [
            { "required": ["a"] },
            { "required": ["b"] }
        ]
    });
    assert!(compact_mcp_schema(&closed_ap, &CompactOptions::default()).is_err());

    // Closed unevaluatedProperties: false beside composition must also fail closed.
    let closed_up = json!({
        "type": "object",
        "unevaluatedProperties": false,
        "properties": { "id": { "type": "string" } },
        "allOf": [
            { "properties": { "x": { "type": "number" } } }
        ]
    });
    assert!(compact_mcp_schema(&closed_up, &CompactOptions::default()).is_err());
}

#[test]
fn compact_factors_repeated_subtrees_with_distinct_descriptions_and_preserves_recursion() {
    let address_props = json!({
        "street_address": { "type": "string", "description": "Primary street address line." },
        "address_locality": { "type": "string", "description": "City or locality name." },
        "address_region": { "type": "string", "description": "State or province code." },
        "postal_code": { "type": "string", "description": "Postal or ZIP code." },
        "address_country": { "type": "string", "description": "Two-letter ISO 3166-1 country code." }
    });

    let raw = json!({
        "type": "object",
        "$defs": {
            "Node": {
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "children": {
                        "type": "array",
                        "items": { "$ref": "#/$defs/Node" }
                    }
                }
            }
        },
        "properties": {
            "billing": {
                "type": "object",
                "description": "Billing address.",
                "properties": address_props
            },
            "shipping": {
                "type": "object",
                "description": "Shipping address.",
                "properties": address_props
            },
            "tree": { "$ref": "#/$defs/Node" }
        }
    });

    let raw_bytes = serde_json::to_vec(&raw).unwrap().len();
    let compacted = compact_mcp_schema(&raw, &CompactOptions::default()).unwrap();
    let cmp_bytes = serde_json::to_vec(&compacted).unwrap().len();

    assert_zero_host_hazards(&compacted, 24);
    assert!(
        cmp_bytes < raw_bytes,
        "expected factoring to shrink schema ({cmp_bytes} < {raw_bytes})"
    );
    assert!(
        compacted["$defs"].get("Node").is_some(),
        "recursive def kept"
    );
    assert_eq!(
        compacted["properties"]["billing"]["description"],
        "Billing address."
    );
    assert_eq!(
        compacted["properties"]["shipping"]["description"],
        "Shipping address."
    );
    assert!(compacted["properties"]["billing"].get("$ref").is_some());
    assert_eq!(
        compacted["properties"]["billing"]["$ref"],
        compacted["properties"]["shipping"]["$ref"]
    );

    assert_validation_equivalent(
        &raw,
        &compacted,
        &[
            json!({ "billing": { "street_address": "1 Main" }, "shipping": { "postal_code": "10001" } }),
            json!({ "billing": { "street_address": 42 } }),
            json!({ "tree": { "name": "root", "children": [{ "name": "leaf" }] } }),
            json!({ "tree": { "name": "root", "children": [{ "name": 99 }] } }),
        ],
    );
}

#[test]
fn compact_factors_common_anyof_properties_and_merges_plain_array_items() {
    let raw = json!({
        "type": "object",
        "allOf": [
            {
                "type": "object",
                "anyOf": [
                    {
                        "type": "object",
                        "required": ["line_items"],
                        "properties": {
                            "line_items": {
                                "type": "array",
                                "minItems": 1,
                                "items": {
                                    "type": "object",
                                    "required": ["sku"],
                                    "properties": { "sku": { "type": "string" } }
                                }
                            },
                            "cart_id": { "type": "string" },
                            "currency": { "type": "string" }
                        }
                    },
                    {
                        "type": "object",
                        "required": ["cart_id"],
                        "properties": {
                            "line_items": {
                                "type": "array",
                                "minItems": 1,
                                "items": {
                                    "type": "object",
                                    "required": ["sku"],
                                    "properties": { "sku": { "type": "string" } }
                                }
                            },
                            "cart_id": { "type": "string" },
                            "currency": { "type": "string" }
                        }
                    }
                ]
            },
            {
                "type": "object",
                "properties": {
                    "line_items": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": { "option_id": { "type": "string" } }
                        }
                    },
                    "discount_code": { "type": "string" }
                }
            }
        ]
    });

    let compacted = compact_mcp_schema(&raw, &CompactOptions::default()).unwrap();
    assert_zero_host_hazards(&compacted, 24);
    let compact_str = serde_json::to_string(&compacted).unwrap();
    // Shared properties (`currency`, `option_id`) appear once (`sku` appears twice: once in
    // `required` and once in `properties`, down from 4 copies across the two anyOf branches).
    assert_eq!(compact_str.matches("\"currency\"").count(), 1);
    assert_eq!(compact_str.matches("\"sku\"").count(), 2);
    assert_eq!(compact_str.matches("\"option_id\"").count(), 1);

    assert_validation_equivalent(
        &raw,
        &compacted,
        &[
            json!({ "cart_id": "c1" }),
            json!({ "line_items": [{ "sku": "A1", "option_id": "opt1" }] }),
            json!({ "line_items": [] }),
            json!({ "line_items": [{ "option_id": "opt1" }] }),
            json!({ "line_items": [{ "sku": "A1", "option_id": 123 }] }),
            json!({ "currency": "USD" }),
            json!({ "cart_id": "c1", "currency": 42 }),
            json!("not-an-object"),
        ],
    );
}

#[test]
fn compact_preserves_type_restrictions_prefix_items_array_const_unevaluated_and_root_recursive_ref()
{
    // 1. Type-only allOf must keep rejecting non-objects (`42`).
    let type_only_allof = json!({ "allOf": [{ "type": "object" }] });
    let cmp1 = compact_mcp_schema(&type_only_allof, &CompactOptions::default()).unwrap();
    assert_validation_equivalent(&type_only_allof, &cmp1, &[json!({}), json!(42), json!("x")]);

    // 2. Untyped `properties` schema must keep accepting non-objects (`42`) by default.
    let untyped_props = json!({ "properties": { "x": { "type": "integer" } } });
    let cmp2 = compact_mcp_schema(&untyped_props, &CompactOptions::default()).unwrap();
    assert_validation_equivalent(
        &untyped_props,
        &cmp2,
        &[json!({ "x": 1 }), json!({ "x": "bad" }), json!(42)],
    );

    // 3. `$ref` with `items: false` sibling referencing `prefixItems` must NOT merge into one object.
    let prefix_sibling = json!({
        "type": "array",
        "$defs": { "T": { "prefixItems": [true] } },
        "$ref": "#/$defs/T",
        "items": false
    });
    let cmp3 = compact_mcp_schema(&prefix_sibling, &CompactOptions::default()).unwrap();
    assert_validation_equivalent(
        &prefix_sibling,
        &cmp3,
        &[json!([]), json!([1]), json!([1, 2])],
    );

    // 4. Conflicting `const` on array properties inside `allOf` must stay unsatisfiable.
    let array_const_conflict = json!({
        "type": "object",
        "allOf": [
            { "type": "object", "properties": { "xs": { "type": "array", "items": {}, "const": [1] } } },
            { "type": "object", "properties": { "xs": { "type": "array", "items": {}, "const": [2] } } }
        ]
    });
    let cmp4 = compact_mcp_schema(&array_const_conflict, &CompactOptions::default()).unwrap();
    assert_validation_equivalent(
        &array_const_conflict,
        &cmp4,
        &[json!({}), json!({ "xs": [1] }), json!({ "xs": [2] })],
    );

    // 5. `additionalProperties: true` beside `unevaluatedProperties: false` must NOT be stripped.
    let uneval_ap = json!({
        "type": "object",
        "additionalProperties": true,
        "unevaluatedProperties": false
    });
    let cmp5 = compact_mcp_schema(&uneval_ap, &CompactOptions::default()).unwrap();
    assert_validation_equivalent(&uneval_ap, &cmp5, &[json!({}), json!({ "x": 1 })]);

    // 6. Common-anyOf factoring beneath `unevaluatedProperties: false` must NOT drop residual branch evaluating `b`.
    let uneval_anyof = json!({
        "type": "object",
        "unevaluatedProperties": false,
        "allOf": [{
            "anyOf": [
                { "type": "object", "properties": { "a": {} } },
                { "type": "object", "properties": { "a": {}, "b": {} } }
            ]
        }]
    });
    let cmp6 = compact_mcp_schema(&uneval_anyof, &CompactOptions::default()).unwrap();
    assert_validation_equivalent(
        &uneval_anyof,
        &cmp6,
        &[
            json!({ "a": 1 }),
            json!({ "a": 1, "b": 2 }),
            json!({ "a": 1, "c": 3 }),
        ],
    );

    // 7. Root `$ref` to a recursive definition must NOT be pruned.
    let root_recursive = json!({
        "$ref": "#/$defs/Node",
        "$defs": {
            "Node": {
                "type": "object",
                "required": ["name"],
                "properties": {
                    "name": { "type": "string" },
                    "next": { "$ref": "#/$defs/Node" }
                }
            }
        }
    });
    let cmp7 = compact_mcp_schema(&root_recursive, &CompactOptions::default()).unwrap();
    assert!(
        cmp7["$defs"].get("Node").is_some(),
        "root-referenced recursive Node must remain"
    );
    assert_validation_equivalent(
        &root_recursive,
        &cmp7,
        &[
            json!({ "name": "a" }),
            json!({ "name": "a", "next": { "name": "b" } }),
            json!({ "name": "a", "next": { "name": 123 } }),
        ],
    );

    // 8. Deep JSON pointers (`#/$defs/A/properties/x`) must NOT be broken by pruning/inlining.
    let deep_ptr = json!({
        "type": "object",
        "$defs": {
            "A": { "type": "object", "properties": { "x": { "type": "integer", "minimum": 10 } } }
        },
        "properties": {
            "val": { "$ref": "#/$defs/A/properties/x" }
        }
    });
    let cmp8 = compact_mcp_schema(&deep_ptr, &CompactOptions::default()).unwrap();
    assert_validation_equivalent(
        &deep_ptr,
        &cmp8,
        &[json!({ "val": 12 }), json!({ "val": 5 })],
    );

    // 9. `dependentRequired` is keyword data, NOT a schema object: keys literally named
    //    `title` or `description` inside `dependentRequired` must NEVER be stripped or deduped.
    let dep_req_title = json!({
        "type": "object",
        "dependentRequired": { "title": ["x"] }
    });
    let cmp9 = compact_mcp_schema(&dep_req_title, &CompactOptions::default()).unwrap();
    assert_validation_equivalent(
        &dep_req_title,
        &cmp9,
        &[
            json!({}),
            json!({ "title": "hello" }),
            json!({ "title": "hello", "x": 1 }),
        ],
    );

    let dep_req_desc_allof = json!({
        "allOf": [
            { "dependentRequired": { "description": ["a"] } },
            { "dependentRequired": { "description": ["b"] } }
        ]
    });
    let cmp10 = compact_mcp_schema(&dep_req_desc_allof, &CompactOptions::default()).unwrap();
    assert_validation_equivalent(
        &dep_req_desc_allof,
        &cmp10,
        &[
            json!({}),
            json!({ "description": "d", "a": 1 }),
            json!({ "description": "d", "b": 1 }),
            json!({ "description": "d", "a": 1, "b": 1 }),
        ],
    );

    // 10. Large integers (> 2^53) in merged numeric bounds must compare exactly (no f64 rounding).
    let big_int_bounds = json!({
        "allOf": [
            { "type": "integer", "minimum": 9_007_199_254_740_992_i64 },
            { "type": "integer", "minimum": 9_007_199_254_740_993_i64 }
        ]
    });
    let cmp11 = compact_mcp_schema(&big_int_bounds, &CompactOptions::default()).unwrap();
    assert_validation_equivalent(
        &big_int_bounds,
        &cmp11,
        &[
            json!(9_007_199_254_740_992_i64),
            json!(9_007_199_254_740_993_i64),
        ],
    );

    // 11. `allOf: [{"type":"object","additionalProperties":true}]` beneath `unevaluatedProperties: false`
    //     evaluates all properties and must NOT be dropped as a type-only stub.
    let uneval_stub = json!({
        "type": "object",
        "allOf": [{ "type": "object", "additionalProperties": true }],
        "unevaluatedProperties": false
    });
    let cmp12 = compact_mcp_schema(&uneval_stub, &CompactOptions::default()).unwrap();
    assert_validation_equivalent(&uneval_stub, &cmp12, &[json!({}), json!({ "x": 1 })]);
}

#[test]
fn discriminated_if_then_lowering_and_subset_factoring_are_lossless() {
    let raw = json!({
        "type": "object",
        "properties": {
            "primary_contact": {
                "type": "object",
                "properties": {
                    "street_line": { "type": "string" },
                    "city_name": { "type": "string" },
                    "region_code": { "type": "string" },
                    "postal_code": { "type": "string" },
                    "country_code": { "type": "string" }
                }
            },
            "channels": {
                "type": "array",
                "items": {
                    "type": "object",
                    "allOf": [
                        {
                            "type": "object",
                            "properties": { "kind": { "type": "string" } }
                        },
                        {
                            "if": { "properties": { "kind": { "const": "courier" } }, "required": ["kind"] },
                            "then": {
                                "properties": {
                                    "targets": {
                                        "type": "array",
                                        "items": {
                                            "type": "object",
                                            "properties": {
                                                "id": { "type": "string" },
                                                "street_line": { "type": "string" },
                                                "city_name": { "type": "string" },
                                                "region_code": { "type": "string" },
                                                "postal_code": { "type": "string" },
                                                "country_code": { "type": "string" }
                                            }
                                        }
                                    }
                                }
                            }
                        },
                        {
                            "if": { "properties": { "kind": { "const": "counter" } }, "required": ["kind"] },
                            "then": { "properties": {} }
                        }
                    ]
                }
            }
        }
    });

    let compacted = compact_mcp_schema(&raw, &CompactOptions::default()).unwrap();
    let serialized = serde_json::to_string(&compacted).unwrap();
    assert!(
        !serialized.contains("\"if\""),
        "discriminated if/then must lower to anyOf: {serialized}"
    );
    assert!(
        serialized.contains("\"targets\""),
        "conditional property must survive lowering"
    );
    assert!(
        compacted
            .get("$defs")
            .and_then(Value::as_object)
            .is_some_and(|d| d.contains_key("Shared0")),
        "shared property subset should factor into $defs/Shared0: {serialized}"
    );
    assert_validation_equivalent(
        &raw,
        &compacted,
        &[
            json!({ "channels": [{ "kind": "courier", "targets": [{ "id": "t1", "street_line": "10 Oak" }] }] }),
            json!({ "channels": [{ "kind": "courier", "targets": "invalid" }] }),
            json!({ "channels": [{ "kind": "counter" }] }),
            json!({ "channels": [{ "kind": "counter", "targets": "ignored" }] }),
            json!({ "channels": [{ "kind": "other", "targets": 99 }] }),
            json!({ "channels": [{}] }),
            json!({ "primary_contact": { "street_line": "1 Elm", "postal_code": "10001" } }),
            json!({ "primary_contact": { "street_line": 123 } }),
        ],
    );
}

#[test]
fn preserves_non_defs_deep_pointer_refs_without_breaking_hoisting() {
    let raw = json!({
        "type": "object",
        "properties": {
            "a": { "type": "string", "minLength": 2 },
            "b": { "$ref": "#/properties/a" }
        },
        "allOf": [
            { "required": ["a"] }
        ]
    });
    let compacted = compact_mcp_schema(&raw, &CompactOptions::default()).unwrap();
    assert_validation_equivalent(
        &raw,
        &compacted,
        &[
            json!({ "a": "ok", "b": "ok" }),
            json!({ "a": "ok", "b": "x" }),
            json!({ "b": "ok" }),
            json!({ "a": "ok", "b": 42 }),
        ],
    );
}

#[test]
fn preserves_root_id_and_defs_when_uri_self_ref_present() {
    let raw = json!({
        "$id": "https://example.test/root.json",
        "type": "object",
        "properties": {
            "x": { "$ref": "https://example.test/root.json#/$defs/X" }
        },
        "$defs": {
            "X": { "type": "string", "minLength": 3 }
        }
    });
    let compacted = compact_mcp_schema(&raw, &CompactOptions::default()).unwrap();
    assert_eq!(
        compacted.get("$id").and_then(Value::as_str),
        Some("https://example.test/root.json"),
        "root $id must be preserved when URI-based $ref is present"
    );
    assert!(
        compacted
            .get("$defs")
            .and_then(Value::as_object)
            .is_some_and(|d| d.contains_key("X")),
        "$defs/X must not be pruned when referenced via root $id URI"
    );
    assert_validation_equivalent(
        &raw,
        &compacted,
        &[
            json!({ "x": "abc" }),
            json!({ "x": "ab" }),
            json!({ "x": 123 }),
        ],
    );
}

#[test]
fn does_not_unsoundly_lower_if_then_on_untyped_nullable_or_contradictory_disc() {
    // Case 1: enclosing schema allows null or non-object values.
    let nullable_raw = json!({
        "type": ["object", "null"],
        "allOf": [
            {
                "if": {
                    "properties": { "kind": { "const": "a" } },
                    "required": ["kind"]
                },
                "then": {
                    "properties": { "x": { "type": "integer" } },
                    "required": ["x"]
                }
            }
        ]
    });
    let nullable_compacted = compact_mcp_schema(&nullable_raw, &CompactOptions::default()).unwrap();
    assert_validation_equivalent(
        &nullable_raw,
        &nullable_compacted,
        &[
            json!(null),
            json!({ "kind": "a", "x": 1 }),
            json!({ "kind": "a" }),
            json!({ "kind": "b" }),
        ],
    );

    // Case 2: contradictory discriminator type (`const: "a"` + `type: "number"`) never matches
    // in JSON Schema; lowering must NOT rewrite `type: "number"` to `type: "string"`.
    let contradictory_raw = json!({
        "type": "object",
        "allOf": [
            {
                "if": {
                    "properties": { "kind": { "const": "a", "type": "number" } },
                    "required": ["kind"]
                },
                "then": {
                    "properties": { "x": { "type": "integer" } },
                    "required": ["x"]
                }
            }
        ]
    });
    let contradictory_compacted =
        compact_mcp_schema(&contradictory_raw, &CompactOptions::default()).unwrap();
    assert_validation_equivalent(
        &contradictory_raw,
        &contradictory_compacted,
        &[
            json!({ "kind": "a" }),
            json!({ "kind": "a", "x": "not-int" }),
            json!({ "kind": 1 }),
        ],
    );

    // Case 3: `if.type` is not `"object"` (e.g. `"array"`), so `if` is always false for objects.
    let if_array_raw = json!({
        "type": "object",
        "allOf": [
            {
                "if": {
                    "type": "array",
                    "properties": { "kind": { "const": "a" } },
                    "required": ["kind"]
                },
                "then": {
                    "required": ["x"]
                }
            }
        ]
    });
    let if_array_compacted = compact_mcp_schema(&if_array_raw, &CompactOptions::default()).unwrap();
    assert_validation_equivalent(
        &if_array_raw,
        &if_array_compacted,
        &[json!({ "kind": "a" }), json!({ "kind": "a", "x": 1 })],
    );
}

#[test]
fn subset_factoring_respects_untyped_schemas_annotations_and_unevaluated() {
    // Untyped object-shaped schemas with ensure_object_type=false must NOT acquire `"type": "object"`.
    let untyped = json!({
        "type": "object",
        "properties": {
            "a": {
                "properties": {
                    "street_line_one": { "type": "string", "description": "Primary street address line." },
                    "street_line_two": { "type": "string", "description": "Secondary street address line." },
                    "locality_name": { "type": "string", "description": "City or town name." },
                    "postal_code": { "type": "string", "description": "Postal or ZIP code." }
                }
            },
            "b": {
                "properties": {
                    "street_line_one": { "type": "string", "description": "Primary street address line." },
                    "street_line_two": { "type": "string", "description": "Secondary street address line." },
                    "locality_name": { "type": "string", "description": "City or town name." },
                    "postal_code": { "type": "string", "description": "Postal or ZIP code." },
                    "extra_note": { "type": "string" }
                }
            }
        }
    });
    let mut opts = CompactOptions::default();
    opts.ensure_object_type = false;
    let compacted_untyped = compact_mcp_schema(&untyped, &opts).unwrap();
    assert_validation_equivalent(
        &untyped,
        &compacted_untyped,
        &[
            json!({ "a": "non-object-is-valid", "b": 42 }),
            json!({ "a": { "postal_code": "10001" }, "b": { "postal_code": 1 } }),
        ],
    );

    // Non-description annotations and `additionalProperties: true` are preserved when factoring runs.
    let annotated = json!({
        "type": "object",
        "properties": {
            "a": {
                "type": "object",
                "default": { "postal_code": "00000" },
                "deprecated": true,
                "additionalProperties": true,
                "properties": {
                    "street_line_one": { "type": "string", "description": "Primary street address line." },
                    "street_line_two": { "type": "string", "description": "Secondary street address line." },
                    "locality_name": { "type": "string", "description": "City or town name." },
                    "postal_code": { "type": "string", "description": "Postal or ZIP code." }
                }
            },
            "b": {
                "type": "object",
                "examples": [{ "postal_code": "10001", "extra_note": "hi" }],
                "additionalProperties": true,
                "properties": {
                    "street_line_one": { "type": "string", "description": "Primary street address line." },
                    "street_line_two": { "type": "string", "description": "Secondary street address line." },
                    "locality_name": { "type": "string", "description": "City or town name." },
                    "postal_code": { "type": "string", "description": "Postal or ZIP code." },
                    "extra_note": { "type": "string" }
                }
            }
        }
    });
    let mut keep_ap_opts = CompactOptions::default();
    keep_ap_opts.strip_redundant_additional_properties = false;
    let compacted_annotated = compact_mcp_schema(&annotated, &keep_ap_opts).unwrap();
    let prop_a = &compacted_annotated["properties"]["a"];
    let prop_b = &compacted_annotated["properties"]["b"];
    assert_eq!(prop_a.get("deprecated"), Some(&json!(true)));
    assert_eq!(
        prop_a.get("default"),
        Some(&json!({ "postal_code": "00000" }))
    );
    assert_eq!(prop_a.get("additionalProperties"), Some(&json!(true)));
    assert!(prop_b.get("examples").is_some());
    assert_eq!(prop_b.get("additionalProperties"), Some(&json!(true)));

    // Under `unevaluatedProperties: false`, subset factoring must not drop `additionalProperties: true`
    // or alter evaluated-property tracking.
    let uneval = json!({
        "type": "object",
        "properties": {
            "a": {
                "type": "object",
                "additionalProperties": true,
                "unevaluatedProperties": false,
                "properties": {
                    "street_line_one": { "type": "string", "description": "Primary street address line." },
                    "street_line_two": { "type": "string", "description": "Secondary street address line." },
                    "locality_name": { "type": "string", "description": "City or town name." },
                    "postal_code": { "type": "string", "description": "Postal or ZIP code." }
                }
            },
            "b": {
                "type": "object",
                "properties": {
                    "street_line_one": { "type": "string", "description": "Primary street address line." },
                    "street_line_two": { "type": "string", "description": "Secondary street address line." },
                    "locality_name": { "type": "string", "description": "City or town name." },
                    "postal_code": { "type": "string", "description": "Postal or ZIP code." },
                    "extra_note": { "type": "string" }
                }
            }
        }
    });
    let compacted_uneval = compact_mcp_schema(&uneval, &CompactOptions::default()).unwrap();
    assert_validation_equivalent(
        &uneval,
        &compacted_uneval,
        &[
            json!({ "a": { "postal_code": "10001", "other": 1 } }),
            json!({ "b": { "postal_code": "10001", "extra_note": "ok" } }),
        ],
    );
}

#[test]
fn preserves_deep_pointer_targets_legacy_definitions_percent_encoded_defs_and_uri_anchors() {
    // 4A: Deep pointer targeting `additionalProperties: true` must not delete target.
    let ap_ptr = json!({
        "type": "object",
        "properties": { "x": { "$ref": "#/additionalProperties" } },
        "additionalProperties": true
    });
    let ap_cmp = compact_mcp_schema(&ap_ptr, &CompactOptions::default()).unwrap();
    assert_eq!(ap_cmp.get("additionalProperties"), Some(&json!(true)));
    assert_validation_equivalent(&ap_ptr, &ap_cmp, &[json!({ "x": 1 }), json!({ "x": "a" })]);

    // 4B: Legacy `definitions` referencing recursive `$defs/B` must not prune `B`.
    let legacy_defs = json!({
        "type": "object",
        "$ref": "#/definitions/A",
        "definitions": {
            "A": { "$ref": "#/$defs/B", "minProperties": 1 }
        },
        "$defs": {
            "B": {
                "type": "object",
                "properties": { "next": { "$ref": "#/$defs/B" } }
            }
        }
    });
    let legacy_cmp = compact_mcp_schema(&legacy_defs, &CompactOptions::default()).unwrap();
    assert_validation_equivalent(
        &legacy_defs,
        &legacy_cmp,
        &[json!({ "next": {} }), json!({})],
    );

    // 4C: Percent-encoded `$defs` token `#/$defs/a%20b` must match `$defs["a b"]`.
    let pct_defs = json!({
        "type": "object",
        "properties": { "x": { "$ref": "#/$defs/a%20b" } },
        "$defs": { "a b": { "type": "integer", "minimum": 1 } }
    });
    let pct_cmp = compact_mcp_schema(&pct_defs, &CompactOptions::default()).unwrap();
    assert_validation_equivalent(
        &pct_defs,
        &pct_cmp,
        &[json!({ "x": 5 }), json!({ "x": 0 }), json!({ "x": "bad" })],
    );

    // 4D: URI anchor (`https://example.test/root.json#X`) and absolute `$dynamicRef`
    // must preserve both root `$id` and `$anchor`.
    let uri_anchor = json!({
        "$id": "https://example.test/root.json",
        "type": "object",
        "properties": { "x": { "$ref": "https://example.test/root.json#X" } },
        "$defs": {
            "Target": { "$anchor": "X", "type": "string", "minLength": 2 }
        }
    });
    let uri_anchor_cmp = compact_mcp_schema(&uri_anchor, &CompactOptions::default()).unwrap();
    assert_eq!(
        uri_anchor_cmp.get("$id").and_then(Value::as_str),
        Some("https://example.test/root.json")
    );
    assert_eq!(
        uri_anchor_cmp["$defs"]["Target"]
            .get("$anchor")
            .and_then(Value::as_str),
        Some("X")
    );
    assert_validation_equivalent(
        &uri_anchor,
        &uri_anchor_cmp,
        &[json!({ "x": "ok" }), json!({ "x": "a" })],
    );

    let abs_dyn = json!({
        "$id": "https://example.test/root.json",
        "type": "object",
        "properties": { "n": { "$dynamicRef": "https://example.test/root.json#node" } },
        "$defs": {
            "Node": { "$dynamicAnchor": "node", "type": "integer" }
        }
    });
    let abs_dyn_cmp = compact_mcp_schema(&abs_dyn, &CompactOptions::default()).unwrap();
    assert_eq!(
        abs_dyn_cmp.get("$id").and_then(Value::as_str),
        Some("https://example.test/root.json")
    );
    assert_validation_equivalent(
        &abs_dyn,
        &abs_dyn_cmp,
        &[json!({ "n": 42 }), json!({ "n": "bad" })],
    );

    // Percent-decoding MUST happen before JSON Pointer `/` segmentation per RFC 6901 §6:
    // `#/$defs/Node%2Fproperties%2Fvalue` targets `Node.properties.value` (integer), NOT
    // `$defs["Node/properties/value"]` (string).
    let encoded_slash = json!({
        "type": "object",
        "properties": {
            "x": { "$ref": "#/$defs/Node%2Fproperties%2Fvalue" }
        },
        "$defs": {
            "Node": { "properties": { "value": { "type": "integer" } } },
            "Node/properties/value": { "type": "string" }
        }
    });
    let encoded_slash_cmp = compact_mcp_schema(&encoded_slash, &CompactOptions::default()).unwrap();
    assert_validation_equivalent(
        &encoded_slash,
        &encoded_slash_cmp,
        &[json!({ "x": 42 }), json!({ "x": "string-must-fail" })],
    );

    // #6A: Deep pointer into non-schema container `#/components/schemas/Foo` referencing `#/$defs/Bar`.
    let comp_ptr = json!({
        "type": "object",
        "properties": { "x": { "$ref": "#/components/schemas/Foo" } },
        "components": {
            "schemas": {
                "Foo": { "$ref": "#/$defs/Bar" }
            }
        },
        "$defs": {
            "Bar": { "type": "string", "minLength": 2 }
        }
    });
    let comp_cmp = compact_mcp_schema(&comp_ptr, &CompactOptions::default()).unwrap();
    assert_validation_equivalent(
        &comp_ptr,
        &comp_cmp,
        &[json!({ "x": "ok" }), json!({ "x": "a" })],
    );

    // #6B: Deep pointer into nested `$defs` (`#/$defs/A/$defs/H`) referencing `#/$defs/Node`.
    let nested_defs = json!({
        "type": "object",
        "properties": { "x": { "$ref": "#/$defs/A/$defs/H" } },
        "$defs": {
            "A": {
                "$defs": {
                    "H": { "$ref": "#/$defs/Node" }
                }
            },
            "Node": {
                "type": "object",
                "properties": { "next": { "$ref": "#/$defs/Node" } },
                "required": ["next"]
            }
        }
    });
    let nested_cmp = compact_mcp_schema(&nested_defs, &CompactOptions::default()).unwrap();
    assert_validation_equivalent(&nested_defs, &nested_cmp, &[json!({ "x": {} }), json!({})]);

    // #6C: Empty `$defs` key `#/$defs/` must survive compaction.
    let empty_def = json!({
        "type": "object",
        "properties": { "x": { "$ref": "#/$defs/" } },
        "$defs": { "": { "type": "integer", "minimum": 5 } }
    });
    let empty_def_cmp = compact_mcp_schema(&empty_def, &CompactOptions::default()).unwrap();
    assert_validation_equivalent(
        &empty_def,
        &empty_def_cmp,
        &[json!({ "x": 5 }), json!({ "x": 4 })],
    );

    // #7: URI `$ref` and `$dynamicRef` with JSON Pointer fragments targeting `additionalProperties: true`
    // must preserve `additionalProperties: true`.
    let uri_ap = json!({
        "$id": "https://example.test/root.json",
        "type": "object",
        "properties": {
            "x": { "$ref": "https://example.test/root.json#/additionalProperties" }
        },
        "additionalProperties": true
    });
    let uri_ap_cmp = compact_mcp_schema(&uri_ap, &CompactOptions::default()).unwrap();
    assert_eq!(uri_ap_cmp.get("additionalProperties"), Some(&json!(true)));
    assert_validation_equivalent(
        &uri_ap,
        &uri_ap_cmp,
        &[json!({ "x": 1 }), json!({ "x": "a" })],
    );

    let dyn_ap = json!({
        "type": "object",
        "properties": { "x": { "$dynamicRef": "#/additionalProperties" } },
        "additionalProperties": true
    });
    let dyn_ap_cmp = compact_mcp_schema(&dyn_ap, &CompactOptions::default()).unwrap();
    assert_eq!(dyn_ap_cmp.get("additionalProperties"), Some(&json!(true)));
    assert_validation_equivalent(
        &dyn_ap,
        &dyn_ap_cmp,
        &[json!({ "x": 1 }), json!({ "x": "a" })],
    );
}
