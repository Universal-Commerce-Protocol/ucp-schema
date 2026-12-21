use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, path::Path};
use ucp_schema::{
    compiler::{
        compile_activation, compile_independent_layers, discover_profile, Acquirer,
        AcquisitionPolicy, Activation,
    },
    Capability, Direction, ResolveOptions,
};
fn acquire(root: &Path, count: usize) -> (Acquirer, Activation) {
    let a = Acquirer::new(AcquisitionPolicy::new([root.into()], false).unwrap());
    let docs: Vec<_> = (0..count)
        .map(|i| {
            a.acquire(root.join(format!("{i}.json")).to_str().unwrap())
                .unwrap()
        })
        .collect();
    let capabilities: Vec<_> = docs
        .iter()
        .enumerate()
        .map(|(i, d)| Capability {
            name: if i == 0 {
                "dev.test.base".into()
            } else {
                format!("dev.test.e{i}")
            },
            version: "".into(),
            schema_url: d.logical_uri().into(),
            extends: if i == 0 {
                None
            } else {
                Some(vec!["dev.test.base".into()])
            },
        })
        .collect();
    let sources = capabilities
        .iter()
        .zip(&docs)
        .map(|(c, d)| (c.schema_url.clone(), d.clone()))
        .collect::<BTreeMap<_, _>>();
    (
        a,
        Activation::new(docs[0].clone(), capabilities, sources).unwrap(),
    )
}
fn write(root: &Path, i: usize, value: Value) {
    fs::write(
        root.join(format!("{i}.json")),
        serde_json::to_vec(&value).unwrap(),
    )
    .unwrap();
}
fn options() -> ResolveOptions {
    ResolveOptions::new(Direction::Request, "complete")
}
fn additive(root: &Path) -> (Acquirer, Activation) {
    write(
        root,
        0,
        json!({"name":"dev.test.base","type":"object","properties":{"id":{"type":"string"},"nested":{"type":"object","properties":{"country":{"type":"string"}},"required":["country"]}},"required":["id","nested"]}),
    );
    write(
        root,
        1,
        json!({"name":"dev.test.e1","$defs":{"dev.test.base":{"allOf":[{"$ref":"0.json"},{"type":"object","properties":{"token":{"type":"string"}},"required":["token"]}]}}}),
    );
    write(
        root,
        2,
        json!({"name":"dev.test.e2","$defs":{"dev.test.base":{"allOf":[{"$ref":"0.json"},{"type":"object","properties":{"nested":{"type":"object","properties":{"note":{"type":"string"}},"required":["note"]}},"required":["nested"]}]}}}),
    );
    acquire(root, 3)
}
#[test]
fn four_explicit_additive_contexts_match_hand_derived_witnesses() {
    let d = tempfile::tempdir().unwrap();
    let (a, act) = additive(d.path());
    let o = options();
    let mut layers = compile_independent_layers(&a, &act, &o).unwrap();
    // No contexts, including base-only, are implicitly certified by preparation.
    assert!(layers
        .certificate_for(&a, &act, &act.capabilities()[..1], &o)
        .is_err());
    for subset in [vec![0], vec![0, 1], vec![0, 2], vec![0, 1, 2]] {
        let caps: Vec<_> = subset
            .iter()
            .map(|i| act.capabilities()[*i].clone())
            .collect();
        let cert = layers.certify(&a, &act, &caps, &o).unwrap();
        assert_eq!(cert.layers().len(), subset.len());
        let exact = compile_activation(&a, &caps, "same nominal display", &o).unwrap();
        let validator = jsonschema::options()
            .with_draft(jsonschema::Draft::Draft202012)
            .should_validate_formats(true)
            .build(exact.schema().as_value())
            .unwrap();
        // Hand-derived, not an oracle inferred from the generated schemas:
        // id/country always required; token iff E1; string note iff E2.
        let cases = [
            (
                json!({"id":"i","nested":{"country":"CA","note":"n"},"token":"t","extra":42}),
                true,
            ),
            (
                json!({"nested":{"country":"CA","note":"n"},"token":"t"}),
                false,
            ),
            (json!({"id":"i","nested":{"note":"n"},"token":"t"}), false),
            (
                json!({"id":"i","nested":{"country":"CA","note":"n"}}),
                !subset.contains(&1),
            ),
            (
                json!({"id":"i","nested":{"country":"CA"},"token":"t"}),
                !subset.contains(&2),
            ),
            (
                json!({"id":"i","nested":{"country":"CA","note":9},"token":"t"}),
                !subset.contains(&2),
            ),
        ];
        for (payload, expected) in cases {
            assert_eq!(
                validator.is_valid(&payload),
                expected,
                "runtime {subset:?}: {payload}"
            );
            assert_eq!(
                cert.validate(&payload).is_ok(),
                expected,
                "layers {subset:?}: {payload}"
            );
        }
        assert!(layers.certificate_for(&a, &act, &caps, &o).is_ok());
    }
    let reverse = vec![
        act.capabilities()[0].clone(),
        act.capabilities()[2].clone(),
        act.capabilities()[1].clone(),
    ];
    assert!(layers.certificate_for(&a, &act, &reverse, &o).is_err());
    // Explicitly requested reverse order may be proved separately.
    layers.certify(&a, &act, &reverse, &o).unwrap();
}
#[test]
fn token_only_replacement_is_not_independent() {
    let d = tempfile::tempdir().unwrap();
    write(
        d.path(),
        0,
        json!({"name":"dev.test.base","type":"object","properties":{"x":{"type":"integer","ucp_request":{"complete":"optional"}}}}),
    );
    write(
        d.path(),
        1,
        json!({"name":"dev.test.e1","$defs":{"dev.test.base":{"type":"object","properties":{"token":{"type":"string"}},"required":["token"]}}}),
    );
    let (a, act) = acquire(d.path(), 2);
    let o = options();
    let exact = compile_activation(&a, act.capabilities(), "same nominal display", &o).unwrap();
    let witness = json!({"token":"t","x":"runtime allows this"});
    assert!(jsonschema::validator_for(exact.schema().as_value())
        .unwrap()
        .is_valid(&witness));
    let mut layers = compile_independent_layers(&a, &act, &o).unwrap();
    let base = layers
        .certify(&a, &act, &act.capabilities()[..1], &o)
        .unwrap();
    assert!(base.validate(&witness).is_err());
    // Mutation sentinel: removing ONLY the normal-form equality gate must fail
    // this assertion, even though all domain checks and compilation still pass.
    let rejection = layers
        .certify(&a, &act, act.capabilities(), &o)
        .err()
        .unwrap()
        .to_string();
    assert!(
        rejection.contains("structure/binding mismatch"),
        "{rejection}"
    );
    assert!(layers
        .certificate_for(&a, &act, act.capabilities(), &o)
        .is_err());
}
#[test]
fn exact_context_not_display_identity_or_a_forgeable_subset() {
    let d = tempfile::tempdir().unwrap();
    let (a, act) = additive(d.path());
    let o = options();
    let mut layers = compile_independent_layers(&a, &act, &o).unwrap();
    layers.certify(&a, &act, act.capabilities(), &o).unwrap();
    for changed in [
        ResolveOptions::new(Direction::Response, "complete"),
        ResolveOptions::new(Direction::Request, "read"),
        o.clone().strict(true),
        ResolveOptions {
            include_future: true,
            ..o.clone()
        },
        ResolveOptions {
            def_name: Some("other".into()),
            ..o.clone()
        },
        ResolveOptions {
            operation: "COMPLETE".into(),
            ..o.clone()
        },
    ] {
        assert!(layers
            .certificate_for(&a, &act, act.capabilities(), &changed)
            .is_err());
        assert!(layers
            .certify(&a, &act, act.capabilities(), &changed)
            .is_err());
    }
    for field in ["version", "url", "name", "extends"] {
        let mut forged = act.capabilities().to_vec();
        match field {
            "version" => forged[1].version = "2026-01-01".into(),
            "url" => forged[1].schema_url = forged[0].schema_url.clone(),
            "name" => forged[1].name = "dev.test.unknown".into(),
            _ => forged[1].extends = Some(vec!["dev.test.e2".into()]),
        }
        assert!(layers.certificate_for(&a, &act, &forged, &o).is_err());
    }
    assert!(layers
        .certificate_for(&a, &act, &act.capabilities()[..2], &o)
        .is_err());
    let mut reordered = act.capabilities().to_vec();
    reordered.swap(1, 2);
    let reordered_universe =
        Activation::new(act.root().clone(), reordered, act.sources().clone()).unwrap();
    assert!(layers
        .certificate_for(&a, &reordered_universe, act.capabilities(), &o)
        .is_err());
    // Frozen caches preserve old sources; freshly acquired changed source fails.
    write(
        d.path(),
        0,
        json!({"name":"dev.test.base","type":"object","required":["changed"]}),
    );
    let (fresh, changed) = acquire(d.path(), 3);
    assert!(layers
        .certificate_for(&fresh, &changed, act.capabilities(), &o)
        .is_err());
    assert!(layers
        .certificate_for(&a, &act, act.capabilities(), &o)
        .is_ok());
}
#[test]
fn conservative_domain_rejections_leave_exact_specialization_available() {
    for forbidden in [
        json!({"if":{"required":["x"]},"then":{"required":["y"]}}),
        json!({"anyOf":[{"type":"string"},{"type":"integer"}]}),
        json!({"oneOf":[{"type":"string"},{"type":"integer"}]}),
        json!({"not":{"type":"string"}}),
        json!({"type":"object","additionalProperties":false}),
        json!({"type":"object","unevaluatedProperties":false}),
        json!({"type":"object","minProperties":1}),
        json!({"type":"array","maxItems":2}),
        json!({"type":"array","contains":{"type":"string"}}),
        json!({"type":"object","unknownAssertion":true}),
        json!({"type":["string","integer"]}),
        json!({"type":"object","properties":{"next":{"$ref":"#"}}}),
        json!({"allOf":[{"type":"object"}],"required":["x"]}),
    ] {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), 0, forbidden.clone());
        let (a, act) = acquire(d.path(), 1);
        assert!(
            compile_activation(&a, act.capabilities(), "exact", &options()).is_ok(),
            "{forbidden}"
        );
        assert!(
            compile_independent_layers(&a, &act, &options()).is_err(),
            "{forbidden}"
        );
    }
    let d = tempfile::tempdir().unwrap();
    let (a, act) = additive(d.path());
    assert!(compile_independent_layers(&a, &act, &options().strict(true)).is_err());
    let mut capabilities = act.capabilities().to_vec();
    capabilities[2].extends = Some(vec!["dev.test.e1".into()]);
    let act = Activation::new(act.root().clone(), capabilities, act.sources().clone()).unwrap();
    assert!(compile_independent_layers(&a, &act, &options()).is_err());
}
#[test]
fn open_arrays_format_assertions_and_bound_helpers() {
    let d = tempfile::tempdir().unwrap();
    write(
        d.path(),
        0,
        json!({"name":"dev.test.base","type":"array","items":{"$ref":"helper.json"}}),
    );
    fs::write(
        d.path().join("helper.json"),
        serde_json::to_vec(&json!({"type":"string","format":"email"})).unwrap(),
    )
    .unwrap();
    let (a, act) = acquire(d.path(), 1);
    let o = options();
    let mut layers = compile_independent_layers(&a, &act, &o).unwrap();
    let cert = layers.certify(&a, &act, act.capabilities(), &o).unwrap();
    assert!(cert.validate(&json!(["buyer@example.com"])).is_ok());
    assert!(cert.validate(&json!(["not an email"])).is_err());
    // Dependency-only edit must invalidate lookup in a newly acquired context.
    fs::write(
        d.path().join("helper.json"),
        serde_json::to_vec(&json!({"type":"integer"})).unwrap(),
    )
    .unwrap();
    let (fresh, changed) = acquire(d.path(), 1);
    assert!(layers
        .certificate_for(&fresh, &changed, act.capabilities(), &o)
        .is_err());
    // Context lookup may acquire/check sources; the held handle never does.
    let cert = layers
        .certificate_for(&a, &act, act.capabilities(), &o)
        .unwrap();
    fs::remove_file(d.path().join("0.json")).unwrap();
    fs::remove_file(d.path().join("helper.json")).unwrap();
    assert!(cert.validate(&json!(["buyer@example.com"])).is_ok());
    assert!(cert.validate(&json!(["no"])).is_err());
}

