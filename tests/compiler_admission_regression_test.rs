//! Foundation admission and cache-identity regressions for `compiler`.
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, path::Path};
use ucp_schema::{
    compiler::{compile_profile, discover_profile, Acquirer, AcquisitionPolicy, Activation},
    Capability, Direction, ResolveOptions,
};

fn save(root: &Path, file: &str, value: Value) {
    fs::write(root.join(file), serde_json::to_vec(&value).unwrap()).unwrap();
}
fn options() -> ResolveOptions {
    ResolveOptions::new(Direction::Request, "complete")
}
fn profile(name: &str, schema: &str) -> Value {
    json!({"ucp":{"capabilities":{name:[{"version":"2026-01-01","schema":schema}]}}})
}
fn mirrored(root: &Path, origin: &str) -> Acquirer {
    Acquirer::new(
        AcquisitionPolicy::new([root.into()], false)
            .unwrap()
            .with_mirror(origin, root)
            .unwrap(),
    )
}
fn namespace_error<T>(result: Result<T, ucp_schema::compiler::LinkError>) {
    let err = result
        .err()
        .expect("namespace violation was admitted")
        .to_string();
    assert!(err.contains("not namespaced under host"), "{err}");
}

#[test]
fn relative_and_absolute_foreign_http_capabilities_are_equally_denied() {
    let d = tempfile::tempdir().unwrap();
    save(
        d.path(),
        "cap.json",
        json!({"name":"dev.ucp.shopping.checkout","type":"string"}),
    );
    for schema in ["cap.json", "https://attacker.invalid/cap.json"] {
        save(
            d.path(),
            "profile.json",
            profile("dev.ucp.shopping.checkout", schema),
        );
        let a = mirrored(d.path(), "https://attacker.invalid/");
        namespace_error(compile_profile(
            &a,
            "https://attacker.invalid/profile.json",
            "exact",
            &options(),
        ));
        namespace_error(discover_profile(
            &a,
            "https://attacker.invalid/profile.json",
        ));
    }
}

#[test]
fn admission_precedes_any_mirrored_child_read() {
    let d = tempfile::tempdir().unwrap();
    // No child exists: an acquisition error would prove admission happened too late.
    save(
        d.path(),
        "profile.json",
        profile("dev.ucp.shopping.checkout", "missing.json"),
    );
    let a = mirrored(d.path(), "https://attacker.invalid/");
    namespace_error(compile_profile(
        &a,
        "https://attacker.invalid/profile.json",
        "exact",
        &options(),
    ));
    namespace_error(discover_profile(
        &a,
        "https://attacker.invalid/profile.json",
    ));
}

#[test]
#[cfg(feature = "remote")]
fn http_profile_namespace_failure_never_requests_child() {
    let mut server = mockito::Server::new();
    let parent = server
        .mock("GET", "/profile.json")
        .with_body(profile("dev.ucp.shopping.checkout", "cap.json").to_string())
        .expect(2)
        .create();
    let child = server
        .mock("GET", "/cap.json")
        .with_body(json!({"type":"string"}).to_string())
        .expect(0)
        .create();
    for discover in [false, true] {
        let a = Acquirer::new(AcquisitionPolicy::new([], true).unwrap());
        let uri = format!("{}/profile.json", server.url());
        let err = if discover {
            discover_profile(&a, &uri).err()
        } else {
            compile_profile(&a, &uri, "exact", &options()).err()
        }
        .expect("HTTP namespace admitted")
        .to_string();
        assert!(err.contains("must use https"), "{err}");
    }
    parent.assert();
    child.assert();
}

#[test]
#[cfg(not(feature = "remote"))]
fn nonremote_build_rejects_network_even_when_policy_opts_in() {
    let mut server = mockito::Server::new();
    let no_request = server
        .mock("GET", "/profile.json")
        .with_body(profile("dev.ucp.shopping.checkout", "cap.json").to_string())
        .expect(0)
        .create();
    let a = Acquirer::new(AcquisitionPolicy::new([], true).unwrap());
    assert!(a
        .acquire(&format!("{}/profile.json", server.url()))
        .is_err());
    no_request.assert();
}

