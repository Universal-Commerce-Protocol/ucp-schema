//! Draft 2020-12 conformance for `$ref` bundling.
//!
//! Discipline: every assertion here is checked against the `jsonschema`
//! crate as the Draft 2020-12 oracle — accept/reject verdicts or
//! meta-schema validity — never against our own emitted schema text.
//! Text-shaped assertions rot: the original resource-rebasing bug survived
//! a green suite precisely because tests asserted that `"$ref": "#"`
//! *survived* bundling, not what it *denoted* afterwards.
//!
//! These cases were introduced `#[ignore]`d against the legacy transplanting
//! bundler; the referencing-engine rewrite made them pass and removed the
//! attributes.

use std::fs;
use std::path::Path;

use serde_json::{json, Value};
use tempfile::TempDir;
use ucp_schema::{bundle_refs, load_schema};

/// Bundle `root` (a file inside `dir`) and return the self-contained schema.
fn bundle(dir: &Path, root: &str) -> Value {
    let path = dir.join(root);
    let mut schema = load_schema(&path).expect("fixture loads");
    bundle_refs(&mut schema, path.parent().expect("fixture has a parent"))
        .expect("bundling succeeds");
    schema
}

/// Compile the bundled schema with the oracle and classify an instance.
fn oracle_is_valid(schema: &Value, instance: &Value) -> bool {
    let v = jsonschema::validator_for(schema)
        .expect("bundled output must compile under a Draft 2020-12 validator");
    let ok = v.is_valid(instance);
    if !ok {
        for e in v.iter_errors(instance) {
            eprintln!("oracle: {} at {}", e, e.instance_path());
        }
    }
    ok
}

/// The #744 shape: an external *fragment* ref whose target contains a
/// recursive `$ref: "#"`. Draft 2020-12 §8.2.1: the nested `#` denotes the
/// *referenced* resource's root, not the referencing document's root.
///
/// resource A (constraint grammar): forbids `path` everywhere.
/// resource B (outer binding): allows `path` at its own root only.
#[test]
fn fragment_ref_into_recursive_resource_preserves_target_root() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("a.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/a.json",
            "type": "object",
            "properties": {
                "properties": {
                    "type": "object",
                    "additionalProperties": { "$ref": "#" }
                }
            },
            "additionalProperties": false
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("b.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/b.json",
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "properties": { "$ref": "a.json#/properties/properties" }
            },
            "additionalProperties": false
        })
        .to_string(),
    )
    .unwrap();

    let bundled = bundle(dir.path(), "b.json");

    // `path` inside a nested constraint is governed by A's root, which
    // forbids it. The buggy bundler rebased `#` onto B, which allows it.
    let bad = json!({ "properties": { "line": { "path": "$" } } });
    let good = json!({ "path": "$", "properties": { "line": { "properties": {} } } });
    assert!(
        !oracle_is_valid(&bundled, &bad),
        "nested `path` must be rejected by resource A's root"
    );
    assert!(oracle_is_valid(&bundled, &good));
}

/// Draft 2020-12 evaluates `$ref` siblings conjunctively: both the target's
/// and the sibling's constraints apply. The legacy bundler let sibling keys
/// *replace* target keys, silently dropping the target's `maximum: 50`.
#[test]
fn ref_siblings_apply_conjunctively() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("amount.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/amount.json",
            "type": "integer",
            "maximum": 50
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("host.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/host.json",
            "type": "object",
            "properties": {
                "v": { "$ref": "amount.json", "maximum": 100 }
            }
        })
        .to_string(),
    )
    .unwrap();

    let bundled = bundle(dir.path(), "host.json");

    // Conjunction: max(50) AND max(100) — 75 violates the target's bound.
    assert!(
        !oracle_is_valid(&bundled, &json!({ "v": 75 })),
        "target's maximum: 50 must survive bundling alongside the sibling"
    );
    assert!(oracle_is_valid(&bundled, &json!({ "v": 42 })));
}

/// Mutual recursion across files is legal JSON Schema (trees, graphs).
/// The bundler must retain the cycle with resource identity intact rather
/// than reject the schema.
#[test]
fn cross_file_recursion_bundles_and_validates() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("a.json"),
        json!({
            "$id": "https://example.test/a.json",
            "type": "object",
            "properties": { "b": { "$ref": "b.json" } },
            "additionalProperties": false
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("b.json"),
        json!({
            "$id": "https://example.test/b.json",
            "type": "object",
            "properties": { "a": { "$ref": "a.json" } },
            "additionalProperties": false
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("root.json"),
        json!({
            "type": "object",
            "properties": { "root": { "$ref": "a.json" } }
        })
        .to_string(),
    )
    .unwrap();

    let bundled = bundle(dir.path(), "root.json");

    assert!(oracle_is_valid(
        &bundled,
        &json!({ "root": { "b": { "a": { "b": {} } } } })
    ));
    assert!(
        !oracle_is_valid(
            &bundled,
            &json!({ "root": { "b": { "a": { "oops": 1 } } } })
        ),
        "violations deep inside the cycle must still be caught"
    );
}

/// A diamond: two properties reference the same non-recursive resource.
/// Materialized copies are ordinary subschemas; they must not carry the
/// resource's `$id`/`$schema` (Draft 2020-12 §8.1.1 forbids `$schema`
/// outside a resource root, and repeated `$id` claims are degenerate).
#[test]
fn materialized_copies_shed_resource_identity() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("amount.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/amount.json",
            "type": "integer",
            "minimum": 0
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("price.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/price.json",
            "type": "object",
            "properties": {
                "net": { "$ref": "amount.json" },
                "gross": { "$ref": "amount.json" }
            }
        })
        .to_string(),
    )
    .unwrap();

    let bundled = bundle(dir.path(), "price.json");

    assert_eq!(
        count_nested_identity(&bundled),
        0,
        "no materialized copy of a non-recursive resource may keep $id/$schema: {bundled}"
    );
    assert!(!oracle_is_valid(&bundled, &json!({ "net": -1 })));
    assert!(oracle_is_valid(&bundled, &json!({ "net": 1, "gross": 2 })));
}

/// §8.1.1: `$schema` MUST NOT appear in non-resource-root schema objects.
/// Every `$schema` below the document root must sit beside an `$id`
/// (i.e. on an embedded resource root). Guards the defect class where a
/// bundler strips `$id` but leaves `$schema` orphaned.
#[test]
fn bundled_output_declares_schema_only_at_resource_roots() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("leaf.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/leaf.json",
            "type": "string"
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("root.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/root.json",
            "type": "object",
            "properties": { "leaf": { "$ref": "leaf.json" } }
        })
        .to_string(),
    )
    .unwrap();

    let bundled = bundle(dir.path(), "root.json");
    assert_eq!(
        count_orphan_schema(&bundled, true),
        0,
        "orphaned $schema below the document root: {bundled}"
    );
    assert!(
        jsonschema::meta::validate(&bundled).is_ok(),
        "bundled output must satisfy its own meta-schema"
    );
}

/// The most common CLI invocation — a bare relative filename whose
/// `Path::parent()` is the empty string — must keep working.
#[test]
fn bare_filename_schema_argument_resolves() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("leaf.json"),
        json!({ "type": "integer" }).to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("schema.json"),
        json!({
            "type": "object",
            "properties": { "leaf": { "$ref": "leaf.json" } }
        })
        .to_string(),
    )
    .unwrap();

    let output = std::process::Command::new(env!("CARGO_BIN_EXE_ucp-schema"))
        .current_dir(dir.path())
        .args([
            "resolve",
            "schema.json",
            "--request",
            "--op",
            "create",
            "--bundle",
        ])
        .output()
        .expect("binary runs");
    assert!(
        output.status.success(),
        "bare-filename bundling failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bundled: Value = serde_json::from_slice(&output.stdout).expect("emits JSON");
    assert!(oracle_is_valid(&bundled, &json!({ "leaf": 3 })));
    assert!(!oracle_is_valid(&bundled, &json!({ "leaf": "nope" })));
}

