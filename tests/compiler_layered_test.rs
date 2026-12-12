use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, path::Path};
use ucp_schema::{
    compiler::{
        compile_layered, Acquirer, AcquisitionPolicy, Activation, OperationKey, ShareDisposition,
    },
    Capability, Direction, ResolveOptions,
};

fn activation(root: &Path, base: Value, extension: Value) -> (Acquirer, Activation) {
    fs::write(root.join("base.json"), serde_json::to_vec(&base).unwrap()).unwrap();
    fs::write(
        root.join("ext.json"),
        serde_json::to_vec(&extension).unwrap(),
    )
    .unwrap();
    let a = Acquirer::new(AcquisitionPolicy::new([root.into()], false).unwrap());
    let b = a.acquire(root.join("base.json").to_str().unwrap()).unwrap();
    let e = a.acquire(root.join("ext.json").to_str().unwrap()).unwrap();
    let caps = vec![
        Capability {
            name: "dev.test.base".into(),
            version: "".into(),
            schema_url: b.logical_uri().into(),
            extends: None,
        },
        Capability {
            name: "dev.test.ext".into(),
            version: "".into(),
            schema_url: e.logical_uri().into(),
            extends: Some(vec!["dev.test.base".into()]),
        },
    ];
    let sources = BTreeMap::from([
        (caps[0].schema_url.clone(), b.clone()),
        (caps[1].schema_url.clone(), e),
    ]);
    (a, Activation::new(b, caps, sources).unwrap())
}
fn operation() -> OperationKey {
    OperationKey {
        capability: "dev.test.base".into(),
        version: "".into(),
        entry: "Complete".into(),
        options: ResolveOptions::new(Direction::Request, "complete"),
    }
}
fn synthetic(root: &Path) -> (Acquirer, Activation) {
    activation(
        root,
        json!({"$schema":"https://json-schema.org/draft/2020-12/schema","name":"dev.test.base","type":"object","properties":{"id":{"type":"string"}},"required":["id"]}),
        json!({"name":"dev.test.ext","$defs":{"helper":{"type":"object","properties":{"nested":{"type":"string"}},"required":["nested"]},"dev.test.base":{"allOf":[{"$ref":"base.json"},{"type":"object","properties":{"token":{"type":"string"},"helper":{"$ref":"#/$defs/helper"}},"required":["token","helper"]}]}}}),
    )
}
fn linked_extension(output: &ucp_schema::compiler::LayeredSchemas) -> Value {
    let mut builder = ucp_schema::compiler::SourceStoreBuilder::new();
    let mut extension = None;
    for (path, value) in output.documents() {
        let id = builder.add_document(path, value.clone());
        builder.register_schema(id, "", format!("https://layered.invalid/{path}"));
        if path.contains("extensions") {
            extension = Some(id);
        }
    }
    let store = builder.build().unwrap();
    ucp_schema::compiler::link(store.select(extension.unwrap(), "/$defs/Complete").unwrap())
        .unwrap()
        .into_value()
}
#[test]
fn complete_singleton_required_and_checked_reuse() {
    let d = tempfile::tempdir().unwrap();
    let (a, act) = synthetic(d.path());
    let mut second = act.sources()[&act.capabilities()[1].schema_url]
        .value()
        .clone();
    second["name"] = json!("dev.test.ext2");
    fs::write(
        d.path().join("ext2.json"),
        serde_json::to_vec(&second).unwrap(),
    )
    .unwrap();
    let second = a
        .acquire(d.path().join("ext2.json").to_str().unwrap())
        .unwrap();
    let mut cap = act.capabilities()[1].clone();
    cap.name = "dev.test.ext2".into();
    cap.schema_url = second.logical_uri().into();
    let mut sources = act.sources().clone();
    let mut capabilities = act.capabilities().to_vec();
    sources.insert(cap.schema_url.clone(), second);
    capabilities.push(cap);
    let act = Activation::new(act.root().clone(), capabilities, sources).unwrap();
    let out = compile_layered(&a, &act, &[operation()]).unwrap();
    assert_eq!(out.receipts.len(), 2);
    assert!(
        matches!(out.receipts[0].disposition, ShareDisposition::Shared { .. }),
        "{:?}",
        out.receipts
    );
    if let Some(dest) = std::env::var_os("UCP_LAYERED_SYNTHETIC_OUTPUT") {
        out.write(Path::new(&dest)).unwrap();
        ucp_schema::compiler::dto_view(&out)
            .write(&Path::new(&dest).join("dto-view"))
            .unwrap();
    }
    let schema = linked_extension(&out);
    let validator = jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .build(&schema)
        .unwrap();
    assert!(validator.is_valid(&json!({"id":"x","token":"t","helper":{"nested":"n"}})));
    for v in [
        json!({"token":"t","helper":{"nested":"n"}}),
        json!({"id":"x","helper":{"nested":"n"}}),
        json!({"id":"x","token":"t","helper":{}}),
    ] {
        assert!(!validator.is_valid(&v));
    }
    let extension = out.documents()["schemas/extensions/dev.test.ext.json"].to_string();
    assert!(extension.contains("../base/types.json#/$defs/Complete"));
    assert!(
        !extension.contains("\"id\":"),
        "base property copied despite exact whole match"
    );
}
#[test]
fn guards_before_writes() {
    let d = tempfile::tempdir().unwrap();
    let (a, act) = synthetic(d.path());
    let mut capabilities = act.capabilities().to_vec();
    capabilities[1].name = "../escape".into();
    assert!(Activation::new(
        act.root().clone(),
        capabilities.clone(),
        act.sources().clone()
    )
    .is_err());
    capabilities[1].name = "dev.test.ext".into();
    capabilities[1].extends = Some(vec!["dev.test.base".into(), "dev.test.other".into()]);
    let alternative =
        Activation::new(act.root().clone(), capabilities, act.sources().clone()).unwrap();
    // Declared parents are alternative activation paths; inactive alternatives
    // do not introduce multiple inheritance (the composer owns this rule).
    assert!(compile_layered(&a, &alternative, &[operation()]).is_ok());
    assert!(compile_layered(&a, &act, &[operation(), operation()]).is_err());
    let mut alias = operation();
    alias.entry = "DifferentEntry".into();
    assert!(compile_layered(&a, &act, &[operation(), alias.clone()]).is_err());
    alias.options = ResolveOptions::new(Direction::Request, "lookup");
    let multiple = compile_layered(&a, &act, &[operation(), alias]).unwrap();
    assert!(multiple.documents()["schemas/base/types.json"]["$defs"]
        .get("DifferentEntry")
        .is_some());
    let out = compile_layered(&a, &act, &[operation()]).unwrap();
    let base_dir = d.path().canonicalize().unwrap();

    // Reject empty, `.`, and `..` traversal roots directly at the library boundary.
    // Use non-verbatim `d.path()` because Windows `PathBuf::join` on `\\?\` verbatim
    // paths strips `nonexistent/..` inside `std::path::PathBuf::_push` before `write` runs.
    let traversal_abs = d.path().join("nonexistent/../escape");
    for bad_root in [
        Path::new(""),
        Path::new("."),
        Path::new("nonexistent/../escape"),
        traversal_abs.as_path(),
    ] {
        let err = out.write(bad_root).unwrap_err().to_string();
        assert!(err.contains("unsafe output path"), "{err}");
    }

    let dest = base_dir.join("output");
    fs::create_dir_all(dest.join("schemas/extensions")).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            d.path().join("escape"),
            dest.join("schemas/extensions/dev.test.ext.json"),
        )
        .unwrap();
        let err = out.write(&dest).unwrap_err().to_string();
        assert!(err.contains("unsafe output target"), "{err}");
        assert!(!dest.join("schemas/base").exists());
        fs::remove_file(dest.join("schemas/extensions/dev.test.ext.json")).unwrap();
    }
    fs::create_dir(dest.join("schemas/Base")).unwrap();
    let err = out.write(&dest).unwrap_err().to_string();
    assert!(err.contains("case-colliding output target"), "{err}");
    assert!(!dest.join("manifest.json").exists());
    fs::remove_dir(dest.join("schemas/Base")).unwrap();
    #[cfg(unix)]
    {
        fs::remove_dir(dest.join("schemas/extensions")).unwrap();
        std::os::unix::fs::symlink(d.path(), dest.join("schemas/extensions")).unwrap();
        let err = out.write(&dest).unwrap_err().to_string();
        assert!(err.contains("unsafe output target"), "{err}");
        assert!(!dest.join("schemas/base").exists());
        fs::remove_file(dest.join("schemas/extensions")).unwrap();

        // A symlink at `dest` itself pointing to an empty directory must also fail.
        let empty_victim = base_dir.join("empty_victim");
        fs::create_dir(&empty_victim).unwrap();
        let sym_dest = base_dir.join("sym_dest");
        std::os::unix::fs::symlink(&empty_victim, &sym_dest).unwrap();
        let err = out.write(&sym_dest).unwrap_err().to_string();
        assert!(err.contains("unsafe output target"), "{err}");
        assert!(fs::read_dir(&empty_victim).unwrap().next().is_none());
    }
    // Non-empty directory with no symlinks or case collisions fails the fresh/empty check.
    fs::write(dest.join("stale.txt"), b"x").unwrap();
    let err = out.write(&dest).unwrap_err().to_string();
    assert!(err.contains("fresh or empty"), "{err}");

    // Fresh destinations only: remove the test scaffolding.
    fs::remove_dir_all(&dest).unwrap();
    out.write(&dest).unwrap();
    assert!(dest.join("manifest.json").is_file());
    let err = out.write(&dest).unwrap_err().to_string();
    assert!(err.contains("fresh or empty"), "{err}");
}
#[test]
fn evaluation_sensitive_inheritance_keeps_applicator_scopes() {
    let d = tempfile::tempdir().unwrap();
    let (a, act) = activation(
        d.path(),
        json!({"name":"dev.test.base","allOf":[{"properties":{"id":true}}],"unevaluatedProperties":false}),
        json!({"name":"dev.test.ext","$defs":{"dev.test.base":{"allOf":[{"$ref":"base.json"},{"required":["id"]}]}}}),
    );
    let out = compile_layered(&a, &act, &[operation()]).unwrap();
    let schema = linked_extension(&out);
    let validator = jsonschema::validator_for(&schema).unwrap();
    assert!(validator.is_valid(&json!({"id":1})));
    assert!(!validator.is_valid(&json!({"id":1,"unknown":2})));
    assert!(!validator.is_valid(&json!({})));
    let mutation = json!({"allOf":[true],"unevaluatedProperties":false});
    assert!(!jsonschema::validator_for(&mutation)
        .unwrap()
        .is_valid(&json!({"id":1})));
}

