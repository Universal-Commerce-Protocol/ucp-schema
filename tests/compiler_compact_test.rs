use serde_json::{json, Value};
use ucp_schema::compiler::{
    compact_mcp_schema, compact_schema, link, CompactDisposition, CompactOptions,
    SourceStoreBuilder,
};

struct Deny;
impl jsonschema::Retrieve for Deny {
    fn retrieve(
        &self,
        uri: &jsonschema::Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        panic!("offline compaction oracle attempted retrieval: {uri}");
    }
}

fn validator(schema: &Value) -> jsonschema::Validator {
    jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .should_validate_formats(true)
        .with_retriever(Deny)
        .build(schema)
        .unwrap()
}

fn compact(schema: &Value) -> Value {
    compact_mcp_schema(schema, CompactOptions::default())
        .unwrap()
        .schema
}

fn size(schema: &Value) -> usize {
    serde_json::to_vec(schema).unwrap().len()
}

fn equivalent(schema: &Value, witnesses: &[Value], shrinking: bool) -> Value {
    let output = compact(schema);
    let source = validator(schema);
    let result = validator(&output);
    let mut positive = 0;
    let mut negative = 0;
    for witness in witnesses {
        let expected = source.is_valid(witness);
        if expected {
            positive += 1;
        } else {
            negative += 1;
        }
        assert_eq!(
            expected,
            result.is_valid(witness),
            "witness {witness}\nsource {schema}\noutput {output}"
        );
    }
    assert!(
        positive > 0 && negative > 0,
        "vacuous witness set: {schema}"
    );
    assert!(size(&output) <= size(schema));
    if shrinking {
        assert!(size(&output) < size(schema), "did not shrink: {schema}");
        assert_eq!(
            compact_mcp_schema(schema, CompactOptions::default())
                .unwrap()
                .disposition,
            CompactDisposition::Compacted
        );
    }
    assert_eq!(output, compact(&output), "not a fixed point");
    assert_eq!(
        serde_json::to_vec(&output).unwrap(),
        serde_json::to_vec(&compact(schema)).unwrap()
    );
    output
}

fn annotated(mut value: Value) -> Value {
    value.as_object_mut().unwrap().insert(
        "description".into(),
        json!("An intentionally retained, identical annotation. ".repeat(8)),
    );
    value
}

#[test]
fn f07_f08_f09_generated_schema_guided_contexts() {
    // Exhaustive bounded product, not arbitrary JSON fuzzing: 8 semantic leaves
    // x 5 logical contexts x 2 placements, each with positive AND negative data.
    let leaves = vec![
        json!({"type":"integer", "minimum":0}),
        json!({"type":"string", "format":"date"}),
        json!({"type":"object", "properties":{"x":{"type":"integer"}}, "additionalProperties":false}),
        json!({"type":"object", "allOf":[{"properties":{"x":true}}], "unevaluatedProperties":false}),
        json!({"type":"object", "anyOf":[{"properties":{"x":true}}, {"properties":{"y":true}}], "unevaluatedProperties":false}),
        json!({"type":"array", "prefixItems":[{"type":"integer"}], "items":false}),
        json!({"type":"array", "allOf":[{"prefixItems":[true]}], "unevaluatedItems":false}),
        json!({"type":"array", "contains":{"const":1}, "minContains":1, "maxContains":1}),
    ];
    let data = vec![
        json!(null),
        json!(false),
        json!(-1),
        json!(0),
        json!(1),
        json!(1.5),
        json!("2026-12-09"),
        json!("2026-02-30"),
        json!("text"),
        json!({}),
        json!({"x":1}),
        json!({"x":"s"}),
        json!({"y":1}),
        json!({"x":1,"y":2}),
        json!({"z":1}),
        json!([]),
        json!([1]),
        json!(["s"]),
        json!([1, 2]),
        json!([1, 1]),
    ];
    for leaf in leaves {
        let contexts = vec![
            leaf.clone(),
            json!({"anyOf":[leaf.clone(),false]}),
            json!({"oneOf":[leaf.clone(),false]}),
            json!({"not":leaf.clone()}),
            json!({"if":leaf,"then":false,"else":true}),
        ];
        for context in contexts {
            let repeated = annotated(context);
            let schema = json!({"allOf":[repeated.clone(),repeated.clone(),repeated]});
            equivalent(&schema, &data, true);
            let nested = json!({"type":"object", "required":["v"], "properties":{"v":schema}, "additionalProperties":false});
            let nested_data: Vec<_> = data.iter().map(|v| json!({"v":v})).collect();
            equivalent(&nested, &nested_data, true);
        }
    }
}