/// Count `$schema` keywords below the document root that do not sit on an
/// embedded resource root (no `$id` sibling).
fn count_orphan_schema(value: &Value, is_root: bool) -> usize {
    match value {
        Value::Object(obj) => {
            let own =
                usize::from(!is_root && obj.contains_key("$schema") && !obj.contains_key("$id"));
            own + obj
                .values()
                .map(|v| count_orphan_schema(v, false))
                .sum::<usize>()
        }
        Value::Array(arr) => arr.iter().map(|v| count_orphan_schema(v, false)).sum(),
        _ => 0,
    }
}

/// Count `$id` or `$schema` declarations below the document root.
fn count_nested_identity(value: &Value) -> usize {
    fn walk(value: &Value, is_root: bool) -> usize {
        match value {
            Value::Object(obj) => {
                let own = usize::from(
                    !is_root && (obj.contains_key("$id") || obj.contains_key("$schema")),
                );
                own + obj.values().map(|v| walk(v, false)).sum::<usize>()
            }
            Value::Array(arr) => arr.iter().map(|v| walk(v, false)).sum(),
            _ => 0,
        }
    }
    walk(value, true)
}

/// `$ref`-shaped objects inside instance-data keywords (`const`, `enum`,
/// `default`) are payload, not references. Bundling must neither rewrite
/// them structurally nor try to load the documents they appear to name.
#[test]
fn ref_shaped_instance_data_is_left_verbatim() {
    let dir = TempDir::new().unwrap();
    // `./phantom.json` deliberately does not exist: chasing it fails loudly.
    fs::write(
        dir.path().join("schema.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/schema.json",
            "type": "object",
            "properties": {
                "template": {
                    "const": { "$ref": "phantom.json", "note": "instance data" }
                },
                "kind": {
                    "enum": [ { "$ref": "#" }, "plain" ],
                    "default": { "$ref": "also-not-a-ref.json" }
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let bundled = bundle(dir.path(), "schema.json");

    assert_eq!(
        bundled["properties"]["template"]["const"],
        json!({ "$ref": "phantom.json", "note": "instance data" }),
        "const value must survive byte-identical"
    );
    assert_eq!(
        bundled["properties"]["kind"]["enum"][0],
        json!({ "$ref": "#" }),
        "enum member must survive byte-identical"
    );

    // And the oracle agrees the instance data still matches exactly.
    assert!(oracle_is_valid(
        &bundled,
        &json!({ "template": { "$ref": "phantom.json", "note": "instance data" } })
    ));
    assert!(!oracle_is_valid(
        &bundled,
        &json!({ "template": { "$ref": "phantom.json" } })
    ));
}

/// Sibling hoisting must also skip instance data: an object value that
/// happens to contain a `$ref` key plus other members would otherwise be
/// rewritten into an `allOf` conjunction, corrupting the payload.
#[test]
fn hoisting_does_not_restructure_enum_members() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("leaf.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/leaf.json",
            "type": "string"
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("schema.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/schema.json",
            "type": "object",
            "properties": {
                // Real reference with siblings: must hoist + re-merge.
                "name": { "$ref": "leaf.json", "description": "display name" },
                // Instance data that merely looks like one: must not move.
                "shape": { "const": { "$ref": "leaf.json", "extra": 1 } }
            }
        })
        .to_string(),
    )
    .unwrap();

    let bundled = bundle(dir.path(), "schema.json");

    assert_eq!(
        bundled["properties"]["shape"]["const"],
        json!({ "$ref": "leaf.json", "extra": 1 })
    );
    // The real ref materialized with its sibling annotation intact.
    assert_eq!(bundled["properties"]["name"]["type"], json!("string"));
    assert_eq!(
        bundled["properties"]["name"]["description"],
        json!("display name")
    );
    assert!(oracle_is_valid(&bundled, &json!({ "name": "x" })));
    assert!(!oracle_is_valid(&bundled, &json!({ "name": 7 })));
}

/// The transitive closure: a fetched document's *own* external refs must
/// also resolve (root → mid → leaf). Distilled from the corpus chain
/// capability.json → ucp.json → common types, which the registry must be
/// pre-populated to satisfy.
#[test]
fn transitively_referenced_documents_resolve() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("leaf.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/leaf.json",
            "type": "integer",
            "minimum": 1
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("mid.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/mid.json",
            "type": "object",
            "properties": { "leaf": { "$ref": "leaf.json" } }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("root.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/root.json",
            "type": "object",
            "properties": { "mid": { "$ref": "mid.json" } }
        })
        .to_string(),
    )
    .unwrap();

    let bundled = bundle(dir.path(), "root.json");
    assert!(oracle_is_valid(&bundled, &json!({ "mid": { "leaf": 2 } })));
    assert!(!oracle_is_valid(&bundled, &json!({ "mid": { "leaf": 0 } })));
}

/// A referencing document's declared `$id` can imply a directory nested
/// one level deeper than its actual disk location relative to a sibling
/// directory (real shape: a UCP source checkout where `discovery/` sits on
/// disk beside `schemas/`, but `discovery/profile_schema.json` declares
/// `$id: https://ucp.dev/schemas/discovery/profile.json` — nesting
/// `discovery` *under* `schemas` in URL terms). A relative `$ref` written
/// to be correct on disk (`../shared/mid.json`, walking up to the common
/// parent and back down into the sibling) is then wrong when resolved by
/// pure URL join against the declared `$id`: it doubles the shared
/// directory segment (`shared/shared/mid.json`).
///
/// The retriever still locates the right file on disk (its directory-anchor
/// relocation cancels the extra segment), but upstream dereference
/// independently re-derives the same doubled URI when it resolves the
/// referencing document's `$ref`, and then resolves *that* document's own
/// relative refs against the URI it was reached by rather than its
/// declared `$id` — so any further hop must be reachable under the doubled
/// base too, or bundling fails with "not present in a registry" even
/// though every file exists exactly where its `$id` and disk layout
/// (independently) say it should.
#[test]
fn sibling_directory_nested_under_id_resolves_without_doubling() {
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("outer")).unwrap();
    fs::create_dir_all(dir.path().join("shared")).unwrap();
    fs::write(
        dir.path().join("outer/entry.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/shared/outer/entry.json",
            "$ref": "../shared/mid.json#/$defs/base"
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("shared/mid.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/shared/mid.json",
            "$defs": {
                "base": {
                    "type": "object",
                    "properties": { "code": { "$ref": "leaf.json" } },
                    "required": ["code"],
                    "additionalProperties": false
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("shared/leaf.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/shared/leaf.json",
            "type": "string",
            "pattern": "^[a-z]+$"
        })
        .to_string(),
    )
    .unwrap();

    let bundled = bundle(dir.path(), "outer/entry.json");
    assert!(oracle_is_valid(&bundled, &json!({ "code": "abc" })));
    assert!(
        !oracle_is_valid(&bundled, &json!({ "code": "ABC" })),
        "leaf.json's pattern must survive being reached through the doubled base"
    );
    assert!(!oracle_is_valid(&bundled, &json!({})));
}

/// The same sibling/nested-under-`$id` layout mismatch, through
/// `bundle_refs_with_url_mapping` (the `--schema-local-base` +
/// `--schema-remote-base` pair, also used internally by `compose` for
/// cross-URL capability schema resolution). The two bundling entry points
/// share the same `crawl_external_refs` core, but
/// `bundle_refs_with_url_mapping` had no direct test before this; its only
/// prior coverage came through CLI fixtures whose declared `$id` and disk
/// layout agree.
#[test]
fn sibling_directory_nested_under_id_resolves_without_doubling_with_url_mapping() {
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("outer")).unwrap();
    fs::create_dir_all(dir.path().join("shared")).unwrap();
    fs::write(
        dir.path().join("outer/entry.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/draft/shared/outer/entry.json",
            "$ref": "../shared/mid.json#/$defs/base"
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("shared/mid.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/draft/shared/mid.json",
            "$defs": {
                "base": {
                    "type": "object",
                    "properties": { "code": { "$ref": "leaf.json" } },
                    "required": ["code"],
                    "additionalProperties": false
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("shared/leaf.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/draft/shared/leaf.json",
            "type": "string",
            "pattern": "^[a-z]+$"
        })
        .to_string(),
    )
    .unwrap();

    let path = dir.path().join("outer/entry.json");
    let mut schema = load_schema(&path).unwrap();
    ucp_schema::bundle_refs_with_url_mapping(
        &mut schema,
        path.parent().unwrap(),
        dir.path(),
        "https://example.test/draft",
    )
    .expect("bundling succeeds");

    assert!(oracle_is_valid(&schema, &json!({ "code": "abc" })));
    assert!(!oracle_is_valid(&schema, &json!({ "code": "ABC" })));
}

/// A fragment ref into a fetched resource whose target pointer-refs a
/// *sibling* definition: `#/$defs/wrapper` inside lib.json refs
/// `#/$defs/base` — both pointers must keep resolving within lib.json.
#[test]
fn fragment_target_referencing_sibling_def_resolves_in_source_resource() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("lib.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/lib.json",
            "$defs": {
                "base": { "type": "string", "minLength": 2 },
                "wrapper": {
                    "type": "object",
                    "properties": { "value": { "$ref": "#/$defs/base" } }
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("root.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/root.json",
            "type": "object",
            "properties": { "w": { "$ref": "lib.json#/$defs/wrapper" } }
        })
        .to_string(),
    )
    .unwrap();

    let bundled = bundle(dir.path(), "root.json");
    assert!(oracle_is_valid(
        &bundled,
        &json!({ "w": { "value": "ok" } })
    ));
    assert!(
        !oracle_is_valid(&bundled, &json!({ "w": { "value": "x" } })),
        "sibling-def minLength must survive materialization"
    );
}

/// Materialization must not swallow UCP resolver diagnostics: a base
/// requirement weakened by an extension branch is a monotonicity violation
/// whether the base arrives inline or through an external `$ref`.
#[test]
fn external_allof_monotonicity_violation_still_errors() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("base.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/base.json",
            "type": "object",
            "required": ["id"],
            "properties": { "id": { "type": "string" } }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("ext.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/ext.json",
            "allOf": [
                { "$ref": "base.json" },
                {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "ucp_response": "omit" }
                    }
                }
            ]
        })
        .to_string(),
    )
    .unwrap();

    let bundled = bundle(dir.path(), "ext.json");
    let opts = ucp_schema::ResolveOptions::new(ucp_schema::Direction::Response, "search");
    assert!(
        matches!(
            ucp_schema::resolve(&bundled, &opts),
            Err(ucp_schema::ResolveError::MonotonicityViolation { .. })
        ),
        "omitting a base-required field must stay a monotonicity violation after bundling"
    );
}

/// Same for type conflicts across externally referenced allOf branches.
#[test]
fn external_allof_type_conflict_still_errors() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("base.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/base.json",
            "type": "object",
            "properties": { "count": { "type": "string" } }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("ext.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/ext.json",
            "allOf": [
                { "$ref": "base.json" },
                {
                    "type": "object",
                    "properties": { "count": { "type": "number" } }
                }
            ]
        })
        .to_string(),
    )
    .unwrap();

    let bundled = bundle(dir.path(), "ext.json");
    let opts = ucp_schema::ResolveOptions::new(ucp_schema::Direction::Response, "search");
    assert!(matches!(
        ucp_schema::resolve(&bundled, &opts),
        Err(ucp_schema::ResolveError::TypeConflict { .. })
    ));
}

