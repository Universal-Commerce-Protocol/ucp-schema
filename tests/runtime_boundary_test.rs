//! Falsifying runtime-boundary witnesses. Optional evidence is consumed by
//! independent_runtime_oracle.py; legacy is a mutation control, not an oracle.
use serde_json::{json, Value};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};
use ucp_schema::{bundle_refs, resolve, select_operation_schema, Direction, ResolveOptions};

struct Deny(Arc<AtomicUsize>);
impl jsonschema::Retrieve for Deny {
    fn retrieve(
        &self,
        _: &jsonschema::Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err("outbound retrieval forbidden".into())
    }
}
fn validator(schema: &Value) -> jsonschema::Validator {
    let calls = Arc::new(AtomicUsize::new(0));
    let v = jsonschema::options()
        .should_validate_formats(true)
        .with_retriever(Deny(calls.clone()))
        .build(schema)
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    v
}
fn put(root: &Path, name: &str, value: &Value) {
    let path = root.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, value.to_string()).unwrap();
}
fn bundle(root: &Value, resources: &[(&str, Value)]) -> Value {
    let t = tempfile::tempdir().unwrap();
    for (name, value) in resources {
        put(t.path(), name, value);
    }
    let mut output = root.clone();
    bundle_refs(&mut output, t.path()).unwrap();
    output
}
fn check(
    name: &str,
    source: &Value,
    resources: &[(&str, Value)],
    output: &Value,
    cases: &[(Value, bool)],
) {
    // Write before asserting so a failing output remains independently inspectable.
    if let Some(dir) = std::env::var_os("UCP_RUNTIME_EVIDENCE") {
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let resources: Vec<_> = resources.iter().map(|(name, value)| json!({"uri":format!("https://boundary.test/{name}"),"schema":value})).collect();
        std::fs::write(
            dir.join(format!("{name}.json")),
            json!({
                "name":name,"source":source,"base":"https://boundary.test/root.json",
                "resources":resources,"output":output,"cases":cases
            })
            .to_string(),
        )
        .unwrap();
    }
    let v = validator(output);
    for (instance, expected) in cases {
        assert_eq!(
            v.is_valid(instance),
            *expected,
            "{name}: {instance}; output={output}"
        );
    }
}

#[test]
fn recursive_resource_occurrences_and_nested_targets_do_not_inherit_siblings() {
    let node = json!({"$id":"https://boundary.test/node.json","type":"object",
        "properties":{"child":{"$ref":"#"},"tag":{"type":"integer"}}});
    let root = json!({"$id":"https://boundary.test/root.json","type":"object","properties":{
        "loose":{"$ref":"node.json"},"tight":{"$ref":"node.json","minProperties":1},
        "nested":{"$ref":"node.json#/properties/child"}}});
    let resources = [("node.json", node)];
    let output = bundle(&root, &resources);
    check(
        "recursive-occurrences",
        &root,
        &resources,
        &output,
        &[
            (json!({"loose":{},"nested":{}}), true),
            (json!({"tight":{}}), false),
            (json!({"tight":{"child":{}}}), true),
            (json!({"loose":{"child":{"child":{}}}}), true),
            (json!({"nested":{"tag":"bad"}}), false),
            (json!({"tight":{"child":{"tag":"bad"}}}), false),
        ],
    );
}

#[test]
fn closed_ref_target_does_not_see_sibling_properties() {
    let root = json!({"$id":"https://boundary.test/root.json","$ref":"closed.json","properties":{"x":true}});
    let resources = [(
        "closed.json",
        json!({"type":"object","additionalProperties":false}),
    )];
    let output = bundle(&root, &resources);
    check(
        "closed-ref-sibling",
        &root,
        &resources,
        &output,
        &[(json!({}), true), (json!({"x":1}), false)],
    );
    if let Some(binary) = std::env::var_os("UCP_LEGACY_BINARY") {
        let t = tempfile::tempdir().unwrap();
        put(t.path(), "root.json", &root);
        put(t.path(), "closed.json", &resources[0].1);
        let old = std::process::Command::new(binary)
            .args(["resolve", "--request", "--op", "create", "--bundle"])
            .arg(t.path().join("root.json"))
            .output()
            .unwrap();
        assert!(
            old.status.success(),
            "{}",
            String::from_utf8_lossy(&old.stderr)
        );
        let old: Value = serde_json::from_slice(&old.stdout).unwrap();
        assert!(
            validator(&old).is_valid(&json!({"x":1})),
            "legacy mutation control must expose the known bug"
        );
        eprintln!("legacy control: admits {{x:1}}, source and repaired bundle reject it");
    }
}

