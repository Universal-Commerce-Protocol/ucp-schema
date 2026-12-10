//! Commit 3 review repros, ported from the independent probe, plus boundary controls.
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::Path};
use ucp_schema::{
    compiler::{Acquirer, AcquisitionPolicy},
    mcp::{compile_service, GenerateMcpOptions, MethodContext},
};
struct Deny;
impl jsonschema::Retrieve for Deny {
    fn retrieve(
        &self,
        uri: &jsonschema::Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        panic!("probe attempted retrieval: {uri}");
    }
}
fn validator(v: &Value) -> jsonschema::Validator {
    jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .should_validate_formats(true)
        .with_retriever(Deny)
        .build(v)
        .unwrap()
}
fn put(root: &Path, path: &str, v: Value) {
    let p = root.join(path);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, serde_json::to_vec(&v).unwrap()).unwrap();
}
fn contexts() -> BTreeMap<String, MethodContext> {
    BTreeMap::from([(
        "custom".into(),
        MethodContext {
            operation: "custom".into(),
            strict: false,
            include_future: false,
        },
    )])
}
fn service(params: Value, components: Value) -> Value {
    json!({"components":{"schemas":components},"methods":[{"name":"custom","params":params,"result":{"schema":{"type":"object"}}}]})
}
fn options(compact: bool) -> GenerateMcpOptions {
    GenerateMcpOptions {
        compact,
        ..Default::default()
    }
}
#[test]
fn aliases_with_distinct_logical_bases_must_not_share_auxiliary_bundle() {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    put(
        r,
        "shared/helper.json",
        json!({"$ref":"../types/leaf.json"}),
    );
    put(r, "a/leaf.json", json!({"type":"string","const":"A"}));
    put(r, "b/leaf.json", json!({"type":"string","const":"B"}));
    put(
        r,
        "service.json",
        service(
            json!([
              {"name":"a","required":true,"schema":{"$ref":"https://a.test/shared/helper.json"}},
              {"name":"b","required":true,"schema":{"$ref":"https://b.test/shared/helper.json"}}
            ]),
            json!({}),
        ),
    );
    let policy = AcquisitionPolicy::new([r.into()], false)
        .unwrap()
        .with_mirror("https://a.test/shared/", &r.join("shared"))
        .unwrap()
        .with_mirror("https://b.test/shared/", &r.join("shared"))
        .unwrap()
        .with_mirror("https://a.test/types/", &r.join("a"))
        .unwrap()
        .with_mirror("https://b.test/types/", &r.join("b"))
        .unwrap();
    let a = Acquirer::new(policy);
    let s = a.acquire(r.join("service.json").to_str().unwrap()).unwrap();
    let left = a.acquire("https://a.test/shared/helper.json").unwrap();
    let right = a.acquire("https://b.test/shared/helper.json").unwrap();
    assert!(left.same_resource(&right));
    let va = validator(&a.bundle(&left).unwrap());
    let vb = validator(&a.bundle(&right).unwrap());
    assert!(va.is_valid(&json!("A")) && !va.is_valid(&json!("B")));
    assert!(vb.is_valid(&json!("B")) && !vb.is_valid(&json!("A")));
    let mut verdicts = Vec::new();
    for compact in [false, true] {
        let out = compile_service(&a, &s, &[], &contexts(), &options(compact)).unwrap();
        let v = validator(&out["tools"][0]["inputSchema"]);
        let good = v.is_valid(&json!({"a":"A","b":"B"}));
        let bad = v.is_valid(&json!({"a":"B","b":"B"}));
        println!("ALIASES compact={compact}: expected good=true bad=false; actual good={good} bad={bad}; schema={}",out["tools"][0]["inputSchema"]);
        verdicts.push((good, bad));
    }
    assert_eq!(verdicts, vec![(true, false), (true, false)]);
}
#[test]
fn embedded_id_is_an_in_document_resource_not_a_file() {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    put(
        r,
        "service.json",
        service(
            json!([{ "name":"n","required":true,"schema":{"$ref":"child.json"}}]),
            json!({"child":{"$id":"child.json","$anchor":"node","type":"integer","minimum":4}}),
        ),
    );
    let a = Acquirer::new(AcquisitionPolicy::new([r.into()], false).unwrap());
    let s = a.acquire(r.join("service.json").to_str().unwrap()).unwrap();
    let mut b = ucp_schema::compiler::SourceStoreBuilder::new();
    let id = b.add_document("source", s.value().clone());
    b.register_schema(id, "/components/schemas/child", s.logical_uri());
    b.register_schema(id, "/methods/0/params/0/schema", s.logical_uri());
    let store = b.build().unwrap();
    let linked =
        ucp_schema::compiler::link(store.select(id, "/methods/0/params/0/schema").unwrap())
            .unwrap();
    let baseline = validator(linked.as_value());
    assert!(baseline.is_valid(&json!(4)));
    assert!(!baseline.is_valid(&json!("decoy")));
    let absent = compile_service(&a, &s, &[], &contexts(), &options(false));
    println!("EMBEDDED_ID absent file: {absent:?}");
    put(
        r,
        "child.json",
        json!({"$anchor":"node","type":"string","const":"decoy"}),
    );
    let mut verdicts = Vec::new();
    for compact in [false, true] {
        let out = compile_service(&a, &s, &[], &contexts(), &options(compact));
        println!("EMBEDDED_ID decoy compact={compact}: {out:?}");
        if let Ok(out) = out {
            let v = validator(&out["tools"][0]["inputSchema"]);
            let good = v.is_valid(&json!({"n":4}));
            let bad = v.is_valid(&json!({"n":"decoy"}));
            println!("EMBEDDED_ID verdicts: expected true/false; actual {good}/{bad}");
            verdicts.push((good, bad));
        }
    }
    assert_eq!(verdicts, vec![(true, false), (true, false)]);
    assert!(absent.is_ok());
}
#[test]
fn retrieval_uri_self_reference_must_match_fragment_only() {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    for (path, reference) in [
        ("fragment.json", "#/components/schemas/leaf"),
        ("self.json", "self.json#/components/schemas/leaf"),
    ] {
        put(
            r,
            path,
            service(
                json!([{ "name":"n","required":true,"schema":{"$ref":reference}}]),
                json!({"leaf":{"type":"integer","minimum":4}}),
            ),
        );
        let a = Acquirer::new(AcquisitionPolicy::new([r.into()], false).unwrap());
        let s = a.acquire(r.join(path).to_str().unwrap()).unwrap();
        for compact in [false, true] {
            let out = compile_service(&a, &s, &[], &contexts(), &options(compact)).unwrap();
            let v = validator(&out["tools"][0]["inputSchema"]);
            assert!(v.is_valid(&json!({"n":4,"extra":"open root"})));
            assert!(!v.is_valid(&json!({"n":3})));
        }
    }
}
#[test]
fn indexing_carrier_is_not_an_authored_reference_target() {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    put(
        r,
        "service.json",
        service(
            json!([{ "name":"n","required":true,"schema":{"$ref":"#/$defs/registered-region"}}]),
            json!({"leaf":{"type":"integer","minimum":4}}),
        ),
    );
    let a = Acquirer::new(AcquisitionPolicy::new([r.into()], false).unwrap());
    let s = a.acquire(r.join("service.json").to_str().unwrap()).unwrap();
    assert!(s.value().pointer("/$defs/registered-region").is_none());
    for compact in [false, true] {
        let out = compile_service(&a, &s, &[], &contexts(), &options(compact));
        println!("INDEX_CARRIER compact={compact}: {out:?}");
        assert!(out.is_err());
    }
}

