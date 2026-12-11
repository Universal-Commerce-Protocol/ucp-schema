use serde_json::{json, Value};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};
use ucp_schema::{
    compiler::*, compose_schema_with_loader, resolve, select_operation_schema, Capability,
    Direction, ResolveOptions,
};

fn put(root: &Path, name: &str, value: Value) -> String {
    let path = root.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, value.to_string()).unwrap();
    path.to_str().unwrap().to_owned()
}
fn reader(root: &Path) -> Acquirer {
    Acquirer::new(AcquisitionPolicy::new([root.to_owned()], false).unwrap())
}
fn cap(name: &str, source: String, parent: Option<&str>) -> Capability {
    Capability {
        name: name.into(),
        schema_url: source,
        version: "2026-01-11".into(),
        extends: parent.map(|p| vec![p.into()]),
    }
}
fn opts() -> ResolveOptions {
    ResolveOptions::new(Direction::Request, "create")
}
struct Deny(Arc<AtomicUsize>);
impl jsonschema::Retrieve for Deny {
    fn retrieve(
        &self,
        _: &jsonschema::Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err("denied".into())
    }
}
fn validator(schema: &Value) -> jsonschema::Validator {
    let count = Arc::new(AtomicUsize::new(0));
    let v = jsonschema::options()
        .should_validate_formats(true)
        .with_retriever(Deny(count.clone()))
        .build(schema)
        .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 0);
    v
}

#[test]
fn f13_compose_before_resolve_cross_branch_optional_integer_omit() {
    let t = tempfile::tempdir().unwrap();
    let base = put(
        t.path(),
        "base.json",
        json!({"type":"object","properties":{"x":{"type":"integer"}}}),
    );
    let ext = put(
        t.path(),
        "ext.json",
        json!({"$defs":{"dev.test.base":{"allOf":[{"$ref":"base.json"},{"properties":{"x":{"ucp_request":"omit"}}}]}}}),
    );
    let caps = vec![
        cap("dev.test.base", base.clone(), None),
        cap("dev.test.ext", ext, Some("dev.test.base")),
    ];
    let r = reader(t.path());
    let composed =
        compose_schema_with_loader(&caps, |s| Ok(r.bundle(&r.acquire(s).unwrap()).unwrap()))
            .unwrap();
    assert!(
        composed["allOf"][0]["allOf"].is_array(),
        "stage witness: {composed}"
    );
    let runtime = select_operation_schema(&resolve(&composed, &opts()).unwrap(), &opts()).unwrap();
    let exact = compile_activation(&r, &caps, "base.create", &opts()).unwrap();
    let witness = json!({"x":"not-an-integer"});
    assert!(validator(&runtime).is_valid(&witness));
    assert!(validator(exact.schema().as_value()).is_valid(&witness));
    let independently_resolved = compile_operation(
        "base",
        &r.bundle(&r.acquire(&base).unwrap()).unwrap(),
        &opts(),
    )
    .unwrap();
    assert!(!validator(independently_resolved.schema().as_value()).is_valid(&witness));
    assert_eq!(exact.identity(), "base.create");
    assert_eq!(exact.options().operation, "create");
}

#[test]
fn f17_exact_not_dto_patterns_contains_and_closed_objects() {
    let schema = json!({"type":"object","properties":{
        "at":{"type":"string","format":"date-time","pattern":"Z$"},
        "xs":{"type":"array","contains":{"const":7}}
    },"required":["at","xs"],"additionalProperties":false});
    let exact = compile_operation("custom", &schema, &opts()).unwrap();
    let v = validator(exact.schema().as_value());
    assert!(v.is_valid(&json!({"at":"2026-01-01T00:00:00Z","xs":[7]})));
    for payload in [
        json!({"at":"2026-01-01T00:00:00+00:00","xs":[7]}),
        json!({"at":"2026-01-01T00:00:00Z","xs":[8]}),
        json!({"at":"2026-01-01T00:00:00Z","xs":[7],"extra":1}),
    ] {
        assert!(!v.is_valid(&payload));
    }
}

