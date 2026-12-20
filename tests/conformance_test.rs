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

mod common;

use common::{fixture_schemas_dir, TempSchemaDir};
use serde_json::{json, Value};
use ucp_schema::{bundle_refs, load_schema};

/// Bundle `root` (a file inside `dir`) and return the self-contained schema.
fn bundle(dir: &TempSchemaDir, root: &str) -> Value {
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
    let dir = TempSchemaDir::new();
    dir.write_json(
        "a.json",
        &json!({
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
        }),
    );
    dir.write_json(
        "b.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/b.json",
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "properties": { "$ref": "a.json#/properties/properties" }
            },
            "additionalProperties": false
        }),
    );

    let bundled = bundle(&dir, "b.json");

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
    let dir = TempSchemaDir::new();
    dir.write_json(
        "amount.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/amount.json",
            "type": "integer",
            "maximum": 50
        }),
    );
    dir.write_json(
        "host.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/host.json",
            "type": "object",
            "properties": {
                "v": { "$ref": "amount.json", "maximum": 100 }
            }
        }),
    );

    let bundled = bundle(&dir, "host.json");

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
    let dir = TempSchemaDir::new();
    dir.write_json(
        "a.json",
        &json!({
            "$id": "https://example.test/a.json",
            "type": "object",
            "properties": { "b": { "$ref": "b.json" } },
            "additionalProperties": false
        }),
    );
    dir.write_json(
        "b.json",
        &json!({
            "$id": "https://example.test/b.json",
            "type": "object",
            "properties": { "a": { "$ref": "a.json" } },
            "additionalProperties": false
        }),
    );
    dir.write_json(
        "root.json",
        &json!({
            "type": "object",
            "properties": { "root": { "$ref": "a.json" } }
        }),
    );

    let bundled = bundle(&dir, "root.json");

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
    let dir = TempSchemaDir::new();
    dir.write_json(
        "amount.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/amount.json",
            "type": "integer",
            "minimum": 0
        }),
    );
    dir.write_json(
        "price.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/price.json",
            "type": "object",
            "properties": {
                "net": { "$ref": "amount.json" },
                "gross": { "$ref": "amount.json" }
            }
        }),
    );

    let bundled = bundle(&dir, "price.json");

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
    let dir = TempSchemaDir::new();
    dir.write_json(
        "leaf.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/leaf.json",
            "type": "string"
        }),
    );
    dir.write_json(
        "root.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/root.json",
            "type": "object",
            "properties": { "leaf": { "$ref": "leaf.json" } }
        }),
    );

    let bundled = bundle(&dir, "root.json");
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
    let dir = TempSchemaDir::new();
    dir.write_json("leaf.json", &json!({ "type": "integer" }));
    dir.write_json(
        "schema.json",
        &json!({
            "type": "object",
            "properties": { "leaf": { "$ref": "leaf.json" } }
        }),
    );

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
    let dir = TempSchemaDir::new();
    // `./phantom.json` deliberately does not exist: chasing it fails loudly.
    dir.write_json(
        "schema.json",
        &json!({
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
        }),
    );

    let bundled = bundle(&dir, "schema.json");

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
    let dir = TempSchemaDir::new();
    dir.write_json(
        "leaf.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/leaf.json",
            "type": "string"
        }),
    );
    dir.write_json(
        "schema.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/schema.json",
            "type": "object",
            "properties": {
                // Real reference with siblings: must hoist + re-merge.
                "name": { "$ref": "leaf.json", "description": "display name" },
                // Instance data that merely looks like one: must not move.
                "shape": { "const": { "$ref": "leaf.json", "extra": 1 } }
            }
        }),
    );

    let bundled = bundle(&dir, "schema.json");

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
    let dir = TempSchemaDir::new();
    dir.write_json(
        "leaf.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/leaf.json",
            "type": "integer",
            "minimum": 1
        }),
    );
    dir.write_json(
        "mid.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/mid.json",
            "type": "object",
            "properties": { "leaf": { "$ref": "leaf.json" } }
        }),
    );
    dir.write_json(
        "root.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/root.json",
            "type": "object",
            "properties": { "mid": { "$ref": "mid.json" } }
        }),
    );

    let bundled = bundle(&dir, "root.json");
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
    let dir = TempSchemaDir::new();
    dir.write_json(
        "outer/entry.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/shared/outer/entry.json",
            "$ref": "../shared/mid.json#/$defs/base"
        }),
    );
    dir.write_json(
        "shared/mid.json",
        &json!({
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
        }),
    );
    dir.write_json(
        "shared/leaf.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/shared/leaf.json",
            "type": "string",
            "pattern": "^[a-z]+$"
        }),
    );

    let bundled = bundle(&dir, "outer/entry.json");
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
    let dir = TempSchemaDir::new();
    let path = dir.write_json(
        "outer/entry.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/draft/shared/outer/entry.json",
            "$ref": "../shared/mid.json#/$defs/base"
        }),
    );
    dir.write_json(
        "shared/mid.json",
        &json!({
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
        }),
    );
    dir.write_json(
        "shared/leaf.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/draft/shared/leaf.json",
            "type": "string",
            "pattern": "^[a-z]+$"
        }),
    );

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
    let dir = TempSchemaDir::new();
    dir.write_json(
        "lib.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/lib.json",
            "$defs": {
                "base": { "type": "string", "minLength": 2 },
                "wrapper": {
                    "type": "object",
                    "properties": { "value": { "$ref": "#/$defs/base" } }
                }
            }
        }),
    );
    dir.write_json(
        "root.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/root.json",
            "type": "object",
            "properties": { "w": { "$ref": "lib.json#/$defs/wrapper" } }
        }),
    );

    let bundled = bundle(&dir, "root.json");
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
    let dir = TempSchemaDir::new();
    dir.write_json(
        "base.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/base.json",
            "type": "object",
            "required": ["id"],
            "properties": { "id": { "type": "string" } }
        }),
    );
    dir.write_json(
        "ext.json",
        &json!({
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
        }),
    );

    let bundled = bundle(&dir, "ext.json");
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
    let dir = TempSchemaDir::new();
    dir.write_json(
        "base.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/base.json",
            "type": "object",
            "properties": { "count": { "type": "string" } }
        }),
    );
    dir.write_json(
        "ext.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/ext.json",
            "allOf": [
                { "$ref": "base.json" },
                {
                    "type": "object",
                    "properties": { "count": { "type": "number" } }
                }
            ]
        }),
    );

    let bundled = bundle(&dir, "ext.json");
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
    let dir = TempSchemaDir::new();
    dir.write_json(
        "base.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/base.json",
            "type": "object",
            "properties": { "id": { "type": "string" } }
        }),
    );
    dir.write_json(
        "ext.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/ext.json",
            "allOf": [
                { "$ref": "base.json" },
                {
                    "type": "object",
                    "properties": { "note": { "type": "string" } }
                }
            ]
        }),
    );

    let bundled = bundle(&dir, "ext.json");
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