#[test]
fn unused_raw_dependency_change_invalidates_receipt_not_bundle() {
    let d = tempfile::tempdir().unwrap();
    write(
        d.path(),
        0,
        json!({"name":"dev.test.base","type":"object","properties":{"x":{"$ref":"helper.json#/$defs/used"}}}),
    );
    let helper = d.path().join("helper.json");
    fs::write(
        &helper,
        serde_json::to_vec(
            &json!({"$defs":{"used":{"type":"string"},"unused":{"type":"integer"}}}),
        )
        .unwrap(),
    )
    .unwrap();
    let (a, act) = acquire(d.path(), 1);
    let o = options();
    let before = a.bundle(act.root()).unwrap();
    let mut layers = compile_independent_layers(&a, &act, &o).unwrap();
    layers.certify(&a, &act, act.capabilities(), &o).unwrap();
    fs::write(
        &helper,
        serde_json::to_vec(
            &json!({"$defs":{"used":{"type":"string"},"unused":{"type":"boolean"}}}),
        )
        .unwrap(),
    )
    .unwrap();
    let (fresh, changed) = acquire(d.path(), 1);
    assert_eq!(before, fresh.bundle(changed.root()).unwrap());
    let rejection = layers
        .certificate_for(&fresh, &changed, act.capabilities(), &o)
        .err()
        .expect("raw dependency edit must invalidate lookup")
        .to_string();
    assert!(rejection.contains("snapshot mismatch"), "{rejection}");
    assert!(layers
        .certify(&fresh, &changed, act.capabilities(), &o)
        .is_err());
    assert!(layers
        .certificate_for(&a, &act, act.capabilities(), &o)
        .is_ok());
    // Unrelated acquisitions must not become part of the scoped receipt.
    write(d.path(), 9, json!({"type":"boolean"}));
    a.acquire(d.path().join("9.json").to_str().unwrap())
        .unwrap();
    assert!(layers
        .certificate_for(&a, &act, act.capabilities(), &o)
        .is_ok());
}