#[test]
fn f12_container_arbitrary_operation_and_explicit_selection() {
    let schema = json!({"$defs":{"lookup_request":{"type":"object","properties":{"id":{"type":"integer"}},"required":["id"]},"search_request":{"type":"object","required":["q"]}}});
    let options = ResolveOptions::new(Direction::Request, "lookup");
    let exact = compile_operation("lookup", &schema, &options).unwrap();
    let v = validator(exact.schema().as_value());
    assert!(v.is_valid(&json!({"id":1})));
    assert!(!v.is_valid(&json!({"q":"s"})));
    assert!(compile_operation("unknown", &schema, &opts()).is_err());
    let mut explicit = opts();
    explicit.def_name = Some("lookup_request".into());
    assert!(compile_operation("explicit", &schema, &explicit).is_ok());
}

#[test]
fn f13_strict_closure_after_composition_and_activation_errors_before_io() {
    let t = tempfile::tempdir().unwrap();
    let base = put(
        t.path(),
        "base.json",
        json!({"type":"object","properties":{"x":{"type":"integer"}}}),
    );
    let ext = put(
        t.path(),
        "ext.json",
        json!({"$defs":{"dev.test.base":{"allOf":[{"$ref":"base.json"},{"properties":{"y":{"type":"integer"}}}]}}}),
    );
    let caps = vec![
        cap("dev.test.base", base, None),
        cap("dev.test.ext", ext, Some("dev.test.base")),
    ];
    let mut options = opts();
    options.strict = true;
    let exact = compile_activation(&reader(t.path()), &caps, "strict", &options).unwrap();
    let v = validator(exact.schema().as_value());
    assert!(v.is_valid(&json!({"x":1,"y":2})));
    assert!(!v.is_valid(&json!({"x":1,"y":2,"z":3})));
    let orphan = vec![
        caps[0].clone(),
        cap("dev.test.orphan", "missing".into(), Some("unknown")),
    ];
    let mut calls = 0;
    let err = compose_schema_with_loader(&orphan, |_| {
        calls += 1;
        unreachable!()
    })
    .unwrap_err();
    assert_eq!(calls, 0);
    assert!(err.to_string().contains("root"));
    let authority = vec![cap(
        "dev.test.base",
        "https://evil.test/base.json".into(),
        None,
    )];
    assert!(compose_schema_with_loader(&authority, |_| {
        calls += 1;
        unreachable!()
    })
    .is_err());
    assert_eq!(calls, 0);
}

#[test]
fn f01_profile_service_cache_aliases_and_duplicate_claims() {
    let t = tempfile::tempdir().unwrap();
    let base = put(
        t.path(),
        "base.json",
        json!({"$id":"https://test.dev/base.json","type":"integer"}),
    );
    let profile = put(
        t.path(),
        "profile.json",
        json!({"ucp":{"capabilities":{"dev.test.base":[{"schema":base,"version":"2026-01-11"}]}}}),
    );
    let service = put(
        t.path(),
        "services/rpc.json",
        json!({"openrpc":"1.3.2","methods":[]}),
    );
    let r = reader(t.path());
    let acquired = r.acquire(&profile).unwrap();
    assert!(acquired.logical_uri().starts_with("file:"));
    std::fs::write(&profile, "not JSON anymore").unwrap();
    let exact = compile_profile(&r, &profile, "cached-profile", &opts()).unwrap();
    assert!(validator(exact.schema().as_value()).is_valid(&json!(7)));
    assert_eq!(r.acquire(&service).unwrap().value()["openrpc"], "1.3.2");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&base, t.path().join("alias.json")).unwrap();
        assert_eq!(
            r.acquire(&base).unwrap().value(),
            r.acquire(t.path().join("alias.json").to_str().unwrap())
                .unwrap()
                .value()
        );
    }
    let duplicate = put(
        t.path(),
        "duplicate.json",
        json!({"$id":"https://test.dev/base.json","type":"integer"}),
    );
    assert!(r
        .acquire(&duplicate)
        .unwrap_err()
        .to_string()
        .contains("distinct sources"));
}