#[test]
fn unevaluated_properties_and_items_keep_evaluation_effects() {
    for (name, root, resources, cases) in [
        (
            "unevaluated-properties",
            json!({"$ref":"target.json","unevaluatedProperties":false}),
            vec![("target.json", json!({"allOf":[{"properties":{"x":true}}]}))],
            vec![(json!({"x":1}), true), (json!({"y":1}), false)],
        ),
        (
            "unevaluated-items",
            json!({"$ref":"target.json","unevaluatedItems":false}),
            vec![(
                "target.json",
                json!({"allOf":[{"prefixItems":[{"type":"integer"}]}]}),
            )],
            vec![
                (json!([1]), true),
                (json!(["bad"]), false),
                (json!([1, 2]), false),
            ],
        ),
    ] {
        let output = bundle(&root, &resources);
        check(name, &root, &resources, &output, &cases);
        let vacuous = if name == "unevaluated-properties" {
            json!({"unevaluatedProperties":false})
        } else {
            json!({"unevaluatedItems":false})
        };
        assert!(
            !validator(&vacuous).is_valid(&cases[0].0),
            "target's evaluation effect is load-bearing"
        );
    }
}

#[test]
fn target_unevaluated_closure_does_not_see_use_site_evaluations() {
    for (name, root, target, cases) in [
        (
            "target-unevaluated-properties",
            json!({"$ref":"target.json","properties":{"x":true}}),
            json!({"unevaluatedProperties":false}),
            vec![(json!({}), true), (json!({"x":1}), false)],
        ),
        (
            "target-unevaluated-items",
            json!({"$ref":"target.json","prefixItems":[true]}),
            json!({"unevaluatedItems":false}),
            vec![(json!([]), true), (json!([1]), false)],
        ),
    ] {
        let resources = [("target.json", target)];
        let output = bundle(&root, &resources);
        check(name, &root, &resources, &output, &cases);
    }
}

#[test]
fn referenced_format_assertions_are_not_vacuous() {
    // `date` is built into the independent Python checker's minimal install;
    // `date-time` there needs an absent optional dependency. Rust separately
    // exercises date-time assertions in compiler_exact_test.
    let root = json!({"$ref":"date.json","pattern":"^2026-"});
    let resources = [("date.json", json!({"type":"string","format":"date"}))];
    let output = bundle(&root, &resources);
    check(
        "format-assertion",
        &root,
        &resources,
        &output,
        &[
            (json!("2026-01-01"), true),
            (json!("2026-02-30"), false),
            (json!("2025-01-01"), false),
        ],
    );
}

#[test]
fn nested_ids_anchors_are_scoped_without_outbound_retrieval() {
    let root = json!({"$id":"https://boundary.test/root.json","type":"object","$defs":{
        "outer":{"$id":"scopes/outer.json","$defs":{
            "local":{"$anchor":"kind","type":"integer"},
            "inner":{"$id":"inner.json","$defs":{"local":{"$anchor":"kind","type":"string"}},"$ref":"#kind"}
        },"type":"object","properties":{"n":{"$ref":"#kind"},"s":{"$ref":"inner.json"}}}
    },"properties":{"v":{"$ref":"scopes/outer.json"}}});
    // Deny network acquisition as well as validation: embedded resources and
    // anchors must be found in the raw document, not fetched by their IDs.
    let t = tempfile::tempdir().unwrap();
    put(t.path(), "root.json", &root);
    let acquirer = ucp_schema::compiler::Acquirer::new(
        ucp_schema::compiler::AcquisitionPolicy::new([t.path().to_owned()], false).unwrap(),
    );
    let acquired = acquirer
        .acquire(t.path().join("root.json").to_str().unwrap())
        .unwrap();
    let output = acquirer.bundle(&acquired).unwrap();
    check(
        "nested-scopes",
        &root,
        &[],
        &output,
        &[
            (json!({"v":{"n":1,"s":"ok"}}), true),
            (json!({"v":{"n":"bad","s":"ok"}}), false),
            (json!({"v":{"n":1,"s":1}}), false),
        ],
    );
}