/// Strict resolution across a bundled external ref where both base and
/// extension declare the same nested object property, and the base property
/// references its own embedded `$defs` via a fragment `$ref`.
#[test]
fn strict_mode_merges_shared_object_property_across_bundled_allof_with_defs() {
    let dir = TempSchemaDir::new();
    dir.write_json(
        "base.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/base.json",
            "$defs": {
                "Icon": {
                    "type": "object",
                    "required": ["url"],
                    "properties": {
                        "url": { "type": "string" }
                    }
                }
            },
            "type": "object",
            "properties": {
                "id": { "type": "string" },
                "display": {
                    "type": "object",
                    "properties": {
                        "icon": { "$ref": "#/$defs/Icon" }
                    }
                }
            }
        }),
    );
    dir.write_json(
        "ext.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/ext.json",
            "allOf": [
                { "$ref": "base.json" },
                {
                    "type": "object",
                    "properties": {
                        "type": { "const": "card" },
                        "display": {
                            "type": "object",
                            "properties": {
                                "brand": { "type": "string" },
                                "last_digits": { "type": "string" }
                            }
                        }
                    }
                }
            ]
        }),
    );

    let bundled = bundle(&dir, "ext.json");
    let opts =
        ucp_schema::ResolveOptions::new(ucp_schema::Direction::Response, "read").strict(true);
    let resolved = ucp_schema::resolve(&bundled, &opts).expect("strict resolve succeeds");

    assert_eq!(
        resolved["properties"]["display"]["allOf"]
            .as_array()
            .map(Vec::len),
        Some(2),
        "bundled base and extension branches must both be composed into parent properties.display"
    );

    assert!(
        oracle_is_valid(
            &resolved,
            &json!({
                "id": "pi_1",
                "type": "card",
                "display": {
                    "icon": { "url": "https://example.test/card.png" },
                    "brand": "mastercard",
                    "last_digits": "5678"
                }
            })
        ),
        "strict mode must accept valid keys contributed across bundled allOf branches"
    );
    assert!(
        !oracle_is_valid(
            &resolved,
            &json!({
                "id": "pi_1",
                "type": "card",
                "display": {
                    "icon": { "url": "https://example.test/card.png", "extra": 1 },
                    "brand": "mastercard"
                }
            })
        ),
        "strict mode must still close $defs referenced from hoisted property"
    );
    assert!(
        !oracle_is_valid(
            &resolved,
            &json!({
                "id": "pi_1",
                "type": "card",
                "display": {
                    "brand": "mastercard",
                    "rich_text_description": "unexpected"
                }
            })
        ),
        "strict mode must reject undeclared keys on merged nested object"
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
    let dir = TempSchemaDir::new();
    dir.write_json(
        "capability.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/capability.json",
            "$defs": {
                "platform_schema": {
                    "type": "object",
                    "required": ["version"],
                    "properties": { "version": { "type": "string" } }
                }
            }
        }),
    );
    dir.write_json(
        "cap.json",
        &json!({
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
        }),
    );

    let bundled = bundle(&dir, "cap.json");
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
    let dir = TempSchemaDir::new();
    dir.write_json(
        "target.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/target.json",
            "type": "string",
            "minLength": 5
        }),
    );
    dir.write_json(
        "host.json",
        &json!({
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
        }),
    );

    let bundled = bundle(&dir, "host.json");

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
    let dir = TempSchemaDir::new();
    for (file, max) in [("one.json", 1), ("two.json", 2)] {
        dir.write_json(
            file,
            &json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "$id": "https://example.test/shared.json",
                "type": "integer",
                "maximum": max
            }),
        );
    }
    let path = dir.write_json(
        "root.json",
        &json!({
            "type": "object",
            "properties": {
                "a": { "$ref": "one.json" },
                "b": { "$ref": "two.json" }
            }
        }),
    );

    let mut schema = load_schema(&path).unwrap();
    let err = bundle_refs(&mut schema, path.parent().unwrap()).unwrap_err();
    let message = err.to_string();
    assert!(
        message.contains("claim the same canonical $id"),
        "expected duplicate-$id diagnostic, got: {message}"
    );
}