#[test]
fn profile_derived_capabilities_do_not_gain_file_authority() {
    let t = tempfile::tempdir().unwrap();
    let local = put(t.path(), "local.json", json!({"type":"integer"}));
    let file_uri = url::Url::from_file_path(&local).unwrap().to_string();
    for remote in [false, true] {
        for source in [&local, &file_uri] {
            put(
                t.path(),
                "profile.json",
                json!({"ucp":{"capabilities":{"dev.test.base":[{"schema":source,"version":"2026-01-11"}]}}}),
            );
            let r = Acquirer::new(
                AcquisitionPolicy::new([t.path().to_owned()], remote)
                    .unwrap()
                    .with_mirror("https://test.dev/profiles", t.path())
                    .unwrap(),
            );
            // Cached and in-root is not permission for an HTTP profile to read it.
            r.acquire(&local).unwrap();
            let result = compile_profile(
                &r,
                "https://test.dev/profiles/profile.json",
                "untrusted-profile",
                &opts(),
            );
            assert!(
                result.is_err(),
                "HTTP profile admitted local capability {source}: {result:?}"
            );
            assert!(result.unwrap_err().to_string().contains("access denied"));
        }
    }
}

#[test]
fn profile_derived_relative_capabilities_use_profile_base() {
    let t = tempfile::tempdir().unwrap();
    let local = put(
        t.path(),
        "profiles/profile.json",
        json!({"ucp":{"capabilities":{"dev.test.base":[{"schema":"cap.json","version":"2026-01-11"}]}}}),
    );
    put(t.path(), "profiles/cap.json", json!({"type":"integer"}));
    for source in [local.as_str(), "https://test.dev/profiles/profile.json"] {
        let r = Acquirer::new(
            AcquisitionPolicy::new([t.path().to_owned()], false)
                .unwrap()
                .with_mirror("https://test.dev/", t.path())
                .unwrap(),
        );
        let exact = compile_profile(&r, source, "relative-profile", &opts()).unwrap();
        let v = validator(exact.schema().as_value());
        assert!(v.is_valid(&json!(1)));
        assert!(!v.is_valid(&json!("s")));
    }
}

#[test]
#[cfg(feature = "remote")]
fn profile_derived_http_capabilities_do_not_gain_file_authority() {
    let t = tempfile::tempdir().unwrap();
    let local = put(t.path(), "local.json", json!({"type":"integer"}));
    let file_uri = url::Url::from_file_path(&local).unwrap().to_string();
    let mut server = mockito::Server::new();
    for source in [&local, &file_uri] {
        let profile = json!({"ucp":{"capabilities":{"dev.test.base":[{"schema":source,"version":"2026-01-11"}]}}});
        let mock = server
            .mock("GET", "/profile.json")
            .with_body(profile.to_string())
            .create();
        let r = Acquirer::new(AcquisitionPolicy::new([t.path().to_owned()], true).unwrap());
        let result = compile_profile(
            &r,
            &format!("{}/profile.json", server.url()),
            "http-profile",
            &opts(),
        );
        assert!(
            result.is_err(),
            "HTTP profile admitted local capability {source}: {result:?}"
        );
        mock.assert();
    }
}

#[test]
fn f01_local_relative_absolute_and_mapped_ids_have_same_verdicts() {
    let t = tempfile::tempdir_in(".").unwrap();
    let absolute = t.path().canonicalize().unwrap();
    let source = put(
        t.path(),
        "base.json",
        json!({"$id":"https://test.dev/schemas/base.json","type":"object","properties":{"x":{"$ref":"types.json"}}}),
    );
    put(t.path(), "types.json", json!({"type":"integer"}));
    let policy = AcquisitionPolicy::new([absolute.clone()], false)
        .unwrap()
        .with_mirror("https://test.dev/schemas", &absolute)
        .unwrap();
    let r = Acquirer::new(policy);
    for source in [
        source,
        absolute.join("base.json").to_str().unwrap().to_owned(),
        "https://test.dev/schemas/base.json".into(),
    ] {
        let exact =
            compile_activation(&r, &[cap("dev.test.base", source, None)], "base", &opts()).unwrap();
        let v = validator(exact.schema().as_value());
        assert!(v.is_valid(&json!({"x":1})));
        assert!(!v.is_valid(&json!({"x":"s"})));
    }
}