#[test]
fn all_effective_declarations_are_admitted_before_any_child_read() {
    let d = tempfile::tempdir().unwrap();
    // The valid declaration sorts first, but its missing child must not be read.
    save(
        d.path(),
        "profile.json",
        json!({"ucp":{"capabilities":{
            "com.example.valid":[{"version":"2026-01-01","schema":"missing.json"}],
            "dev.ucp.shopping.checkout":[{"version":"2026-01-01","schema":"cap.json"}]
        }}}),
    );
    let a = mirrored(d.path(), "https://example.com/");
    namespace_error(compile_profile(
        &a,
        "https://example.com/profile.json",
        "exact",
        &options(),
    ));
    namespace_error(discover_profile(&a, "https://example.com/profile.json"));
}

#[test]
fn valid_relative_http_and_user_selected_local_sources_still_work() {
    let d = tempfile::tempdir().unwrap();
    save(
        d.path(),
        "cap.json",
        json!({"name":"dev.ucp.shopping.checkout","type":"object"}),
    );
    save(
        d.path(),
        "profile.json",
        profile("dev.ucp.shopping.checkout", "cap.json"),
    );
    for source in [
        "https://ucp.dev/profile.json".to_owned(),
        d.path().join("profile.json").to_str().unwrap().to_owned(),
    ] {
        let a = mirrored(d.path(), "https://ucp.dev/");
        compile_profile(&a, &source, "exact", &options()).unwrap();
        let active = discover_profile(&a, &source).unwrap();
        assert_eq!(active.len(), 1);
    }
}

#[test]
fn activation_constructor_rejects_laundered_effective_origin() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    save(
        root,
        "cap.json",
        json!({"name":"dev.ucp.shopping.checkout","type":"string"}),
    );
    let a = mirrored(root, "https://attacker.invalid/");
    let doc = a.acquire("https://attacker.invalid/cap.json").unwrap();
    let cap = Capability {
        name: "dev.ucp.shopping.checkout".into(),
        version: "2026-01-01".into(),
        schema_url: "cap.json".into(),
        extends: None,
    };
    namespace_error(Activation::new(
        doc.clone(),
        vec![cap.clone()],
        BTreeMap::from([(cap.schema_url, doc)]),
    ));
}

#[test]
fn activation_constructor_proves_source_metadata_and_base_ownership() {
    let d = tempfile::tempdir().unwrap();
    save(d.path(), "base.json", json!({"name":"dev.test.base"}));
    save(d.path(), "other.json", json!({"name":"dev.test.other"}));
    let a = Acquirer::new(AcquisitionPolicy::new([d.path().into()], false).unwrap());
    let base = a
        .acquire(d.path().join("base.json").to_str().unwrap())
        .unwrap();
    let other = a
        .acquire(d.path().join("other.json").to_str().unwrap())
        .unwrap();
    let cap = Capability {
        name: "dev.test.base".into(),
        version: "".into(),
        schema_url: "base.json".into(),
        extends: None,
    };
    let sources = BTreeMap::from([(cap.schema_url.clone(), base.clone())]);
    assert!(Activation::new(base.clone(), vec![cap.clone()], sources.clone()).is_ok());
    assert!(Activation::new(base.clone(), vec![cap.clone()], BTreeMap::new()).is_err());
    assert!(Activation::new(
        base.clone(),
        vec![cap.clone(), cap.clone()],
        sources.clone()
    )
    .is_err());
    assert!(Activation::new(other.clone(), vec![cap.clone()], sources).is_err());
    assert!(Activation::new(
        other.clone(),
        vec![cap.clone()],
        BTreeMap::from([(cap.schema_url, other)])
    )
    .is_err());
}

#[test]
fn cached_relative_identity_conflict_is_rejected_in_both_orders() {
    let d = tempfile::tempdir().unwrap();
    save(
        d.path(),
        "root.json",
        json!({"$id":"child.json","type":"string"}),
    );
    save(
        d.path(),
        "other.json",
        json!({"$id":"https://b.test/child.json","type":"integer"}),
    );
    for alias_first in [false, true] {
        let a = Acquirer::new(
            AcquisitionPolicy::new([d.path().into()], false)
                .unwrap()
                .with_mirror("https://a.test/", d.path())
                .unwrap()
                .with_mirror("https://b.test/", d.path())
                .unwrap(),
        );
        a.acquire("https://a.test/root.json").unwrap();
        let alias = "https://b.test/root.json";
        let other = d.path().join("other.json");
        let other = other.to_str().unwrap();
        let (first, second) = if alias_first {
            (alias, other)
        } else {
            (other, alias)
        };
        a.acquire(first).unwrap();
        let err = a
            .acquire(second)
            .expect_err("cached logical context failed to register identity")
            .to_string();
        assert!(
            err.contains("distinct sources claim logical identity https://b.test/child.json"),
            "{err}"
        );
    }
}