#[test]
fn actual_omit_and_optional_contribution_order_are_checked() {
    let d = tempfile::tempdir().unwrap();
    write(
        d.path(),
        0,
        json!({"name":"dev.test.base","type":"object","properties":{"x":{"type":"integer"}}}),
    );
    for (i, annotation) in [(1, "optional"), (2, "omit")] {
        write(
            d.path(),
            i,
            json!({"name":format!("dev.test.e{i}"),"$defs":{"dev.test.base":{"allOf":[{"$ref":"0.json"},{"properties":{"x":{"ucp_request":annotation}}}]}}}),
        );
    }
    let (a, act) = acquire(d.path(), 3);
    let o = options();
    let mut layers = compile_independent_layers(&a, &act, &o).unwrap();
    let witness = json!({"x":"not an integer"});
    let base = layers
        .certify(&a, &act, &act.capabilities()[..1], &o)
        .unwrap();
    assert!(base.validate(&witness).is_err());
    for (indices, admits) in [
        (vec![0, 2], true),
        (vec![0, 1, 2], false),
        (vec![0, 2, 1], false),
    ] {
        let caps: Vec<_> = indices
            .iter()
            .map(|i| act.capabilities()[*i].clone())
            .collect();
        assert!(layers.certificate_for(&a, &act, &caps, &o).is_err());
        let exact = compile_activation(&a, &caps, "order witness", &o).unwrap();
        assert_eq!(
            jsonschema::validator_for(exact.schema().as_value())
                .unwrap()
                .is_valid(&witness),
            admits,
            "{indices:?}"
        );
        let result = layers.certify(&a, &act, &caps, &o);
        if admits {
            let rejection = result
                .err()
                .expect("omitted base assertion cannot be independent")
                .to_string();
            assert!(
                rejection.contains("structure/binding mismatch"),
                "{rejection}"
            );
        } else {
            assert!(result.unwrap().validate(&witness).is_err());
        }
        assert_eq!(layers.certificate_for(&a, &act, &caps, &o).is_ok(), !admits);
    }
    // Both orders preserve optional's integer assertion in this runtime, but
    // each required explicit issuance (lookup failed before each).
    let reverse = vec![
        act.capabilities()[0].clone(),
        act.capabilities()[2].clone(),
        act.capabilities()[1].clone(),
    ];
    assert!(layers.certificate_for(&a, &act, &reverse, &o).is_ok());
    let omit_only = vec![act.capabilities()[0].clone(), act.capabilities()[2].clone()];
    assert!(layers.certificate_for(&a, &act, &omit_only, &o).is_err());
    assert!(layers
        .certificate_for(&a, &act, act.capabilities(), &o)
        .is_ok());
}