#[test]
fn f12_fixture_corpus_runtime_differential() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/compose");
    let policy = AcquisitionPolicy::new([root.clone()], false)
        .unwrap()
        .with_mirror("https://ucp.dev/", &root)
        .unwrap();
    let r = Acquirer::new(policy);
    let profile = root.join("response_with_extensions.json");
    let profile_value = r.acquire(profile.to_str().unwrap()).unwrap();
    let caps = ucp_schema::capabilities_from_profile(profile_value.value()).unwrap();
    let config = ucp_schema::SchemaBaseConfig {
        local_base: Some(&root),
        remote_base: Some("https://ucp.dev"),
    };
    let composed = ucp_schema::compose_schema(&caps, &config).unwrap();
    for direction in [Direction::Request, Direction::Response] {
        for strict in [false, true] {
            let mut options = ResolveOptions::new(direction, "create");
            options.strict = strict;
            let runtime =
                select_operation_schema(&resolve(&composed, &options).unwrap(), &options).unwrap();
            let exact = compile_profile(&r, profile.to_str().unwrap(), "corpus", &options).unwrap();
            let oracle = validator(&runtime);
            let compiled = validator(exact.schema().as_value());
            for payload in [
                profile_value.value().clone(),
                json!({}),
                json!(null),
                json!({"line_items":[{"sku":"ABC","quantity":1}]}),
            ] {
                assert_eq!(
                    oracle.is_valid(&payload),
                    compiled.is_valid(&payload),
                    "{direction:?} strict={strict}: {payload}"
                );
            }
        }
    }
}

