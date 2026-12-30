//! CLI integration tests for ucp-schema binary.

mod common;

use assert_cmd::Command;
use common::{fixture_schemas_dir, TempSchemaDir};
use predicates::prelude::*;
use std::fs;

fn cmd() -> Command {
    Command::new(assert_cmd::cargo::cargo_bin!("ucp-schema"))
}

mod resolve_command {
    use super::*;

    #[test]
    fn basic_resolve() {
        let dir = TempSchemaDir::new();
        let schema = dir.write_str(
            "schema.json",
            r#"{
                "type": "object",
                "properties": {
                    "id": { "type": "string", "ucp_request": "required" },
                    "name": { "type": "string" }
                }
            }"#,
        );

        cmd()
            .args([
                "resolve",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "create",
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains(r#""required":["id"]"#));
    }

    #[test]
    fn resolve_with_pretty() {
        let dir = TempSchemaDir::new();
        let schema = dir.write_str(
            "schema.json",
            r#"{"type":"object","properties":{"id":{"type":"string"}}}"#,
        );

        cmd()
            .args([
                "resolve",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "create",
                "--pretty",
            ])
            .assert()
            .success()
            // Pretty output has newlines and indentation
            .stdout(predicate::str::contains("{\n"));
    }

    #[test]
    fn resolve_with_output_file() {
        let dir = TempSchemaDir::new();
        let schema = dir.write_str(
            "schema.json",
            r#"{"type":"object","properties":{"id":{"type":"string"}}}"#,
        );
        let output = dir.path().join("output.json");

        cmd()
            .args([
                "resolve",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "create",
                "--output",
                output.to_str().unwrap(),
            ])
            .assert()
            .success()
            .stdout(predicate::str::is_empty());

        // Verify file was written
        let content = fs::read_to_string(&output).unwrap();
        assert!(content.contains(r#""type":"object""#));
    }

    #[test]
    fn resolve_strips_annotations() {
        let dir = TempSchemaDir::new();
        let schema = dir.write_str(
            "schema.json",
            r#"{
                "type": "object",
                "properties": {
                    "id": { "type": "string", "ucp_request": "required" }
                }
            }"#,
        );

        cmd()
            .args([
                "resolve",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "create",
            ])
            .assert()
            .success()
            // Should not contain UCP annotations in output
            .stdout(predicate::str::contains("ucp_request").not());
    }

    #[test]
    fn resolve_omits_field() {
        let dir = TempSchemaDir::new();
        let schema = dir.write_str(
            "schema.json",
            r#"{
                "type": "object",
                "properties": {
                    "id": { "type": "string", "ucp_request": "omit" },
                    "name": { "type": "string" }
                }
            }"#,
        );

        cmd()
            .args([
                "resolve",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "create",
            ])
            .assert()
            .success()
            // Should not contain "id" property in output
            .stdout(predicate::str::contains(r#""id""#).not())
            .stdout(predicate::str::contains(r#""name""#));
    }

    #[test]
    fn resolve_response_direction() {
        let dir = TempSchemaDir::new();
        let schema = dir.write_str(
            "schema.json",
            r#"{
                "type": "object",
                "properties": {
                    "id": { "type": "string", "ucp_response": "required" }
                }
            }"#,
        );

        cmd()
            .args([
                "resolve",
                schema.to_str().unwrap(),
                "--response",
                "--op",
                "read",
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains(r#""required":["id"]"#));
    }

    #[test]
    fn resolve_operation_case_insensitive() {
        let dir = TempSchemaDir::new();
        let schema = dir.write_str(
            "schema.json",
            r#"{
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "ucp_request": { "create": "required", "update": "omit" }
                    }
                }
            }"#,
        );

        // Using uppercase CREATE should work and match "create"
        cmd()
            .args([
                "resolve",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "CREATE",
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains(r#""required":["id"]"#));
    }
}

mod validate_command {
    use super::*;

    #[test]
    fn validate_valid_payload() {
        let dir = TempSchemaDir::new();
        let schema = dir.write_str(
            "schema.json",
            r#"{
                "type": "object",
                "properties": {
                    "name": { "type": "string", "ucp_request": "required" }
                }
            }"#,
        );
        let payload = dir.write_str("payload.json", r#"{"name": "test"}"#);

        cmd()
            .args([
                "validate",
                payload.to_str().unwrap(),
                "--schema",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "create",
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains("Valid"));
    }

    #[test]
    fn validate_missing_required_field() {
        let dir = TempSchemaDir::new();
        let schema = dir.write_str(
            "schema.json",
            r#"{
                "type": "object",
                "properties": {
                    "name": { "type": "string", "ucp_request": "required" }
                }
            }"#,
        );
        let payload = dir.write_str("payload.json", r#"{}"#);

        cmd()
            .args([
                "validate",
                payload.to_str().unwrap(),
                "--schema",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "create",
            ])
            .assert()
            .code(1)
            .stderr(predicate::str::contains("Validation failed"));
    }

    #[test]
    fn validate_keeps_else_of_a_conditional_on_an_omitted_field() {
        let dir = tempfile::TempDir::new().unwrap();
        let write = |name: &str, content: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, content).unwrap();
            path
        };
        let schema = write(
            "schema.json",
            r#"{
                "type": "object",
                "properties": {
                    "status": { "type": "string", "ucp_request": "omit" },
                    "note": { "type": "string" }
                },
                "allOf": [
                    { "if": { "required": ["status"] }, "then": {}, "else": { "required": ["note"] } },
                    { "required": [] }
                ]
            }"#,
        );
        let validate = |payload: &str| {
            let payload = write("payload.json", payload);
            cmd()
                .args([
                    "validate",
                    payload.to_str().unwrap(),
                    "--schema",
                    schema.to_str().unwrap(),
                    "--request",
                    "--op",
                    "create",
                ])
                .assert()
        };
        validate("{}")
            .code(1)
            .stderr(predicate::str::contains("note"));
        validate(r#"{"note": "x"}"#)
            .success()
            .stdout(predicate::str::contains("Valid"));
    }

    #[test]
    fn validate_schema_agrees_with_resolve_on_a_one_branch_all_of() {
        // validate --schema bundles the schema, which moves the branch's
        // if/then onto the object. Both paths must prune it.
        let dir = tempfile::TempDir::new().unwrap();
        let write = |name: &str, content: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, content).unwrap();
            path
        };
        let schema = write(
            "schema.json",
            r#"{
                "type": "object",
                "properties": {
                    "status": { "type": "string", "ucp_request": "omit" },
                    "note": { "type": "string" }
                },
                "allOf": [
                    { "if": { "required": ["status"] }, "then": { "required": ["note"] } }
                ]
            }"#,
        );
        let payload = write("payload.json", r#"{"status": "done"}"#);
        let output = cmd()
            .args([
                "resolve",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "create",
            ])
            .output()
            .unwrap();
        assert!(output.status.success());
        let resolved = write("resolved.json", &String::from_utf8(output.stdout).unwrap());

        for s in [&schema, &resolved] {
            cmd()
                .args([
                    "validate",
                    payload.to_str().unwrap(),
                    "--schema",
                    s.to_str().unwrap(),
                    "--request",
                    "--op",
                    "create",
                ])
                .assert()
                .success()
                .stdout(predicate::str::contains("Valid"));
        }
    }

    #[test]
    fn validate_schema_agrees_with_resolve_on_siblings_of_a_pruned_conditional() {
        // Pruning strips only the branch's if/then; its `required` must hold
        // in both resolve and validate --schema.
        let dir = tempfile::TempDir::new().unwrap();
        let write = |name: &str, content: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, content).unwrap();
            path
        };
        let schema = write(
            "schema.json",
            r#"{
                "type": "object",
                "properties": {
                    "status": { "type": "string", "ucp_request": "omit" },
                    "confirmation": { "type": "string" },
                    "note": { "type": "string" }
                },
                "allOf": [
                    {
                        "required": ["note"],
                        "if": { "required": ["status"] },
                        "then": { "required": ["confirmation"] }
                    }
                ]
            }"#,
        );
        let resolve = |direction: &str| {
            let output = cmd()
                .args([
                    "resolve",
                    schema.to_str().unwrap(),
                    direction,
                    "--op",
                    "create",
                ])
                .output()
                .unwrap();
            assert!(output.status.success());
            write(
                &format!("resolved{direction}.json"),
                &String::from_utf8(output.stdout).unwrap(),
            )
        };
        let validate = |s: &std::path::Path, direction: &str, payload: &str| {
            let payload = write("payload.json", payload);
            cmd()
                .args([
                    "validate",
                    payload.to_str().unwrap(),
                    "--schema",
                    s.to_str().unwrap(),
                    direction,
                    "--op",
                    "create",
                ])
                .assert()
        };

        let resolved = resolve("--request");
        for s in [&schema, &resolved] {
            validate(s, "--request", "{}")
                .code(1)
                .stderr(predicate::str::contains("note"));
            validate(s, "--request", r#"{"note": "x"}"#)
                .success()
                .stdout(predicate::str::contains("Valid"));
            validate(s, "--request", r#"{"note": "x", "status": "done"}"#)
                .success()
                .stdout(predicate::str::contains("Valid"));
        }

        // The response keeps the conditional.
        let resolved = resolve("--response");
        for s in [&schema, &resolved] {
            validate(s, "--response", r#"{"note": "x", "status": "done"}"#)
                .code(1)
                .stderr(predicate::str::contains("confirmation"));
            validate(
                s,
                "--response",
                r#"{"note": "x", "status": "done", "confirmation": "c"}"#,
            )
            .success()
            .stdout(predicate::str::contains("Valid"));
        }
    }

    #[test]
    fn validate_schema_agrees_with_resolve_next_to_a_ref() {
        // A `$ref` sibling keeps the allOf from being flattened; resolve and
        // validate --schema must still give the same verdict.
        let dir = tempfile::TempDir::new().unwrap();
        let write = |name: &str, content: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, content).unwrap();
            path
        };
        write(
            "base.json",
            r#"{
                "type": "object",
                "properties": {
                    "status": { "type": "string" },
                    "note": { "type": "string" }
                }
            }"#,
        );
        let schema = write(
            "schema.json",
            r#"{
                "type": "object",
                "properties": {
                    "status": { "type": "string", "ucp_request": "omit" },
                    "note": { "type": "string" }
                },
                "allOf": [
                    { "$ref": "base.json" },
                    { "if": { "required": ["status"] }, "then": { "required": ["note"] } }
                ]
            }"#,
        );
        let payload = write("payload.json", r#"{"status": "done"}"#);
        let output = cmd()
            .args([
                "resolve",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "create",
            ])
            .output()
            .unwrap();
        assert!(output.status.success());
        // Saved next to base.json so its `$ref` still resolves.
        let resolved = write("resolved.json", &String::from_utf8(output.stdout).unwrap());

        for s in [&schema, &resolved] {
            cmd()
                .args([
                    "validate",
                    payload.to_str().unwrap(),
                    "--schema",
                    s.to_str().unwrap(),
                    "--request",
                    "--op",
                    "create",
                ])
                .assert()
                .success()
                .stdout(predicate::str::contains("Valid"));
        }
    }

    #[test]
    fn validate_rejects_a_schema_whose_required_is_not_an_array() {
        // A malformed `required` used to be rewritten to an empty array during
        // resolution, so the constraint vanished and an instance missing the
        // field validated cleanly. The authored value now survives, the
        // validator refuses the schema, and the run exits 2 rather than 0.
        let dir = TempSchemaDir::new();
        let schema = dir.write_str(
            "schema.json",
            r#"{
                "type": "object",
                "properties": { "name": { "type": "string" } },
                "required": "name"
            }"#,
        );
        let payload = dir.write_str("payload.json", r#"{}"#);

        cmd()
            .args([
                "validate",
                payload.to_str().unwrap(),
                "--schema",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "create",
            ])
            .assert()
            .code(2)
            .stderr(predicate::str::contains("invalid schema"));
    }

    #[test]
    fn validate_wrong_type() {
        let dir = TempSchemaDir::new();
        let schema = dir.write_str(
            "schema.json",
            r#"{
                "type": "object",
                "properties": {
                    "age": { "type": "number" }
                }
            }"#,
        );
        let payload = dir.write_str("payload.json", r#"{"age": "not-a-number"}"#);

        cmd()
            .args([
                "validate",
                payload.to_str().unwrap(),
                "--schema",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "create",
            ])
            .assert()
            .code(1)
            .stderr(predicate::str::contains("Validation failed"));
    }

    #[test]
    fn validate_additional_property_rejected() {
        let dir = TempSchemaDir::new();
        let schema = dir.write_str(
            "schema.json",
            r#"{
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "id": { "type": "string", "ucp_request": "omit" },
                    "name": { "type": "string" }
                }
            }"#,
        );
        // Try to send "id" which is omitted - should be rejected as additional property
        let payload = dir.write_str("payload.json", r#"{"name": "test", "id": "123"}"#);

        cmd()
            .args([
                "validate",
                payload.to_str().unwrap(),
                "--schema",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "create",
            ])
            .assert()
            .code(1);
    }

    #[test]
    fn validate_json_output_valid() {
        let dir = TempSchemaDir::new();
        let schema = dir.write_str(
            "schema.json",
            r#"{
                "type": "object",
                "properties": {
                    "name": { "type": "string" }
                }
            }"#,
        );
        let payload = dir.write_str("payload.json", r#"{"name": "test"}"#);

        cmd()
            .args([
                "validate",
                payload.to_str().unwrap(),
                "--schema",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "create",
                "--json",
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains(r#"{"valid":true}"#));
    }

    #[test]
    fn validate_json_output_invalid() {
        let dir = TempSchemaDir::new();
        let schema = dir.write_str(
            "schema.json",
            r#"{
                "type": "object",
                "properties": {
                    "name": { "type": "string", "ucp_request": "required" }
                }
            }"#,
        );
        let payload = dir.write_str("payload.json", r#"{}"#);

        cmd()
            .args([
                "validate",
                payload.to_str().unwrap(),
                "--schema",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "create",
                "--json",
            ])
            .assert()
            .code(1)
            .stdout(predicate::str::contains(r#""valid":false"#))
            .stdout(predicate::str::contains(r#""errors":"#));
    }

    #[test]
    fn validate_json_output_file_error() {
        let dir = TempSchemaDir::new();
        let payload = dir.write_str("payload.json", r#"{}"#);

        cmd()
            .args([
                "validate",
                payload.to_str().unwrap(),
                "--schema",
                "/nonexistent/schema.json",
                "--request",
                "--op",
                "create",
                "--json",
            ])
            .assert()
            .code(3)
            .stdout(predicate::str::contains(r#""valid":false"#))
            .stdout(predicate::str::contains(r#""errors":"#));
    }

    fn validate_stdin(args: &[&str], stdin: &str) -> assert_cmd::assert::Assert {
        cmd()
            .args(["validate", "-"])
            .args(args)
            .write_stdin(stdin.to_owned())
            .assert()
    }

    #[test]
    fn validate_enforces_formats_and_supports_stdin_modes() {
        let dir = TempSchemaDir::new();
        let fmt_schema = dir.write_str(
            "fmt.json",
            r#"{"type":"object","properties":{"endpoint":{"type":"string","format":"uri"},"ts":{"type":"string","format":"date-time"},"email":{"type":"string","format":"email"}}}"#,
        );
        let fmt_args = [
            "--schema",
            fmt_schema.to_str().unwrap(),
            "--request",
            "-o",
            "create",
        ];
        validate_stdin(
            &fmt_args,
            r#"{"endpoint":"https://ucp.dev/ucp","ts":"2026-08-25T10:00:00Z","email":"a@b.co"}"#,
        )
        .success();
        for bad in [
            r#"{"endpoint":"not a uri"}"#,
            r#"{"ts":"not-a-timestamp"}"#,
            r#"{"email":"bad-email"}"#,
        ] {
            validate_stdin(&fmt_args, bad)
                .code(1)
                .stderr(predicate::str::contains("Validation failed"));
        }

        let blob_schema = dir.write_str(
            "blob.json",
            r#"{"type":"object","properties":{"blob":{"type":"string"}},"required":["blob"]}"#,
        );
        let blob_s = blob_schema.to_str().unwrap();
        let large = format!(r#"{{"blob":"{}"}}"#, "x".repeat(80 * 1024));
        validate_stdin(
            &["--schema", blob_s, "--request", "-o", "create", "-v"],
            &large,
        )
        .success()
        .stderr(predicate::str::contains(
            "[load] reading payload from stdin",
        ));

        let resp =
            fs::read_to_string("tests/fixtures/compose/response_checkout_only.json").unwrap();
        validate_stdin(
            &[
                "-o",
                "read",
                "--schema-local-base",
                "tests/fixtures/compose",
            ],
            &resp,
        )
        .success();

        dir.copy_from(
            fixture_schemas_dir().join("shopping/checkout.json"),
            "schemas/shopping/checkout.json",
        );
        dir.write_str(
            "profile.json",
            r#"{"ucp":{"version":"2026-01-11","capabilities":{"dev.ucp.shopping.checkout":[{"version":"2026-01-11","schema":"https://ucp.dev/schemas/shopping/checkout.json"}]}}}"#,
        );
        let base = dir.path().to_str().unwrap();
        let prof = "https://ucp.dev/profile.json";
        validate_stdin(
            &[
                "--profile",
                prof,
                "-o",
                "create",
                "--schema-local-base",
                base,
            ],
            r#"{"line_items":[{"sku":"SKU1","quantity":1}]}"#,
        )
        .success();
        validate_stdin(
            &["-o", "create", "--schema-local-base", base],
            r#"{"meta":{"profile":"https://ucp.dev/profile.json"},"checkout":{"line_items":[{"sku":"SKU1","quantity":1}]}}"#,
        )
        .success();

        validate_stdin(
            &["--schema", blob_s, "--request", "-o", "create", "--json"],
            "",
        )
        .code(2)
        .stdout(predicate::str::contains(r#""valid":false"#));
        validate_stdin(
            &["--schema", blob_s, "--request", "-o", "create"],
            "{invalid",
        )
        .code(2)
        .stderr(predicate::str::contains("invalid JSON"));

        dir.write_str("-", r#"{"blob":"on-disk"}"#);
        cmd()
            .current_dir(dir.path())
            .args([
                "validate",
                "./-",
                "--schema",
                blob_s,
                "--request",
                "-o",
                "create",
            ])
            .write_stdin("not json")
            .assert()
            .success();
    }
}

mod error_handling {
    use super::*;

    #[test]
    fn file_not_found() {
        cmd()
            .args([
                "resolve",
                "/nonexistent/schema.json",
                "--request",
                "--op",
                "create",
            ])
            .assert()
            .code(3)
            .stderr(
                predicate::str::contains("not found").or(predicate::str::contains("No such file")),
            );
    }

    #[test]
    fn invalid_json_schema() {
        let dir = TempSchemaDir::new();
        let schema = dir.write_str("bad.json", r#"{ not valid json"#);

        cmd()
            .args([
                "resolve",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "create",
            ])
            .assert()
            .code(2);
    }

    #[test]
    fn invalid_annotation_type() {
        let dir = TempSchemaDir::new();
        let schema = dir.write_str(
            "schema.json",
            r#"{
                "type": "object",
                "properties": {
                    "id": { "type": "string", "ucp_request": 123 }
                }
            }"#,
        );

        cmd()
            .args([
                "resolve",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "create",
            ])
            .assert()
            .code(2)
            .stderr(predicate::str::contains("annotation"));
    }

    #[test]
    fn unknown_visibility_value() {
        let dir = TempSchemaDir::new();
        let schema = dir.write_str(
            "schema.json",
            r#"{
                "type": "object",
                "properties": {
                    "id": { "type": "string", "ucp_request": "readonly" }
                }
            }"#,
        );

        cmd()
            .args([
                "resolve",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "create",
            ])
            .assert()
            .code(2)
            .stderr(predicate::str::contains("unknown visibility"));
    }
}

mod required_args {
    use super::*;

    #[test]
    fn missing_direction_flag() {
        let dir = TempSchemaDir::new();
        let schema = dir.write_str("schema.json", r#"{"type":"object"}"#);

        cmd()
            .args(["resolve", schema.to_str().unwrap(), "--op", "create"])
            .assert()
            .failure()
            .stderr(
                predicate::str::contains("--request").or(predicate::str::contains("--response")),
            );
    }

    #[test]
    fn missing_op_flag() {
        let dir = TempSchemaDir::new();
        let schema = dir.write_str("schema.json", r#"{"type":"object"}"#);

        cmd()
            .args(["resolve", schema.to_str().unwrap(), "--request"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("--op"));
    }

    #[test]
    fn conflicting_direction_flags() {
        let dir = TempSchemaDir::new();
        let schema = dir.write_str("schema.json", r#"{"type":"object"}"#);

        cmd()
            .args([
                "resolve",
                schema.to_str().unwrap(),
                "--request",
                "--response",
                "--op",
                "create",
            ])
            .assert()
            .failure()
            .stderr(predicate::str::contains("cannot be used with"));
    }

    #[test]
    fn missing_schema_path() {
        cmd()
            .args(["resolve", "--request", "--op", "create"])
            .assert()
            .failure();
    }

    #[test]
    fn missing_payload_for_validate() {
        // Payload is now required positional argument
        cmd()
            .args(["validate", "--request", "--op", "create"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("PAYLOAD"));
    }
}

mod help_and_version {
    use super::*;

    #[test]
    fn help_flag() {
        cmd()
            .arg("--help")
            .assert()
            .success()
            .stdout(predicate::str::contains("Resolve and validate UCP schema"));
    }

    #[test]
    fn version_flag() {
        cmd()
            .arg("--version")
            .assert()
            .success()
            .stdout(predicate::str::contains("ucp-schema"));
    }

    #[test]
    fn resolve_help() {
        cmd()
            .args(["resolve", "--help"])
            .assert()
            .success()
            .stdout(predicate::str::contains("--request"))
            .stdout(predicate::str::contains("--response"))
            .stdout(predicate::str::contains("--op"))
            .stdout(predicate::str::contains("--schema-local-base"))
            .stdout(predicate::str::contains("--schema-remote-base"));
    }

    #[test]
    fn validate_help() {
        cmd()
            .args(["validate", "--help"])
            .assert()
            .success()
            .stdout(predicate::str::contains("--request"))
            .stdout(predicate::str::contains("--response"))
            .stdout(predicate::str::contains("--op"));
    }
}

mod fixtures {
    use super::*;

    #[test]
    fn resolve_checkout_fixture_create() {
        let fixture = "tests/fixtures/checkout.json";

        cmd()
            .args(["resolve", fixture, "--request", "--op", "create"])
            .assert()
            .success()
            // line_items is required for create
            .stdout(predicate::str::contains("line_items"));
    }

    #[test]
    fn resolve_checkout_fixture_update() {
        let fixture = "tests/fixtures/checkout.json";

        cmd()
            .args(["resolve", fixture, "--request", "--op", "update"])
            .assert()
            .success()
            // id is required for update
            .stdout(predicate::str::contains(r#""required":["id"]"#));
    }

    #[test]
    fn validate_checkout_create_valid() {
        let dir = TempSchemaDir::new();
        let payload = dir.write_str(
            "payload.json",
            r#"{
                "line_items": [
                    { "sku": "ABC123", "quantity": 2 }
                ]
            }"#,
        );

        cmd()
            .args([
                "validate",
                payload.to_str().unwrap(),
                "--schema",
                "tests/fixtures/checkout.json",
                "--request",
                "--op",
                "create",
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains("Valid"));
    }

    #[test]
    fn validate_checkout_create_missing_required() {
        let dir = TempSchemaDir::new();
        // Missing line_items which is required for create
        let payload = dir.write_str("payload.json", r#"{}"#);

        cmd()
            .args([
                "validate",
                payload.to_str().unwrap(),
                "--schema",
                "tests/fixtures/checkout.json",
                "--request",
                "--op",
                "create",
            ])
            .assert()
            .code(1)
            .stderr(predicate::str::contains("Validation failed"));
    }
}

/// Bundle flag tests - resolve external $refs
mod bundle {
    use super::*;

    #[test]
    fn bundle_resolves_external_ref() {
        let dir = TempSchemaDir::new();

        // Create a referenced type schema
        dir.write_str(
            "types/buyer.json",
            r#"{"type":"object","properties":{"email":{"type":"string"}}}"#,
        );

        // Create main schema with $ref
        let schema = dir.write_str(
            "schema.json",
            r#"{
                "type": "object",
                "properties": {
                    "buyer": { "$ref": "types/buyer.json" }
                }
            }"#,
        );

        cmd()
            .args([
                "resolve",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "create",
                "--bundle",
            ])
            .assert()
            .success()
            // $ref should be resolved, email property should be present
            .stdout(predicate::str::contains(r#""email""#))
            // No $ref should remain (except self-refs)
            .stdout(predicate::str::contains(r#""$ref":"types/buyer.json""#).not());
    }

    // The base URI is built with `Url::from_directory_path`, which percent-
    // encodes. Decoding it by stripping the `file://` prefix as text inverts
    // neither the encoding nor Windows' `file:///C:/x` drive-letter form, so
    // external refs failed to load from any path needing either. A space is
    // the portable stand-in: it reproduces on every platform, where the
    // drive-letter half only reproduces on Windows.
    #[test]
    fn bundle_resolves_external_ref_from_a_percent_encoded_path() {
        let dir = TempSchemaDir::new();
        dir.write_str(
            "schema dir/types/buyer.json",
            r#"{"type":"object","properties":{"email":{"type":"string"}}}"#,
        );
        let schema = dir.write_str(
            "schema dir/schema.json",
            r#"{"type":"object","properties":{"buyer":{"$ref":"types/buyer.json"}}}"#,
        );

        cmd()
            .args([
                "resolve",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "create",
                "--bundle",
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains(r#""email""#));
    }

    #[test]
    fn bundle_resolves_fragment_ref() {
        let dir = TempSchemaDir::new();

        // Create schema with $defs
        dir.write_str(
            "types/common.json",
            r#"{
                "$defs": {
                    "address": {
                        "type": "object",
                        "properties": {
                            "street": { "type": "string" }
                        }
                    }
                }
            }"#,
        );

        // Reference specific $def with fragment
        let schema = dir.write_str(
            "schema.json",
            r#"{
                "type": "object",
                "properties": {
                    "shipping": { "$ref": "types/common.json#/$defs/address" }
                }
            }"#,
        );

        cmd()
            .args([
                "resolve",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "create",
                "--bundle",
            ])
            .assert()
            .success()
            // Fragment should be resolved, street property should be present
            .stdout(predicate::str::contains(r#""street""#));
    }

    #[test]
    fn bundle_preserves_self_root_ref() {
        let dir = TempSchemaDir::new();

        // Create schema with self-root ref (recursive type)
        dir.write_str(
            "types/node.json",
            r##"{
                "type": "object",
                "properties": {
                    "value": { "type": "string" },
                    "children": {
                        "type": "array",
                        "items": { "$ref": "#" }
                    }
                }
            }"##,
        );

        let schema = dir.write_str(
            "schema.json",
            r#"{
                "type": "object",
                "properties": {
                    "tree": { "$ref": "types/node.json" }
                }
            }"#,
        );

        let output = cmd()
            .args([
                "resolve",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "create",
                "--bundle",
            ])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        // The recursion is retained as a reference (it cannot be inlined) and
        // still denotes node.json's root, not the bundling document's root.
        // Asserted as verdicts: the retained ref's text is a bundling detail.
        let bundled: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert!(bundled.to_string().contains(r##""$ref":"#/definitions/"##));
        let validator = jsonschema::validator_for(&bundled).unwrap();
        let deep = |value: serde_json::Value| serde_json::json!({"tree":{"children":[{"children":[{"value": value}]}]}});
        assert!(validator.is_valid(&deep(serde_json::json!("leaf"))));
        assert!(!validator.is_valid(&deep(serde_json::json!(1))));
        assert!(validator.is_valid(&serde_json::json!({"tree":{"children":[{"tree":1}]}})));
    }

    #[test]
    fn bundle_resolves_internal_refs_in_external_files() {
        let dir = TempSchemaDir::new();

        // External file with internal $defs reference
        dir.write_str(
            "types/wrapper.json",
            r##"{
                "$defs": {
                    "inner": {
                        "type": "string",
                        "minLength": 1
                    }
                },
                "type": "object",
                "properties": {
                    "data": { "$ref": "#/$defs/inner" }
                }
            }"##,
        );

        let schema = dir.write_str(
            "schema.json",
            r#"{
                "type": "object",
                "properties": {
                    "wrapped": { "$ref": "types/wrapper.json" }
                }
            }"#,
        );

        cmd()
            .args([
                "resolve",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "create",
                "--bundle",
            ])
            .assert()
            .success()
            // Internal ref should be resolved
            .stdout(predicate::str::contains(r#""minLength""#));
    }

    #[test]
    fn bundle_resolves_internal_defs_in_root_schema() {
        let dir = TempSchemaDir::new();

        // Root schema with $defs and an internal $ref — the ref should be inlined
        let schema = dir.write_str(
            "schema.json",
            r##"{
                "$defs": {
                    "search_filter": {
                        "type": "object",
                        "properties": {
                            "available": { "type": "boolean" }
                        }
                    }
                },
                "type": "object",
                "properties": {
                    "search_filters": {
                        "allOf": [
                            { "$ref": "#/$defs/search_filter" }
                        ]
                    }
                }
            }"##,
        );

        let assert = cmd()
            .args([
                "resolve",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "create",
                "--bundle",
            ])
            .assert()
            .success();

        let stdout = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
        let bundled: serde_json::Value = serde_json::from_str(&stdout).unwrap();

        // The internal #/$defs/ ref is inlined and the single-branch allOf
        // wrapper is collapsed (a one-branch allOf is the same conjunction).
        let filters = &bundled["properties"]["search_filters"];
        assert!(
            filters.get("$ref").is_none() && filters.get("allOf").is_none(),
            "Internal #/$defs/ ref should be inlined flat, got: {filters}"
        );
        assert!(
            filters["properties"]["available"]["type"].as_str() == Some("boolean"),
            "Inlined def should contain 'available: boolean', got: {filters}"
        );
    }

    #[test]
    fn bundle_retains_cross_file_recursion_as_refs() {
        let dir = TempSchemaDir::new();

        // Mutual recursion across files: legal JSON Schema (e.g. trees, graphs).
        // The bundler must retain the cycle as a `$ref` with resource identity
        // intact instead of erroring, and the result must validate correctly.
        dir.write_str(
            "types/a.json",
            r#"{"$id":"https://example.test/types/a.json","type":"object","properties":{"b":{"$ref":"b.json"}},"additionalProperties":false}"#,
        );
        dir.write_str(
            "types/b.json",
            r#"{"$id":"https://example.test/types/b.json","type":"object","properties":{"a":{"$ref":"a.json"}},"additionalProperties":false}"#,
        );

        let schema = dir.write_str(
            "schema.json",
            r#"{
                "type": "object",
                "properties": {
                    "root": { "$ref": "types/a.json" }
                }
            }"#,
        );

        let output = cmd()
            .args([
                "resolve",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "create",
                "--bundle",
            ])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let loaded: serde_json::Value = serde_json::from_slice(&output).unwrap();

        // Bundled output must be self-contained and compilable...
        let validator = jsonschema::validator_for(&loaded).unwrap();
        // ...accept valid recursion...
        assert!(validator.is_valid(&serde_json::json!({"root": {"b": {"a": {"b": {}}}}})));
        // ...and reject a violation deep inside the cycle.
        assert!(!validator.is_valid(&serde_json::json!({"root": {"b": {"a": {"unknown": 1}}}})));
    }

    #[test]
    fn bundle_output_is_valid_json() {
        let dir = TempSchemaDir::new();

        dir.write_str(
            "types/item.json",
            r#"{"type":"object","properties":{"id":{"type":"string"}}}"#,
        );

        let schema = dir.write_str(
            "schema.json",
            r#"{
                "type": "object",
                "properties": {
                    "item": { "$ref": "types/item.json" }
                }
            }"#,
        );

        let output = dir.path().join("bundled.json");

        cmd()
            .args([
                "resolve",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "create",
                "--bundle",
                "--output",
                output.to_str().unwrap(),
            ])
            .assert()
            .success();

        // Verify output is valid JSON
        let content = fs::read_to_string(&output).unwrap();
        let parsed: Result<serde_json::Value, _> = serde_json::from_str(&content);
        assert!(parsed.is_ok(), "Bundle output should be valid JSON");
    }
}

/// Remote schema loading tests — use local mock server (no external dependencies)
#[cfg(feature = "remote")]
mod remote {
    use super::*;

    #[test]
    fn resolve_from_url() {
        let mut server = mockito::Server::new();
        let mock = server
            .mock("GET", "/schema.json")
            .with_body(r#"{"type": "object", "properties": {"name": {"type": "string"}}}"#)
            .create();

        cmd()
            .args([
                "resolve",
                &format!("{}/schema.json", server.url()),
                "--request",
                "--op",
                "create",
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains("name"));

        mock.assert();
    }

    #[test]
    fn resolve_from_url_with_bundle() {
        let mut server = mockito::Server::new();
        let root_mock = server
            .mock("GET", "/schema.json")
            .with_body(
                r#"{
                    "type": "object",
                    "properties": {
                        "item": { "$ref": "types/item.json" }
                    }
                }"#,
            )
            .create();
        let ref_mock = server
            .mock("GET", "/types/item.json")
            .with_body(
                r#"{
                    "type": "object",
                    "properties": {
                        "sku": { "type": "string", "ucp_request": "required" }
                    }
                }"#,
            )
            .create();

        cmd()
            .args([
                "resolve",
                &format!("{}/schema.json", server.url()),
                "--request",
                "--op",
                "create",
                "--bundle",
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains(r#""sku""#))
            .stdout(predicate::str::contains(r#""required":["sku"]"#))
            .stdout(predicate::str::contains("ucp_request").not());

        root_mock.assert();
        ref_mock.assert();
    }

    #[test]
    fn resolve_url_404() {
        let mut server = mockito::Server::new();
        let mock = server
            .mock("GET", "/missing.json")
            .with_status(404)
            .create();

        cmd()
            .args([
                "resolve",
                &format!("{}/missing.json", server.url()),
                "--request",
                "--op",
                "create",
            ])
            .assert()
            .code(3)
            .stderr(
                predicate::str::contains("failed to fetch").or(predicate::str::contains("404")),
            );

        mock.assert();
    }

    #[test]
    fn resolve_url_invalid_host() {
        // DNS failure is local — no mock needed
        cmd()
            .args([
                "resolve",
                "https://this-domain-does-not-exist-12345.invalid/schema.json",
                "--request",
                "--op",
                "create",
            ])
            .assert()
            .code(3);
    }

    #[test]
    fn validate_with_remote_schema() {
        let mut server = mockito::Server::new();
        let mock = server
            .mock("GET", "/schema.json")
            .with_body(r#"{"type": "object", "properties": {"name": {"type": "string"}}}"#)
            .create();

        let dir = TempSchemaDir::new();
        let payload = dir.write_str("payload.json", r#"{"name": "test"}"#);

        cmd()
            .args([
                "validate",
                payload.to_str().unwrap(),
                "--schema",
                &format!("{}/schema.json", server.url()),
                "--request",
                "--op",
                "create",
            ])
            .assert()
            .success();

        mock.assert();
    }
}

/// Schema composition tests - self-describing payloads
mod compose {
    use super::*;

    #[test]
    fn self_describing_checkout_only() {
        // Validate a self-describing response against local schemas
        // Note: --strict=false because strict mode + allOf composition conflict
        cmd()
            .args([
                "validate",
                "tests/fixtures/compose/response_checkout_only.json",
                "--schema-local-base",
                "tests/fixtures/compose",
                "--response",
                "--op",
                "read",
                "--strict=false",
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains("Valid"));
    }

    #[test]
    fn self_describing_with_extensions() {
        // Validate a self-describing response with discount + fulfillment extensions
        // Note: --strict=false because strict mode + allOf composition conflict
        cmd()
            .args([
                "validate",
                "tests/fixtures/compose/response_with_extensions.json",
                "--schema-local-base",
                "tests/fixtures/compose",
                "--response",
                "--op",
                "read",
                "--strict=false",
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains("Valid"));
    }

    #[test]
    fn direction_auto_inferred_response() {
        // Direction should be auto-inferred from ucp.capabilities
        // Note: --strict=false because strict mode + allOf composition conflict
        cmd()
            .args([
                "validate",
                "tests/fixtures/compose/response_checkout_only.json",
                "--schema-local-base",
                "tests/fixtures/compose",
                "--op",
                "read",
                "--strict=false",
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains("Valid"));
    }

    #[test]
    fn schema_remote_base_maps_url_prefix() {
        // Test that --schema-remote-base strips URL prefix when mapping to local
        // Fixture has schema URL like https://ucp.dev/schemas/shopping/checkout.json
        // With remote base, this maps to tests/fixtures/compose/schemas/shopping/checkout.json
        let dir = TempSchemaDir::new();
        let payload = dir.write_str(
            "payload.json",
            r#"{
                "ucp": {
                    "capabilities": {
                        "dev.ucp.shopping.checkout": [{
                            "version": "2026-01-11",
                            "schema": "https://ucp.dev/versioned/schemas/shopping/checkout.json"
                        }]
                    },
                    "payment_handlers": {}
                },
                "id": "123",
                "line_items": [],
                "status": "incomplete",
                "currency": "USD",
                "totals": [],
                "links": []
            }"#,
        );

        // Without remote base, would try to extract /versioned/schemas/... path
        // With remote base https://ucp.dev/versioned, strips prefix leaving /schemas/...
        cmd()
            .args([
                "validate",
                payload.to_str().unwrap(),
                "--schema-local-base",
                "tests/fixtures/compose",
                "--schema-remote-base",
                "https://ucp.dev/versioned",
                "--response",
                "--op",
                "read",
                "--strict=false",
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains("Valid"));
    }

    #[test]
    fn schema_remote_base_requires_local_base() {
        // --schema-remote-base requires --schema-local-base
        cmd()
            .args([
                "validate",
                "tests/fixtures/compose/response_checkout_only.json",
                "--schema-remote-base",
                "https://ucp.dev/draft",
                "--op",
                "read",
            ])
            .assert()
            .failure()
            .stderr(predicate::str::contains("schema-local-base"));
    }

    #[test]
    fn not_self_describing_requires_schema() {
        let dir = TempSchemaDir::new();
        // Payload without UCP metadata
        let payload = dir.write_str("payload.json", r#"{"name": "test"}"#);

        cmd()
            .args(["validate", payload.to_str().unwrap(), "--op", "create"])
            .assert()
            .code(2)
            .stderr(predicate::str::contains("cannot infer direction"));
    }

    #[test]
    fn explicit_schema_overrides_self_describing() {
        let dir = TempSchemaDir::new();
        // Self-describing payload but we override with explicit schema
        let schema = dir.write_str(
            "schema.json",
            r#"{"type": "object", "properties": {"custom": {"type": "string"}}}"#,
        );
        let payload = dir.write_str("payload.json", r#"{"custom": "value"}"#);

        cmd()
            .args([
                "validate",
                payload.to_str().unwrap(),
                "--schema",
                schema.to_str().unwrap(),
                "--request",
                "--op",
                "create",
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains("Valid"));
    }

    #[test]
    fn missing_schema_base_error() {
        // Self-describing payload without --schema-local-base, no network (simulated by invalid path)
        cmd()
            .args([
                "validate",
                "tests/fixtures/compose/response_checkout_only.json",
                "--schema-local-base",
                "/nonexistent/schemas",
                "--response",
                "--op",
                "read",
            ])
            .assert()
            .failure()
            .stderr(predicate::str::contains("failed to fetch schema"));
    }

    #[test]
    fn empty_capabilities_error() {
        let dir = TempSchemaDir::new();
        let payload = dir.write_str(
            "payload.json",
            r#"{
                "ucp": {
                    "capabilities": {}
                },
                "id": "123"
            }"#,
        );

        cmd()
            .args([
                "validate",
                payload.to_str().unwrap(),
                "--schema-local-base",
                "tests/fixtures/compose",
                "--response",
                "--op",
                "read",
            ])
            .assert()
            .code(2)
            .stderr(predicate::str::contains("no capabilities"));
    }

    #[test]
    fn orphan_extension_error() {
        let dir = TempSchemaDir::new();
        // Extension has no active path to the declared root.
        let payload = dir.write_str(
            "payload.json",
            r#"{
                "ucp": {
                    "capabilities": {
                        "dev.ucp.shopping.checkout": [{
                            "version": "2026-01-11",
                            "schema": "https://ucp.dev/schemas/shopping/checkout.json"
                        }],
                        "dev.ucp.shopping.discount": [{
                            "version": "2026-01-11",
                            "schema": "https://ucp.dev/schemas/shopping/discount.json",
                            "extends": "dev.ucp.shopping.nonexistent"
                        }]
                    }
                }
            }"#,
        );

        cmd()
            .args([
                "validate",
                payload.to_str().unwrap(),
                "--schema-local-base",
                "tests/fixtures/compose",
                "--response",
                "--op",
                "read",
            ])
            .assert()
            .code(2)
            .stderr(predicate::str::contains(
                "extension 'dev.ucp.shopping.discount' does not connect to root 'dev.ucp.shopping.checkout'",
            ));
    }

    #[test]
    fn json_output_compose_error() {
        let dir = TempSchemaDir::new();
        let payload = dir.write_str(
            "payload.json",
            r#"{
                "ucp": {
                    "capabilities": {}
                }
            }"#,
        );

        cmd()
            .args([
                "validate",
                payload.to_str().unwrap(),
                "--schema-local-base",
                "tests/fixtures/compose",
                "--response",
                "--op",
                "read",
                "--json",
            ])
            .assert()
            .code(2)
            .stdout(predicate::str::contains(r#""valid":false"#))
            .stdout(predicate::str::contains(r#""errors":"#));
    }
}

mod lint_command {
    use super::*;

    #[test]
    fn valid_schema_succeeds() {
        let dir = TempSchemaDir::new();
        let schema = dir.write_str(
            "schema.json",
            r#"{
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "$id": "https://example.com/schema.json",
                "type": "object",
                "properties": { "id": { "type": "string" } }
            }"#,
        );

        cmd()
            .args(["lint", schema.to_str().unwrap()])
            .assert()
            .success()
            .stdout(predicate::str::contains("all passed"));
    }

    #[test]
    fn broken_internal_ref_fails_with_diagnostic_code() {
        let dir = TempSchemaDir::new();
        let schema = dir.write_str(
            "schema.json",
            r##"{
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "$id": "https://example.com/schema.json",
                "$ref": "#/$defs/missing"
            }"##,
        );

        cmd()
            .args(["lint", schema.to_str().unwrap()])
            .assert()
            .code(1)
            .stdout(predicate::str::contains("E003"));
    }

    #[test]
    fn json_pointer_refs_resolve_in_local_and_sibling_schemas() {
        let dir = TempSchemaDir::new();
        let target = serde_json::json!({
            "$id": "https://example.com/target.json",
            "allOf": [{ "type": "string" }],
            "": { "type": "number" },
            "$defs": { "a/b~c": { "type": "integer" } }
        });
        dir.write_json("target.json", &target);

        for reference in ["#/allOf/0", "#/", "#/$defs/a~1b~0c"] {
            for prefix in ["", "target.json"] {
                let mut schema = target.clone();
                schema["$ref"] = serde_json::json!(format!("{prefix}{reference}"));
                let path = dir.write_json("schema.json", &schema);
                let result = cmd()
                    .args(["lint", path.to_str().unwrap(), "--format", "json"])
                    .assert()
                    .success();
                let output: serde_json::Value =
                    serde_json::from_slice(&result.get_output().stdout).unwrap();
                assert_eq!(output["errors"], 0);
            }
        }
    }

    #[test]
    fn json_pointer_refs_reject_missing_empty_keys_and_invalid_indexes() {
        let dir = TempSchemaDir::new();
        for reference in ["#/", "#/allOf/1", "#/allOf/00", "#/allOf/-"] {
            let schema = serde_json::json!({
                "$id": "https://example.com/schema.json",
                "allOf": [{ "type": "string" }],
                "$ref": reference
            });
            let path = dir.write_json("schema.json", &schema);
            cmd()
                .args(["lint", path.to_str().unwrap()])
                .assert()
                .code(1)
                .stdout(predicate::str::contains("E003"));
        }
    }

    #[test]
    fn json_output_is_parseable() {
        let dir = TempSchemaDir::new();
        let schema = dir.write_str(
            "schema.json",
            r#"{
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "$id": "https://example.com/schema.json",
                "type": "string"
            }"#,
        );

        let assert = cmd()
            .args(["lint", schema.to_str().unwrap(), "--format", "json"])
            .assert()
            .success();
        let output: serde_json::Value =
            serde_json::from_slice(&assert.get_output().stdout).unwrap();

        assert_eq!(output["files_checked"], 1);
        assert_eq!(output["errors"], 0);
        assert_eq!(output["results"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn unsupported_format_fails_before_linting() {
        let dir = TempSchemaDir::new();
        let schema = dir.write_str(
            "schema.json",
            r#"{
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "$id": "https://example.com/schema.json",
                "type": "string"
            }"#,
        );

        cmd()
            .args(["lint", schema.to_str().unwrap(), "--format", "yaml"])
            .assert()
            .code(2)
            .stderr(predicate::str::contains(
                "unsupported lint output format: yaml",
            ));
    }
}

/// Compose subcommand tests — output composed schemas (annotations preserved)
mod compose_command {
    use super::*;

    #[test]
    fn compose_checkout_only() {
        let assert = cmd()
            .args([
                "compose",
                "tests/fixtures/compose/response_checkout_only.json",
                "--schema-local-base",
                "tests/fixtures/compose",
            ])
            .assert()
            .success();

        let stdout = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
        let schema: serde_json::Value = serde_json::from_str(&stdout).unwrap();

        // Should produce a composed schema with properties
        assert!(schema["properties"]["id"].is_object());
        assert!(schema["properties"]["status"].is_object());
        // UCP annotations should be PRESERVED (compose is pure composition)
        assert!(
            schema["properties"]["id"].get("ucp_response").is_some()
                || schema["properties"]["id"].get("ucp_request").is_some(),
            "compose should preserve UCP annotations"
        );
    }

    #[test]
    fn compose_with_extensions() {
        let assert = cmd()
            .args([
                "compose",
                "tests/fixtures/compose/response_with_extensions.json",
                "--schema-local-base",
                "tests/fixtures/compose",
                "--pretty",
            ])
            .assert()
            .success();

        let stdout = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
        let schema: serde_json::Value = serde_json::from_str(&stdout).unwrap();

        // Should produce an allOf composition
        let all_of = schema["allOf"].as_array().unwrap();
        assert_eq!(all_of.len(), 2); // discount + fulfillment

        // Both branches should have their specific properties
        let has_discounts = all_of
            .iter()
            .any(|s| s["properties"]["discounts"].is_object());
        let has_fulfillment = all_of
            .iter()
            .any(|s| s["properties"]["fulfillment"].is_object());
        assert!(has_discounts, "Should include discount properties");
        assert!(has_fulfillment, "Should include fulfillment properties");

        // UCP annotations should be PRESERVED in compose output
        assert!(
            stdout.contains("ucp_response") || stdout.contains("ucp_request"),
            "compose should preserve UCP annotations"
        );
    }

    #[test]
    fn compose_multi_parent_selects_checkout_def_with_absent_cart() {
        let assert = cmd()
            .args([
                "compose",
                "tests/fixtures/compose/response_discount_checkout_multi_parent.json",
                "--schema-local-base",
                "tests/fixtures/compose",
            ])
            .assert()
            .success();

        let stdout = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
        let schema: serde_json::Value = serde_json::from_str(&stdout).unwrap();
        let all_of = schema["allOf"].as_array().unwrap();

        assert_eq!(all_of.len(), 1);
        assert_eq!(all_of[0]["title"], "Checkout with Discount");
        assert!(all_of[0]["properties"]["line_items"].is_object());
    }

    #[test]
    fn compose_multi_parent_selects_cart_def_with_absent_checkout() {
        let assert = cmd()
            .args([
                "compose",
                "tests/fixtures/compose/response_discount_cart_multi_parent.json",
                "--schema-local-base",
                "tests/fixtures/compose",
            ])
            .assert()
            .success();

        let stdout = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
        let schema: serde_json::Value = serde_json::from_str(&stdout).unwrap();
        let all_of = schema["allOf"].as_array().unwrap();

        assert_eq!(all_of.len(), 1);
        assert_eq!(all_of[0]["title"], "Cart with Discount");
        assert!(all_of[0]["properties"]["items"].is_object());
    }

    #[test]
    fn compose_needs_no_direction_or_op() {
        // compose is pure composition — no --op, no --request/--response needed
        cmd()
            .args([
                "compose",
                "tests/fixtures/compose/response_checkout_only.json",
                "--schema-local-base",
                "tests/fixtures/compose",
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains("properties"));
    }

    #[test]
    fn compose_non_payload_error() {
        let dir = TempSchemaDir::new();
        let schema = dir.write_str("schema.json", r#"{"name": "test"}"#);

        // compose requires a self-describing payload; plain schema should error
        cmd()
            .args(["compose", schema.to_str().unwrap()])
            .assert()
            .code(2)
            .stderr(predicate::str::contains("not a self-describing payload"));
    }

    #[test]
    fn compose_empty_capabilities_error() {
        let dir = TempSchemaDir::new();
        let payload = dir.write_str("payload.json", r#"{"ucp": {"capabilities": {}}}"#);

        cmd()
            .args(["compose", payload.to_str().unwrap()])
            .assert()
            .code(2)
            .stderr(predicate::str::contains("no capabilities"));
    }

    #[test]
    fn compose_missing_schema_base_error() {
        cmd()
            .args([
                "compose",
                "tests/fixtures/compose/response_checkout_only.json",
                "--schema-local-base",
                "/nonexistent/schemas",
            ])
            .assert()
            .failure()
            .stderr(predicate::str::contains("failed to fetch schema"));
    }

    #[test]
    fn compose_with_output_file() {
        let dir = TempSchemaDir::new();
        let output = dir.path().join("composed.json");

        cmd()
            .args([
                "compose",
                "tests/fixtures/compose/response_checkout_only.json",
                "--schema-local-base",
                "tests/fixtures/compose",
                "--output",
                output.to_str().unwrap(),
            ])
            .assert()
            .success()
            .stdout(predicate::str::is_empty());

        let content = fs::read_to_string(&output).unwrap();
        let schema: serde_json::Value = serde_json::from_str(&content).unwrap();
        assert!(schema["properties"]["id"].is_object());
    }

    #[test]
    fn compose_with_pretty() {
        cmd()
            .args([
                "compose",
                "tests/fixtures/compose/response_checkout_only.json",
                "--schema-local-base",
                "tests/fixtures/compose",
                "--pretty",
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains("{\n"));
    }

    #[test]
    fn compose_schema_remote_base() {
        let dir = TempSchemaDir::new();
        let payload = dir.write_str(
            "payload.json",
            r#"{
                "ucp": {
                    "capabilities": {
                        "dev.ucp.shopping.checkout": [{
                            "version": "2026-01-11",
                            "schema": "https://ucp.dev/versioned/schemas/shopping/checkout.json"
                        }]
                    }
                }
            }"#,
        );

        cmd()
            .args([
                "compose",
                payload.to_str().unwrap(),
                "--schema-local-base",
                "tests/fixtures/compose",
                "--schema-remote-base",
                "https://ucp.dev/versioned",
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains("properties"));
    }

    #[test]
    fn compose_help() {
        cmd()
            .args(["compose", "--help"])
            .assert()
            .success()
            .stdout(predicate::str::contains("--schema-local-base"))
            .stdout(predicate::str::contains("--pretty"))
            .stdout(predicate::str::contains("--output"))
            // compose is pure composition — no direction or op flags
            .stdout(predicate::str::contains("--request").not())
            .stdout(predicate::str::contains("--response").not())
            .stdout(predicate::str::contains("--op").not());
    }
}

/// Resolve auto-composes when given a self-describing payload
mod resolve_payload {
    use super::*;

    #[test]
    fn resolve_auto_composes_payload() {
        // resolve with a payload should auto-compose + resolve in one step
        let assert = cmd()
            .args([
                "resolve",
                "tests/fixtures/compose/response_checkout_only.json",
                "--response",
                "--op",
                "read",
                "--schema-local-base",
                "tests/fixtures/compose",
            ])
            .assert()
            .success();

        let stdout = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
        let schema: serde_json::Value = serde_json::from_str(&stdout).unwrap();

        // Should have resolved properties (annotations stripped)
        assert!(schema["properties"]["id"].is_object());
        // UCP annotations should be STRIPPED (resolve goes beyond compose)
        assert!(
            !stdout.contains("ucp_response") && !stdout.contains("ucp_request"),
            "resolve should strip UCP annotations"
        );
    }

    #[test]
    fn resolve_auto_infers_direction_from_payload() {
        // Direction is auto-inferred from payload's ucp.capabilities
        let assert = cmd()
            .args([
                "resolve",
                "tests/fixtures/compose/response_checkout_only.json",
                "--op",
                "read",
                "--schema-local-base",
                "tests/fixtures/compose",
            ])
            .assert()
            .success();

        let stdout = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
        let schema: serde_json::Value = serde_json::from_str(&stdout).unwrap();
        assert!(schema["properties"]["id"].is_object());
    }

    #[test]
    fn resolve_no_warning_on_schema_input() {
        cmd()
            .args([
                "resolve",
                "tests/fixtures/checkout.json",
                "--response",
                "--op",
                "read",
            ])
            .assert()
            .success()
            .stderr(predicate::str::contains("compose").not());
    }
}

/// Flag/input-type compatibility: reject flags that don't apply
mod flag_validation {
    use super::*;

    // resolve: --bundle rejected for payload input
    #[test]
    fn resolve_bundle_rejected_for_payload() {
        cmd()
            .args([
                "resolve",
                "tests/fixtures/compose/response_checkout_only.json",
                "--bundle",
                "--op",
                "read",
                "--schema-local-base",
                "tests/fixtures/compose",
            ])
            .assert()
            .code(2)
            .stderr(predicate::str::contains(
                "--bundle does not apply to payload input",
            ));
    }

    // resolve: --schema-local-base accepted for schema input (used during bundling)
    #[test]
    fn resolve_schema_local_base_accepted_for_schema() {
        cmd()
            .args([
                "resolve",
                "tests/fixtures/checkout.json",
                "--schema-local-base",
                "tests/fixtures/compose",
                "--request",
                "--op",
                "create",
            ])
            .assert()
            .success();
    }

    // resolve: --schema-remote-base + --schema-local-base accepted for schema input
    #[test]
    fn resolve_schema_remote_base_accepted_for_schema() {
        cmd()
            .args([
                "resolve",
                "tests/fixtures/checkout.json",
                "--schema-local-base",
                "tests/fixtures/compose",
                "--schema-remote-base",
                "https://ucp.dev/draft",
                "--request",
                "--op",
                "create",
            ])
            .assert()
            .success();
    }

    // validate: --schema-local-base accepted with explicit --schema (used for URL mapping).
    // Exits 1 (validation failure on test data) not 2 (flag rejection) — flags are accepted.
    #[test]
    fn validate_schema_local_base_accepted_with_explicit_schema() {
        cmd()
            .args([
                "validate",
                "tests/fixtures/compose/response_checkout_only.json",
                "--schema",
                "tests/fixtures/checkout.json",
                "--schema-local-base",
                "tests/fixtures/compose",
                "--response",
                "--op",
                "read",
            ])
            .assert()
            .code(1)
            .stderr(predicate::str::contains("Validation failed"));
    }

    // validate: --schema-remote-base accepted with explicit --schema (used for URL mapping).
    // Exits 1 (validation failure on test data) not 2 (flag rejection) — flags are accepted.
    #[test]
    fn validate_schema_remote_base_accepted_with_explicit_schema() {
        cmd()
            .args([
                "validate",
                "tests/fixtures/compose/response_checkout_only.json",
                "--schema",
                "tests/fixtures/checkout.json",
                "--schema-local-base",
                "tests/fixtures/compose",
                "--schema-remote-base",
                "https://ucp.dev/draft",
                "--response",
                "--op",
                "read",
            ])
            .assert()
            .code(1)
            .stderr(predicate::str::contains("Validation failed"));
    }
}

/// URL mapping tests: resolve and validate with absolute URL $ref values
mod url_mapping {
    use super::*;

    // resolve --bundle with --schema-remote-base maps absolute URL refs to local files
    #[test]
    fn resolve_bundle_with_url_mapping() {
        cmd()
            .args([
                "resolve",
                "tests/fixtures/extension_with_absolute_refs.json",
                "--bundle",
                "--schema-local-base",
                "tests/fixtures/compose/schemas",
                "--schema-remote-base",
                "https://ucp.dev/schemas",
                "--response",
                "--op",
                "read",
            ])
            .assert()
            .success()
            // The absolute URL ref should be resolved/inlined
            .stdout(predicate::str::contains("checkout").and(predicate::str::contains("status")));
    }

    // resolve --bundle without mapping falls back to remote HTTP fetch for absolute URL refs
    #[cfg(feature = "remote")]
    #[test]
    fn resolve_bundle_absolute_url_without_mapping_uses_remote_fallback() {
        // Without --schema-remote-base, an absolute URL ref attempts an HTTP fetch.
        // Use a local mock server returning 404 so the test is deterministic and
        // never depends on live external hosts.
        let mut server = mockito::Server::new();
        let mock = server
            .mock("GET", "/schemas/shopping/checkout.json")
            .with_status(404)
            .expect(1)
            .create();

        let dir = TempSchemaDir::new();
        let schema_path = dir.write_str(
            "extension.json",
            &format!(
                r#"{{
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "type": "object",
                    "allOf": [{{ "$ref": "{}/schemas/shopping/checkout.json" }}]
                }}"#,
                server.url()
            ),
        );

        cmd()
            .args([
                "resolve",
                schema_path.to_str().unwrap(),
                "--bundle",
                "--response",
                "--op",
                "read",
            ])
            .assert()
            .failure()
            .stderr(predicate::str::contains("404").or(predicate::str::contains("fetch")));

        mock.assert();
    }

    // Without the `remote` feature, URL sources are rejected locally without
    // attempting any network fetch.
    #[cfg(not(feature = "remote"))]
    #[test]
    fn resolve_rejects_url_when_remote_feature_disabled() {
        let mut server = mockito::Server::new();
        let mock = server
            .mock("GET", "/schema.json")
            .with_status(200)
            .with_body(r#"{"type":"object"}"#)
            .expect(0)
            .create();

        cmd()
            .args([
                "resolve",
                &format!("{}/schema.json", server.url()),
                "--request",
                "--op",
                "create",
            ])
            .assert()
            .failure()
            .code(3)
            .stderr(predicate::str::contains("file not found"));

        mock.assert();
    }

    #[cfg(not(feature = "remote"))]
    #[test]
    fn remote_disabled_rejects_root_and_transitive_urls_without_fetching() {
        let mut server = mockito::Server::new();
        let mock = server
            .mock("GET", "/schema.json")
            .with_status(200)
            .with_body(r#"{"type":"string"}"#)
            .expect(0)
            .create();
        let url = format!("{}/schema.json", server.url());
        cmd()
            .args(["resolve", &url, "--request", "--op", "create"])
            .assert()
            .failure();
        let tmp = TempSchemaDir::new();
        let schema = tmp.write_json("root.json", &serde_json::json!({"$ref":url}));
        cmd()
            .arg("resolve")
            .arg(schema)
            .args(["--bundle", "--request", "--op", "create"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("cannot retrieve"));
        mock.assert();
    }

    // resolve --bundle verbose output shows mapping info
    #[test]
    fn resolve_bundle_url_mapping_verbose() {
        cmd()
            .args([
                "resolve",
                "tests/fixtures/extension_with_absolute_refs.json",
                "--bundle",
                "--schema-local-base",
                "tests/fixtures/compose/schemas",
                "--schema-remote-base",
                "https://ucp.dev/schemas",
                "--response",
                "--op",
                "read",
                "--verbose",
            ])
            .assert()
            .success()
            .stderr(predicate::str::contains("mapping"));
    }
}

/// Verbose mode tests
mod verbose {
    use super::*;

    #[test]
    fn resolve_verbose_shows_pipeline_stages() {
        cmd()
            .args([
                "resolve",
                "tests/fixtures/compose/response_checkout_only.json",
                "--op",
                "read",
                "--schema-local-base",
                "tests/fixtures/compose",
                "--verbose",
            ])
            .assert()
            .success()
            .stderr(predicate::str::contains("[load]"))
            .stderr(predicate::str::contains("[detect]"))
            .stderr(predicate::str::contains("[compose]"))
            .stderr(predicate::str::contains("[resolve]"));
    }

    #[test]
    fn compose_verbose_shows_annotations_preserved() {
        cmd()
            .args([
                "compose",
                "tests/fixtures/compose/response_checkout_only.json",
                "--schema-local-base",
                "tests/fixtures/compose",
                "--verbose",
            ])
            .assert()
            .success()
            .stderr(predicate::str::contains(
                "[compose] composing schemas (annotations preserved)",
            ));
    }

    #[test]
    fn resolve_verbose_schema_input() {
        cmd()
            .args([
                "resolve",
                "tests/fixtures/checkout.json",
                "--request",
                "--op",
                "create",
                "--verbose",
            ])
            .assert()
            .success()
            .stderr(predicate::str::contains("[detect] input is a schema file"))
            .stderr(predicate::str::contains(
                "[resolve] resolving for request/create",
            ));
    }

    #[test]
    fn no_verbose_output_by_default() {
        cmd()
            .args([
                "resolve",
                "tests/fixtures/checkout.json",
                "--request",
                "--op",
                "create",
            ])
            .assert()
            .success()
            .stderr(predicate::str::contains("[load]").not())
            .stderr(predicate::str::contains("[resolve]").not());
    }
}
