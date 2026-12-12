//! Explicit representative shopping profile: catalog search, cart, checkout,
//! and discount's two alternative parent views. Local corpus only; no traffic.
use serde_json::json;
use std::{fs, process::Command};

#[test]
#[ignore = "requires UCP_COMPILER_CORPUS"]
fn shopping_profile_multi_root_exact_and_dto_cli() {
    let source = std::path::PathBuf::from(std::env::var_os("UCP_COMPILER_CORPUS").unwrap());
    let t = tempfile::tempdir().unwrap();
    let root = t.path().canonicalize().unwrap();
    let profile_dir = root.join("input");
    fs::create_dir(&profile_dir).unwrap();
    let profile = profile_dir.join("profile.json");
    let mut caps = serde_json::Map::new();
    for (name, file) in [
        ("dev.ucp.shopping.catalog.search", "catalog_search"),
        ("dev.ucp.shopping.cart", "cart"),
        ("dev.ucp.shopping.checkout", "checkout"),
        ("dev.ucp.shopping.discount", "discount"),
    ] {
        let mut cap = json!({"version":"2026-01-11","schema":format!("https://ucp.dev/schemas/shopping/{file}.json")});
        if file == "discount" {
            cap["extends"] = json!(["dev.ucp.shopping.cart", "dev.ucp.shopping.checkout"]);
        }
        caps.insert(name.into(), json!([cap]));
    }
    fs::write(
        &profile,
        serde_json::to_vec(&json!({"ucp":{"version":"2026-01-11","capabilities":caps}})).unwrap(),
    )
    .unwrap();
    for dto in [false, true] {
        let dest = root.join(if dto { "dto" } else { "exact" });
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ucp-schema"));
        cmd.args(["generate-types", "--layered", "--profile"])
            .arg(&profile)
            .args(["--schema-local-base"])
            .arg(&source)
            .args([
                "--schema-remote-base",
                "https://ucp.dev/",
                "--request",
                "--op",
                "dev.ucp.shopping.catalog.search=search",
                "--op",
                "dev.ucp.shopping.cart=read",
                "--op",
                "dev.ucp.shopping.checkout=complete",
                "--entry",
                "Selected",
                "--out-dir",
            ])
            .arg(&dest);
        if dto {
            cmd.arg("--dto-view");
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let base: serde_json::Value =
            serde_json::from_slice(&fs::read(dest.join("schemas/base/types.json")).unwrap())
                .unwrap();
        assert!(base["$defs"]
            .get("dev_ucp_shopping_catalog_search__Selected")
            .is_some());
        for parent in ["cart", "checkout"] {
            let view = dest.join(format!(
                "schemas/extensions/dev.ucp.shopping.discount__dev.ucp.shopping.{parent}.json"
            ));
            assert!(view.exists());
        }
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(dest.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest["reuse"].as_array().unwrap().len(), 2);
        eprintln!(
            "shopping {} manifest: {}",
            if dto { "dto" } else { "exact" },
            manifest
        );
    }
}