/// Strict resolution across a materialized external ref: the composed
/// schema must reject unknown fields while accepting fields contributed by
/// every branch (unevaluatedProperties semantics over allOf).
#[test]
fn strict_mode_closes_bundled_composition() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("base.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/base.json",
            "type": "object",
            "properties": { "id": { "type": "string" } }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("ext.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/ext.json",
            "allOf": [
                { "$ref": "base.json" },
                {
                    "type": "object",
                    "properties": { "note": { "type": "string" } }
                }
            ]
        })
        .to_string(),
    )
    .unwrap();

    let bundled = bundle(dir.path(), "ext.json");
    let opts =
        ucp_schema::ResolveOptions::new(ucp_schema::Direction::Response, "search").strict(true);
    let resolved = ucp_schema::resolve(&bundled, &opts).expect("strict resolve succeeds");

    assert!(oracle_is_valid(
        &resolved,
        &json!({ "id": "a", "note": "b" })
    ));
    assert!(
        !oracle_is_valid(&resolved, &json!({ "id": "a", "unknown": true })),
        "strict mode must reject fields no branch declares"
    );
}

/// The #744 shape over HTTP: remote bundling must preserve the fetched
/// resource's root for its internal `$ref: "#"` exactly like local bundling.
#[cfg(feature = "remote")]
#[test]
fn remote_fragment_ref_preserves_target_resource_root() {
    let mut server = mockito::Server::new();
    let a = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": format!("{}/a.json", server.url()),
        "type": "object",
        "properties": {
            "properties": {
                "type": "object",
                "additionalProperties": { "$ref": "#" }
            }
        },
        "additionalProperties": false
    });
    let _a = server
        .mock("GET", "/a.json")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(a.to_string())
        .create();

    let mut schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": format!("{}/b.json", server.url()),
        "type": "object",
        "properties": {
            "path": { "type": "string" },
            "properties": { "$ref": "a.json#/properties/properties" }
        },
        "additionalProperties": false
    });
    ucp_schema::bundle_refs_remote(&mut schema, &format!("{}/b.json", server.url()))
        .expect("remote bundling succeeds");

    assert!(!oracle_is_valid(
        &schema,
        &json!({ "properties": { "line": { "path": "$" } } })
    ));
    assert!(oracle_is_valid(
        &schema,
        &json!({ "path": "$", "properties": { "line": { "properties": {} } } })
    ));
}