/// The masking sentinel is reserved everywhere: a schema key with that name
/// would otherwise be silently rewritten to `$ref` by the final unmask.
#[test]
fn sentinel_member_name_is_rejected_anywhere() {
    let dir = TempSchemaDir::new();
    let path = dir.write_json(
        "schema.json",
        &json!({
            "type": "object",
            "properties": {
                "__ucp_instance_ref__": { "type": "string" }
            }
        }),
    );

    let mut schema = load_schema(&path).unwrap();
    let err = bundle_refs(&mut schema, path.parent().unwrap()).unwrap_err();
    assert!(err.to_string().contains("reserved member name"));
}

// ---------------------------------------------------------------------------
// Scenarios adopted from the reported bundler defects (issues #43, #45, #46
// and the accompanying PRs #44, #47, #51), distilled to self-contained
// fixtures and locked as verdict assertions. Fixture shape mirrors the
// shipped chain: checkout.json -> payment.json ->
// payment_instrument.json#/$defs/selected_payment_instrument, whose
// allOf[0] is `$ref: "#"` (the instrument file's own root).
// ---------------------------------------------------------------------------

fn write_instrument_chain() -> TempSchemaDir {
    let dir = TempSchemaDir::new();
    dir.write_json(
        "instrument.json",
        &json!({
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
        }),
    );
    dir.write_json(
        "payment.json",
        &json!({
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
        }),
    );
    dir.write_json(
        "checkout.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/checkout.json",
            "type": "object",
            "properties": { "payment": { "$ref": "payment.json" } }
        }),
    );
    dir
}

/// Issue #43, false accept: an instrument with none of the required fields
/// must fail — under the old bundler `#` bound to the inlining file, so the
/// instrument base schema never applied.
#[test]
fn instrument_chain_rejects_missing_required_fields() {
    let dir = write_instrument_chain();
    let bundled = bundle(&dir, "checkout.json");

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
    let dir = write_instrument_chain();
    let bundled = bundle(&dir, "checkout.json");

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
    let dir = write_instrument_chain();
    let bundled = bundle(&dir, "checkout.json");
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
    let dir = write_instrument_chain();
    dir.write_json(
        "good-inst.json",
        &json!({ "id": "i1", "handler_id": "h", "type": "card" }),
    );
    dir.write_json("bad-inst.json", &json!({ "selected": true }));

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
    let dir = TempSchemaDir::new();
    dir.write_json(
        "recursive.json",
        &json!({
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
        }),
    );

    let bundled = bundle(&dir, "recursive.json");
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
    let dir = TempSchemaDir::new();
    dir.copy_from(
        fixture_schemas_dir().join("shopping/checkout.json"),
        "schemas/shopping/checkout.json",
    );
    dir.write_json(
        "schemas/shopping/treeext.json",
        &json!({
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
        }),
    );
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
    dir.write_json("good.json", &payload);
    let mut bad = payload;
    bad["category_tree"]["children"][0]["bogus_key"] = json!(1);
    dir.write_json("bad.json", &bad);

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
    let dir = TempSchemaDir::new();
    dir.copy_from(
        fixture_schemas_dir().join("shopping/checkout.json"),
        "schemas/shopping/checkout.json",
    );
    dir.write_json(
        "schemas/shopping/acycext.json",
        &json!({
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
        }),
    );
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
    dir.write_json("good.json", &payload);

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
    let dir = TempSchemaDir::new();
    // A: the grammar. `anyOf` is a property name; its items recurse to A's root.
    dir.write_json(
        "a.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/a.json",
            "type": "object",
            "properties": {
                "required": { "type": "array", "items": { "type": "string" } },
                "anyOf": { "type": "array", "minItems": 1, "items": { "$ref": "#" } }
            },
            "additionalProperties": false
        }),
    );
    // B: the binding. Admits `path` at its own root only.
    dir.write_json(
        "b.json",
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/b.json",
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "required": { "type": "array", "items": { "type": "string" } },
                "anyOf": { "type": "array", "minItems": 1, "items": { "$ref": "a.json" } }
            },
            "additionalProperties": false
        }),
    );

    let bundled = bundle(&dir, "b.json");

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