#[test]
fn f03_f04_f05_generated_recursive_resource_pointer_and_data_variants() {
    for (key, token) in [("", ""), ("a/b~c", "a~1b~0c"), ("a b", "a%20b")] {
        for depth in 1..=3 {
            let data = json!({"$ref":"https://never-fetch.invalid/data","$id":"instance"});
            let mut target = json!({"$id":format!("node-{depth}"),"$anchor":"target","type":"object","properties":{"next":{"$ref":"#"},"default":{"const":data,"default":data},"$id":{"type":"string"}},"additionalProperties":false});
            let mut suffix = String::new();
            for _ in 0..depth {
                target = json!({"$defs":{"":target}});
                suffix.push_str("/$defs/");
            }
            let repeated = annotated(json!({"type":"string","default":data}));
            let schema = json!({"type":"object","properties":{
                "value":{"$ref":format!("#/$defs/{token}{suffix}")},
                "alias":{"$ref":format!("node-{depth}#target")},
                "next":{"$ref":"#"},"a":repeated.clone(),"b":repeated
            },"additionalProperties":false,"$defs":{key:target}});
            let output = equivalent(
                &schema,
                &[
                    json!({"value":{"next":{"default":data}},"alias":{"$id":"literal"}}),
                    json!({"next":{"value":{"default":data}}}),
                    json!({"value":{"next":{"default":{}}}}),
                    json!({"alias":{"$id":1}}),
                    json!({"next":{"unknown":1}}),
                ],
                true,
            );
            assert_eq!(output["properties"]["next"]["$ref"], "#");
        }
    }
}

#[test]
fn f08_hand_derived_evaluation_scope_witness_and_mutation() {
    for (fragment, witness, closure) in [
        (
            json!({"additionalProperties":true}),
            json!({"x":1}),
            "unevaluatedProperties",
        ),
        (json!({"items":true}), json!([1]), "unevaluatedItems"),
    ] {
        // Both fragments accept every instance standalone. Only one evaluates
        // the location that the enclosing unevaluated closure needs.
        assert!(validator(&fragment).is_valid(&witness));
        assert!(validator(&json!({})).is_valid(&witness));
        let mut enclosing = json!({"allOf":[fragment]});
        enclosing[closure] = json!(false);
        assert!(validator(&enclosing).is_valid(&witness));
        assert!(validator(&compact(&enclosing)).is_valid(&witness));
        enclosing["allOf"][0] = compact(&enclosing["allOf"][0]);
        assert!(validator(&enclosing).is_valid(&witness));
        enclosing["allOf"][0] = json!({}); // killed M08, Boolean-only substitution
        assert!(!validator(&enclosing).is_valid(&witness));
    }
}

#[test]
fn f08_shrinking_rewrites_preserve_outer_evaluated_locations() {
    for (fragment, kind, closure, positive, negative) in [
        (
            json!({"properties":{"x":true}}),
            "object",
            "unevaluatedProperties",
            json!({"x":1}),
            json!({"y":1}),
        ),
        (
            json!({"prefixItems":[true]}),
            "array",
            "unevaluatedItems",
            json!([1]),
            json!([1, 2]),
        ),
    ] {
        let target = annotated(fragment);
        let shared = json!({"type":kind,"allOf":[target.clone(),target.clone(),target.clone()],closure:false});
        let shared_out = equivalent(&shared, &[positive.clone(), negative.clone()], true);
        assert!(
            shared_out.get("$defs").is_some(),
            "sharing was not exercised"
        );
        let name = "long_definition_name_".repeat(12);
        let inlined = json!({"type":kind,"allOf":[{"$ref":format!("#/$defs/{name}")}],closure:false,"$defs":{name:target}});
        let inlined_out = equivalent(&inlined, &[positive, negative], true);
        assert!(
            inlined_out.get("$defs").is_none(),
            "inlining was not exercised"
        );
    }
}