#[test]
fn no_share_is_explicit_and_unreachable_equal_declarations_are_not_receipts() {
    let d = tempfile::tempdir().unwrap();
    let base = json!({"name":"dev.test.base","type":"object","properties":{"x":{"type":"integer","ucp_request":{"complete":"optional"}}}});
    let extension = json!({"name":"dev.test.ext","$defs":{"unused":base.clone(),"dev.test.base":{"type":"object","properties":{"token":{"type":"string"}},"required":["token"]}}});
    let (a, act) = activation(d.path(), base, extension);
    let out = compile_layered(&a, &act, &[operation()]).unwrap();
    assert_eq!(out.receipts[0].disposition, ShareDisposition::NoShare);
    let schema = linked_extension(&out);
    assert!(jsonschema::validator_for(&schema)
        .unwrap()
        .is_valid(&json!({"token":"t","x":"not an integer"})));
}

#[test]
fn recursive_operation_entry_is_not_bundle_root() {
    let d = tempfile::tempdir().unwrap();
    let (a, act) = activation(
        d.path(),
        json!({"name":"dev.test.base","type":"object","properties":{"next":{"$ref":"#"}}}),
        json!({"name":"dev.test.ext"}),
    );
    let act = Activation::new(
        act.root().clone(),
        act.capabilities()[..1].to_vec(),
        act.sources().clone(),
    )
    .unwrap();
    let out = compile_layered(&a, &act, &[operation()]).unwrap();
    let base = &out.documents()["schemas/base/types.json"];
    // Runtime bundling materializes an original source-root slot distinct
    // from the selected entry. It remains a local helper, never bundle '#'.
    assert!(base.to_string().contains("#/$defs/d0"));
    assert!(!base.to_string().contains("\"$ref\":\"#\""));
}