#[test]
#[ignore = "set UCP_COMPILER_CORPUS to a real source directory and run explicitly"]
fn real_corpus_checkout_runtime_differential() {
    let root = std::path::PathBuf::from(
        std::env::var_os("UCP_COMPILER_CORPUS").expect("UCP_COMPILER_CORPUS"),
    );
    let policy = AcquisitionPolicy::new([root.clone()], false)
        .unwrap()
        .with_mirror("https://ucp.dev/", &root)
        .unwrap();
    let r = Acquirer::new(policy);
    let caps = vec![cap(
        "dev.ucp.shopping.checkout",
        "https://ucp.dev/schemas/shopping/checkout.json".into(),
        None,
    )];
    let config = ucp_schema::SchemaBaseConfig {
        local_base: Some(&root),
        remote_base: Some("https://ucp.dev"),
    };
    let composed = ucp_schema::compose_schema(&caps, &config).unwrap();
    for direction in [Direction::Request, Direction::Response] {
        for operation in ["create", "read", "complete"] {
            for strict in [false, true] {
                let mut options = ResolveOptions::new(direction, operation);
                options.strict = strict;
                let runtime =
                    select_operation_schema(&resolve(&composed, &options).unwrap(), &options)
                        .unwrap();
                let exact = compile_activation(&r, &caps, "real-checkout", &options).unwrap_or_else(|error| {
                fn find_ids(value: &Value, path: &str, ids: &mut std::collections::BTreeMap<String, Vec<String>>) {
                    match value {
                        Value::Object(map) => {
                            if let Some(id) = map.get("$id").and_then(Value::as_str) { ids.entry(id.into()).or_default().push(path.into()); }
                            for (key, child) in map { find_ids(child, &format!("{path}/{key}"), ids); }
                        }
                        Value::Array(values) => for (index, child) in values.iter().enumerate() { find_ids(child, &format!("{path}/{index}"), ids); },
                        _ => {}
                    }
                }
                let mut ids = std::collections::BTreeMap::new();
                find_ids(&runtime, "", &mut ids);
                let duplicates = ids.into_iter().filter(|(_, paths)| paths.len() > 1).collect::<Vec<_>>();
                panic!("{direction:?}/{operation}: {error}; duplicate IDs in runtime target: {duplicates:#?}")
            });
                let oracle = validator(&runtime);
                let compiled = validator(exact.schema().as_value());
                // Hand-derived from checkout.json: create may use cart_id;
                // read retains required line_items; complete requires payment.
                // Keep a positive per variant so strict checks are not vacuous.
                let positive = match direction {
                    Direction::Request => match operation {
                        "create" => json!({"cart_id":"cart_1"}),
                        "read" => json!({"line_items":[]}),
                        "complete" => json!({"payment":{}}),
                        _ => unreachable!(),
                    },
                    Direction::Response => serde_json::from_str(include_str!(
                        "../fixtures/valid/valid-checkout-response.json"
                    ))
                    .unwrap(),
                };
                assert!(oracle.is_valid(&positive), "hand-derived positive rejected: {direction:?}/{operation} strict={strict}: {:?}", oracle.iter_errors(&positive).map(|e|e.to_string()).collect::<Vec<_>>());
                assert!(compiled.is_valid(&positive));
                let payloads = [
                    positive,
                    json!({}),
                    json!(null),
                    serde_json::from_str(include_str!(
                        "../fixtures/valid/valid-checkout-create.json"
                    ))
                    .unwrap(),
                    serde_json::from_str(include_str!(
                        "../fixtures/valid/valid-checkout-response.json"
                    ))
                    .unwrap(),
                ];
                let cases: Vec<_> = payloads
                    .into_iter()
                    .map(|payload| {
                        let expected = oracle.is_valid(&payload);
                        assert_eq!(
                            expected,
                            compiled.is_valid(&payload),
                            "{direction:?}/{operation} strict={strict}: {payload}"
                        );
                        (payload, expected)
                    })
                    .collect();
                if let Some(dir) = std::env::var_os("UCP_RUNTIME_EVIDENCE") {
                    let dir = std::path::PathBuf::from(dir);
                    std::fs::create_dir_all(&dir).unwrap();
                    let name = format!("corpus-{direction:?}-{operation}-strict-{strict}");
                    std::fs::write(
                        dir.join(format!("{name}.json")),
                        json!({
                            "name":name,"source":runtime,"base":"https://boundary.test/corpus.json",
                            "resources":[],"output":exact.schema().as_value(),"cases":cases
                        })
                        .to_string(),
                    )
                    .unwrap();
                }
                eprintln!(
                    "real checkout {direction:?}/{operation} strict={strict}: {} witnesses agree",
                    cases.len()
                );
            }
        }
    }
}

#[test]
fn f19_mirror_origin_prefix_normalization_and_denial_no_fallback() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("mirror");
    std::fs::create_dir(&root).unwrap();
    put(&root, "ok.json", json!({"type":"integer"}));
    put(t.path(), "secret.json", json!({"type":"string"}));
    let p = AcquisitionPolicy::new([root.clone()], true)
        .unwrap()
        .with_mirror("https://test.dev/draft/schemas", &root)
        .unwrap();
    assert!(matches!(
        p.map_url(&url::Url::parse("https://test.dev/draft/schemas/ok.json").unwrap()),
        Mapping::Local(_)
    ));
    for url in [
        "https://test.dev/draft/schemas-evil/ok.json",
        "https://test.dev/draft/schemas/../../secret.json",
        "https://test.dev/draft/schemas/%2e%2e/secret.json",
        "https://test.dev/draft/schemas/a%2f..%2f..%2fsecret.json",
    ] {
        assert!(
            matches!(
                p.map_url(&url::Url::parse(url).unwrap()),
                Mapping::AccessDenied(_)
            ),
            "{url}"
        );
    }
    assert_eq!(
        p.map_url(&url::Url::parse("https://test.dev.evil/draft/schemas/ok.json").unwrap()),
        Mapping::NotApplicable
    );
    let r = Acquirer::new(p);
    assert!(r
        .acquire("https://test.dev/draft/schemas/../../secret.json")
        .unwrap_err()
        .to_string()
        .contains("access denied"));
    assert!(r
        .acquire("https://test.dev/draft/schemas/missing.json")
        .unwrap_err()
        .to_string()
        .contains("access denied"));
}