#[test]
fn extension_sorting_before_base_and_repeat_certify_dedup() {
    let d = tempfile::tempdir().unwrap();
    fs::write(
        d.path().join("base.json"),
        serde_json::to_vec(&json!({
            "name": "dev.ucp.shopping.checkout",
            "type": "object",
            "properties": { "id": { "type": "string" } },
            "required": ["id"]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        d.path().join("ext.json"),
        serde_json::to_vec(&json!({
            "name": "com.acme.ext",
            "$defs": {
                "dev.ucp.shopping.checkout": {
                    "allOf": [
                        { "$ref": "base.json" },
                        { "type": "object", "properties": { "loyalty": { "type": "string" } }, "required": ["loyalty"] }
                    ]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        d.path().join("profile.json"),
        serde_json::to_vec(&json!({
            "ucp": {
                "capabilities": {
                    "com.acme.ext": [{ "version": "2026-01-01", "schema": "ext.json", "extends": ["dev.ucp.shopping.checkout"] }],
                    "dev.ucp.shopping.checkout": [{ "version": "2026-01-01", "schema": "base.json" }]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let a = Acquirer::new(AcquisitionPolicy::new([d.path().into()], false).unwrap());
    let discovered = discover_profile(&a, d.path().join("profile.json").to_str().unwrap()).unwrap();
    let o = options();
    let mut layers = compile_independent_layers(&a, &discovered[0], &o).unwrap();
    let p1 = layers
        .certify(&a, &discovered[0], discovered[0].capabilities(), &o)
        .unwrap() as *const _;
    let p2 = layers
        .certify(&a, &discovered[0], discovered[0].capabilities(), &o)
        .unwrap() as *const _;
    assert_eq!(p1, p2, "repeat certify must deduplicate");

    // Also test explicit `Activation::new` where extension precedes base in `capabilities`.
    let base_doc = a
        .acquire(d.path().join("base.json").to_str().unwrap())
        .unwrap();
    let ext_doc = a
        .acquire(d.path().join("ext.json").to_str().unwrap())
        .unwrap();
    let ext_cap = Capability {
        name: "com.acme.ext".into(),
        version: "2026-01-01".into(),
        schema_url: "ext.json".into(),
        extends: Some(vec!["dev.ucp.shopping.checkout".into()]),
    };
    let base_cap = Capability {
        name: "dev.ucp.shopping.checkout".into(),
        version: "2026-01-01".into(),
        schema_url: "base.json".into(),
        extends: None,
    };
    let ext_first = Activation::new(
        base_doc.clone(),
        vec![ext_cap.clone(), base_cap.clone()],
        BTreeMap::from([("ext.json".into(), ext_doc), ("base.json".into(), base_doc)]),
    )
    .unwrap();
    let mut ext_first_layers = compile_independent_layers(&a, &ext_first, &o).unwrap();
    let cert = ext_first_layers
        .certify(&a, &ext_first, &[base_cap.clone(), ext_cap.clone()], &o)
        .unwrap();
    assert!(cert
        .validate(&json!({"id": "1", "loyalty": "gold"}))
        .is_ok());
    assert!(cert.validate(&json!({"id": "1"})).is_err());

    //Dependency edit invalidates against a fresh Acquirer even on extension-first universe.
    fs::write(
        d.path().join("ext.json"),
        serde_json::to_vec(&json!({
            "name": "com.acme.ext",
            "$defs": {
                "dev.ucp.shopping.checkout": {
                    "allOf": [
                        { "$ref": "base.json" },
                        { "type": "object", "properties": { "loyalty": { "type": "integer" } }, "required": ["loyalty"] }
                    ]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let fresh_a = Acquirer::new(AcquisitionPolicy::new([d.path().into()], false).unwrap());
    let fresh_base = fresh_a
        .acquire(d.path().join("base.json").to_str().unwrap())
        .unwrap();
    let fresh_ext = fresh_a
        .acquire(d.path().join("ext.json").to_str().unwrap())
        .unwrap();
    let fresh_act = Activation::new(
        fresh_base.clone(),
        vec![ext_cap.clone(), base_cap.clone()],
        BTreeMap::from([
            ("ext.json".into(), fresh_ext),
            ("base.json".into(), fresh_base),
        ]),
    )
    .unwrap();
    assert!(ext_first_layers
        .certificate_for(&fresh_a, &fresh_act, &[base_cap, ext_cap], &o)
        .is_err());
}
