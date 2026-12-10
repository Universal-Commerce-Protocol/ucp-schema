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
}
