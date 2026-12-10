//! Whole-branch blockers: effective authority, view-key uniqueness and cached identities.
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, path::Path, process::Command};
use ucp_schema::{
    compiler::{
        compile_independent_layers, compile_layered_roots, compile_profile, Acquirer,
        AcquisitionPolicy, OperationKey,
    },
    mcp::{discover_profile, Activation},
    Capability, Direction, ResolveOptions,
};

fn save(root: &Path, file: &str, value: Value) {
    fs::write(root.join(file), serde_json::to_vec(&value).unwrap()).unwrap();
}
fn options() -> ResolveOptions {
    ResolveOptions::new(Direction::Request, "complete")
}
fn operation(name: &str, entry: &str) -> OperationKey {
    OperationKey {
        capability: name.into(),
        version: "2026-01-01".into(),
        entry: entry.into(),
        options: options(),
    }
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
        json!({"name":"dev.ucp.shopping.checkout","type":"string"}),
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
        let mut layers = compile_independent_layers(&a, &active[0], &options()).unwrap();
        layers
            .certify(&a, &active[0], active[0].capabilities(), &options())
            .unwrap();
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

fn colliding_profile(root: &Path) -> Value {
    let mut caps = serde_json::Map::new();
    for (i, (base, ext)) in [
        ("dev.test.b", "dev.test.e__dev.test.a"),
        ("dev.test.a__dev.test.b", "dev.test.e"),
    ]
    .iter()
    .enumerate()
    {
        let b = format!("base{i}.json");
        let e = format!("ext{i}.json");
        save(root, &b, json!({"name":base,"type":"object"}));
        save(
            root,
            &e,
            json!({"name":ext,"$defs":{*base:{"allOf":[{"$ref":b},{"properties":{"x":{"type":"string"}}}]}}}),
        );
        caps.insert((*base).into(), json!([{"version":"2026-01-01","schema":b}]));
        caps.insert(
            (*ext).into(),
            json!([{"version":"2026-01-01","schema":e,"extends":[base]}]),
        );
    }
    json!({"ucp":{"capabilities":caps}})
}
#[test]
fn ambiguous_layered_view_keys_fail_library_without_writes() {
    let d = tempfile::tempdir().unwrap();
    let p = colliding_profile(d.path());
    save(d.path(), "profile.json", p);
    let a = Acquirer::new(AcquisitionPolicy::new([d.path().into()], false).unwrap());
    let active = discover_profile(&a, d.path().join("profile.json").to_str().unwrap()).unwrap();
    let ops = [
        operation("dev.test.b", "First"),
        operation("dev.test.a__dev.test.b", "Second"),
    ];
    let dest = d.path().canonicalize().unwrap().join("output");
    let result = compile_layered_roots(&a, &active, &ops).and_then(|out| out.write(&dest));
    assert!(!dest.exists(), "collision caused output writes");
    let err = result
        .expect_err("ambiguous view key silently replaced singleton")
        .to_string();
    assert!(err.contains("duplicate layered view key"), "{err}");
}
#[test]
fn ambiguous_layered_view_keys_fail_cli_without_writes() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().canonicalize().unwrap();
    let input = root.join("input");
    fs::create_dir(&input).unwrap();
    let p = colliding_profile(&input);
    save(&input, "profile.json", p);
    let dest = root.join("output");
    let out = Command::new(env!("CARGO_BIN_EXE_ucp-schema"))
        .current_dir(&root)
        .args(["generate-types", "--layered", "--profile"])
        .arg(input.join("profile.json"))
        .args([
            "--op",
            "complete",
            "--request",
            "--entry",
            "Complete",
            "--out-dir",
        ])
        .arg(&dest)
        .output()
        .unwrap();
    assert!(!dest.exists(), "collision caused CLI output writes");
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("duplicate layered view key"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
