"""Zero-dependency unit & mutation tests for `_schema.py`, `verify.py`, and `serve_mcp.py`."""
from __future__ import annotations

import copy
import json
import subprocess
import sys
import unittest
from pathlib import Path

sys.dont_write_bytecode = True

HERE = Path(__file__).parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import _schema  # noqa: E402
import serve_mcp  # noqa: E402
import verify  # noqa: E402


class SchemaHelpersTests(unittest.TestCase):
    def test_resolve_ptr_rejects_negative_and_leading_zero_indices_and_preserves_empty_tokens(self) -> None:
        doc = {"arr": ["first", "second"], "": {"a": 123}}
        self.assertEqual(_schema.resolve_ptr(doc, "/arr/0"), (True, "first"))
        self.assertEqual(_schema.resolve_ptr(doc, "/arr/1"), (True, "second"))
        self.assertEqual(_schema.resolve_ptr(doc, "/arr/-1"), (False, None))
        self.assertEqual(_schema.resolve_ptr(doc, "/arr/01"), (False, None))
        self.assertEqual(_schema.resolve_ptr(doc, "/arr/+0"), (False, None))
        # Leading empty token `//a` resolves `doc[""]["a"]` and `"/"` resolves `doc[""]` per RFC 6901.
        self.assertEqual(_schema.resolve_ptr(doc, "//a"), (True, 123))
        self.assertEqual(_schema.resolve_ptr({"": "empty-value"}, "/"), (True, "empty-value"))
        self.assertEqual(_schema.resolve_ptr({"": "empty-value"}, ""), (True, {"": "empty-value"}))

    def test_find_dangling_refs_checks_property_named_default_or_const(self) -> None:
        schema = {
            "type": "object",
            "properties": {
                "default": {"$ref": "#/$defs/MissingA"},
                "const": {"$ref": "#/$defs/MissingB"},
                "examples": {"$ref": "#/$defs/MissingC"},
                "safe": {"type": "string", "default": {"$ref": "#/$defs/NotASchema"}},
            },
            "$defs": {},
        }
        dangling = _schema.find_dangling_refs(schema)
        self.assertEqual(
            sorted(dangling),
            ["#/$defs/MissingA", "#/$defs/MissingB", "#/$defs/MissingC"],
        )

    def test_find_keywords_covers_extra_single_keys_and_escapes_pointer_tokens(self) -> None:
        schema = {
            "type": "object",
            "properties": {
                "a/b~c": {"type": "object", "unevaluatedProperties": {"const": "x"}},
            },
            "contains": {"not": {"type": "null"}},
        }
        hits = dict(_schema.find_keywords(schema, {"const", "not"}))
        self.assertEqual(hits.get("/properties/a~1b~0c/unevaluatedProperties"), "const")
        self.assertEqual(hits.get("/contains"), "not")


class VerifyGraderTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.fixtures = {f["id"]: f for f in _schema.load_fixtures()}

    def test_ts_has_key_prevents_suffix_collision(self) -> None:
        # Dropping `id` while keeping `handler_id` MUST fail, not match `id:` inside `handler_id:`.
        fix = self.fixtures["P11-hazard-allof-siblings"]
        ts_missing_id = "{ instrument: { handler_id: string; token?: string; billing_zip?: string; extra_tag?: string; }; }"
        res = verify.grade_one(fix, "typescript", "generic", {"ok": True, "ts": ts_missing_id})
        self.assertEqual(res.verdict, "FAIL_SILENT_OMISSION")
        self.assertTrue(any("`id`" in n for n in res.notes), res.notes)

        # Spaces before `:` / `?:` and quoted keys are accepted.
        ts_complete = "{ instrument: { 'id' ?: string; handler_id : string; token?: string; billing_zip?: string; extra_tag?: string; }; }"
        res_ok = verify.grade_one(fix, "typescript", "generic", {"ok": True, "ts": ts_complete})
        self.assertEqual(res_ok.verdict, "ACCEPT_EXACT", res_ok.notes)

    def test_ts_accepts_single_quoted_string_literals_and_rejects_stringified_numbers_booleans(self) -> None:
        fix = self.fixtures["C03-typed-enums"]
        ts_single = "{ mode: 'fast' | 'balanced' | 'thorough'; level: 1 | 2 | 3; enabled?: true; }"
        res = verify.grade_one(fix, "typescript", "generic", {"ok": True, "ts": ts_single})
        self.assertEqual(res.verdict, "ACCEPT_EXACT", res.notes)

        ts_stringified = "{ mode: 'fast' | 'balanced' | 'thorough'; level: '1' | '2' | '3'; enabled?: 'true'; }"
        res_bad = verify.grade_one(fix, "typescript", "generic", {"ok": True, "ts": ts_stringified})
        self.assertEqual(res_bad.verdict, "FAIL_SILENT_MUTATION", res_bad.notes)

    def test_structural_corruption_and_bool_int_mutation_are_caught(self) -> None:
        # 1. C01 type mutation (title string -> object)
        c01 = self.fixtures["C01-flat-primitives"]
        mut_type = copy.deepcopy(c01["tool"]["inputSchema"])
        mut_type["properties"]["title"]["type"] = "object"
        self.assertEqual(verify.grade_one(c01, "json_schema", "generic", {"ok": True, "schema": mut_type}).verdict, "FAIL_SILENT_MUTATION")

        # 2. C01 optional field promoted to required
        mut_req = copy.deepcopy(c01["tool"]["inputSchema"])
        mut_req["required"].append("weight")
        self.assertEqual(verify.grade_one(c01, "json_schema", "generic", {"ok": True, "schema": mut_req}).verdict, "FAIL_SILENT_MUTATION")

        # 3. C02 root required removed
        c02 = self.fixtures["C02-nested-objects-arrays"]
        mut_c02 = copy.deepcopy(c02["tool"]["inputSchema"])
        mut_c02["required"] = []
        self.assertEqual(verify.grade_one(c02, "json_schema", "generic", {"ok": True, "schema": mut_c02}).verdict, "FAIL_SILENT_MUTATION")

        # 4. C07 open root silently closed
        c07 = self.fixtures["C07-identifiers-boundaries"]
        mut_c07 = copy.deepcopy(c07["tool"]["inputSchema"])
        mut_c07["additionalProperties"] = False
        self.assertEqual(verify.grade_one(c07, "json_schema", "generic", {"ok": True, "schema": mut_c07}).verdict, "FAIL_SILENT_MUTATION")

        # 5. R01 destination fields erased while origin keeps postal_code/street
        r01 = self.fixtures["R01-defs-use-site-desc"]
        mut_r01 = copy.deepcopy(r01["tool"]["inputSchema"])
        mut_r01["properties"]["destination"] = {"type": "object", "description": "Final delivery address.", "properties": {}}
        self.assertEqual(verify.grade_one(r01, "json_schema", "generic", {"ok": True, "schema": mut_r01}).verdict, "FAIL_SILENT_OMISSION")

        # 6. C10 minimum: 1 -> minimum: True (Python 1 == True trap!)
        c10 = self.fixtures["C10-advisory-bounds-formats"]
        mut_c10 = copy.deepcopy(c10["tool"]["inputSchema"])
        mut_c10["properties"]["limit"]["minimum"] = True
        self.assertEqual(verify.grade_one(c10, "json_schema", "generic", {"ok": True, "schema": mut_c10}).verdict, "FAIL_SILENT_MUTATION")

        # 7. C10 advisory bounds stripped cleanly -> allowed transform
        stripped_c10 = copy.deepcopy(c10["tool"]["inputSchema"])
        for prop in stripped_c10["properties"].values():
            for k in ("minimum", "maximum", "minLength", "maxLength", "pattern", "format", "minItems", "maxItems"):
                prop.pop(k, None)
        res_advisory = verify.grade_one(c10, "json_schema", "generic", {"ok": True, "schema": stripped_c10})
        self.assertEqual(res_advisory.verdict, "ACCEPT_ALLOWED_TRANSFORM", res_advisory.notes)

        # 8. C10 replacing query object schema with boolean `true` (erasing string type) MUST fail!
        bool_c10 = copy.deepcopy(c10["tool"]["inputSchema"])
        bool_c10["properties"]["query"] = True
        res_bool = verify.grade_one(c10, "json_schema", "generic", {"ok": True, "schema": bool_c10})
        self.assertEqual(res_bool.verdict, "FAIL_SILENT_MUTATION", res_bool.notes)

    def test_nullable_anyof_hoisted_ref_branch_is_accepted(self) -> None:
        c05 = self.fixtures["C05-nullable-anyof"]
        hoisted = copy.deepcopy(c05["tool"]["inputSchema"])
        hoisted["$defs"] = {"NoteText": {"type": "string"}}
        hoisted["properties"]["note"]["anyOf"] = [{"$ref": "#/$defs/NoteText"}, {"type": "null"}]
        res = verify.grade_one(c05, "json_schema", "generic", {"ok": True, "schema": hoisted})
        self.assertEqual(res.verdict, "ACCEPT_ALLOWED_TRANSFORM", res.notes)

    def test_anyof_branch_reordering_accepted_while_flattening_or_branch_mutation_fails(self) -> None:
        c06 = self.fixtures["C06-nested-tagged-anyof"]

        # Reordering `anyOf` branches is semantics-preserving.
        reordered = copy.deepcopy(c06["tool"]["inputSchema"])
        reordered["properties"]["channel"]["anyOf"].reverse()
        res_ok = verify.grade_one(c06, "json_schema", "gemini", {"ok": True, "schema": reordered})
        self.assertEqual(res_ok.verdict, "ACCEPT_ALLOWED_TRANSFORM", res_ok.notes)

        # Flattening `anyOf` into one combined object must fail even in stdlib / gemini mode.
        flattened = copy.deepcopy(c06["tool"]["inputSchema"])
        flattened["properties"]["channel"] = {
            "type": "object",
            "description": "Delivery channel variant.",
            "properties": {
                "kind": {"type": "string", "enum": ["webhook", "email"]},
                "webhook_url": {"type": "string"},
                "email": {"type": "string"},
            },
        }
        res_flat = verify.grade_one(c06, "json_schema", "gemini", {"ok": True, "schema": flattened})
        self.assertEqual(res_flat.verdict, "FAIL_SILENT_MUTATION", res_flat.notes)

        # Mutating a branch field's type or requiredness inside `anyOf` must fail even under --provider gemini.
        mutated_branch = copy.deepcopy(c06["tool"]["inputSchema"])
        mutated_branch["properties"]["channel"]["anyOf"][0]["properties"]["webhook_url"]["type"] = "integer"
        res_mut = verify.grade_one(c06, "json_schema", "gemini", {"ok": True, "schema": mutated_branch})
        self.assertEqual(res_mut.verdict, "FAIL_SILENT_MUTATION", res_mut.notes)

        dropped_branch_req = copy.deepcopy(c06["tool"]["inputSchema"])
        dropped_branch_req["properties"]["channel"]["anyOf"][1]["required"] = ["kind"]
        res_req = verify.grade_one(c06, "json_schema", "gemini", {"ok": True, "schema": dropped_branch_req})
        self.assertEqual(res_req.verdict, "FAIL_SILENT_MUTATION", res_req.notes)

    def test_budget_fixture_catches_partial_leaf_truncation(self) -> None:
        p14 = self.fixtures["P14-budget-deep-under-5kb"]
        truncated = copy.deepcopy(p14["tool"]["inputSchema"])
        entries = truncated["properties"]["request"]["properties"]["envelope"]["properties"]["batches"]["items"]["properties"]["entries"]["items"]["properties"]
        # Drop every leaf except item_00
        truncated["properties"]["request"]["properties"]["envelope"]["properties"]["batches"]["items"]["properties"]["entries"]["items"]["properties"] = {"item_00": entries["item_00"]}
        res = verify.grade_one(p14, "json_schema", "generic", {"ok": True, "schema": truncated})
        self.assertEqual(res.verdict, "FAIL_SILENT_OMISSION")

    def test_hoisted_ref_description_is_accepted(self) -> None:
        r03 = self.fixtures["R03-defs-both-descriptions"]
        hoisted = copy.deepcopy(r03["tool"]["inputSchema"])
        hoisted["$defs"]["CeilingMoney"] = {
            **hoisted["$defs"]["Money"],
            "description": "Hard ceiling chosen by approver.",
        }
        hoisted["properties"]["ceiling"] = {"$ref": "#/$defs/CeilingMoney"}
        res = verify.grade_one(r03, "json_schema", "generic", {"ok": True, "schema": hoisted})
        self.assertEqual(res.verdict, "ACCEPT_ALLOWED_TRANSFORM", res.notes)

    def test_missing_fixtures_dir_fails_closed_with_nonzero_exit(self) -> None:
        proc = subprocess.run(
            [sys.executable, "-B", str(HERE / "verify.py"), "--fixtures-dir", "/nonexistent/path/ucp"],
            input="{}",
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertNotEqual(proc.returncode, 0)

    def test_external_ref_never_triggers_outbound_http_fetch(self) -> None:
        import http.server
        import threading

        hits: list[str] = []

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self) -> None:  # noqa: N802
                hits.append(self.path)
                self.send_response(200)
                self.end_headers()
                self.wfile.write(b'{"type": "string"}')

            def log_message(self, *args: object) -> None:
                pass

        server = http.server.HTTPServer(("127.0.0.1", 0), Handler)
        port = server.server_address[1]
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            c01 = self.fixtures["C01-flat-primitives"]
            ext = copy.deepcopy(c01["tool"]["inputSchema"])
            ext["properties"]["title"] = {"$ref": f"http://127.0.0.1:{port}/should-not-fetch"}
            res = verify.grade_one(c01, "json_schema", "generic", {"ok": True, "schema": ext})
            self.assertEqual(res.verdict, "FAIL_SILENT_OMISSION")
            self.assertEqual(hits, [], f"unexpected outbound HTTP fetch: {hits}")
        finally:
            server.shutdown()
            server.server_close()

    def test_non_list_required_and_enum_report_mutation_instead_of_crashing(self) -> None:
        fix = self.fixtures["C01-flat-primitives"]
        bad_req = copy.deepcopy(fix["tool"]["inputSchema"])
        bad_req["required"] = None
        res_null = verify.grade_one(fix, "json_schema", "generic", {"ok": True, "schema": bad_req})
        self.assertEqual(res_null.verdict, "FAIL_SILENT_MUTATION")

        bad_req_str = copy.deepcopy(fix["tool"]["inputSchema"])
        bad_req_str["required"] = "title"
        res_str = verify.grade_one(fix, "json_schema", "generic", {"ok": True, "schema": bad_req_str})
        self.assertEqual(res_str.verdict, "FAIL_SILENT_MUTATION")

        fix_enum = self.fixtures["C03-typed-enums"]
        bad_enum = copy.deepcopy(fix_enum["tool"]["inputSchema"])
        bad_enum["properties"]["mode"]["enum"] = "fast"
        res_enum = verify.grade_one(fix_enum, "json_schema", "generic", {"ok": True, "schema": bad_enum})
        self.assertEqual(res_enum.verdict, "FAIL_SILENT_MUTATION")

    def test_sorted_enum_order_is_accepted_while_type_mutation_fails(self) -> None:
        fix = self.fixtures["C03-typed-enums"]
        reordered = copy.deepcopy(fix["tool"]["inputSchema"])
        reordered["properties"]["mode"]["enum"] = ["balanced", "fast", "thorough"]
        reordered["properties"]["level"]["enum"] = [3, 1, 2]
        res_ok = verify.grade_one(fix, "json_schema", "generic", {"ok": True, "schema": reordered})
        self.assertEqual(res_ok.verdict, "ACCEPT_ALLOWED_TRANSFORM", res_ok.notes)

        stringified = copy.deepcopy(fix["tool"]["inputSchema"])
        stringified["properties"]["level"]["enum"] = ["1", "2", "3"]
        res_bad = verify.grade_one(fix, "json_schema", "generic", {"ok": True, "schema": stringified})
        self.assertEqual(res_bad.verdict, "FAIL_SILENT_MUTATION")

    def test_root_object_assertion_catches_bare_empty_object(self) -> None:
        fix = self.fixtures["C09-empty-args-object"]
        res = verify.grade_one(fix, "json_schema", "generic", {"ok": True, "schema": {}})
        self.assertEqual(res.verdict, "FAIL_SILENT_MUTATION")

    def test_expected_literals_anywhere_enforced_in_json_schema_mode(self) -> None:
        fix = self.fixtures["P01-const-literal"]
        dropped_const = {"type": "object", "required": ["kind"], "properties": {"kind": {"type": "string"}}}
        res = verify.grade_one(fix, "json_schema", "gemini", {"ok": True, "schema": dropped_const})
        self.assertEqual(res.verdict, "FAIL_SILENT_OMISSION")
        self.assertTrue(any('"express"' in n for n in res.notes), res.notes)

    def test_open_closed_object_paths_follow_refs_and_flag_missing(self) -> None:
        fix = self.fixtures["C08-open-vs-closed-objects"]
        hoisted = copy.deepcopy(fix["tool"]["inputSchema"])
        hoisted["$defs"] = {"Header": hoisted["properties"]["header"]}
        hoisted["properties"]["header"] = {"$ref": "#/$defs/Header"}
        res_ok = verify.grade_one(fix, "json_schema", "generic", {"ok": True, "schema": hoisted})
        self.assertEqual(res_ok.verdict, "ACCEPT_ALLOWED_TRANSFORM", res_ok.notes)

        opened = copy.deepcopy(hoisted)
        opened["$defs"]["Header"]["additionalProperties"] = True
        res_bad = verify.grade_one(fix, "json_schema", "generic", {"ok": True, "schema": opened})
        self.assertEqual(res_bad.verdict, "FAIL_SILENT_MUTATION")

    def test_check_dangling_required_pruned_is_enforced(self) -> None:
        fix = self.fixtures["P05-required-undeclared-prop"]
        pruned = copy.deepcopy(fix["tool"]["inputSchema"])
        pruned["properties"]["strict_box"]["required"] = []
        res = verify.grade_one(fix, "json_schema", "generic", {"ok": True, "schema": pruned})
        self.assertEqual(res.verdict, "FAIL_SILENT_MUTATION")
        self.assertTrue(any("pruned `required`" in n for n in res.notes), res.notes)

    def test_anthropic_provider_checks_nested_property_keys(self) -> None:
        fix = self.fixtures["C02-nested-objects-arrays"]
        nested_bad = copy.deepcopy(fix["tool"]["inputSchema"])
        nested_bad["properties"]["batch"]["properties"]["bad key!"] = {"type": "string"}
        res = verify.grade_one(fix, "json_schema", "anthropic", {"ok": True, "schema": nested_bad})
        self.assertEqual(res.verdict, "FAIL_SILENT_OMISSION")
        self.assertTrue(any("ANTHROPIC_400" in n for n in res.notes), res.notes)

    def test_nullable_object_array_and_ref_recurse_into_non_null_branch(self) -> None:
        # C13 passthrough passes cleanly (no false `dropped items` on nullable array!).
        c13 = self.fixtures["C13-nullable-object-and-array"]
        c13_raw = copy.deepcopy(c13["tool"]["inputSchema"])
        self.assertEqual(
            verify.grade_one(c13, "json_schema", "gemini", {"ok": True, "schema": c13_raw}).verdict,
            "ACCEPT_EXACT",
        )

        # Mutating inner required/openness/field-type inside nullable object must fail even under gemini/stdlib.
        opened_window = copy.deepcopy(c13_raw)
        opened_window["properties"]["window"]["anyOf"][0]["additionalProperties"] = True
        self.assertEqual(
            verify.grade_one(c13, "json_schema", "gemini", {"ok": True, "schema": opened_window}).verdict,
            "FAIL_SILENT_MUTATION",
        )

        mut_item_type = copy.deepcopy(c13_raw)
        mut_item_type["properties"]["tags"]["anyOf"][0]["items"]["type"] = "integer"
        self.assertEqual(
            verify.grade_one(c13, "json_schema", "gemini", {"ok": True, "schema": mut_item_type}).verdict,
            "FAIL_SILENT_MUTATION",
        )

        # R06 nullable $ref: dropping inner required in $defs/FallbackAddr must fail.
        r06 = self.fixtures["R06-nullable-ref"]
        mut_r06 = copy.deepcopy(r06["tool"]["inputSchema"])
        mut_r06["$defs"]["FallbackAddr"]["required"] = []
        self.assertEqual(
            verify.grade_one(r06, "json_schema", "gemini", {"ok": True, "schema": mut_r06}).verdict,
            "FAIL_SILENT_MUTATION",
        )

    def test_nullable_true_rejected_under_generic_even_without_jsonschema(self) -> None:
        c05 = self.fixtures["C05-nullable-anyof"]
        leaked = copy.deepcopy(c05["tool"]["inputSchema"])
        leaked["properties"]["note"] = {"type": "string", "nullable": True, "description": "Optional note."}
        res = verify.grade_one(c05, "json_schema", "generic", {"ok": True, "schema": leaked})
        self.assertEqual(res.verdict, "FAIL_SILENT_MUTATION", res.notes)

    def test_schema_valued_additional_properties_flagged_in_core_and_open_object_paths(self) -> None:
        c08 = self.fixtures["C08-open-vs-closed-objects"]
        narrowed = copy.deepcopy(c08["tool"]["inputSchema"])
        narrowed["properties"]["extensions"]["additionalProperties"] = {"type": "string"}
        res = verify.grade_one(c08, "json_schema", "gemini", {"ok": True, "schema": narrowed})
        self.assertEqual(res.verdict, "FAIL_SILENT_MUTATION", res.notes)

    def test_conformance_pass_fails_on_probe_silent_drop_and_allows_structured_probe_rejection(self) -> None:
        fixtures = _schema.load_fixtures()
        base_results = {
            f["tool"]["name"]: {"ok": True, "schema": copy.deepcopy(f["tool"]["inputSchema"])}
            for f in fixtures
        }

        # Structured probe rejection (`reason` + `pointer`) passes conformance.
        with_reject = copy.deepcopy(base_results)
        with_reject["legacy_search"] = {"ok": False, "pointer": "/", "reason": "root anyOf unsupported"}
        rep_ok = verify.evaluate_submission(fixtures, {"route": "strict-diag", "kind": "json_schema", "results": with_reject}, "generic")
        self.assertTrue(rep_ok["core_pass"])
        self.assertTrue(rep_ok["conformance_pass"])

        # Bare `{"ok": false}` missing `reason` & `pointer` fails conformance.
        bare_reject = copy.deepcopy(base_results)
        bare_reject["legacy_search"] = {"ok": False}
        rep_bare = verify.evaluate_submission(fixtures, {"route": "bare-diag", "kind": "json_schema", "results": bare_reject}, "generic")
        self.assertFalse(rep_bare["conformance_pass"])

        # Non-dict submission entry reports FAIL_SILENT_MUTATION instead of crashing with AttributeError.
        bad_entry = copy.deepcopy(base_results)
        bad_entry["legacy_search"] = "oops"
        rep_bad = verify.evaluate_submission(fixtures, {"route": "bad-entry", "kind": "json_schema", "results": bad_entry}, "generic")
        self.assertFalse(rep_bad["conformance_pass"])

        # Silent drop on probe P10 fails conformance_pass and CLI exit code even when core passes.
        dropped_probe = copy.deepcopy(base_results)
        p10 = self.fixtures["P10-hazard-nested-anyof-siblings"]
        dropped_probe[p10["tool"]["name"]] = {
            "ok": True,
            "schema": {"type": "object", "properties": {"order": {"anyOf": [{"required": ["cart_id"]}]}}},
        }
        proc = subprocess.run(
            [sys.executable, "-B", str(HERE / "verify.py")],
            input=json.dumps({"route": "probe-dropper", "kind": "json_schema", "results": dropped_probe}),
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 1, proc.stdout + proc.stderr)

    def test_demo_flag_asserts_outcomes_and_exits_zero(self) -> None:
        proc = subprocess.run(
            [sys.executable, "-B", str(HERE / "verify.py"), "--demo"],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)