#[test]
fn f19_transitive_parent_file_and_symlink_escapes_denied() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("mirror");
    std::fs::create_dir(&root).unwrap();
    let secret = put(t.path(), "secret.json", json!({"type":"string"}));
    let file_uri = url::Url::from_file_path(&secret).unwrap().to_string();
    for reference in ["../secret.json".to_owned(), file_uri.clone()] {
        let source = put(&root, "base.json", json!({"$ref":"child.json"}));
        put(&root, "child.json", json!({"$ref":reference}));
        let r = reader(&root);
        assert!(r
            .bundle(&r.acquire(&source).unwrap())
            .unwrap_err()
            .to_string()
            .contains("access denied"));
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&secret, root.join("link.json")).unwrap();
        assert!(reader(&root)
            .acquire(root.join("link.json").to_str().unwrap())
            .is_err());
    }
    // Even an otherwise-authorized local file cannot be reached from an HTTP
    // child of a local root. No permission laundering through child refs.
    put(&root, "permitted.json", json!({"type":"integer"}));
    let permitted = url::Url::from_file_path(root.join("permitted.json"))
        .unwrap()
        .to_string();
    let local = put(
        &root,
        "base.json",
        json!({"$ref":"https://test.dev/schemas/child.json"}),
    );
    put(&root, "child.json", json!({"$ref":permitted}));
    let r = Acquirer::new(
        AcquisitionPolicy::new([root.clone()], false)
            .unwrap()
            .with_mirror("https://test.dev/schemas", &root)
            .unwrap(),
    );
    assert!(r
        .bundle(&r.acquire(&local).unwrap())
        .unwrap_err()
        .to_string()
        .contains("access denied"));
    assert!(r.acquire("https://test.dev/schemas/child.json").is_err());
}