#[test]
fn auxiliary_source_anchor_must_survive_selection() {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    put(
        r,
        "aux.json",
        json!({"$anchor":"node","type":"integer","minimum":4}),
    );
    put(
        r,
        "nested.json",
        json!({"$defs":{"leaf":{"$anchor":"node","type":"integer","minimum":4}}}),
    );
    for compact in [false, true] {
        for reference in [
            "aux.json#node",
            "aux.json#",
            "nested.json#node",
            "nested.json#/$defs/leaf",
        ] {
            put(
                r,
                "service.json",
                service(
                    json!([{ "name":"n","required":true,"schema":{"$ref":reference}}]),
                    json!({}),
                ),
            );
            // A fresh acquirer avoids the intentionally immutable parsed-source cache.
            let fresh = Acquirer::new(AcquisitionPolicy::new([r.into()], false).unwrap());
            let s = fresh
                .acquire(r.join("service.json").to_str().unwrap())
                .unwrap();
            let out = compile_service(&fresh, &s, &[], &contexts(), &options(compact)).unwrap();
            let v = validator(&out["tools"][0]["inputSchema"]);
            assert!(v.is_valid(&json!({"n":4,"extra":true})));
            assert!(!v.is_valid(&json!({"n":3})));
        }
    }
}

#[test]
fn synthetic_pointer_and_marker_collisions_are_not_owned_coordinates() {
    use ucp_schema::compiler::{link, SourceStoreBuilder};
    for marker_collision in [false, true] {
        for authored in [false, true] {
            let mut doc = json!({"components":{"schemas":{"leaf":{"type":"integer","minimum":4}}},"entry":{"$ref":"#/$defs/registered-region"}});
            if marker_collision {
                doc["components"]["schemas"]["leaf"]["x-ucp-link-coordinate"] = json!(2);
                doc["components"]["schemas"]["leaf"]["x-ucp-link-coordinate_"] = json!(2);
            }
            if authored {
                doc["$defs"] = json!({"registered-region":{"type":"string","const":"authored"}});
            }
            let mut b = SourceStoreBuilder::new();
            let id = b.add_document("original", doc);
            b.register_schema(
                id,
                "/components/schemas/leaf",
                "https://example.test/service",
            );
            b.register_schema(id, "/entry", "https://example.test/service");
            if authored {
                b.register_schema(
                    id,
                    "/$defs/registered-region",
                    "https://example.test/service",
                );
            }
            let store = b.build().unwrap();
            let result = link(store.select(id, "/entry").unwrap());
            if authored {
                let schema = result.unwrap();
                let v = validator(schema.as_value());
                assert!(v.is_valid(&json!("authored")));
                assert!(!v.is_valid(&json!(4)));
            } else {
                assert!(
                    result.is_err(),
                    "synthetic carrier must not be addressable: {result:?}"
                );
            }
        }
    }
}