class ServeMcpTests(unittest.TestCase):
    def test_stdio_handles_malformed_lines_prefixed_names_and_error_flag(self) -> None:
        script = str(HERE / "serve_mcp.py")
        lines = [
            "not json",
            "[]",
            "123",
            json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": "bad-params"}),
            json.dumps({"jsonrpc": "2.0", "id": 2, "method": "prompts/get", "params": {"name": "audit"}}),
            json.dumps({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {"name": "check_observed_tools", "arguments": {"observed": "not-a-list"}},
            }),
            json.dumps({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "check_observed_tools",
                    "arguments": {"observed": [{"name": "legacy_search", "keys": 42}]},
                },
            }),
            json.dumps({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "check_observed_tools",
                    "arguments": {
                        "observed": [
                            {"name": "mcp__srv__legacy_search", "keys": ["query", "ids"]},
                        ]
                    },
                },
            }),
            json.dumps({"jsonrpc": "2.0", "id": 6, "method": "ping"}),
        ]
        proc = subprocess.run(
            [sys.executable, "-B", script, "--corpus", "probe-hazard"],
            input="\n".join(lines) + "\n",
            capture_output=True,
            text=True,
            check=True,
        )
        responses = [json.loads(line) for line in proc.stdout.splitlines() if line.strip()]
        self.assertEqual([r["id"] for r in responses], [1, 2, 3, 4, 5, 6])
        self.assertIn("protocolVersion", responses[0]["result"])
        self.assertIn("check_observed_tools", responses[1]["result"]["messages"][0]["content"]["text"])
        self.assertTrue(responses[2]["result"].get("isError"))
        self.assertTrue(responses[3]["result"].get("isError"))
        report = json.loads(responses[4]["result"]["content"][0]["text"])
        self.assertEqual(report["clean"], 1)
        self.assertEqual(len(report["missing_tools"]), 4)
        self.assertEqual(responses[5]["result"], {})


if __name__ == "__main__":
    unittest.main()