#[test]
fn relative_root_id_and_parent_dir_id_relocation_with_idless_child() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().canonicalize().unwrap();

    // 1. Relative root `$id` succeeds through `compile_operation` and `compile_activation`.
    let rel_cap = put(
        &root,
        "cap.json",
        json!({
            "$id": "cap.json",
            "name": "dev.test.cap",
            "type": "object",
            "properties": { "v": { "type": "integer" } },
            "required": ["v"]
        }),
    );
    let r = reader(&root);
    let op = compile_activation(&r, &[cap("dev.test.cap", rel_cap, None)], "rel-id", &opts())
        .expect("relative root $id must link cleanly against hierarchical synthetic base");
    assert!(validator(op.schema().as_value()).is_valid(&json!({"v": 1})));
    assert!(!validator(op.schema().as_value()).is_valid(&json!({})));

    // 2. Local `sub/a.json` (`$id: https://ucp.dev/sub/a.json`) referencing `../b.json`
    // (inside `root`, with NO `$id` on `b.json`) -> referencing `c.json` (`root/c.json`).
    let a_path = put(
        &root,
        "sub/a.json",
        json!({
            "$id": "https://ucp.dev/sub/a.json",
            "type": "object",
            "properties": { "b": { "$ref": "../b.json" } }
        }),
    );
    put(
        &root,
        "b.json",
        json!({
            "type": "object",
            "properties": { "c": { "$ref": "c.json" } },
            "additionalProperties": false
        }),
    );
    put(&root, "c.json", json!({ "type": "string", "minLength": 2 }));

    let bundled = r.bundle(&r.acquire(&a_path).unwrap()).unwrap();
    let v = validator(&bundled);
    assert!(v.is_valid(&json!({ "b": { "c": "ok" } })));
    assert!(!v.is_valid(&json!({ "b": { "c": "x" } })));
    assert!(!v.is_valid(&json!({ "b": { "extra": 1 } })));

    // Missing same-origin relocated target fails closed even when `remote = true`.
    let missing_path = put(
        &root,
        "sub/missing_ref.json",
        json!({
            "$id": "https://ucp.dev/sub/missing_ref.json",
            "$ref": "../does_not_exist.json"
        }),
    );
    let r_remote = Acquirer::new(AcquisitionPolicy::new([root.clone()], true).unwrap());
    let err = r_remote
        .bundle(&r_remote.acquire(&missing_path).unwrap())
        .unwrap_err()
        .to_string();
    assert!(err.contains("access denied"), "{err}");

    // 3. Forward-declared embedded `$id` succeeds in BOTH `allOf` branch orders.
    put(
        &root,
        "pack.json",
        json!({
            "$id": "https://a.test/s/pack.json",
            "$defs": {
                "emb": {
                    "$id": "https://a.test/s/emb",
                    "type": "integer",
                    "minimum": 5
                }
            }
        }),
    );
    for reversed in [false, true] {
        let branches = if !reversed {
            json!([{ "$ref": "https://a.test/s/emb" }, { "$ref": "pack.json" }])
        } else {
            json!([{ "$ref": "pack.json" }, { "$ref": "https://a.test/s/emb" }])
        };
        let fwd_root = put(
            &root,
            &format!("fwd_{reversed}.json"),
            json!({
                "$id": "https://a.test/s/root.json",
                "allOf": branches
            }),
        );
        let fresh = reader(&root);
        let bundled_fwd = fresh.bundle(&fresh.acquire(&fwd_root).unwrap()).unwrap();
        let vf = validator(&bundled_fwd);
        assert!(vf.is_valid(&json!(5)), "reversed={reversed}");
        assert!(!vf.is_valid(&json!(2)), "reversed={reversed}");
    }

    // 4. Offline denied-vs-relocated order-independence: if a mirrored HTTP parent
    // (denied unmirrored `https://unmirrored.test/only_local.json` when `remote = false`)
    // and a `File`-origin parent (relocating `https://unmirrored.test/only_local.json` on disk)
    // both reference that standalone file, BOTH `allOf` orders fail identically.
    put(&root, "only_local.json", json!({ "type": "string" }));
    let file_parent = put(
        &root,
        "file_parent.json",
        json!({
            "$id": "https://unmirrored.test/file_parent.json",
            "$ref": "https://unmirrored.test/only_local.json"
        }),
    );
    put(
        &root,
        "mirrored_parent.json",
        json!({ "$ref": "https://unmirrored.test/only_local.json" }),
    );
    for reversed in [false, true] {
        let branches = if !reversed {
            json!([
                { "$ref": "https://mirror.test/mirrored_parent.json" },
                { "$ref": url::Url::from_file_path(&file_parent).unwrap().to_string() }
            ])
        } else {
            json!([
                { "$ref": url::Url::from_file_path(&file_parent).unwrap().to_string() },
                { "$ref": "https://mirror.test/mirrored_parent.json" }
            ])
        };
        let mix = put(
            &root,
            &format!("mix_{reversed}.json"),
            json!({ "allOf": branches }),
        );
        let pol = AcquisitionPolicy::new([root.clone()], false)
            .unwrap()
            .with_mirror("https://mirror.test/", &root)
            .unwrap();
        let acq = Acquirer::new(pol);
        assert!(
            acq.bundle(&acq.acquire(&mix).unwrap()).is_err(),
            "denied HTTP edge must not be forgiven when File branch runs after it (reversed={reversed})"
        );
    }

    // 5. Referencing both `https://mirror.test/idless.json` and trailing-dot
    // `https://mirror.test./idless.json` in one bundle resolves both spellings cleanly.
    put(
        &root,
        "idless.json",
        json!({ "type": "string", "minLength": 3 }),
    );
    let dual_spell = put(
        &root,
        "dual_spell.json",
        json!({
            "type": "object",
            "properties": {
                "a": { "$ref": "https://mirror.test/idless.json" },
                "b": { "$ref": "https://mirror.test./idless.json" }
            }
        }),
    );
    let acq = Acquirer::new(
        AcquisitionPolicy::new([root.clone()], false)
            .unwrap()
            .with_mirror("https://mirror.test/", &root)
            .unwrap(),
    );
    let bundled_dual = acq.bundle(&acq.acquire(&dual_spell).unwrap()).unwrap();
    let vd = validator(&bundled_dual);
    assert!(vd.is_valid(&json!({ "a": "abc", "b": "xyz" })));
    assert!(!vd.is_valid(&json!({ "a": "abc", "b": "x" })));
}