#[test]
fn deep_same_basename_resources_stay_distinct() {
    let root = json!({"type":"object","properties":{"a":{"$ref":"deep/a/types/node.json"},"b":{"$ref":"deep/b/types/node.json"}}});
    let resources = [
        (
            "deep/a/types/node.json",
            json!({"type":"object","properties":{"next":{"$ref":"#"},"value":{"type":"integer"}}}),
        ),
        (
            "deep/b/types/node.json",
            json!({"type":"object","properties":{"next":{"$ref":"#"},"value":{"type":"string"}}}),
        ),
    ];
    let output = bundle(&root, &resources);
    check(
        "same-basename",
        &root,
        &resources,
        &output,
        &[
            (
                json!({"a":{"next":{"value":1}},"b":{"next":{"value":"ok"}}}),
                true,
            ),
            (json!({"a":{"next":{"value":"bad"}}}), false),
            (json!({"b":{"next":{"value":1}}}), false),
        ],
    );
}

#[test]
fn failure_is_transactional_for_duplicate_ids_and_unresolved_refs() {
    let t = tempfile::tempdir().unwrap();
    for name in ["deep/a/node.json", "deep/b/node.json"] {
        put(
            t.path(),
            name,
            &json!({"$id":"https://boundary.test/same.json","type":"integer"}),
        );
    }
    for original in [
        json!({"allOf":[{"$ref":"deep/a/node.json"},{"$ref":"deep/b/node.json"}]}),
        json!({"$defs":{"one":{"$id":"same","type":"integer"},"two":{"$id":"same","type":"integer"}}}),
        json!({"properties":{"valid":{"$ref":"deep/a/node.json"},"broken":{"$ref":"missing.json"}}}),
    ] {
        let mut output = original.clone();
        assert!(
            bundle_refs(&mut output, t.path()).is_err(),
            "must reject: {original}"
        );
        assert_eq!(
            output, original,
            "failure must leave the caller's source unchanged"
        );
    }
}

#[test]
fn arena_does_not_change_root_body_or_container_dispatch_and_carriers_survive() {
    let recursive =
        json!({"type":"object","properties":{"child":{"$ref":"#"},"n":{"type":"integer"}}});
    let resources = [("node.json", recursive)];
    let options = ResolveOptions::new(Direction::Request, "create");
    for (name, root, container) in [
        ("root", json!({"$ref":"node.json"}), false),
        (
            "body",
            json!({"type":"object","properties":{"v":{"$ref":"node.json"}},"$defs":{"helper":true},"definitions":{"ucp_bundle":{"const":"authored"}}}),
            false,
        ),
        (
            "container",
            json!({"$defs":{"create_request":{"$ref":"node.json"},"read_response":{"type":"string"},"dev.test.cap":{"platform_schema":{"$ref":"node.json"}}},"feed":[{"record_schema":{"$ref":"node.json"}}]}),
            true,
        ),
    ] {
        let output = bundle(&root, &resources);
        assert_eq!(
            ucp_schema::is_container_schema(&output),
            container,
            "{name}"
        );
        assert!(
            output.get("definitions").is_some(),
            "recursive arena is load-bearing"
        );
        if name == "body" {
            assert_eq!(
                output["definitions"]["ucp_bundle"],
                root["definitions"]["ucp_bundle"]
            );
        }
        if container {
            assert_eq!(output["$defs"].as_object().unwrap().len(), 3);
            assert!(output["$defs"]["dev.test.cap"]["platform_schema"]["properties"].is_object());
            assert!(output["feed"][0]["record_schema"]["properties"].is_object());
        }
        let selected =
            select_operation_schema(&resolve(&output, &options).unwrap(), &options).unwrap();
        let semantic_source = if container {
            json!({"$ref":"node.json"})
        } else {
            root.clone()
        };
        let cases = if name == "body" {
            vec![
                (json!({"v":{"child":{"n":1}}}), true),
                (json!({"v":{"child":{"n":"bad"}}}), false),
            ]
        } else {
            vec![
                (json!({"child":{"n":1}}), true),
                (json!({"child":{"n":"bad"}}), false),
            ]
        };
        check(
            &format!("dispatch-{name}"),
            &semantic_source,
            &resources,
            &selected,
            &cases,
        );
        if container {
            let missing = ResolveOptions::new(Direction::Request, "missing");
            assert!(select_operation_schema(&output, &missing).is_err());
            let mut explicit = options.clone();
            explicit.def_name = Some("read_response".into());
            assert!(
                validator(&select_operation_schema(&output, &explicit).unwrap())
                    .is_valid(&json!("ok"))
            );
        }
    }
}