#[test]
fn f07_no_object_injection_or_conditional_lowering() {
    for schema in [
        json!({"type":["object","null"], "allOf":[{"if":{"required":["kind"],"properties":{"kind":{"const":"a"}}},"then":{"required":["x"]}}]}),
        json!({"if":{"properties":{"kind":{"const":"a","type":"number"}},"required":["kind"]},"then":false}),
        json!({"if":{},"then":{"type":"object"}}),
        json!({"properties":{"x":{"type":"string"}}}),
    ] {
        equivalent(
            &schema,
            &[
                json!(null),
                json!(42),
                json!({}),
                json!({"kind":"a"}),
                json!({"kind":"a","x":1}),
                json!({"x":1}),
            ],
            false,
        );
    }
}

#[test]
fn f08_f09_ref_siblings_never_merge_into_target() {
    for (schema, valid, invalid) in [
        (
            json!({"$defs":{"T":{"prefixItems":[true]}},"$ref":"#/$defs/T","items":false}),
            json!([]),
            json!([1]),
        ),
        (
            json!({"$defs":{"T":{"type":"object","additionalProperties":false}},"$ref":"#/$defs/T","properties":{"x":true}}),
            json!({}),
            json!({"x":1}),
        ),
        (
            json!({"$defs":{"T":{"unevaluatedProperties":false}},"$ref":"#/$defs/T","properties":{"x":true}}),
            json!({}),
            json!({"x":1}),
        ),
        (
            json!({"allOf":[{"minimum":9007199254740992u64},{"minimum":9007199254740993u64}]}),
            json!(9007199254740993u64),
            json!(9007199254740992u64),
        ),
    ] {
        equivalent(&schema, &[valid, invalid], false);
    }
    for schema in [json!(true), json!(false)] {
        assert_eq!(compact(&schema), schema);
    }
}

#[test]
fn f08_inline_requires_a_pure_reference_use_site() {
    let schema = json!({"$defs":{"T":{"type":"object","properties":{"x":{"type":"string"}}}},"properties":{"v":{"$ref":"#/$defs/T","minProperties":1,"description":"use-site annotation"}}});
    equivalent(
        &schema,
        &[
            json!({"v":{"x":"s"}}),
            json!({"v":{}}),
            json!({"v":{"x":1}}),
        ],
        false,
    );
}

#[test]
fn f04_simple_inlining_and_sharing_are_nonvacuous_and_keep_descriptions() {
    let target = annotated(json!({"type":"string"}));
    let inline =
        json!({"$defs":{"Single":target.clone()},"properties":{"x":{"$ref":"#/$defs/Single"}}});
    let output = equivalent(&inline, &[json!({"x":"ok"}), json!({"x":2})], true);
    assert_eq!(output["properties"]["x"], target);
    assert!(output.get("$defs").is_none());
    let repeated = json!({"properties":{"x":target.clone(),"y":target.clone(),"z":target.clone()}});
    let output = equivalent(&repeated, &[json!({"x":"ok"}), json!({"y":2})], true);
    eprintln!(
        "retained-description sharing: {} -> {} bytes",
        size(&repeated),
        size(&output)
    );
    assert!(output.get("$defs").is_some());
    assert!(output["$defs"]
        .as_object()
        .unwrap()
        .values()
        .any(|v| v == &target));

    let distinct = json!({"properties":{"x":{"type":"string","description":"first"},"y":{"type":"string","description":"second"}}});
    assert_eq!(compact(&distinct), distinct);
}