#[test]
#[ignore = "requires UCP_COMPILER_CORPUS"]
fn real_ap2_complete_whole_base_boundary() {
    let root = std::path::PathBuf::from(std::env::var_os("UCP_COMPILER_CORPUS").unwrap());
    let a = Acquirer::new(
        AcquisitionPolicy::new([root.clone()], false)
            .unwrap()
            .with_mirror("https://ucp.dev/", &root)
            .unwrap(),
    );
    let b = a
        .acquire("https://ucp.dev/schemas/shopping/checkout.json")
        .unwrap();
    let e = a
        .acquire("https://ucp.dev/schemas/common/payment_ap2_mandate.json")
        .unwrap();
    let caps = vec![
        Capability {
            name: "dev.ucp.shopping.checkout".into(),
            version: "".into(),
            schema_url: b.logical_uri().into(),
            extends: None,
        },
        Capability {
            name: "dev.ucp.common.payment.ap2_mandate".into(),
            version: "".into(),
            schema_url: e.logical_uri().into(),
            extends: Some(vec!["dev.ucp.shopping.checkout".into()]),
        },
    ];
    let sources = BTreeMap::from([
        (caps[0].schema_url.clone(), b.clone()),
        (caps[1].schema_url.clone(), e),
    ]);
    let act = Activation::new(b, caps, sources).unwrap();
    let mut op = operation();
    op.capability = "dev.ucp.shopping.checkout".into();
    let out = compile_layered(&a, &act, &[op]).unwrap();
    eprintln!("AP2 reuse: {:?}", out.receipts);
    if let Some(dest) = std::env::var_os("UCP_LAYERED_AP2_OUTPUT") {
        out.write(Path::new(&dest)).unwrap();
        let dto = ucp_schema::compiler::dto_view(&out);
        assert!(!dto.removals.is_empty());
        eprintln!("DTO removals: {:?}", dto.removals);
        dto.write(&Path::new(&dest).join("dto-view")).unwrap();
    }
    assert_eq!(
        out.receipts[0].disposition,
        ShareDisposition::Shared {
            pointers: vec!["/allOf/0/allOf/0".into()]
        }
    );
    let schema = linked_extension(&out);
    let validator = jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .build(&schema)
        .unwrap();
    assert!(validator.is_valid(&json!({"payment":{},"ap2":{"checkout_mandate":"a.b.c"}})));
    assert!(!validator.is_valid(&json!({"ap2":{"checkout_mandate":"a.b.c"}})));
    assert!(!validator.is_valid(&json!({"payment":{}})));
    assert!(!validator.is_valid(&json!({"payment":{},"ap2":{}})));
    assert!(!validator.is_valid(&json!({"payment":{},"ap2":{"checkout_mandate":"invalid"}})));
    assert!(
        !out.documents()["schemas/extensions/dev.ucp.common.payment.ap2_mandate.json"]
            .to_string()
            .contains("\"payment\":")
    );
    assert!(
        matches!(out.receipts[0].disposition, ShareDisposition::Shared { .. }),
        "required native-inheritance boundary: no exact whole-base match"
    );
}