#[test]
fn annotation_target_visibility_and_use_site_override_through_retained_wrappers() {
    let root = json!({"type":"object","properties":{
        "inherited":{"$ref":"integer.json","minimum":0},
        "overridden":{"$ref":"integer.json","minimum":0,"ucp_request":"optional"}
    }});
    let resources = [(
        "integer.json",
        json!({"type":"integer","ucp_request":"omit"}),
    )];
    let output = bundle(&root, &resources);
    for strict in [false, true] {
        let options = ResolveOptions::new(Direction::Request, "create").strict(strict);
        let resolved = resolve(&output, &options).unwrap();
        let expected = json!({"type":"object","properties":{"overridden":{"type":"integer","minimum":0}},"additionalProperties":!strict});
        check(
            &format!("annotations-{strict}"),
            &expected,
            &[],
            &resolved,
            &[
                (json!({}), true),
                (json!({"overridden":1}), true),
                (json!({"overridden":"bad"}), false),
                (json!({"overridden":-1}), false),
                (json!({"inherited":"no integer constraint"}), !strict),
            ],
        );
    }
}

#[test]
fn wrapped_annotation_collection_propagates_target_omit() {
    let root = json!({"allOf":[
        {"properties":{"x":{"type":"integer"}}},
        {"properties":{"x":{"$ref":"#/$defs/hidden","minimum":0}}}
    ],"$defs":{"hidden":{"type":"integer","ucp_request":"omit"}}});
    let output = resolve(
        &bundle(&root, &[]),
        &ResolveOptions::new(Direction::Request, "create"),
    )
    .unwrap();
    check(
        "wrapped-annotation-collection",
        &json!({}),
        &[],
        &output,
        &[(json!({"x":"s"}), true)],
    );
}

#[test]
fn wrapped_annotation_injection_preserves_existing_target_required() {
    let root = json!({"allOf":[
        {"properties":{"x":{"$ref":"#/$defs/hidden","minimum":0}}},
        {"properties":{"x":{"ucp_request":"omit"}}}
    ],"$defs":{"hidden":{"type":"integer","ucp_request":"required"}}});
    let output = resolve(
        &bundle(&root, &[]),
        &ResolveOptions::new(Direction::Request, "create"),
    )
    .unwrap();
    check(
        "wrapped-annotation-injection",
        &json!({"properties":{"x":{"type":"integer","minimum":0}},"required":["x"]}),
        &[],
        &output,
        &[
            (json!({}), false),
            (json!({"x":1}), true),
            (json!({"x":"s"}), false),
        ],
    );
}

#[test]
fn wrapped_target_visibility_updates_outer_required_without_flattening() {
    for (name, annotation, expected, cases) in [
        (
            "omit",
            json!("omit"),
            json!({"type":"object","properties":{"v":{"properties":{}}}}),
            vec![(json!({"v":{}}), true), (json!({"v":{"x":"s"}}), true)],
        ),
        (
            "optional",
            json!("optional"),
            json!({"type":"object","properties":{"v":{"properties":{"x":{"type":"integer"}}}}}),
            vec![(json!({"v":{}}), true), (json!({"v":{"x":"s"}}), false)],
        ),
        (
            "required",
            json!("required"),
            json!({"type":"object","properties":{"v":{"properties":{"x":{"type":"integer"}},"required":["x"]}}}),
            vec![(json!({"v":{}}), false), (json!({"v":{"x":1}}), true)],
        ),
        (
            "include",
            json!({"update":"omit"}),
            json!({"type":"object","properties":{"v":{"properties":{"x":{"type":"integer"}},"required":["x"]}}}),
            vec![(json!({"v":{}}), false), (json!({"v":{"x":1}}), true)],
        ),
    ] {
        let root = json!({"type":"object","properties":{
            "v":{"$ref":"#/$defs/body","required":["x"]}
        },"$defs":{"body":{"properties":{"x":{"type":"integer","ucp_request":annotation}}}}});
        let bundled = bundle(&root, &[]);
        assert!(bundled["properties"]["v"]["allOf"].is_array());
        let output = resolve(&bundled, &ResolveOptions::new(Direction::Request, "create")).unwrap();
        assert!(
            output["properties"]["v"]["allOf"].is_array(),
            "keep validation scopes separate"
        );
        check(
            &format!("wrapped-required-{name}"),
            &expected,
            &[],
            &output,
            &cases,
        );
    }
}