/// The UCP capability-container convention: `$defs/<capability-name>` is a
/// *container* whose named members (actor schemas, operation shapes) are
/// schemas one level deeper — the same shape `select_operation_schema`
/// selects through. Refs live only inside container members here, so the
/// crawl, sibling protection, and identity stripping must all traverse it.
#[test]
fn capability_container_members_bundle_with_protected_siblings() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("capability.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/capability.json",
            "$defs": {
                "platform_schema": {
                    "type": "object",
                    "required": ["version"],
                    "properties": { "version": { "type": "string" } }
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("cap.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/cap.json",
            "$defs": {
                "dev.example.capability": {
                    "platform_schema": {
                        "$ref": "capability.json#/$defs/platform_schema",
                        "description": "use-site annotation",
                        "ucp_response": "optional"
                    }
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let bundled = bundle(dir.path(), "cap.json");
    let member = &bundled["$defs"]["dev.example.capability"]["platform_schema"];

    // Ref materialized: target constraints present, no $ref left behind.
    assert_eq!(
        member["required"],
        json!(["version"]),
        "target must materialize: {member}"
    );
    // Siblings survived (annotation + UCP applicability annotation).
    assert_eq!(member["description"], json!("use-site annotation"));
    assert_eq!(member["ucp_response"], json!("optional"));
    // Materialized copy shed the source's resource identity.
    assert!(
        member.get("$id").is_none() && member.get("$schema").is_none(),
        "container member must not inherit the source resource identity: {member}"
    );
}

/// An authored `allOf` coexisting with a `$ref` and colliding use-site
/// constraints: everything is one conjunction. The ref joins the authored
/// branches; the use site's stricter `minLength` must keep applying.
#[test]
fn authored_allof_with_ref_sibling_applies_conjunctively() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("target.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/target.json",
            "type": "string",
            "minLength": 5
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("host.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/host.json",
            "type": "object",
            "properties": {
                "v": {
                    "$ref": "target.json",
                    "allOf": [ { "maxLength": 10 } ],
                    "minLength": 7
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let bundled = bundle(dir.path(), "host.json");

    // Effective: minLength 7 (use site) AND minLength 5 (target) AND maxLength 10.
    assert!(
        !oracle_is_valid(&bundled, &json!({ "v": "123456" })),
        "len 6 violates use-site minLength 7"
    );
    assert!(oracle_is_valid(&bundled, &json!({ "v": "1234567" })));
    assert!(
        !oracle_is_valid(&bundled, &json!({ "v": "12345678901" })),
        "len 11 violates branch maxLength 10"
    );
}

/// Two different documents claiming the same canonical `$id` is an
/// authoring error; silent first-wins would bind `$id`-relative refs to
/// whichever file the crawl reached first.
#[test]
fn duplicate_canonical_id_claims_error() {
    let dir = TempDir::new().unwrap();
    for (file, max) in [("one.json", 1), ("two.json", 2)] {
        fs::write(
            dir.path().join(file),
            json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "$id": "https://example.test/shared.json",
                "type": "integer",
                "maximum": max
            })
            .to_string(),
        )
        .unwrap();
    }
    fs::write(
        dir.path().join("root.json"),
        json!({
            "type": "object",
            "properties": {
                "a": { "$ref": "one.json" },
                "b": { "$ref": "two.json" }
            }
        })
        .to_string(),
    )
    .unwrap();

    let path = dir.path().join("root.json");
    let mut schema = load_schema(&path).unwrap();
    let err = bundle_refs(&mut schema, path.parent().unwrap()).unwrap_err();
    let message = err.to_string();
    assert!(
        message.contains("claim the same canonical $id"),
        "expected duplicate-$id diagnostic, got: {message}"
    );
}

/// Bundling traverses schema positions directly without sentinel renaming, so
/// arbitrary property names (including the former masking sentinel) pass
/// through unchanged alongside `$ref`-shaped instance data.
#[test]
fn former_sentinel_member_name_bundles_cleanly() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("schema.json"),
        json!({
            "type": "object",
            "properties": {
                "__ucp_instance_ref__": { "type": "string" }
            }
        })
        .to_string(),
    )
    .unwrap();

    let bundled = bundle(dir.path(), "schema.json");
    assert!(oracle_is_valid(
        &bundled,
        &json!({ "__ucp_instance_ref__": "ok" })
    ));
    assert!(!oracle_is_valid(
        &bundled,
        &json!({ "__ucp_instance_ref__": 123 })
    ));
}

// ---------------------------------------------------------------------------
// Scenarios adopted from the reported bundler defects (issues #43, #45, #46
// and the accompanying PRs #44, #47, #51), distilled to self-contained
// fixtures and locked as verdict assertions. Fixture shape mirrors the
// shipped chain: checkout.json -> payment.json ->
// payment_instrument.json#/$defs/selected_payment_instrument, whose
// allOf[0] is `$ref: "#"` (the instrument file's own root).
// ---------------------------------------------------------------------------

fn write_instrument_chain(dir: &Path) {
    fs::write(
        dir.join("instrument.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/instrument.json",
            "type": "object",
            "required": ["id", "handler_id", "type"],
            "properties": {
                "id": { "type": "string" },
                "handler_id": { "type": "string" },
                "type": { "type": "string" }
            },
            "$defs": {
                "selected": {
                    "allOf": [
                        { "$ref": "#" },
                        {
                            "type": "object",
                            "properties": { "selected": { "type": "boolean" } }
                        }
                    ]
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("payment.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/payment.json",
            "type": "object",
            "properties": {
                // Deliberately shares the name `instruments` with an
                // instrument-level extra property in the false-reject case.
                "instruments": {
                    "type": "array",
                    "items": { "$ref": "instrument.json#/$defs/selected" }
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("checkout.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/checkout.json",
            "type": "object",
            "properties": { "payment": { "$ref": "payment.json" } }
        })
        .to_string(),
    )
    .unwrap();
}

/// Issue #43, false accept: an instrument with none of the required fields
/// must fail — under the old bundler `#` bound to the inlining file, so the
/// instrument base schema never applied.
#[test]
fn instrument_chain_rejects_missing_required_fields() {
    let dir = TempDir::new().unwrap();
    write_instrument_chain(dir.path());
    let bundled = bundle(dir.path(), "checkout.json");

    let bad = json!({ "payment": { "instruments": [ { "selected": true } ] } });
    let good = json!({ "payment": { "instruments": [
        { "id": "i1", "handler_id": "h1", "type": "card", "selected": true }
    ] } });
    assert!(
        !oracle_is_valid(&bundled, &bad),
        "instrument base schema must apply"
    );
    assert!(oracle_is_valid(&bundled, &good));
}

/// Issue #43, false reject: a spec-valid instrument carrying an extra
/// property that happens to share a name with the *inlining* file's property
/// (`instruments`) must stay valid. Under the old bundler `#` bound to
/// payment.json, which types that name as an array.
#[test]
fn instrument_chain_accepts_extra_property_aliasing_outer_schema() {
    let dir = TempDir::new().unwrap();
    write_instrument_chain(dir.path());
    let bundled = bundle(dir.path(), "checkout.json");

    let aliased = json!({ "payment": { "instruments": [
        { "id": "i1", "handler_id": "h1", "type": "card",
          "instruments": "bogus-string" }
    ] } });
    assert!(
        oracle_is_valid(&bundled, &aliased),
        "instrument-level extra property must be judged by instrument.json's root, not payment.json's"
    );
}

/// Issue #43, strict mode: a valid instrument must stay valid under strict
/// resolution. The old bundler closed objects against the wrong root, so
/// every instrument field counted as unevaluated.
#[test]
fn instrument_chain_strict_accepts_valid_instrument() {
    let dir = TempDir::new().unwrap();
    write_instrument_chain(dir.path());
    let bundled = bundle(dir.path(), "checkout.json");
    let opts =
        ucp_schema::ResolveOptions::new(ucp_schema::Direction::Response, "create").strict(true);
    let resolved = ucp_schema::resolve(&bundled, &opts).expect("strict resolve succeeds");

    assert!(oracle_is_valid(
        &resolved,
        &json!({ "payment": { "instruments": [
        { "id": "i1", "handler_id": "h1", "type": "card", "selected": true }
    ] } })
    ));
    assert!(!oracle_is_valid(
        &resolved,
        &json!({ "payment": { "instruments": [
        { "id": "i1", "handler_id": "h1", "type": "card", "unknown_field": 1 }
    ] } })
    ));
}

/// Issue #45 as filed (CLI): `validate --def` on a def whose subtree carries
/// `$ref: "#"` must not crash and must validate against the *source* root.
#[test]
fn validate_def_cli_with_self_root_ref() {
    let dir = TempDir::new().unwrap();
    write_instrument_chain(dir.path());
    fs::write(
        dir.path().join("good-inst.json"),
        json!({ "id": "i1", "handler_id": "h", "type": "card" }).to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("bad-inst.json"),
        json!({ "selected": true }).to_string(),
    )
    .unwrap();

    let run = |payload: &str| {
        std::process::Command::new(env!("CARGO_BIN_EXE_ucp-schema"))
            .current_dir(dir.path())
            .args([
                "validate",
                payload,
                "--op",
                "create",
                "--schema",
                "instrument.json",
                "--def",
                "selected",
                "--json",
            ])
            .output()
            .expect("binary runs")
    };
    let good = run("good-inst.json");
    assert!(
        good.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&good.stderr)
    );
    let bad = run("bad-inst.json");
    let verdict: Value = serde_json::from_slice(&bad.stdout).expect("json output");
    assert_eq!(
        verdict["valid"],
        json!(false),
        "the source root's required fields must reach the selected def: {verdict}"
    );
}

/// Issue #46: an internal recursive pointer ref (`#/$defs/node` self-cycle)
/// is legal Draft 2020-12 and must bundle and validate, not overflow the
/// stack. (The old bundler guarded only the external-ref branch.)
#[test]
fn internal_recursive_pointer_ref_bundles_and_validates() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("recursive.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/recursive.json",
            "type": "object",
            "properties": { "root": { "$ref": "#/$defs/node" } },
            "$defs": {
                "node": {
                    "type": "object",
                    "properties": { "child": { "$ref": "#/$defs/node" } },
                    "additionalProperties": false
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let bundled = bundle(dir.path(), "recursive.json");
    assert!(oracle_is_valid(
        &bundled,
        &json!({ "root": { "child": { "child": {} } } })
    ));
    assert!(
        !oracle_is_valid(&bundled, &json!({ "root": { "child": { "oops": 1 } } })),
        "violations deep in the recursion must be caught"
    );
}

/// Issue #46's remote twin: the same internal self-cycle fetched over HTTP.
#[cfg(feature = "remote")]
#[test]
fn internal_recursive_pointer_ref_bundles_remotely() {
    let mut server = mockito::Server::new();
    let doc = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": format!("{}/recursive.json", server.url()),
        "type": "object",
        "properties": { "root": { "$ref": "#/$defs/node" } },
        "$defs": {
            "node": {
                "type": "object",
                "properties": { "child": { "$ref": "#/$defs/node" } },
                "additionalProperties": false
            }
        }
    });
    let _m = server
        .mock("GET", "/recursive.json")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(doc.to_string())
        .create();

    let mut schema = doc.clone();
    ucp_schema::bundle_refs_remote(&mut schema, &format!("{}/recursive.json", server.url()))
        .expect("remote bundling succeeds");
    assert!(oracle_is_valid(
        &schema,
        &json!({ "root": { "child": {} } })
    ));
    assert!(!oracle_is_valid(&schema, &json!({ "root": { "oops": 1 } })));
}

/// Compose-path twin of the resource-identity fix (issue #43's third organ,
/// PR #44's territory): an extension whose contribution uses a *recursive
/// helper def* (`#/$defs/tree_node` self-cycle). The bundler retains the
/// cycle; extraction into a composed document must anchor it to the source
/// document instead of letting it dangle
/// (`Pointer '/$defs/tree_node' does not exist`) or rebind.
#[test]
fn composed_extension_with_recursive_helper_def_validates() {
    let dir = TempDir::new().unwrap();
    let schemas = dir.path().join("schemas/shopping");
    fs::create_dir_all(&schemas).unwrap();
    fs::copy(
        "tests/fixtures/compose/schemas/shopping/checkout.json",
        schemas.join("checkout.json"),
    )
    .unwrap();
    fs::write(
        schemas.join("treeext.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://ucp.dev/schemas/shopping/treeext.json",
            "name": "dev.ucp.shopping.treeext",
            "version": "2026-01-11",
            "title": "Tree Extension",
            "$defs": {
                "dev.ucp.shopping.checkout": {
                    "type": "object",
                    "additionalProperties": true,
                    "properties": {
                        "category_tree": { "$ref": "#/$defs/tree_node" }
                    }
                },
                "tree_node": {
                    "type": "object",
                    "properties": {
                        "label": { "type": "string" },
                        "children": { "type": "array", "items": { "$ref": "#/$defs/tree_node" } }
                    },
                    "additionalProperties": false
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let payload = json!({
        "ucp": {
            "capabilities": {
                "dev.ucp.shopping.checkout": [
                    { "version": "2026-01-11", "schema": "https://ucp.dev/schemas/shopping/checkout.json" }
                ],
                "dev.ucp.shopping.treeext": [
                    { "version": "2026-01-11", "schema": "https://ucp.dev/schemas/shopping/treeext.json", "extends": "dev.ucp.shopping.checkout" }
                ]
            }
        },
        "id": "chk_1",
        "status": "incomplete",
        "category_tree": { "label": "root", "children": [ { "label": "kid", "children": [] } ] }
    });
    fs::write(dir.path().join("good.json"), payload.to_string()).unwrap();
    let mut bad = payload;
    bad["category_tree"]["children"][0]["bogus_key"] = json!(1);
    fs::write(dir.path().join("bad.json"), bad.to_string()).unwrap();

    let run = |name: &str| {
        std::process::Command::new(env!("CARGO_BIN_EXE_ucp-schema"))
            .current_dir(dir.path())
            .args([
                "validate",
                name,
                "--response",
                "--op",
                "create",
                "--schema-local-base",
                ".",
                "--schema-remote-base",
                "https://ucp.dev",
                "--json",
            ])
            .output()
            .expect("binary runs")
    };
    let good = run("good.json");
    let verdict: Value = serde_json::from_slice(&good.stdout).expect("json output");
    assert_eq!(
        verdict["valid"],
        json!(true),
        "recursive extension must compose: {verdict}"
    );
    let bad_out = run("bad.json");
    let verdict: Value = serde_json::from_slice(&bad_out.stdout).expect("json output");
    assert_eq!(
        verdict["valid"],
        json!(false),
        "violations inside the recursion must be caught: {verdict}"
    );
}

/// Compose anchoring stays dormant for acyclic helpers: the bundler
/// pre-materializes them, so the extracted contribution carries no
/// root-local refs and passes through without any embedded source
/// (no urn: markers, no capability-name $defs entry).
#[test]
fn composed_extension_with_acyclic_helper_needs_no_anchor() {
    let dir = TempDir::new().unwrap();
    let schemas = dir.path().join("schemas/shopping");
    fs::create_dir_all(&schemas).unwrap();
    fs::copy(
        "tests/fixtures/compose/schemas/shopping/checkout.json",
        schemas.join("checkout.json"),
    )
    .unwrap();
    fs::write(
        schemas.join("acycext.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://ucp.dev/schemas/shopping/acycext.json",
            "name": "dev.ucp.shopping.acycext",
            "version": "2026-01-11",
            "$defs": {
                "dev.ucp.shopping.checkout": {
                    "type": "object",
                    "additionalProperties": true,
                    "properties": { "badge": { "$ref": "#/$defs/badge" } }
                },
                "badge": {
                    "type": "object",
                    "properties": { "label": { "type": "string" } },
                    "additionalProperties": false
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let payload = json!({
        "ucp": { "capabilities": {
            "dev.ucp.shopping.checkout": [
                { "version": "2026-01-11", "schema": "https://ucp.dev/schemas/shopping/checkout.json" }
            ],
            "dev.ucp.shopping.acycext": [
                { "version": "2026-01-11", "schema": "https://ucp.dev/schemas/shopping/acycext.json", "extends": "dev.ucp.shopping.checkout" }
            ]
        } },
        "id": "c1", "status": "incomplete",
        "badge": { "label": "x" }
    });
    fs::write(dir.path().join("good.json"), payload.to_string()).unwrap();

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_ucp-schema"))
        .current_dir(dir.path())
        .args([
            "resolve",
            "good.json",
            "--response",
            "--op",
            "create",
            "--schema-local-base",
            ".",
            "--schema-remote-base",
            "https://ucp.dev",
        ])
        .output()
        .expect("binary runs");
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        !text.contains("urn:ucp-schema") && !text.contains("acycext.json\""),
        "anchoring must stay dormant for acyclic helpers"
    );
    let resolved: Value = serde_json::from_str(&text).unwrap();
    let validator = jsonschema::validator_for(&resolved).unwrap();
    assert!(validator
        .is_valid(&json!({ "id": "c1", "status": "incomplete", "badge": { "label": "x" } })));
    assert!(
        !validator.is_valid(&json!({ "id": "c1", "status": "incomplete", "badge": { "oops": 1 } }))
    );
}

/// Self-root `$ref: "#"` reached through an array `items` position — the
/// shape UCP's Constraint Expression grammar introduces via
/// `anyOf.items.$ref: "#"` (spec PR #757, where `anyOf` is a *property
/// name*, not an applicator). Draft 2020-12 §8.2.1: the nested `#` denotes
/// the *referenced* resource's root, not the referencing document's root.
///
/// Distinct from `fragment_ref_into_recursive_resource_preserves_target_root`
/// in the traversal position of the recursion (array items vs
/// `properties.additionalProperties`), which is where a position-sensitive
/// bundling pass can diverge — the mid-stack container regression in this
/// very branch is the existence proof for that failure mode.
#[test]
fn self_root_ref_under_array_items_denotes_target_root() {
    let dir = TempDir::new().unwrap();
    // A: the grammar. `anyOf` is a property name; its items recurse to A's root.
    fs::write(
        dir.path().join("a.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/a.json",
            "type": "object",
            "properties": {
                "required": { "type": "array", "items": { "type": "string" } },
                "anyOf": { "type": "array", "minItems": 1, "items": { "$ref": "#" } }
            },
            "additionalProperties": false
        })
        .to_string(),
    )
    .unwrap();
    // B: the binding. Admits `path` at its own root only.
    fs::write(
        dir.path().join("b.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/b.json",
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "required": { "type": "array", "items": { "type": "string" } },
                "anyOf": { "type": "array", "minItems": 1, "items": { "$ref": "a.json" } }
            },
            "additionalProperties": false
        })
        .to_string(),
    )
    .unwrap();

    let bundled = bundle(dir.path(), "b.json");

    assert!(
        oracle_is_valid(
            &bundled,
            &json!({ "path": "$", "anyOf": [{ "required": ["x"] }] })
        ),
        "root path plus one legal branch must validate"
    );
    assert!(
        !oracle_is_valid(&bundled, &json!({ "anyOf": [{ "path": "$" }] })),
        "depth-1 branch must not admit `path` (cross-file ref into A)"
    );
    assert!(
        !oracle_is_valid(
            &bundled,
            &json!({ "anyOf": [{ "anyOf": [{ "path": "$" }] }] })
        ),
        "depth-2 branch must not admit `path` (self-root `#` inside A, via items)"
    );
    assert!(
        oracle_is_valid(
            &bundled,
            &json!({ "anyOf": [{ "anyOf": [{ "required": ["x"] }] }] })
        ),
        "depth-2 legal nesting must still validate"
    );
}

/// Return any `$id` string declared more than once anywhere in `value`.
fn duplicate_ids(value: &Value) -> Vec<(String, usize)> {
    fn walk(value: &Value, counts: &mut std::collections::BTreeMap<String, usize>) {
        match value {
            Value::Object(obj) => {
                if let Some(id) = obj.get("$id").and_then(Value::as_str) {
                    *counts.entry(id.to_string()).or_insert(0) += 1;
                }
                for (k, v) in obj {
                    if !matches!(k.as_str(), "const" | "enum" | "default" | "examples") {
                        walk(v, counts);
                    }
                }
            }
            Value::Array(arr) => arr.iter().for_each(|v| walk(v, counts)),
            _ => {}
        }
    }
    let mut counts = std::collections::BTreeMap::new();
    walk(value, &mut counts);
    counts.into_iter().filter(|(_, n)| *n > 1).collect()
}

/// Issue #104: a recursive external resource referenced from multiple sites
/// (with distinct Draft 2020-12 sibling keywords) is hoisted once into root
/// `$defs` with a unique `$id`, never unrolled and never mutated by use-site
/// siblings.
#[test]
fn recursive_resource_hoisted_once_with_unique_id_and_siblings() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("expr.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/expr.json",
            "type": "object",
            "properties": {
                "value": { "type": "string" },
                "all_of": { "type": "array", "items": { "$ref": "#" } }
            },
            "additionalProperties": false
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("host.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/host.json",
            "type": "object",
            "properties": {
                "a": { "$ref": "expr.json", "description": "first expr" },
                "b": { "$ref": "expr.json", "minProperties": 1 }
            }
        })
        .to_string(),
    )
    .unwrap();

    let bundled = bundle(dir.path(), "host.json");
    assert_eq!(
        duplicate_ids(&bundled),
        vec![],
        "emitted bundle must have zero duplicate $ids: {bundled}"
    );
    assert_eq!(count_orphan_schema(&bundled, true), 0);
    assert!(jsonschema::meta::validate(&bundled).is_ok());

    // Reference sites retain their distinct sibling keywords and point to the
    // single embedded resource URI without duplicating or mutating it.
    assert_eq!(
        bundled["properties"]["a"],
        json!({ "$ref": "https://example.test/expr.json", "description": "first expr" })
    );
    assert_eq!(
        bundled["properties"]["b"],
        json!({ "$ref": "https://example.test/expr.json", "minProperties": 1 })
    );
    let hoisted = &bundled["$defs"]["https://example.test/expr.json"];
    assert_eq!(hoisted["$id"], json!("https://example.test/expr.json"));
    assert!(hoisted.get("description").is_none());
    assert!(hoisted.get("minProperties").is_none());
    assert_eq!(
        hoisted["properties"]["all_of"]["items"],
        json!({ "$ref": "#" })
    );

    assert!(oracle_is_valid(
        &bundled,
        &json!({ "a": {}, "b": { "value": "ok" } })
    ));
    assert!(
        !oracle_is_valid(&bundled, &json!({ "a": {}, "b": {} })),
        "b's minProperties: 1 sibling must be enforced without affecting a"
    );
    assert!(oracle_is_valid(
        &bundled,
        &json!({ "a": { "all_of": [{ "all_of": [{ "value": "deep" }] }] } })
    ));
    assert!(
        !oracle_is_valid(
            &bundled,
            &json!({ "a": { "all_of": [{ "all_of": [{ "bogus": 1 }] }] } })
        ),
        "nested recursion must enforce expr.json's additionalProperties: false"
    );
}

/// Bundling a self-recursive root schema directly (or a root whose `$defs`
/// entry references `#`, like `payment_instrument.json`) must not inline root
/// into itself or duplicate its `$id`.
#[test]
fn self_recursive_root_and_def_backref_emit_unique_ids() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("expr.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/expr.json",
            "type": "object",
            "properties": {
                "value": { "type": "string" },
                "anyOf": { "type": "array", "items": { "$ref": "#", "minProperties": 1 } }
            },
            "additionalProperties": false
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("instrument.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/instrument.json",
            "type": "object",
            "required": ["id"],
            "properties": { "id": { "type": "string" } },
            "$defs": {
                "selected": {
                    "allOf": [
                        { "$ref": "#" },
                        { "type": "object", "properties": { "selected": { "type": "boolean" } } }
                    ]
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let expr_bundled = bundle(dir.path(), "expr.json");
    assert_eq!(duplicate_ids(&expr_bundled), vec![]);
    assert!(oracle_is_valid(
        &expr_bundled,
        &json!({ "anyOf": [{ "value": "x" }] })
    ));
    assert!(!oracle_is_valid(&expr_bundled, &json!({ "anyOf": [{}] })));

    let inst_bundled = bundle(dir.path(), "instrument.json");
    assert_eq!(duplicate_ids(&inst_bundled), vec![]);
    assert!(oracle_is_valid(&inst_bundled, &json!({ "id": "i1" })));
    assert!(!oracle_is_valid(&inst_bundled, &json!({})));
}

/// Internal `#/$defs/...` refs inside a hoisted embedded resource stay anchored
/// to that resource's `$id` (even when the host defines a conflicting `$defs`
/// entry of the same name), and relative external refs inside the hoisted
/// resource pointing to a third acyclic file still resolve cleanly.
#[test]
fn hoisted_resource_keeps_internal_defs_anchored_and_bundles_external_leaf() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("leaf.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/leaf.json",
            "type": "string",
            "pattern": "^[a-z]+$"
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("expr.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/expr.json",
            "type": "object",
            "properties": {
                "tag": { "$ref": "leaf.json" },
                "val": { "$ref": "#/$defs/val_constraint" },
                "nested": { "$ref": "#", "minProperties": 1 }
            },
            "additionalProperties": false,
            "$defs": {
                "val_constraint": {
                    "type": "object",
                    "required": ["const"],
                    "properties": { "const": { "type": "integer" } },
                    "additionalProperties": false
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("host.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/host.json",
            "type": "object",
            "properties": {
                "first": { "$ref": "expr.json" },
                "second": { "$ref": "expr.json#/$defs/val_constraint" }
            },
            "$defs": {
                // Deliberate name collision with expr.json#/$defs/val_constraint.
                "val_constraint": { "type": "boolean" }
            }
        })
        .to_string(),
    )
    .unwrap();

    let bundled = bundle(dir.path(), "host.json");
    assert_eq!(duplicate_ids(&bundled), vec![]);
    assert_eq!(count_orphan_schema(&bundled, true), 0);
    assert!(jsonschema::meta::validate(&bundled).is_ok());

    assert!(oracle_is_valid(
        &bundled,
        &json!({
            "first": { "tag": "abc", "val": { "const": 1 }, "nested": { "tag": "xyz" } },
            "second": { "const": 2 }
        })
    ));
    assert!(
        !oracle_is_valid(&bundled, &json!({ "first": { "tag": "BAD" } })),
        "relative leaf.json pattern inside hoisted resource must apply"
    );
    assert!(
        !oracle_is_valid(&bundled, &json!({ "first": { "val": true } })),
        "expr's #/$defs/val_constraint must not resolve to host's boolean def"
    );
    assert!(
        !oracle_is_valid(&bundled, &json!({ "first": { "nested": {} } })),
        "minProperties: 1 sibling on internal # ref must apply"
    );
}

/// Mutual recursion across files (`A -> B -> A`) and back to an anonymous root
/// (`root -> A -> root`) deduplicates `$id`s and never leaks `file://` URIs.
#[test]
fn mutual_recursion_with_and_without_ids_deduplicates_cleanly() {
    let dir = TempDir::new().unwrap();
    // Case 1: anonymous mutual recursion (no `$id` anywhere), referenced twice.
    fs::write(
        dir.path().join("a.json"),
        json!({
            "type": "object",
            "properties": { "b": { "$ref": "b.json" } },
            "additionalProperties": false
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("b.json"),
        json!({
            "type": "object",
            "properties": { "a": { "$ref": "a.json" } },
            "additionalProperties": false
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("root.json"),
        json!({
            "type": "object",
            "properties": {
                "x": { "$ref": "a.json" },
                "y": { "$ref": "b.json" }
            }
        })
        .to_string(),
    )
    .unwrap();

    let bundled = bundle(dir.path(), "root.json");
    assert_eq!(duplicate_ids(&bundled), vec![]);
    assert!(
        !bundled.to_string().contains("file://"),
        "anonymous hoisted resources must use synthetic URNs, not file:// paths: {bundled}"
    );
    assert!(oracle_is_valid(
        &bundled,
        &json!({ "x": { "b": { "a": {} } }, "y": { "a": { "b": {} } } })
    ));
    assert!(!oracle_is_valid(
        &bundled,
        &json!({ "x": { "b": { "a": { "bad": 1 } } } })
    ));

    // Case 2: anonymous root in mutual cycle with anonymous external file.
    let dir2 = TempDir::new().unwrap();
    fs::write(
        dir2.path().join("loop_root.json"),
        json!({
            "type": "object",
            "properties": { "child": { "$ref": "loop_child.json" } },
            "additionalProperties": false
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir2.path().join("loop_child.json"),
        json!({
            "type": "object",
            "properties": { "parent": { "$ref": "loop_root.json" } },
            "additionalProperties": false
        })
        .to_string(),
    )
    .unwrap();

    let bundled2 = bundle(dir2.path(), "loop_root.json");
    assert_eq!(duplicate_ids(&bundled2), vec![]);
    assert!(oracle_is_valid(
        &bundled2,
        &json!({ "child": { "parent": { "child": {} } } })
    ));
    assert!(!oracle_is_valid(
        &bundled2,
        &json!({ "child": { "parent": { "oops": 1 } } })
    ));
}

/// Two distinct anonymous recursive files sharing the same basename in
/// different subdirectories receive deterministic, distinct synthetic URNs.
#[test]
fn anonymous_recursive_files_with_same_basename_get_distinct_urns() {
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("d1")).unwrap();
    fs::create_dir_all(dir.path().join("d2")).unwrap();
    fs::write(
        dir.path().join("d1/node.json"),
        json!({
            "type": "object",
            "properties": {
                "a": { "type": "string" },
                "next": { "$ref": "#" }
            },
            "additionalProperties": false
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("d2/node.json"),
        json!({
            "type": "object",
            "properties": {
                "b": { "type": "integer" },
                "next": { "$ref": "#" }
            },
            "additionalProperties": false
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("root.json"),
        json!({
            "type": "object",
            "properties": {
                "first": { "$ref": "d1/node.json" },
                "second": { "$ref": "d2/node.json" }
            }
        })
        .to_string(),
    )
    .unwrap();

    let bundled = bundle(dir.path(), "root.json");
    assert_eq!(duplicate_ids(&bundled), vec![]);
    assert!(!bundled.to_string().contains("file://"));
    assert!(oracle_is_valid(
        &bundled,
        &json!({
            "first": { "a": "ok", "next": { "a": "ok2" } },
            "second": { "b": 1, "next": { "b": 2 } }
        })
    ));
    assert!(!oracle_is_valid(&bundled, &json!({ "first": { "b": 1 } })));
    assert!(!oracle_is_valid(
        &bundled,
        &json!({ "second": { "a": "wrong" } })
    ));
}

/// Hoisting into root `$defs` never overwrites an existing `$defs` entry whose
/// key collides with the hoisted resource's URI.
#[test]
fn root_defs_key_collision_preserves_existing_def() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("expr.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/expr.json",
            "type": "object",
            "properties": {
                "v": { "type": "integer" },
                "child": { "$ref": "#" }
            },
            "additionalProperties": false
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("root.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/root.json",
            "type": "object",
            "properties": {
                "label": { "$ref": "#/$defs/https:~1~1example.test~1expr.json" },
                "expr": { "$ref": "expr.json" }
            },
            "$defs": {
                "https://example.test/expr.json": { "type": "string", "minLength": 2 }
            }
        })
        .to_string(),
    )
    .unwrap();

    let bundled = bundle(dir.path(), "root.json");
    assert_eq!(duplicate_ids(&bundled), vec![]);
    assert_eq!(
        bundled["$defs"]["https://example.test/expr.json"],
        json!({ "type": "string", "minLength": 2 })
    );
    assert!(oracle_is_valid(
        &bundled,
        &json!({ "label": "ok", "expr": { "v": 1, "child": { "v": 2 } } })
    ));
    assert!(!oracle_is_valid(&bundled, &json!({ "label": "x" })));
    assert!(!oracle_is_valid(
        &bundled,
        &json!({ "expr": { "child": { "bad": true } } })
    ));
}

/// URL-mapped local bundling (`bundle_refs_with_url_mapping`) and remote HTTP
/// bundling (`bundle_refs_remote`) both deduplicate recursive resources into a
/// single hoisted `$defs` entry.
#[test]
fn url_mapping_bundling_deduplicates_recursive_resource() {
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("types")).unwrap();
    fs::write(
        dir.path().join("types/expr.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/types/expr.json",
            "type": "object",
            "properties": {
                "value": { "type": "string" },
                "child": { "$ref": "#" }
            },
            "additionalProperties": false
        })
        .to_string(),
    )
    .unwrap();
    let host_path = dir.path().join("host.json");
    fs::write(
        &host_path,
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/host.json",
            "type": "object",
            "properties": {
                "a": { "$ref": "https://example.test/types/expr.json" },
                "b": { "$ref": "https://example.test/types/expr.json", "minProperties": 1 }
            }
        })
        .to_string(),
    )
    .unwrap();

    let mut schema = load_schema(&host_path).unwrap();
    ucp_schema::bundle_refs_with_url_mapping(
        &mut schema,
        host_path.parent().unwrap(),
        dir.path(),
        "https://example.test",
    )
    .unwrap();

    assert_eq!(duplicate_ids(&schema), vec![]);
    assert!(oracle_is_valid(
        &schema,
        &json!({ "a": {}, "b": { "child": { "value": "ok" } } })
    ));
    assert!(!oracle_is_valid(&schema, &json!({ "a": {}, "b": {} })));
}

#[cfg(feature = "remote")]
#[test]
fn remote_bundling_deduplicates_recursive_resource() {
    let mut server = mockito::Server::new();
    let expr = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": format!("{}/expr.json", server.url()),
        "type": "object",
        "properties": {
            "value": { "type": "string" },
            "child": { "$ref": "#" }
        },
        "additionalProperties": false
    });
    let mock = server
        .mock("GET", "/expr.json")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(expr.to_string())
        .expect(1)
        .create();

    let mut schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": format!("{}/host.json", server.url()),
        "type": "object",
        "properties": {
            "a": { "$ref": "expr.json" },
            "b": { "$ref": "expr.json", "minProperties": 1 }
        }
    });
    ucp_schema::bundle_refs_remote(&mut schema, &format!("{}/host.json", server.url())).unwrap();
    mock.assert();

    assert_eq!(duplicate_ids(&schema), vec![]);
    assert!(oracle_is_valid(
        &schema,
        &json!({ "a": {}, "b": { "child": { "value": "ok" } } })
    ));
    assert!(!oracle_is_valid(&schema, &json!({ "a": {}, "b": {} })));
}

/// Composing multiple extensions that reach the same recursive external schema
/// (including an extension with its own internal recursive helper) and
/// `--def` selection with both `#` anchoring and a hoisted resource must emit
/// zero duplicate `$id`s and zero dangling `$ref`s.
#[test]
fn compose_and_def_selection_deduplicate_hoisted_embedded_resources() {
    let dir = TempDir::new().unwrap();
    let schemas = dir.path().join("schemas/shopping");
    fs::create_dir_all(&schemas).unwrap();

    fs::write(
        schemas.join("expr.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://ucp.dev/schemas/shopping/expr.json",
            "type": "object",
            "properties": {
                "value": { "type": "string" },
                "all_of": { "type": "array", "items": { "$ref": "#" } }
            },
            "additionalProperties": false
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        schemas.join("base.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://ucp.dev/schemas/shopping/base.json",
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": { "type": "string" },
                "constraints": { "$ref": "expr.json" }
            },
            "$defs": {
                "selected": {
                    "allOf": [
                        { "$ref": "#" },
                        { "type": "object", "properties": { "selected": { "type": "boolean" } } }
                    ]
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        schemas.join("ext1.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://ucp.dev/schemas/shopping/ext1.json",
            "$defs": {
                "dev.ucp.shopping.base": {
                    "allOf": [
                        { "$ref": "base.json" },
                        {
                            "type": "object",
                            "properties": { "tree": { "$ref": "#/$defs/node" } }
                        }
                    ]
                },
                "node": {
                    "type": "object",
                    "properties": { "next": { "$ref": "#/$defs/node" } },
                    "additionalProperties": false
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        schemas.join("ext2.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://ucp.dev/schemas/shopping/ext2.json",
            "$defs": {
                "dev.ucp.shopping.base": {
                    "allOf": [
                        { "$ref": "base.json" },
                        {
                            "type": "object",
                            "properties": { "extra_expr": { "$ref": "expr.json" } }
                        }
                    ]
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    // 1. Composition across two extensions reaching the same recursive resource.
    let payload = json!({
        "ucp": {
            "capabilities": {
                "dev.ucp.shopping.base": [
                    { "version": "2026-08-25", "schema": "https://ucp.dev/schemas/shopping/base.json" }
                ],
                "dev.ucp.shopping.ext1": [
                    { "version": "2026-08-25", "schema": "https://ucp.dev/schemas/shopping/ext1.json", "extends": "dev.ucp.shopping.base" }
                ],
                "dev.ucp.shopping.ext2": [
                    { "version": "2026-08-25", "schema": "https://ucp.dev/schemas/shopping/ext2.json", "extends": "dev.ucp.shopping.base" }
                ]
            }
        },
        "id": "b1",
        "constraints": { "all_of": [{ "value": "ok" }] },
        "extra_expr": { "all_of": [{ "value": "ok2" }] },
        "tree": { "next": {} }
    });
    let cfg = ucp_schema::SchemaBaseConfig {
        local_base: Some(dir.path()),
        remote_base: Some("https://ucp.dev"),
    };
    let composed = ucp_schema::compose_from_payload(&payload, &cfg).unwrap();
    assert_eq!(
        duplicate_ids(&composed),
        vec![],
        "composed schema must not duplicate hoisted $ids: {composed}"
    );
    assert!(oracle_is_valid(&composed, &payload));
    let mut bad = payload.clone();
    bad["extra_expr"] = json!({ "all_of": [{ "bogus": 1 }] });
    assert!(!oracle_is_valid(&composed, &bad));

    // 2. `--def` selection when `anchor_to_source` fires alongside a hoisted resource.
    let bundled_base = bundle(&schemas, "base.json");
    let def_opts = ucp_schema::ResolveOptions::new(ucp_schema::Direction::Response, "read")
        .def_name(Some("selected".to_string()));
    let selected = ucp_schema::select_operation_schema(&bundled_base, &def_opts).unwrap();
    assert_eq!(
        duplicate_ids(&selected),
        vec![],
        "select_operation_schema must not duplicate hoisted $ids: {selected}"
    );
    assert!(oracle_is_valid(
        &selected,
        &json!({ "id": "b1", "selected": true, "constraints": { "all_of": [{ "value": "ok" }] } })
    ));
    assert!(!oracle_is_valid(
        &selected,
        &json!({ "id": "b1", "constraints": { "all_of": [{ "bogus": 1 }] } })
    ));
}

/// Bundling an already-bundled compound schema is idempotent and needs no
/// external files on disk.
#[test]
fn bundling_already_bundled_compound_schema_is_idempotent() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("expr.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/expr.json",
            "type": "object",
            "properties": {
                "value": { "type": "string" },
                "child": { "$ref": "#" }
            },
            "additionalProperties": false
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("host.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/host.json",
            "type": "object",
            "properties": {
                "a": { "$ref": "expr.json" },
                "b": { "$ref": "expr.json" }
            }
        })
        .to_string(),
    )
    .unwrap();

    let mut bundled = bundle(dir.path(), "host.json");
    let empty_dir = TempDir::new().unwrap();
    bundle_refs(&mut bundled, empty_dir.path()).unwrap();

    assert_eq!(duplicate_ids(&bundled), vec![]);
    assert!(oracle_is_valid(
        &bundled,
        &json!({ "a": { "child": { "value": "ok" } }, "b": {} })
    ));
    assert!(!oracle_is_valid(
        &bundled,
        &json!({ "a": { "child": { "bogus": 1 } } })
    ));
}

/// Property names that collide with JSON Schema keywords (`definitions`,
/// `$defs`, `$id`, `$schema`, `default`) live inside the `properties` name map
/// and must not be stripped or skipped when materializing an external schema.
#[test]
fn materialized_properties_named_after_keywords_are_preserved() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("leaf.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/leaf.json",
            "type": "integer",
            "minimum": 1
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("glossary.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/glossary.json",
            "type": "object",
            "properties": {
                "definitions": { "type": "array", "items": { "type": "string" } },
                "$defs": { "type": "string" },
                "$id": { "type": "string" },
                "$schema": { "type": "string" },
                "default": { "$ref": "leaf.json" },
                "term": { "type": "string" }
            },
            "required": ["definitions"],
            "additionalProperties": false
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.path().join("root.json"),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/root.json",
            "type": "object",
            "properties": {
                "g": { "$ref": "glossary.json" }
            }
        })
        .to_string(),
    )
    .unwrap();

    let bundled = bundle(dir.path(), "root.json");
    assert_eq!(duplicate_ids(&bundled), vec![]);
    assert_eq!(count_orphan_schema(&bundled, true), 0);
    assert!(jsonschema::meta::validate(&bundled).is_ok());

    let props = &bundled["properties"]["g"]["properties"];
    for name in ["definitions", "$defs", "$id", "$schema", "default", "term"] {
        assert!(
            props.get(name).is_some(),
            "property {name:?} must survive materialization: {bundled}"
        );
    }

    assert!(oracle_is_valid(
        &bundled,
        &json!({
            "g": {
                "definitions": ["a"],
                "$defs": "ok",
                "$id": "ok",
                "$schema": "ok",
                "default": 2,
                "term": "t"
            }
        })
    ));
    assert!(
        !oracle_is_valid(&bundled, &json!({ "g": { "definitions": [123] } })),
        "definitions property schema must still validate array of strings"
    );
    assert!(
        !oracle_is_valid(
            &bundled,
            &json!({ "g": { "definitions": ["a"], "default": 0 } })
        ),
        "$ref inside property named `default` must still be bundled and enforced"
    );
}