#[test]
fn compound_inlining_and_sharing_strictly_shrink_with_exact_verdicts() {
    let leaf = annotated(json!({"type":"integer","minimum":4,"maximum":6}));
    for applicator in ["allOf", "anyOf", "oneOf"] {
        let target = json!({"type":"object",applicator:[
            {"properties":{"x":leaf.clone()},"required":["x"]},
            {"properties":{"y":leaf.clone()},"required":["y"]}
        ],"unevaluatedProperties":false});
        let schema = json!({"type":"object","properties":{"body":{"$ref":"#/$defs/Single"}},"required":["body"],"$defs":{"Single":target}});
        let out = equivalent(
            &schema,
            &[
                json!({"body":{"x":5}}),
                json!({"body":{"y":5}}),
                json!({"body":{"x":5,"y":5}}),
                json!({"body":{"x":3}}),
                json!({"body":{"x":5,"z":1}}),
                json!({"body":null}),
            ],
            true,
        );
        assert!(
            out["$defs"]
                .as_object()
                .unwrap()
                .values()
                .any(|v| v == &leaf),
            "sharing not exercised: {out}"
        );
        assert!(
            out["properties"]["body"].get("$ref").is_none(),
            "inlining not exercised: {out}"
        );
    }
}

#[test]
fn f03_f04_deep_encoded_empty_def_targets_and_recursive_roots() {
    for (key, reference) in [
        ("", "#/$defs/"),
        ("a/b~c", "#/$defs/a~1b~0c"),
        ("a b", "#/$defs/a%20b"),
    ] {
        let schema = json!({"$defs":{key:{"$defs":{"deep":{"type":"string"}},"$ref":format!("#/$defs/{}/$defs/deep", reference.strip_prefix("#/$defs/").unwrap())}},"$ref":reference});
        equivalent(&schema, &[json!("yes"), json!(1)], true);
    }
    let canonical = json!({"$defs":{"T":{"type":"string"}},"$ref":"#/$defs/T"});
    for reference in ["#%2F$defs%2FT", "#%2f$defs%2fT"] {
        let mut encoded = canonical.clone();
        encoded["$ref"] = json!(reference);
        let output = compact(&encoded);
        assert_eq!(
            ucp_schema::export::export_schema(&output).unwrap(),
            ucp_schema::export::export_schema(&canonical).unwrap()
        );
        assert_eq!(output, compact(&output));
        assert!(validator(&output).is_valid(&json!("s")));
        assert!(!validator(&output).is_valid(&json!(1)));
    }
    let recursive = json!({"$id":"https://scope.test/root","type":"object","properties":{"next":{"$ref":"#"},"a":annotated(json!({"type":"string"})),"b":annotated(json!({"type":"string"}))},"additionalProperties":false});
    let output = equivalent(
        &recursive,
        &[
            json!({"next":{"next":{}}}),
            json!({"next":1}),
            json!({"next":{"unknown":1}}),
        ],
        true,
    );
    assert_eq!(output["properties"]["next"]["$ref"], "#");

    // Embedded recursive resource is NOT the document root.
    let schema = json!({"type":"object","required":["v"],"properties":{"v":{"$ref":"node"}},"$defs":{"node":{"$id":"node","type":"object","properties":{"next":{"$ref":"#"}},"additionalProperties":false}}});
    equivalent(
        &schema,
        &[json!({"v":{"next":{}}}), json!({"v":{"next":1}})],
        false,
    );
}

#[test]
fn f02_f03_distinct_resource_aliases_bind_before_compaction() {
    let schema = json!({"type":"object","properties":{"left":{"$ref":"left#node"},"right":{"$ref":"right#node"}},"$defs":{
        "l":{"$id":"left","$anchor":"node","properties":{"v":{"$ref":"#/$defs/T"}},"$defs":{"T":{"type":"string"}}},
        "r":{"$id":"right","$anchor":"node","properties":{"v":{"$ref":"#/$defs/T"}},"$defs":{"T":{"type":"integer"}}}
    }});
    equivalent(
        &schema,
        &[
            json!({"left":{"v":"s"},"right":{"v":1}}),
            json!({"left":{"v":1},"right":{"v":"s"}}),
        ],
        true,
    );
    let mut outputs = Vec::new();
    for physical in ["first/location.json", "renamed/location.json"] {
        let mut builder = SourceStoreBuilder::new();
        let source = builder.add_document(physical, schema.clone());
        builder.register_schema(source, "", "https://scope.test/root");
        let store = builder.build().unwrap();
        outputs.push(
            compact_schema(
                &link(store.select(source, "").unwrap()).unwrap(),
                CompactOptions::default(),
            )
            .unwrap()
            .schema,
        );
    }
    assert_eq!(outputs[0], outputs[1]);
}