#[test]
fn cross_branch_optional_integer_omit_through_assertion_wrapper_including_strict() {
    let root = json!({"allOf":[{"$ref":"base.json","minProperties":1},{"properties":{"x":{"ucp_request":"omit"},"keep":{"type":"integer"}}}]});
    let resources = [(
        "base.json",
        json!({"type":"object","properties":{"x":{"type":"integer"},"keep":{"type":"integer"}}}),
    )];
    let output = bundle(&root, &resources);
    for strict in [false, true] {
        let options = ResolveOptions::new(Direction::Request, "create").strict(strict);
        let resolved = resolve(&output, &options).unwrap();
        let expected = json!({"type":"object","minProperties":1,"properties":{"keep":{"type":"integer"}},"additionalProperties":!strict});
        check(
            &format!("cross-branch-{strict}"),
            &expected,
            &[],
            &resolved,
            &[
                (json!({"keep":1}), true),
                (json!({}), false),
                (json!({"keep":"bad"}), false),
                (json!({"keep":1,"x":"not-an-integer"}), !strict),
            ],
        );
    }
}

#[test]
fn wrapper_sibling_properties_and_multi_allof_required_families() {
    for (vis_name, ann, id_required, id_typed, id_allowed_strict) in [
        ("omit", json!("omit"), false, false, false),
        ("optional", json!("optional"), false, true, true),
        ("required", json!("required"), true, true, true),
        ("include", json!({"update":"omit"}), true, true, true),
    ] {
        let base = json!({
            "type": "object",
            "properties": { "id": { "type": "string", "ucp_request": ann } }
        });
        let shapes = [
            (
                "ref-sibling",
                json!({
                    "$ref": "base.json",
                    "properties": { "name": { "type": "string" } },
                    "required": ["id", "name"]
                }),
                vec![("base.json", base.clone())],
            ),
            (
                "chained-ref-sibling",
                json!({
                    "$ref": "mid.json",
                    "properties": { "name": { "type": "string" } },
                    "required": ["id", "name"]
                }),
                vec![
                    (
                        "mid.json",
                        json!({
                            "$ref": "base.json",
                            "properties": { "tag": { "type": "integer" } }
                        }),
                    ),
                    ("base.json", base.clone()),
                ],
            ),
            (
                "multi-allof-outer-required",
                json!({
                    "type": "object",
                    "required": ["id", "name"],
                    "allOf": [
                        { "$ref": "base.json" },
                        { "type": "object", "properties": { "name": { "type": "string" } } }
                    ]
                }),
                vec![("base.json", base.clone())],
            ),
        ];

        for (shape_name, root, resources) in shapes {
            let bundled = bundle(&root, &resources);
            for strict in [false, true] {
                let options = ResolveOptions::new(Direction::Request, "create").strict(strict);
                let resolved = resolve(&bundled, &options).unwrap();
                let mut expected_props = serde_json::Map::new();
                expected_props.insert("name".into(), json!({"type": "string"}));
                if shape_name == "chained-ref-sibling" {
                    expected_props.insert("tag".into(), json!({"type": "integer"}));
                }
                if id_typed {
                    expected_props.insert("id".into(), json!({"type": "string"}));
                }
                let expected_req = if id_required {
                    json!(["id", "name"])
                } else {
                    json!(["name"])
                };
                let expected = json!({
                    "type": "object",
                    "properties": expected_props,
                    "required": expected_req,
                    "additionalProperties": !strict
                });
                let cases = vec![
                    (json!({"name": "n"}), !id_required),
                    (
                        json!({"name": "n", "id": "ok"}),
                        if strict { id_allowed_strict } else { true },
                    ),
                    (
                        json!({"name": "n", "id": 99}),
                        if id_typed { false } else { !strict },
                    ),
                    (json!({"id": "ok"}), false),
                    (json!({"name": "n", "id": "ok", "unknown": 1}), !strict),
                ];
                check(
                    &format!("wrapper-family-{shape_name}-{vis_name}-{strict}"),
                    &expected,
                    &[],
                    &resolved,
                    &cases,
                );
            }
        }
    }

    // Use-site sibling `properties` and outer `allOf` overrides propagate into
    // wrapped `$ref` targets while enforcing monotonicity and type compatibility.
    let unannotated_base = json!({
        "type": "object",
        "properties": { "id": { "type": "string" } }
    });
    for (name, root) in [
        (
            "use-site-omit",
            json!({
                "$ref": "base.json",
                "properties": {
                    "id": { "ucp_request": "omit" },
                    "name": { "type": "string" }
                },
                "required": ["id", "name"]
            }),
        ),
        (
            "nested-wrapper-allof-omit",
            json!({
                "allOf": [
                    {
                        "$ref": "base.json",
                        "properties": { "name": { "type": "string" } },
                        "required": ["name"]
                    },
                    { "properties": { "id": { "ucp_request": "omit" } } }
                ]
            }),
        ),
    ] {
        let bundled = bundle(&root, &[("base.json", unannotated_base.clone())]);
        let resolved = resolve(
            &bundled,
            &ResolveOptions::new(Direction::Request, "create").strict(true),
        )
        .unwrap();
        check(
            name,
            &json!({
                "type": "object",
                "properties": { "name": { "type": "string" } },
                "required": ["name"],
                "additionalProperties": false
            }),
            &[],
            &resolved,
            &[
                (json!({"name": "n"}), true),
                (json!({"name": "n", "id": "i"}), false),
            ],
        );
    }

    // Monotonicity and type conflicts still fail closed across `$ref` + sibling `properties`.
    let required_base = json!({
        "type": "object",
        "required": ["id"],
        "properties": { "id": { "type": "string" } }
    });
    for bad_vis in ["omit", "optional"] {
        let bundled = bundle(
            &json!({
                "$ref": "base.json",
                "properties": {
                    "id": { "ucp_request": bad_vis },
                    "name": { "type": "string" }
                }
            }),
            &[("base.json", required_base.clone())],
        );
        assert!(matches!(
            resolve(&bundled, &ResolveOptions::new(Direction::Request, "create")),
            Err(ucp_schema::ResolveError::MonotonicityViolation { .. })
        ));
    }
    let conflict_bundled = bundle(
        &json!({
            "$ref": "base.json",
            "properties": { "id": { "type": "integer" } }
        }),
        &[("base.json", unannotated_base)],
    );
    assert!(matches!(
        resolve(
            &conflict_bundled,
            &ResolveOptions::new(Direction::Request, "create")
        ),
        Err(ucp_schema::ResolveError::TypeConflict { .. })
    ));

    // Wrapper around a multi-branch `allOf` base relaxes outer `required`
    // (including `--include-future` `omit -> required` transitions) without
    // flattening the inner multi-branch composition scope.
    for (ann, include_future) in [
        (json!("omit"), false),
        (
            json!({
                "transition": {
                    "from": "omit",
                    "to": "required",
                    "description": "Planned for v2."
                }
            }),
            true,
        ),
    ] {
        let multi_base = json!({
            "type": "object",
            "allOf": [
                { "properties": { "id": { "type": "string", "ucp_request": ann } } },
                { "properties": { "tag": { "type": "string" } } }
            ]
        });
        let bundled_multi = bundle(
            &json!({
                "$ref": "base.json",
                "properties": { "name": { "type": "string" } },
                "required": ["id", "name"]
            }),
            &[("base.json", multi_base)],
        );
        let resolved_multi = resolve(
            &bundled_multi,
            &ResolveOptions::new(Direction::Request, "create")
                .strict(true)
                .include_future(include_future),
        )
        .unwrap();
        let validator_multi = validator(&resolved_multi);
        assert!(
            validator_multi.is_valid(&json!({"name": "n"})),
            "outer required must relax through nested multi-branch allOf: {resolved_multi}"
        );
        assert_eq!(
            validator_multi.is_valid(&json!({"name": "n", "id": "ok"})),
            include_future
        );
    }

    // Protected `required` branch with its own explicit `ucp_request: "required"`
    // must not falsely reject an unrelated unannotated sibling branch.
    let protected_sibling = json!({
        "type": "object",
        "allOf": [
            {
                "required": ["id"],
                "properties": {
                    "id": { "type": "string", "ucp_request": "required" }
                }
            },
            { "properties": { "id": { "type": "string" } } },
            { "properties": { "id": { "ucp_request": "omit" } } }
        ]
    });
    let resolved_protected = resolve(
        &protected_sibling,
        &ResolveOptions::new(Direction::Request, "create").strict(true),
    )
    .unwrap();
    let v_protected = validator(&resolved_protected);
    assert!(v_protected.is_valid(&json!({"id": "ok"})));
    assert!(!v_protected.is_valid(&json!({})));

    // Same invariant inside a single wrapper chain: when `Base` protects `id`
    // with `ucp_request: "required"` (with or without redundant `required: ["id"]`),
    // an outer documentation wrapper on `Base` plus a later sibling `omit`/`optional`
    // must not falsely fail monotonicity.
    for ext_vis in ["omit", "optional"] {
        for strict in [false, true] {
            let wrapped_protected = bundle(
                &json!({
                    "type": "object",
                    "allOf": [
                        {
                            "$ref": "base.json",
                            "properties": {
                                "id": { "description": "Use-site documentation" }
                            }
                        },
                        { "properties": { "id": { "ucp_request": ext_vis } } }
                    ]
                }),
                &[(
                    "base.json",
                    json!({
                        "required": ["id"],
                        "properties": {
                            "id": { "type": "string", "ucp_request": "required" }
                        }
                    }),
                )],
            );
            let resolved_wp = resolve(
                &wrapped_protected,
                &ResolveOptions::new(Direction::Request, "create").strict(strict),
            )
            .unwrap();
            let v_wp = validator(&resolved_wp);
            assert!(v_wp.is_valid(&json!({"id": "ok"})));
            assert!(!v_wp.is_valid(&json!({})));
            assert!(!v_wp.is_valid(&json!({"id": 123})));
        }
    }

    // Boolean property subschemas (`"id": true`) cannot carry injected object
    // annotations and retain their base requirement after resolution, so a
    // sibling `omit` must not trigger a simulated monotonicity false positive.
    let boolean_prop_required = json!({
        "allOf": [
            {
                "type": "object",
                "required": ["id"],
                "properties": { "id": true }
            },
            {
                "properties": { "id": { "ucp_request": "omit" } }
            }
        ]
    });
    let resolved_bool_prop = resolve(
        &boolean_prop_required,
        &ResolveOptions::new(Direction::Request, "create"),
    )
    .unwrap();
    let v_bool_prop = validator(&resolved_bool_prop);
    assert!(v_bool_prop.is_valid(&json!({"id": 1})));
    assert!(!v_bool_prop.is_valid(&json!({})));

    // Nested `allOf` required relaxation inside a base branch must not mask an
    // outer required constraint on that same base branch from monotonicity.
    let nested_relaxed_plus_outer_required = json!({
        "allOf": [
            {
                "required": ["id"],
                "properties": { "id": { "type": "string" } },
                "allOf": [
                    {
                        "required": ["id"],
                        "allOf": [
                            { "properties": { "id": { "ucp_request": "omit" } } },
                            { "properties": { "tag": { "type": "string" } } }
                        ]
                    }
                ]
            },
            { "properties": { "id": { "ucp_request": "optional" } } }
        ]
    });
    assert!(matches!(
        resolve(
            &nested_relaxed_plus_outer_required,
            &ResolveOptions::new(Direction::Request, "create").strict(true)
        ),
        Err(ucp_schema::ResolveError::MonotonicityViolation { .. })
    ));

    // Property `type` assertions along a retained `$ref` wrapper chain apply
    // conjunctively (`integer` ∩ `["integer","string"]` = `integer`), so a
    // sibling `string` extension still triggers `TypeConflict`.
    let wrapped_prop_type_conflict = bundle(
        &json!({
            "type": "object",
            "required": ["id"],
            "allOf": [
                {
                    "properties": {
                        "id": {
                            "$ref": "id.json",
                            "type": ["integer", "string"]
                        }
                    }
                },
                { "properties": { "id": { "type": "string" } } }
            ]
        }),
        &[("id.json", json!({ "type": "integer" }))],
    );
    assert!(matches!(
        resolve(
            &wrapped_prop_type_conflict,
            &ResolveOptions::new(Direction::Request, "create")
        ),
        Err(ucp_schema::ResolveError::TypeConflict { .. })
    ));

    // Deep wrapper and multi-branch `allOf` chains with `required` scale
    // linearly/polynomially rather than O(2^d) (depth 30 gated at < 500ms).
    let start = std::time::Instant::now();
    let mut deep_protected = json!({
        "type": "object",
        "required": ["id"],
        "properties": { "id": { "type": "string", "ucp_request": "required" } }
    });
    let mut deep_mutated = json!({
        "type": "object",
        "required": ["keep"],
        "properties": {
            "keep": { "type": "string" },
            "drop": { "type": "string" }
        }
    });
    for i in 0..30 {
        deep_protected = json!({ "allOf": [deep_protected] });
        deep_mutated = json!({
            "allOf": [
                deep_mutated,
                { "properties": { format!("f{i}"): { "type": "string", "ucp_request": "omit" }, "drop": { "ucp_request": "omit" } } }
            ]
        });
    }
    let r_deep_protected = resolve(
        &deep_protected,
        &ResolveOptions::new(Direction::Request, "create"),
    )
    .unwrap();
    let r_deep_mutated = resolve(
        &deep_mutated,
        &ResolveOptions::new(Direction::Request, "create").strict(true),
    )
    .unwrap();
    // Wide repeated enclosing `required` arrays across depth 30 (128 fields) also scale linearly.
    let wide_names: Vec<String> = (0..128).map(|i| format!("id{i}")).collect();
    let wide_props: serde_json::Map<String, Value> = wide_names
        .iter()
        .map(|k| {
            (
                k.clone(),
                json!({"type": "string", "ucp_request": "optional"}),
            )
        })
        .collect();
    let mut deep_wide_required = json!({
        "type": "object",
        "required": wide_names,
        "properties": wide_props,
    });
    for _ in 0..30 {
        deep_wide_required = json!({
            "allOf": [deep_wide_required],
            "required": wide_names,
        });
    }
    let r_deep_wide = resolve(
        &deep_wide_required,
        &ResolveOptions::new(Direction::Request, "create"),
    )
    .unwrap();
    assert!(start.elapsed().as_millis() < 500);
    assert_eq!(r_deep_wide["required"], json!([]));
    assert!(validator(&r_deep_protected).is_valid(&json!({"id": "ok"})));
    assert!(!validator(&r_deep_protected).is_valid(&json!({})));
    assert!(validator(&r_deep_mutated).is_valid(&json!({"keep": "ok"})));
    assert!(!validator(&r_deep_mutated).is_valid(&json!({"keep": "ok", "drop": "no"})));

    // Explicit before/after differential control against the pre-rewrite binary
    // when supplied via UCP_LEGACY_BINARY.
    if let Some(binary) = std::env::var_os("UCP_LEGACY_BINARY") {
        let t = tempfile::tempdir().unwrap();
        let witness_schema = json!({
            "$defs": {
                "Base": {
                    "type": "object",
                    "properties": { "id": { "type": "string", "ucp_request": "omit" } }
                }
            },
            "$ref": "#/$defs/Base",
            "properties": { "name": { "type": "string" } },
            "required": ["id", "name"]
        });
        put(t.path(), "witness.json", &witness_schema);
        let old = std::process::Command::new(binary)
            .args([
                "resolve",
                "--request",
                "--op",
                "create",
                "--bundle",
                "--strict",
                "true",
            ])
            .arg(t.path().join("witness.json"))
            .output()
            .unwrap();
        assert!(old.status.success());
        let old_schema: Value = serde_json::from_slice(&old.stdout).unwrap();
        let old_validator = validator(&old_schema);
        assert!(
            !old_validator.is_valid(&json!({"name": "n"}))
                && !old_validator.is_valid(&json!({"name": "n", "id": "i"})),
            "legacy control must exhibit the strict wrapper+sibling contradiction"
        );
    }
}