#[test]
#[cfg(feature = "remote")]
fn remote_child_cannot_launder_local_id_relocation_and_allof_order_agrees() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().canonicalize().unwrap();
    put(
        &root,
        "private.json",
        json!({ "type": "string", "const": "LOCAL_SECRET" }),
    );

    // Hermetic loopback servers: zero external DNS/network calls.
    let mut origin_server = mockito::Server::new();
    let mut remote_server = mockito::Server::new();
    let origin_404 = origin_server
        .mock("GET", "/private.json")
        .with_status(404)
        .expect(1)
        .create();
    let remote_launder = remote_server
        .mock("GET", "/launder.json")
        .with_status(200)
        .with_body(json!({ "$ref": format!("{}/private.json", origin_server.url()) }).to_string())
        .expect(1)
        .create();
    let launder_root = put(
        &root,
        "launder_root.json",
        json!({
            "$id": format!("{}/root.json", origin_server.url()),
            "$ref": format!("{}/launder.json", remote_server.url())
        }),
    );
    // `launder.json` (HTTP origin) must NOT inherit `launder_root.json`'s local
    // `$id` relocation to read `private.json` from disk; it hits `origin_server` (404).
    let r = Acquirer::new(AcquisitionPolicy::new([root.clone()], true).unwrap());
    let res = r.bundle(&r.acquire(&launder_root).unwrap());
    remote_launder.assert();
    origin_404.assert();
    assert!(res.is_err());

    // Order-independence: if a local `$id`-relocated schema and a remote HTTP schema
    // both reference `{origin_server}/shared.json`, BOTH `allOf` orders fail identically.
    let shared_url = format!("{}/shared.json", origin_server.url());
    let _remote_shared = origin_server
        .mock("GET", "/shared.json")
        .with_status(200)
        .with_body(json!({ "type": "integer" }).to_string())
        .create();
    let _remote_parent = remote_server
        .mock("GET", "/remote_parent.json")
        .with_status(200)
        .with_body(json!({ "$ref": shared_url }).to_string())
        .create();

    let local_parent = put(
        &root,
        "local_parent.json",
        json!({
            "$id": format!("{}/local_parent.json", origin_server.url()),
            "$ref": "shared.json"
        }),
    );
    put(&root, "shared.json", json!({ "type": "string" }));

    for reversed in [false, true] {
        let branches = if !reversed {
            json!([
                { "$ref": url::Url::from_file_path(&local_parent).unwrap().to_string() },
                { "$ref": format!("{}/remote_parent.json", remote_server.url()) }
            ])
        } else {
            json!([
                { "$ref": format!("{}/remote_parent.json", remote_server.url()) },
                { "$ref": url::Url::from_file_path(&local_parent).unwrap().to_string() }
            ])
        };
        let order_root = put(
            &root,
            &format!("order_{reversed}.json"),
            json!({ "allOf": branches }),
        );
        let fresh = Acquirer::new(AcquisitionPolicy::new([root.clone()], true).unwrap());
        let outcome = fresh.bundle(&fresh.acquire(&order_root).unwrap());
        assert!(
            outcome.is_err(),
            "conflicting local vs remote resolution must fail in both orders (reversed={reversed})"
        );
    }
}