#[test]
fn f05_instance_data_and_keyword_named_properties_are_opaque() {
    let data = json!({"$ref":"https://must-not-fetch.invalid/data", "$id":"literal", "default":{"$ref":"#"}});
    let target = annotated(json!({"type":"string","default":data,"examples":[data]}));
    let schema = json!({"type":"object", "properties":{"default":target.clone(),"$id":target.clone(),"const":target.clone()},"dependentRequired":{"$id":["default"]},"default":data});
    let output = equivalent(
        &schema,
        &[
            json!({"default":"s","$id":"s"}),
            json!({"$id":"s"}),
            json!({"const":1}),
        ],
        true,
    );
    assert_eq!(output["default"], data);
    assert_eq!(output["dependentRequired"], schema["dependentRequired"]);
    let constant = json!({"const":data,"default":data});
    equivalent(&constant, &[data, json!({})], false);
}

#[test]
fn f09_many_definition_names_and_options_reach_a_byte_fixed_point() {
    for count in [2, 9, 10, 11, 17] {
        let mut defs = serde_json::Map::new();
        let mut properties = serde_json::Map::new();
        for i in 0..count {
            defs.insert(
                format!("long_definition_name_{i}"),
                annotated(json!({"type":"integer", "minimum":i})),
            );
            properties.insert(
                format!("p{i}"),
                json!({"$ref":format!("#/$defs/long_definition_name_{i}")}),
            );
        }
        let schema = json!({"properties":properties,"$defs":defs});
        equivalent(&schema, &[json!({"p0":0}), json!({"p0":-1})], true);
    }
    let target = annotated(json!({"type":"string"}));
    let schema = json!({"allOf":[target.clone(),target]});
    let disabled = CompactOptions {
        share_subtrees: false,
        inline_single_use: false,
    };
    assert_eq!(
        compact_mcp_schema(&schema, disabled).unwrap().schema,
        schema
    );
    let format = compact(&json!({"type":"string","format":"date"}));
    assert!(validator(&format).is_valid(&json!("2026-12-09")));
    assert!(!validator(&format).is_valid(&json!("2026-02-30")));
}