#[test]
fn missing_fragment_in_owned_child_resource_never_uses_decoy() {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    put(
        r,
        "child.json",
        json!({"$defs":{"absent":{"type":"string"}}}),
    );
    put(
        r,
        "service.json",
        service(
            json!([{"name":"n","schema":{"$ref":"child.json#/$defs/absent"}}]),
            json!({"child":{"$id":"child.json","type":"integer"}}),
        ),
    );
    let a = Acquirer::new(AcquisitionPolicy::new([r.into()], false).unwrap());
    let s = a.acquire(r.join("service.json").to_str().unwrap()).unwrap();
    for compact in [false, true] {
        assert!(compile_service(&a, &s, &[], &contexts(), &options(compact)).is_err());
    }
}

#[test]
fn disjoint_registered_regions_preserve_ids_anchors_and_retrieval_aliases() {
    use ucp_schema::compiler::{link, SourceStoreBuilder};
    for reference in [
        "child.json#node",
        "child.json#/$defs/leaf",
        "https://example.test/service#/components/schemas/child/$defs/leaf",
        "#/$defs/local",
    ] {
        let doc = json!({
            "components":{"schemas":{"child":{"$id":"child.json","$defs":{
                "leaf":{"$anchor":"node","type":"integer","minimum":4}
            }}}},
            "$defs":{"local":{"$anchor":"local","type":"integer","minimum":4}},
            "entry":{"$ref":reference}
        });
        let mut b = SourceStoreBuilder::new();
        let id = b.add_document("original", doc);
        for pointer in ["/components/schemas/child", "/$defs/local", "/entry"] {
            b.register_schema(id, pointer, "https://example.test/service");
        }
        let store = b.build().unwrap();
        let result = link(store.select(id, "/entry").unwrap()).unwrap();
        let v = validator(result.as_value());
        assert!(v.is_valid(&json!(4)), "{reference}");
        assert!(!v.is_valid(&json!(3)), "{reference}");
    }
}

