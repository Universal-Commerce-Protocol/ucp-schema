use serde_json::{json, Value};
use std::{fs, path::Path, process::Command};

fn save(path: &Path, value: Value) {
    fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
}
fn command(cwd: &Path, source: &Path, out: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_ucp-schema"))
        .current_dir(cwd)
        .args(["generate-types", "--layered", "--profile"])
        .arg(source)
        .args([
            "--op",
            "complete",
            "--request",
            "--entry",
            "Complete",
            "--out-dir",
        ])
        .arg(out)
        .output()
        .unwrap()
}
fn documents(root: &Path) -> Vec<(String, Value)> {
    fn walk(root: &Path, dir: &Path, result: &mut Vec<(String, Value)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                walk(root, &p, result);
            } else {
                result.push((
                    p.strip_prefix(root)
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .replace('\\', "/"),
                    serde_json::from_slice(&fs::read(p).unwrap()).unwrap(),
                ));
            }
        }
    }
    let mut result = Vec::new();
    walk(root, root, &mut result);
    result.sort_by(|a, b| a.0.cmp(&b.0));
    result
}

#[test]
fn multi_root_profile_aliases_source_protection_and_stale_preflight() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().canonicalize().unwrap();
    let source = root.join("source");
    fs::create_dir(&source).unwrap();
    for (file, name, field) in [("a.json", "dev.test.a", "a"), ("b.json", "dev.test.b", "b")] {
        save(
            &source.join(file),
            json!({"name":name,"type":"object","properties":{field:{"type":"string"}},"required":[field]}),
        );
    }
    save(
        &source.join("extension.json"),
        json!({"name":"dev.test.extension","$defs":{
            "dev.test.a":{"allOf":[{"$ref":"a.json"},{"properties":{"token":{"type":"string"}},"required":["token"]}]},
            "dev.test.b":{"allOf":[{"$ref":"b.json"},{"properties":{"token":{"type":"string"}},"required":["token"]}]}
        }}),
    );
    save(
        &source.join("profile.json"),
        json!({"ucp":{"capabilities":{
            "dev.test.a":[{"version":"2026-01-01","schema":"a.json"}],
            "dev.test.b":[{"version":"2026-01-01","schema":"b.json"}],
            "dev.test.extension":[{"version":"2026-01-01","schema":"extension.json","extends":["dev.test.a","dev.test.b"]}]
        }}}),
    );
    let before = documents(&source);
    let abs = command(&root, &source.join("profile.json"), &root.join("absolute"));
    assert!(
        abs.status.success(),
        "{}",
        String::from_utf8_lossy(&abs.stderr)
    );
    let rel = command(
        &root,
        Path::new("source/profile.json"),
        Path::new("relative"),
    );
    assert!(
        rel.status.success(),
        "{}",
        String::from_utf8_lossy(&rel.stderr)
    );
    assert_eq!(
        documents(&root.join("absolute")),
        documents(&root.join("relative"))
    );
    let docs = documents(&root.join("absolute"));
    let base = &docs
        .iter()
        .find(|(p, _)| p == "schemas/base/types.json")
        .unwrap()
        .1;
    assert_eq!(base["$defs"].as_object().unwrap().len(), 2);
    for parent in ["a", "b"] {
        let path = format!("schemas/extensions/dev.test.extension__dev.test.{parent}.json");
        let view = &docs.iter().find(|(p, _)| p == &path).unwrap().1;
        assert!(view.to_string().contains(&format!(
            "../base/types.json#/$defs/dev_test_{parent}__Complete"
        )));
    }
    for forbidden in [&source, &source.join("new"), &root] {
        let result = command(&root, &source.join("profile.json"), forbidden);
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("source tree"));
        assert_eq!(documents(&source), before);
    }
    let prior = documents(&root.join("absolute"));
    let result = command(&root, &source.join("profile.json"), &root.join("absolute"));
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("fresh"));
    assert_eq!(documents(&root.join("absolute")), prior);

    // Hyphenated capability labels (`com.my-shop.*`), `--dto-view` reuse receipts,
    // and uncanonicalized `tempdir()` destinations (under `/tmp` / `/var` OS symlinks) succeed.
    let hyph_dir = t.path().join("hyphenated");
    fs::create_dir(&hyph_dir).unwrap();
    for (file, name, field) in [
        ("a.json", "com.my-shop.checkout", "a"),
        ("b.json", "com.my-shop.cart", "b"),
    ] {
        save(
            &hyph_dir.join(file),
            json!({"name":name,"type":"object","properties":{field:{"type":"string"}},"required":[field]}),
        );
    }
    save(
        &hyph_dir.join("ext.json"),
        json!({"name":"com.my-shop.discount","$defs":{
            "com.my-shop.checkout":{"allOf":[{"$ref":"a.json"},{"properties":{"code":{"type":"string"}}}]},
            "com.my-shop.cart":{"allOf":[{"$ref":"b.json"},{"properties":{"code":{"type":"string"}}}]}
        }}),
    );
    save(
        &hyph_dir.join("profile.json"),
        json!({"ucp":{"capabilities":{
            "com.my-shop.checkout":[{"version":"2026-01-01","schema":"a.json"}],
            "com.my-shop.cart":[{"version":"2026-01-01","schema":"b.json"}],
            "com.my-shop.discount":[{"version":"2026-01-01","schema":"ext.json","extends":["com.my-shop.checkout","com.my-shop.cart"]}]
        }}}),
    );
    let raw_temp_out = t.path().join("dto-out-under-raw-temp");
    let dto_out = Command::new(env!("CARGO_BIN_EXE_ucp-schema"))
        .args(["generate-types", "--layered", "--dto-view", "--profile"])
        .arg(hyph_dir.join("profile.json"))
        .args([
            "--op",
            "complete",
            "--request",
            "--entry",
            "Complete",
            "--out-dir",
        ])
        .arg(&raw_temp_out)
        .output()
        .unwrap();
    assert!(
        dto_out.status.success(),
        "{}",
        String::from_utf8_lossy(&dto_out.stderr)
    );
    let dto_manifest: Value =
        serde_json::from_slice(&fs::read(raw_temp_out.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(dto_manifest["reuse"].as_array().unwrap().len(), 2);
    let dto_base: Value =
        serde_json::from_slice(&fs::read(raw_temp_out.join("schemas/base/types.json")).unwrap())
            .unwrap();
    assert!(dto_base["$defs"]
        .get("com_my_shop_checkout__Complete")
        .is_some());

    #[cfg(unix)]
    {
        let victim = root.join("cli_sym_victim");
        fs::create_dir(&victim).unwrap();
        let sym_leaf = root.join("cli_sym_leaf");
        std::os::unix::fs::symlink(&victim, &sym_leaf).unwrap();
        for candidate in [
            sym_leaf.clone(),
            std::path::PathBuf::from(format!("{}/", sym_leaf.display())),
            std::path::PathBuf::from("cli_sym_leaf/nested"),
        ] {
            let sym_res = command(&root, &source.join("profile.json"), &candidate);
            assert!(!sym_res.status.success(), "{candidate:?}");
            assert!(fs::read_dir(&victim).unwrap().next().is_none());
        }
    }

    // Existing empty directory differing in case (`CaseDir` vs `--out-dir casedir`)
    // is rejected on case-insensitive filesystems without overwriting casing, and
    // never silently reuses a mismatched directory name.
    let case_existing = root.join("CaseExisting");
    fs::create_dir(&case_existing).unwrap();
    if root.join("caseexisting").exists() {
        let case_res = command(
            &root,
            &source.join("profile.json"),
            Path::new("caseexisting"),
        );
        assert!(!case_res.status.success());
        assert!(
            String::from_utf8_lossy(&case_res.stderr).contains("case-colliding"),
            "{}",
            String::from_utf8_lossy(&case_res.stderr)
        );
    }

    // Synthetic `--schema-dir ... --vertical ... --capability ... --extension ...`
    // directory mode (plus missing `--vertical` failure).
    let dir_corpus = root.join("dir_corpus");
    fs::create_dir_all(dir_corpus.join("schemas/shopping")).unwrap();
    fs::create_dir_all(dir_corpus.join("schemas/common")).unwrap();
    save(
        &dir_corpus.join("schemas/shopping/checkout.json"),
        json!({
            "name": "dev.test.shopping.checkout",
            "type": "object",
            "properties": { "id": { "type": "string" } },
            "required": ["id"]
        }),
    );
    save(
        &dir_corpus.join("schemas/shopping/discount.json"),
        json!({
            "name": "dev.test.shopping.discount",
            "$defs": {
                "dev.test.shopping.checkout": {
                    "allOf": [
                        { "$ref": "checkout.json" },
                        { "properties": { "code": { "type": "string" } } }
                    ]
                }
            }
        }),
    );
    let missing_vert_out = root.join("missing_vert_out");
    let missing_vert = Command::new(env!("CARGO_BIN_EXE_ucp-schema"))
        .current_dir(&root)
        .args(["generate-types", "--layered", "--schema-dir"])
        .arg(&dir_corpus)
        .args([
            "--op",
            "complete",
            "--request",
            "--entry",
            "Complete",
            "--out-dir",
        ])
        .arg(&missing_vert_out)
        .output()
        .unwrap();
    assert!(!missing_vert.status.success());
    assert!(
        String::from_utf8_lossy(&missing_vert.stderr)
            .contains("layered directory requires --vertical"),
        "{}",
        String::from_utf8_lossy(&missing_vert.stderr)
    );
    assert!(!missing_vert_out.exists());

    let dir_mode_out = root.join("dir_mode_out");
    let dir_mode = Command::new(env!("CARGO_BIN_EXE_ucp-schema"))
        .current_dir(&root)
        .args(["generate-types", "--layered", "--schema-dir"])
        .arg(&dir_corpus)
        .args([
            "--vertical",
            "shopping",
            "--capability",
            "dev.test.shopping.checkout",
            "--extension",
            "dev.test.shopping.discount",
            "--op",
            "complete",
            "--request",
            "--entry",
            "Complete",
            "--out-dir",
        ])
        .arg(&dir_mode_out)
        .output()
        .unwrap();
    assert!(
        dir_mode.status.success(),
        "{}",
        String::from_utf8_lossy(&dir_mode.stderr)
    );
    let dir_docs = documents(&dir_mode_out);
    assert!(dir_docs
        .iter()
        .any(|(p, _)| p == "schemas/extensions/dev.test.shopping.discount.json"));

    // Colliding hyphen vs underscore capability prefixes fail cleanly without writes.
    let col_dir = t.path().join("colliding_prefixes");
    fs::create_dir(&col_dir).unwrap();
    save(
        &col_dir.join("a.json"),
        json!({"name":"com.my-shop.a","type":"object"}),
    );
    save(
        &col_dir.join("b.json"),
        json!({"name":"com.my_shop.a","type":"object"}),
    );
    save(
        &col_dir.join("profile.json"),
        json!({"ucp":{"capabilities":{
            "com.my-shop.a":[{"version":"2026-01-01","schema":"a.json"}],
            "com.my_shop.a":[{"version":"2026-01-01","schema":"b.json"}]
        }}}),
    );
    let col_out = t.path().join("col_out");
    let col_res = command(&root, &col_dir.join("profile.json"), &col_out);
    assert!(!col_res.status.success());
    assert!(String::from_utf8_lossy(&col_res.stderr).contains("colliding multi-root entry name"));
    assert!(!col_out.exists());
}