#[test]
fn f06_invalid_and_unsupported_are_errors_not_identity_fallbacks() {
    for schema in [
        json!({"$ref":"#/$defs/missing"}),
        json!({"$ref":"https://unavailable.invalid/schema"}),
        json!({"$ref":3}),
        json!({"$dynamicRef":"#node"}),
        json!({"$vocabulary":{}}),
        json!({"$schema":"http://json-schema.org/draft-07/schema#"}),
        json!({"$ref":"#/$defs/legacy/$defs/T","$defs":{"legacy":{"$schema":"http://json-schema.org/draft-07/schema#","$defs":{"T":{}}}}}),
        json!({"$defs":{"a":{"$id":"duplicate"},"b":{"$id":"duplicate"}}}),
        json!({"const":{"type":"string"},"$ref":"#/const"}),
        json!({"$ref":"#"}),
        json!({"$ref":"#","description":"annotation-only recursive ref"}),
        json!({"type":"object","properties":{"body":{"$ref":"#/$defs/d0"}},"$defs":{"d0":{"$ref":"#/$defs/d1"},"d1":{"$ref":"#/$defs/d1","description":"recursive annotation only"}}}),
        json!({"$ref":"#/$defs/a","$defs":{"a":{"$ref":"#/$defs/b"},"b":{"$ref":"#/$defs/a"}}}),
    ] {
        assert!(
            compact_mcp_schema(&schema, CompactOptions::default()).is_err(),
            "{schema}"
        );
    }
    let schema = json!({"type":"integer"});
    let result = compact_mcp_schema(&schema, CompactOptions::default()).unwrap();
    assert_eq!(result.schema, schema);
    assert_eq!(result.disposition, CompactDisposition::Unchanged);

    // Deep single-use definition whose inlining would exceed serde_json's 128-level
    // parser recursion limit is safely retained in `$defs` rather than panicking.
    fn wrap_props(mut inner: serde_json::Value, depth: usize) -> serde_json::Value {
        for _ in 0..depth {
            inner = json!({ "properties": { "x": inner } });
        }
        inner
    }
    let mut deep_schema = wrap_props(json!({ "$ref": "#/$defs/D" }), 34);
    deep_schema["$defs"] = json!({ "D": wrap_props(json!({ "type": "integer" }), 34) });
    let deep_compacted = compact_mcp_schema(&deep_schema, CompactOptions::default()).unwrap();
    let _: serde_json::Value =
        serde_json::from_slice(&serde_json::to_vec(&deep_compacted.schema).unwrap()).unwrap();

    // Repeated ref-free subtree whose own JSON depth is 125 (`1 + 125 = 126 <= 128`
    // at `/items` and `/contains`) would reach depth `2 + 125 = 127 > 120` if hoisted
    // into `/$defs/c0`; `share_one` skips it cleanly and returns `Unchanged`.
    let mut deep_const = json!(1);
    for _ in 0..124 {
        deep_const = json!([deep_const]);
    }
    let near_limit = json!({ "type": "array", "const": deep_const });
    let deep_share = json!({
        "items": near_limit.clone(),
        "contains": near_limit
    });
    let deep_share_res = compact_mcp_schema(&deep_share, CompactOptions::default()).unwrap();
    assert_eq!(deep_share_res.disposition, CompactDisposition::Unchanged);
    let _: serde_json::Value =
        serde_json::from_slice(&serde_json::to_vec(&deep_share_res.schema).unwrap()).unwrap();

    // Both rewrites disabled preserves `$id` and unused `$defs` verbatim as `Unchanged`.
    let with_meta = json!({
        "$id": "https://example.test/keep.json",
        "type": "object",
        "$defs": { "Unused": { "type": "string" } }
    });
    let no_rewrite = compact_mcp_schema(
        &with_meta,
        CompactOptions {
            share_subtrees: false,
            inline_single_use: false,
        },
    )
    .unwrap();
    assert_eq!(no_rewrite.disposition, CompactDisposition::Unchanged);
    assert_eq!(no_rewrite.schema, with_meta);

    // Key-order differences under `preserve_order` still share identical subtrees.
    let sub_ab: Value = serde_json::from_str(&format!(
        r#"{{"type":"string","minLength":1,"description":"{}"}}"#,
        "shared ".repeat(12)
    ))
    .unwrap();
    let sub_ba: Value = serde_json::from_str(&format!(
        r#"{{"description":"{}","minLength":1,"type":"string"}}"#,
        "shared ".repeat(12)
    ))
    .unwrap();
    let reordered_dup = json!({ "properties": { "a": sub_ab, "b": sub_ba } });
    let reordered_res = compact_mcp_schema(&reordered_dup, CompactOptions::default()).unwrap();
    assert_eq!(reordered_res.disposition, CompactDisposition::Compacted);
    assert!(reordered_res.schema.get("$defs").is_some());

    // Item #9: Enclosing repeated parent subtree wins over a smaller nested child
    // subtree that sorts lexicographically earlier (`"aaa"` < `"zzz"`).
    let inner_child = json!({
        "aaa": "child_desc ".repeat(6),
        "type": "string"
    });
    let outer_parent = json!({
        "zzz": "parent_desc ".repeat(16),
        "type": "object",
        "properties": { "leaf": inner_child }
    });
    let nested_dup = json!({
        "type": "object",
        "properties": {
            "first": outer_parent.clone(),
            "second": outer_parent.clone()
        }
    });
    let nested_res = compact_mcp_schema(&nested_dup, CompactOptions::default()).unwrap();
    assert_eq!(nested_res.disposition, CompactDisposition::Compacted);
    assert_eq!(
        nested_res.schema["$defs"]["c0"], outer_parent,
        "max-savings selection must hoist the larger enclosing parent rather than only inner_child: {}",
        nested_res.schema
    );
}