#[test]
fn auxiliary_selection_keeps_owning_resource_siblings_and_recursion() {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    put(
        r,
        "aux.json",
        json!({"$id":"aux.json","$defs":{
            "leaf":{"type":"integer","minimum":4},
            "node":{"$anchor":"node","type":"object","properties":{
                "value":{"$ref":"#/$defs/leaf"}, "next":{"$ref":"#node"}
            },"required":["value"],"additionalProperties":false}
        }}),
    );
    put(
        r,
        "service.json",
        service(
            json!([
                {"name":"anchor","required":true,"schema":{"$ref":"aux.json#node"}},
                {"name":"pointer","required":true,"schema":{"$ref":"aux.json#/$defs/node"}}
            ]),
            json!({}),
        ),
    );
    let a = Acquirer::new(AcquisitionPolicy::new([r.into()], false).unwrap());
    let s = a.acquire(r.join("service.json").to_str().unwrap()).unwrap();
    for compact in [false, true] {
        let out = compile_service(&a, &s, &[], &contexts(), &options(compact)).unwrap();
        let v = validator(&out["tools"][0]["inputSchema"]);
        assert!(v.is_valid(
            &json!({"anchor":{"value":4,"next":{"value":5}},"pointer":{"value":4},"extra":1})
        ));
        assert!(
            !v.is_valid(&json!({"anchor":{"value":4,"next":{"value":3}},"pointer":{"value":4}}))
        );
        assert!(!v.is_valid(&json!({"anchor":{"value":4},"pointer":{"value":3}})));
    }
}

#[test]
fn auxiliary_selection_resolves_annotations_for_direction_operation_and_options() {
    use ucp_schema::{resolve, Direction, ResolveOptions};
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    let shape = json!({"$anchor":"node","type":"object","properties":{
     "request":{"type":"integer","minimum":4,"ucp_request":{"custom":"required","other":"omit"},"ucp_response":"omit"},
     "response":{"type":"string","const":"yes","ucp_request":"omit","ucp_response":{"custom":"required","other":"omit"}},
     "future":{"type":"boolean","ucp_request":{"custom":{"from":"omit","to":"optional","description":"Planned field."}}}
    }});
    put(r, "aux.json", json!({"$defs":{"shape":shape.clone()}}));
    let mut doc = service(
        json!([{"name":"n","required":true,"schema":{"$ref":"aux.json#node"}}]),
        json!({}),
    );
    doc["methods"][0]["result"]["schema"] = json!({"$ref":"aux.json#/$defs/shape"});
    put(r, "service.json", doc);
    let a = Acquirer::new(AcquisitionPolicy::new([r.into()], false).unwrap());
    let s = a.acquire(r.join("service.json").to_str().unwrap()).unwrap();
    for compact in [false, true] {
        for operation in ["custom", "other"] {
            for strict in [false, true] {
                for include_future in [false, true] {
                    let context = BTreeMap::from([(
                        "custom".into(),
                        MethodContext {
                            operation: operation.into(),
                            strict,
                            include_future,
                        },
                    )]);
                    let out = compile_service(
                        &a,
                        &s,
                        &[],
                        &context,
                        &GenerateMcpOptions {
                            compact,
                            include_output_schemas: true,
                            omit_meta: false,
                        },
                    )
                    .unwrap();
                    for (direction, field) in [
                        (Direction::Request, "inputSchema"),
                        (Direction::Response, "outputSchema"),
                    ] {
                        let expected = resolve(
                            &shape,
                            &ResolveOptions::new(direction, operation)
                                .strict(strict)
                                .include_future(include_future),
                        )
                        .unwrap();
                        let expected = validator(&expected);
                        let actual = validator(&out["tools"][0][field]);
                        for value in [
                            json!({}),
                            json!({"request":4}),
                            json!({"request":3}),
                            json!({"response":"yes"}),
                            json!({"response":"no"}),
                            json!({"request":4,"extra":1}),
                            json!({"request":4,"future":true}),
                        ] {
                            let payload = if direction == Direction::Request {
                                // Strictness applies to the argument schema, not
                                // to the OpenRPC envelope's default-open root.
                                json!({"n":value,"extra_envelope_argument":true})
                            } else {
                                value.clone()
                            };
                            assert_eq!(actual.is_valid(&payload),expected.is_valid(&value),"{operation} {direction:?} strict={strict} future={include_future} compact={compact}: {value}; emitted={}",out["tools"][0][field]);
                        }
                        assert!(!serde_json::to_string(&out["tools"][0][field])
                            .unwrap()
                            .contains("ucp_request"));
                        assert!(!serde_json::to_string(&out["tools"][0][field])
                            .unwrap()
                            .contains("ucp_response"));
                    }
                }
            }
        }
    }
}