#[test]
fn cached_physical_alias_without_identity_conflict_is_accepted() {
    let d = tempfile::tempdir().unwrap();
    save(
        d.path(),
        "root.json",
        json!({"$id":"child.json","type":"string"}),
    );
    let a = Acquirer::new(
        AcquisitionPolicy::new([d.path().into()], false)
            .unwrap()
            .with_mirror("https://a.test/", d.path())
            .unwrap()
            .with_mirror("https://b.test/", d.path())
            .unwrap(),
    );
    let first = a.acquire("https://a.test/root.json").unwrap();
    // A cache hit must not reread physical content.
    save(d.path(), "root.json", json!({"type":"integer"}));
    let second = a.acquire("https://b.test/root.json").unwrap();
    assert!(first.same_resource(&second));
    assert_eq!(first.value(), second.value());
    assert_ne!(first.logical_uri(), second.logical_uri());
}

#[test]
fn acquisition_root_identity_uses_shared_fragment_free_uri_semantics() {
    let d = tempfile::tempdir().unwrap();
    save(
        d.path(),
        "root.json",
        json!({"$id":"nested/../child.json","type":"string"}),
    );
    save(
        d.path(),
        "other.json",
        json!({"$id":"https://b.test/child.json#","type":"integer"}),
    );
    let a = Acquirer::new(
        AcquisitionPolicy::new([d.path().into()], false)
            .unwrap()
            .with_mirror("https://a.test/", d.path())
            .unwrap()
            .with_mirror("https://b.test/", d.path())
            .unwrap(),
    );
    a.acquire("https://a.test/root.json").unwrap();
    a.acquire("https://b.test/root.json").unwrap();
    let err = a
        .acquire(d.path().join("other.json").to_str().unwrap())
        .expect_err("identity claim lost fragment-free semantics")
        .to_string();
    assert!(
        err.contains("distinct sources claim logical identity https://b.test/child.json"),
        "{err}"
    );
}

#[test]
fn uppercase_schemes_and_forged_file_sources_are_rejected() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().canonicalize().unwrap();
    save(
        &root,
        "checkout.json",
        json!({"name": "dev.ucp.shopping.checkout", "type": "object"}),
    );

    // 1. Uppercase / leading-whitespace / non-hierarchical HTTP URLs cannot bypass authority checks.
    let a = Acquirer::new(AcquisitionPolicy::new([root.clone()], false).unwrap());
    for forged_url in [
        "HTTPS://evil.example/checkout.json",
        "  HTTP://evil.example/checkout.json",
        "https:evil.example/checkout.json",
    ] {
        let caps = vec![ucp_schema::Capability {
            name: "dev.ucp.shopping.checkout".into(),
            version: "2026-01-01".into(),
            schema_url: forged_url.into(),
            extends: None,
        }];
        assert!(
            ucp_schema::compiler::compile_activation(
                &a,
                &caps,
                "forged",
                &ucp_schema::ResolveOptions::new(ucp_schema::Direction::Request, "create"),
            )
            .is_err(),
            "forged URL {forged_url} bypassed compile_activation"
        );
        if forged_url.contains("://") {
            assert!(
                ucp_schema::verify_bindings(&json!({
                    "ucp": {
                        "capabilities": {
                            "dev.ucp.shopping.checkout": [{ "version": "2026-01-01", "schema": forged_url }]
                        }
                    }
                }))
                .is_err(),
                "forged URL {forged_url} bypassed verify_bindings"
            );
        }
    }

    // 2. `Activation::new` rejects pairing an HTTPS `schema_url` with a local `file:` AcquiredDocument.
    let local_doc = a
        .acquire(root.join("checkout.json").to_str().unwrap())
        .unwrap();
    let https_url = "https://ucp.dev/schemas/shopping/checkout.json".to_string();
    let forged_activation = ucp_schema::compiler::Activation::new(
        local_doc.clone(),
        vec![ucp_schema::Capability {
            name: "dev.ucp.shopping.checkout".into(),
            version: "2026-01-01".into(),
            schema_url: https_url.clone(),
            extends: None,
        }],
        BTreeMap::from([(https_url, local_doc)]),
    );
    assert!(
        forged_activation.is_err(),
        "HTTPS schema_url must never bind to a file: AcquiredDocument"
    );
}
