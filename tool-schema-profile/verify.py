#!/usr/bin/env python3
"""Zero-dependency white-box grader for the UCP Tool Schema Profile (`ucp-tool-core`).

Usage:
  # 1. Instant offline demo (3 synthetic adapters)
  python3 tool-schema-profile/verify.py --demo

  # 2. Export combined fixture JSON for a harness shim
  python3 tool-schema-profile/verify.py --dump-fixtures

  # 3. Grade a harness adapter via stdin pipe (JSON Schema or TypeScript output)
  node my_adapter.mjs | python3 tool-schema-profile/verify.py [--provider anthropic|gemini|openai]
"""
from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import argparse
import copy
import json
import re
from collections import Counter
from pathlib import Path
from typing import Any, NamedTuple

HERE = Path(__file__).parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

from _schema import (  # noqa: E402
    CORPUS_ORDER,
    DEFAULT_FIXTURES_DIR,
    collect_literal_values,
    collect_property_keys,
    deref_node,
    escape_pointer_token,
    find_dangling_refs,
    find_keywords,
    iter_property_keys,
    json_strict_eq,
    load_fixtures,
    resolve_schema_ptr,
)

try:
    import jsonschema  # type: ignore
except ImportError:
    jsonschema = None

try:
    from referencing import Registry  # type: ignore
    from referencing.exceptions import NoSuchResource  # type: ignore
except ImportError:
    Registry = None
    NoSuchResource = None

_ANTHROPIC_KEY_RE = re.compile(r"^[a-zA-Z0-9_.-]{1,64}$")
_GEMINI_UNDOCUMENTED = {"allOf", "oneOf", "not", "const", "if", "then", "else"}
_ADVISORY_BOUND_KEYS = frozenset({
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "minLength",
    "maxLength",
    "pattern",
    "format",
    "minItems",
    "maxItems",
})


class GradeResult(NamedTuple):
    verdict: str
    notes: list[str]


def _ts_has_key(ts: str, key: str) -> bool:
    """Boundary-aware TypeScript property lookup (prevents suffix collisions like `id` in `handler_id`)."""
    escaped = re.escape(key)
    pattern = rf"(?<![A-Za-z0-9_$])(?:\"{escaped}\"|'{escaped}'|{escaped})\s*\??\s*:"
    return re.search(pattern, ts) is not None


def _ts_single_quoted(value: str) -> str:
    escaped = value.replace("\\", "\\\\").replace("'", "\\'").replace("\n", "\\n").replace("\r", "\\r")
    return f"'{escaped}'"


def _ts_has_literal(ts: str, val: Any) -> bool:
    """Match JSON/TS scalar literals without matching unquoted numbers/booleans inside quoted strings."""
    if isinstance(val, str):
        return json.dumps(val) in ts or _ts_single_quoted(val) in ts
    lit = json.dumps(val)
    return re.search(rf"(?<![A-Za-z0-9_$'\"]){re.escape(lit)}(?![A-Za-z0-9_$'\"])", ts) is not None


def _scalar_multiset(values: list[Any]) -> Counter[tuple[type, Any]] | None:
    counts: Counter[tuple[type, Any]] = Counter()
    for val in values:
        if isinstance(val, (dict, list)):
            return None
        counts[(type(val), val)] += 1
    return counts


def _expected_keys(fix: dict[str, Any]) -> set[str]:
    """Always union all reachable schema property keys with any explicit expected keys."""
    keys: set[str] = set()
    collect_property_keys(fix["tool"]["inputSchema"], keys)
    explicit = fix.get("assertions", {}).get("expected_keys_anywhere")
    if explicit:
        keys.update(explicit)
    return keys


def _unwrap_nullable_node(root: dict[str, Any], node: dict[str, Any]) -> tuple[bool, Any, dict[str, Any] | None]:
    """Return `(is_nullable, non_null_core_type, non_null_schema_node)` for any canonical
    or adapted nullable spelling, dereferencing local `$ref`s inside `anyOf` branches."""
    t = node.get("type")
    if node.get("nullable") is True:
        return True, t, node
    if isinstance(t, list) and "null" in t:
        non_null = [x for x in t if x != "null"]
        core_t = non_null[0] if len(non_null) == 1 else sorted(str(x) for x in non_null)
        return True, core_t, node
    any_of = node.get("anyOf")
    if isinstance(any_of, list):
        deref_branches = [deref_node(root, b) for b in any_of]
        if any(isinstance(b, dict) and b.get("type") == "null" for b in deref_branches):
            non_null_branches = [b for b in deref_branches if not (isinstance(b, dict) and b.get("type") == "null")]
            if len(non_null_branches) == 1 and isinstance(non_null_branches[0], dict):
                inner = non_null_branches[0]
                return True, inner.get("type"), inner
            return True, None, None
    return False, t, node


def _match_anyof_branches(
    raw_root: dict[str, Any],
    got_root: dict[str, Any],
    r_branches: list[Any],
    g_branches: list[Any],
    path: str,
    depth: int,
) -> tuple[bool, list[str], list[str]]:
    """Order-independent structural matching of `anyOf` branches.

    Returns `(matched, omissions, mutations)`. When no exact bijection exists, returns the
    minimum-error branch diagnostics so callers see actionable failures.
    """
    n = len(r_branches)
    # Build pairwise error table; branch counts in tool schemas are tiny (typically 2-5).
    pair_errs: list[list[tuple[list[str], list[str]]]] = []
    for i, r_br in enumerate(r_branches):
        row: list[tuple[list[str], list[str]]] = []
        for g_br in g_branches:
            b_om: list[str] = []
            b_mut: list[str] = []
            _compare_core_structure(raw_root, got_root, r_br, g_br, f"{path}/anyOf/{i}", b_om, b_mut, depth + 1)
            row.append((b_om, b_mut))
        pair_errs.append(row)

    used: set[int] = set()

    def backtrack(idx: int) -> bool:
        if idx == n:
            return True
        for j in range(n):
            if j in used:
                continue
            b_om, b_mut = pair_errs[idx][j]
            if not b_om and not b_mut:
                used.add(j)
                if backtrack(idx + 1):
                    return True
                used.remove(j)
        return False

    if n <= 8 and backtrack(0):
        return True, [], []

    # Fallback: report best-effort greedy match errors for actionable diagnostics.
    agg_om: list[str] = []
    agg_mut: list[str] = []
    taken: set[int] = set()
    for i in range(n):
        best_j = min(
            (j for j in range(n) if j not in taken),
            key=lambda j: len(pair_errs[i][j][0]) + len(pair_errs[i][j][1]),
        )
        taken.add(best_j)
        b_om, b_mut = pair_errs[i][best_j]
        agg_om.extend(b_om)
        agg_mut.extend(b_mut)
    return (not agg_om and not agg_mut), agg_om, agg_mut


def _effective_object_openness(node: dict[str, Any]) -> bool:
    """Draft 2020-12 default: omitted or `true` is open; `false` is closed."""
    return node.get("additionalProperties") is not False


def _compare_core_structure(
    raw_root: dict[str, Any],
    got_root: dict[str, Any],
    raw_node: Any,
    got_node: Any,
    path: str,
    omissions: list[str],
    mutations: list[str],
    depth: int = 0,
) -> None:
    """Recursively verify structural fidelity between source and adapted JSON Schemas.

    Catches type changes, added/removed `required` keys, silent closing/opening of objects,
    and erased sub-properties even when top-level keys survive.
    """
    if depth > 16:
        return
    r = deref_node(raw_root, raw_node)
    g = deref_node(got_root, got_node)
    loc = path or "/"
    if not isinstance(r, dict):
        return
    if not isinstance(g, dict):
        mutations.append(f"mutated schema object at `{loc}` to non-object {g!r}")
        return

    # Compare type + nullability, unwrapping single non-null branch for container recursion
    r_null, r_type, r_inner = _unwrap_nullable_node(raw_root, r)
    g_null, g_type, g_inner = _unwrap_nullable_node(got_root, g)
    if r_type is not None and g_type != r_type:
        # Allow `const` -> `enum` on untyped literal nodes where type was added, otherwise flag mismatch.
        if not ("const" in r and "type" not in r):
            mutations.append(f"mutated type at `{loc}`: expected {r_type!r}, got {g_type!r}")
    if r_null and not g_null:
        mutations.append(f"lost nullability at `{loc}`")
    if not r_null and g_null:
        mutations.append(f"added unexpected nullability at `{loc}`")

    rc = r_inner if isinstance(r_inner, dict) else r
    gc = g_inner if isinstance(g_inner, dict) else g

    # Compare typed enum sets when declared on source node (also discriminates tagged anyOf branches)
    if isinstance(rc.get("enum"), list):
        g_enum = gc.get("enum")
        if not isinstance(g_enum, list):
            if not (len(rc["enum"]) == 1 and "const" in gc and json_strict_eq(rc["enum"][0], gc["const"])):
                mutations.append(f"dropped/mutated `enum` at `{loc}` (got {g_enum!r})")
        else:
            r_ms = _scalar_multiset(rc["enum"])
            g_ms = _scalar_multiset(g_enum)
            if r_ms is None or g_ms is None or g_ms != r_ms:
                mutations.append(f"mutated `enum` at `{loc}`: expected {rc['enum']!r}, got {g_enum!r}")

    # Compare `required` membership exactly (both removals and unexpected additions!)
    if isinstance(rc.get("properties"), dict) or isinstance(rc.get("required"), list):
        r_req = rc.get("required") if isinstance(rc.get("required"), list) else []
        g_req_raw = gc.get("required")
        if g_req_raw is None:
            g_req: list[str] = []
        elif isinstance(g_req_raw, list) and all(isinstance(x, str) for x in g_req_raw):
            g_req = g_req_raw
        else:
            mutations.append(f"invalid non-list `required` at `{loc}` (got {g_req_raw!r})")
            g_req = []
        r_set = set(r_req)
        g_set = set(g_req)
        removed_req = sorted(r_set - g_set)
        added_req = sorted(g_set - r_set)
        if removed_req:
            mutations.append(f"dropped required {removed_req} at `{loc}`")
        if added_req:
            mutations.append(f"unexpectedly made optional field(s) required {added_req} at `{loc}`")

    # Compare object openness (`additionalProperties: false` vs open vs schema-valued narrowing)
    if r_type == "object" or isinstance(rc.get("properties"), dict):
        r_ap = rc.get("additionalProperties")
        g_ap = gc.get("additionalProperties")
        if isinstance(g_ap, dict) and not isinstance(r_ap, dict):
            mutations.append(f"narrowed open object with schema-valued `additionalProperties` at `{loc}`")
        r_open = _effective_object_openness(rc)
        g_open = _effective_object_openness(gc)
        if r_open and not g_open:
            mutations.append(f"silently closed open object at `{loc}`")
        elif not r_open and g_open:
            mutations.append(f"silently opened closed object at `{loc}`")

    # Recurse into properties (on unwrapped non-null branch when nullable)
    r_props = rc.get("properties")
    if isinstance(r_props, dict):
        g_props = gc.get("properties")
        if not isinstance(g_props, dict):
            if r_props:
                omissions.append(f"dropped `properties` object at `{loc}`")
        else:
            for pk, pv in r_props.items():
                prop_path = f"{path}/properties/{escape_pointer_token(pk)}"
                if pk not in g_props:
                    omissions.append(f"missing property `{prop_path}`")
                else:
                    _compare_core_structure(raw_root, got_root, pv, g_props[pk], prop_path, omissions, mutations, depth + 1)

    # Recurse into array items (on unwrapped non-null branch when nullable)
    if isinstance(rc.get("items"), dict):
        if isinstance(gc.get("items"), dict):
            _compare_core_structure(raw_root, got_root, rc["items"], gc["items"], f"{path}/items", omissions, mutations, depth + 1)
        else:
            omissions.append(f"dropped `items` schema at `{loc}`")

    # Recurse into non-nullable `anyOf` unions (including nested `anyOf` inside a nullable wrapper)
    if isinstance(rc.get("anyOf"), list) and not _unwrap_nullable_node(raw_root, rc)[0]:
        g_anyof = gc.get("anyOf")
        if not isinstance(g_anyof, list):
            mutations.append(f"flattened or dropped `anyOf` union at `{loc}`")
        elif len(g_anyof) != len(rc["anyOf"]):
            mutations.append(
                f"mutated `anyOf` branch count at `{loc}`: expected {len(rc['anyOf'])}, got {len(g_anyof)}"
            )
        else:
            matched, b_om, b_mut = _match_anyof_branches(raw_root, got_root, rc["anyOf"], g_anyof, path, depth)
            if not matched:
                omissions.extend(b_om)
                mutations.extend(b_mut)


def _check_provider_rules(provider: str, schema: dict[str, Any]) -> tuple[list[str], list[str]]:
    """Return (omissions, mutations) for static provider-API checks."""
    omissions: list[str] = []
    mutations: list[str] = []
    if provider == "anthropic":
        for bad in ("allOf", "anyOf", "oneOf"):
            if bad in schema:
                omissions.append(f"ANTHROPIC_400: root `{bad}` rejected by Messages API")
        if find_keywords(schema, {"nullable"}):
            mutations.append("ANTHROPIC_MUTATION: leaked OpenAPI `nullable:true` into Anthropic payload")
        for prop_path, key in iter_property_keys(schema):
            if not _ANTHROPIC_KEY_RE.match(key):
                omissions.append(f"ANTHROPIC_400: invalid key `{key[:32]}` at `{prop_path}`")
    elif provider == "gemini":
        undoc = find_keywords(schema, _GEMINI_UNDOCUMENTED)
        if undoc:
            mutations.append(f"GEMINI_UNDOCUMENTED_KEYWORDS: {sorted({k for _, k in undoc})}")
    elif provider in ("openai", "generic"):
        if find_keywords(schema, {"nullable"}):
            mutations.append(f"{provider.upper()}_MUTATION: OpenAPI `nullable:true` is not Draft 2020-12")
    return omissions, mutations


def _grade_typescript(fix: dict[str, Any], rec: dict[str, Any]) -> GradeResult:
    """Structural visibility check for Code Mode TypeScript renderers (properties, literals, comments)."""
    ts = rec.get("ts", "")
    sig = rec.get("signature", ts)
    assertions = fix.get("assertions", {})
    omissions: list[str] = []
    mutations: list[str] = []

    if ts.strip() == "unknown":
        omissions.append("entire inputSchema collapsed to `unknown`")
    for key in sorted(_expected_keys(fix)):
        if not _ts_has_key(ts, key):
            omissions.append(f"TS dropped property `{key}`")
    for ptr, vals in assertions.get("enums", {}).items():
        for val in vals:
            if not _ts_has_literal(ts, val):
                mutations.append(f"TS lost enum literal {json.dumps(val)} at `{ptr}`")
    for lit in assertions.get("expected_literals_anywhere", []):
        if not _ts_has_literal(ts, lit):
            mutations.append(f"TS lost literal {json.dumps(lit)}")
    if rec.get("signature") is not None:
        for ptr, desc in assertions.get("descriptions", {}).items():
            if desc[:24] not in sig:
                mutations.append(f"TS signature lost use-site description at `{ptr}`")
        fb = assertions.get("def_site_description_fallback")
        if fb and fb["expected"][:24] not in sig:
            mutations.append(f"TS signature lost def-site description fallback at `{fb['path']}`")

    if omissions:
        return GradeResult("FAIL_SILENT_OMISSION", omissions + mutations)
    if mutations:
        return GradeResult("FAIL_SILENT_MUTATION", mutations)
    return GradeResult("ACCEPT_EXACT", [])


def _no_network_retrieve(uri: str) -> Any:
    if NoSuchResource is not None:
        raise NoSuchResource(ref=uri)
    raise ValueError(f"external reference fetching disabled: {uri}")


def _check_optional_witnesses(
    fix: dict[str, Any],
    schema: dict[str, Any],
    provider: str,
    omissions: list[str],
    mutations: list[str],
    *,
    skip_network_unsafe: bool,
) -> None:
    if jsonschema is None or provider == "gemini" or skip_network_unsafe:
        return
    try:
        jsonschema.Draft202012Validator.check_schema(schema)
        kwargs: dict[str, Any] = {}
        if Registry is not None:
            kwargs["registry"] = Registry(retrieve=_no_network_retrieve)
        validator = jsonschema.Draft202012Validator(schema, **kwargs)
        witnesses = fix.get("witnesses", {})
        bad_valid = [i for i, inst in enumerate(witnesses.get("valid", [])) if not validator.is_valid(inst)]
        if bad_valid:
            mutations.append(f"witness narrowed: valid indices failed {bad_valid}")
        # Advisory scalar bounds (e.g. C10 minimum/minLength) may legitimately be stripped by Platforms.
        if not fix.get("assertions", {}).get("advisory_bounds"):
            bad_invalid = [i for i, inst in enumerate(witnesses.get("invalid", [])) if validator.is_valid(inst)]
            if bad_invalid:
                mutations.append(f"witness widened: invalid indices passed {bad_invalid}")
    except Exception as exc:
        mutations.append(f"Draft 2020-12 validation error: {type(exc).__name__}: {exc}")


def _grade_json_schema(fix: dict[str, Any], provider: str, rec: dict[str, Any]) -> GradeResult:
    schema = rec.get("schema")
    if not isinstance(schema, dict):
        return GradeResult("FAIL_SILENT_OMISSION", ["missing emitted `schema` object"])

    assertions = fix.get("assertions", {})
    raw_schema = fix["tool"]["inputSchema"]
    omissions: list[str] = []
    mutations: list[str] = []
    transforms: list[str] = []

    if rec.get("lossy"):
        omissions.append("host triggered lossy schema compaction")

    if assertions.get("root_object"):
        if schema.get("type") != "object" or not isinstance(schema.get("properties"), dict):
            mutations.append('root must preserve `type: "object"` and `properties` object')

    dangling = find_dangling_refs(schema)
    if dangling:
        omissions.append(f"dangling $ref: {dangling}")

    got_keys: set[str] = set()
    collect_property_keys(schema, got_keys)
    dropped = sorted(_expected_keys(fix) - got_keys)
    if dropped:
        omissions.append(f"dropped properties: {dropped}")

    # Full structural tree comparison for `core` and `probe-budget` fixtures (catches type mutations,
    # added/removed required keys, closed open objects, and erased subtrees).
    if fix["corpus"] in ("core", "probe-budget") and not dangling:
        _compare_core_structure(raw_schema, schema, raw_schema, schema, "", omissions, mutations)

    expected_lits = assertions.get("expected_literals_anywhere", [])
    if expected_lits:
        found_lits: list[Any] = []
        collect_literal_values(schema, found_lits)
        for lit in expected_lits:
            if not any(json_strict_eq(lit, got) for got in found_lits):
                omissions.append(f"dropped literal {json.dumps(lit)}")

    for ptr in assertions.get("required_paths", []):
        if not resolve_schema_ptr(schema, ptr)[0]:
            omissions.append(f"missing path `{ptr}`")

    for ptr, reqs in assertions.get("required_lists", {}).items():
        ok, node = resolve_schema_ptr(schema, ptr)
        node = deref_node(schema, node) if ok else None
        if not isinstance(node, dict):
            omissions.append(f"missing object at `{ptr}`")
            continue
        raw_req = node.get("required")
        if not isinstance(raw_req, list) or not all(isinstance(r, str) for r in raw_req):
            mutations.append(f"invalid non-list `required` at `{ptr}` (got {raw_req!r})")
            continue
        missing_req = [r for r in reqs if r not in set(raw_req)]
        if missing_req:
            mutations.append(f"dropped required {missing_req} at `{ptr}`")

    for ptr, vals in assertions.get("enums", {}).items():
        ok, node = resolve_schema_ptr(schema, ptr)
        node = deref_node(schema, node) if ok else None
        if not isinstance(node, dict) or "enum" not in node:
            omissions.append(f"dropped enum at `{ptr}`")
            continue
        got = node["enum"]
        if not isinstance(got, list):
            mutations.append(f"non-list `enum` at `{ptr}` (got {got!r})")
            continue
        exp_ms = _scalar_multiset(vals)
        got_ms = _scalar_multiset(got)
        if exp_ms is None or got_ms is None or got_ms != exp_ms:
            mutations.append(f"mutated enum at `{ptr}`: expected {vals!r}, got {got!r}")

    for ptr in assertions.get("nullable_paths", []):
        ok, node = resolve_schema_ptr(schema, ptr)
        node = deref_node(schema, node) if ok else None
        if not isinstance(node, dict):
            omissions.append(f"missing nullable node `{ptr}`")
            continue
        is_null, _, _ = _unwrap_nullable_node(schema, node)
        if not is_null:
            mutations.append(f"lost nullability at `{ptr}`")
        elif node.get("nullable") is True:
            if provider == "gemini":
                transforms.append(f"nullable:true rewrite at `{ptr}`")
            else:
                mutations.append(f"leaked OpenAPI `nullable:true` at `{ptr}`")

    for ptr, expected_desc in assertions.get("descriptions", {}).items():
        ok, node = resolve_schema_ptr(schema, ptr)
        eff = deref_node(schema, node) if ok and isinstance(node, dict) else None
        if not isinstance(eff, dict):
            omissions.append(f"missing described node `{ptr}`")
            continue
        if eff.get("description") != expected_desc:
            mutations.append(f"lost/altered description at `{ptr}`")

    fb = assertions.get("def_site_description_fallback")
    if fb:
        ok, node = resolve_schema_ptr(schema, fb["path"])
        eff = deref_node(schema, node) if ok and isinstance(node, dict) else None
        if not isinstance(eff, dict) or eff.get("description") != fb["expected"]:
            mutations.append(f"lost def-site description fallback at `{fb['path']}`")

    for ptr in assertions.get("open_object_paths", []):
        ok, node = resolve_schema_ptr(schema, ptr)
        node = deref_node(schema, node) if ok else None
        if not isinstance(node, dict):
            omissions.append(f"missing open object at `{ptr}`")
        elif node.get("additionalProperties") is False:
            mutations.append(f"silently closed open object at `{ptr}`")
        elif isinstance(node.get("additionalProperties"), dict):
            mutations.append(f"narrowed open object with schema-valued `additionalProperties` at `{ptr}`")

    for ptr in assertions.get("closed_object_paths", []):
        ok, node = resolve_schema_ptr(schema, ptr)
        node = deref_node(schema, node) if ok else None
        if not isinstance(node, dict):
            omissions.append(f"missing closed object at `{ptr}`")
        elif node.get("additionalProperties") is not False:
            mutations.append(f"silently opened closed object at `{ptr}`")

    prune_ptr = assertions.get("check_dangling_required_pruned")
    if prune_ptr:
        ok, node = resolve_schema_ptr(schema, prune_ptr)
        node = deref_node(schema, node) if ok else None
        raw_ok, raw_node = resolve_schema_ptr(raw_schema, prune_ptr)
        expected_req = raw_node.get("required", []) if raw_ok and isinstance(raw_node, dict) else []
        if not isinstance(node, dict):
            omissions.append(f"missing node at `{prune_ptr}`")
        else:
            got_req = node.get("required")
            if not isinstance(got_req, list) or any(r not in got_req for r in expected_req):
                mutations.append(f"silently pruned `required` at `{prune_ptr}` (expected {expected_req!r}, got {got_req!r})")

    prov_omissions, prov_mutations = _check_provider_rules(provider, schema)
    omissions.extend(prov_omissions)
    mutations.extend(prov_mutations)

    # Check advisory-bound keyword type sanity (catches e.g. minimum: 1 -> minimum: true even without jsonschema)
    for bptr, bkey in find_keywords(schema, _ADVISORY_BOUND_KEYS):
        ok, bnode = resolve_schema_ptr(schema, "" if bptr == "/" else bptr)
        if ok and isinstance(bnode, dict):
            bval = bnode.get(bkey)
            if bkey in ("pattern", "format"):
                if not isinstance(bval, str):
                    mutations.append(f"invalid non-string `{bkey}` at `{bptr}`")
            elif isinstance(bval, bool) or not isinstance(bval, (int, float)):
                mutations.append(f"invalid non-numeric `{bkey}` at `{bptr}` (got {bval!r})")

    _check_optional_witnesses(
        fix,
        schema,
        provider,
        omissions,
        mutations,
        skip_network_unsafe=bool(dangling),
    )

    if omissions:
        return GradeResult("FAIL_SILENT_OMISSION", omissions + mutations)
    if mutations:
        return GradeResult("FAIL_SILENT_MUTATION", mutations)
    if transforms or not json_strict_eq(schema, raw_schema):
        return GradeResult("ACCEPT_ALLOWED_TRANSFORM", transforms or ["normalized"])
    return GradeResult("ACCEPT_EXACT", [])


def grade_one(fix: dict[str, Any], kind: str, provider: str, rec: Any) -> GradeResult:
    if rec is None:
        return GradeResult("FAIL_SILENT_OMISSION", ["tool omitted from emitted output"])
    if not isinstance(rec, dict):
        return GradeResult("FAIL_SILENT_MUTATION", [f"invalid non-object submission entry: {rec!r}"])
    if not rec.get("ok"):
        reason = rec.get("reason")
        pointer = rec.get("pointer")
        missing: list[str] = []
        if not isinstance(reason, str) or not reason.strip():
            missing.append("non-empty string `reason`")
        if not isinstance(pointer, str) or not pointer.strip():
            missing.append("non-empty string `pointer`")
        if missing:
            return GradeResult(
                "FAIL_SILENT_MUTATION",
                [f"unstructured rejection missing {' and '.join(missing)}"],
            )
        return GradeResult("REJECT_DIAGNOSTIC", [f"{pointer}: {reason}"])
    if kind == "typescript":
        return _grade_typescript(fix, rec)
    return _grade_json_schema(fix, provider, rec)


def evaluate_submission(
    fixtures: list[dict[str, Any]],
    submission: dict[str, Any],
    provider: str,
) -> dict[str, Any]:
    route = submission.get("route", "unnamed-route")
    kind = submission.get("kind", "json_schema")
    raw_results = submission.get("results", {})
    results = raw_results if isinstance(raw_results, dict) else {}
    by_corpus: dict[str, Counter[str]] = {}
    scored: list[dict[str, Any]] = []
    core_failures = 0
    silent_failures = 0

    for fix in fixtures:
        corpus = fix["corpus"]
        by_corpus.setdefault(corpus, Counter())
        res = grade_one(fix, kind, provider, results.get(fix["tool"]["name"]))
        by_corpus[corpus][res.verdict] += 1
        if corpus == "core" and res.verdict not in ("ACCEPT_EXACT", "ACCEPT_ALLOWED_TRANSFORM"):
            core_failures += 1
        if res.verdict.startswith("FAIL_SILENT_"):
            silent_failures += 1
        scored.append({
            "id": fix["id"],
            "tool": fix["tool"]["name"],
            "corpus": corpus,
            "verdict": res.verdict,
            "notes": res.notes,
        })

    return {
        "route": route,
        "kind": kind,
        "provider": provider,
        "core_pass": core_failures == 0,
        "conformance_pass": core_failures == 0 and silent_failures == 0,
        "summary": {c: dict(cnt) for c, cnt in by_corpus.items()},
        "fixtures": scored,
    }


def print_report(report: dict[str, Any]) -> None:
    print(f"\n=== Route: {report['route']} (kind={report['kind']}, provider={report['provider']}) ===")
    for corpus in CORPUS_ORDER:
        cnt = report["summary"].get(corpus, {})
        if not cnt:
            continue
        tot = sum(cnt.values())
        ok = cnt.get("ACCEPT_EXACT", 0) + cnt.get("ACCEPT_ALLOWED_TRANSFORM", 0)
        rej = cnt.get("REJECT_DIAGNOSTIC", 0)
        mut = cnt.get("FAIL_SILENT_MUTATION", 0)
        omi = cnt.get("FAIL_SILENT_OMISSION", 0)
        print(f"  {corpus:<14} ok={ok:>2}/{tot:<2}  reject_diag={rej}  silent_mut={mut}  silent_drop={omi}")
    fails = [f for f in report["fixtures"] if f["verdict"].startswith("FAIL")]
    if fails:
        print("  Findings:")
        for f in fails:
            print(f"    - [{f['corpus']}] {f['id']}: {f['verdict']} -> {'; '.join(f['notes'])}")
    print(
        f"  verdict: core={'PASS' if report['core_pass'] else 'FAIL'}  "
        f"conformance={'PASS' if report['conformance_pass'] else 'FAIL'}"
    )


def _run_demo(fixtures: list[dict[str, Any]]) -> int:
    def drop_siblings(node: Any) -> Any:
        if isinstance(node, list):
            return [drop_siblings(x) for x in node]
        if not isinstance(node, dict):
            return node
        for comb in ("anyOf", "oneOf", "allOf"):
            if comb in node:
                return {comb: drop_siblings(node[comb])}
        return {k: drop_siblings(v) for k, v in node.items()}

    def leak_nullable(node: Any) -> Any:
        if isinstance(node, list):
            return [leak_nullable(x) for x in node]
        if not isinstance(node, dict):
            return node
        if isinstance(node.get("anyOf"), list) and len(node["anyOf"]) == 2:
            non_null = [b for b in node["anyOf"] if not (isinstance(b, dict) and b.get("type") == "null")]
            if len(non_null) == 1 and isinstance(non_null[0], dict):
                out = {k: v for k, v in node.items() if k != "anyOf"}
                out.update(non_null[0])
                out["nullable"] = True
                return out
        return {k: leak_nullable(v) for k, v in node.items()}

    demos = (
        ("demo/faithful-passthrough", "generic", copy.deepcopy),
        ("demo/buggy-sibling-dropper", "generic", drop_siblings),
        ("demo/buggy-anthropic-nullable-leak", "anthropic", leak_nullable),
    )
    print(f"Running {len(demos)} built-in offline demo adapters against {len(fixtures)} fixtures...")
    reports: dict[str, dict[str, Any]] = {}
    for route, provider, transform in demos:
        sub = {
            "route": route,
            "kind": "json_schema",
            "results": {
                f["tool"]["name"]: {"ok": True, "schema": transform(copy.deepcopy(f["tool"]["inputSchema"]))}
                for f in fixtures
            },
        }
        rep = evaluate_submission(fixtures, sub, provider)
        reports[route] = rep
        print_report(rep)

    # Assert expected outcomes so CI catches fixture or grader regressions rather than exiting 0 blindly.
    errors: list[str] = []
    loaded_ids = {f["id"] for f in fixtures}

    passthrough = reports["demo/faithful-passthrough"]
    non_exact = [f["id"] for f in passthrough["fixtures"] if f["verdict"] != "ACCEPT_EXACT"]
    if not passthrough["conformance_pass"] or non_exact:
        errors.append(f"faithful-passthrough expected all ACCEPT_EXACT, got non-exact: {non_exact}")

    sibling = reports["demo/buggy-sibling-dropper"]
    expected_sibling_drops = {
        "P09-hazard-root-combinator",
        "P10-hazard-nested-anyof-siblings",
        "P11-hazard-allof-siblings",
    } & loaded_ids
    got_sibling_drops = {
        f["id"] for f in sibling["fixtures"] if f["verdict"] == "FAIL_SILENT_OMISSION"
    }
    if expected_sibling_drops and (sibling["conformance_pass"] or got_sibling_drops != expected_sibling_drops):
        errors.append(
            f"buggy-sibling-dropper expected FAIL_SILENT_OMISSION on {sorted(expected_sibling_drops)}, "
            f"got {sorted(got_sibling_drops)} (conformance_pass={sibling['conformance_pass']})"
        )

    nullable = reports["demo/buggy-anthropic-nullable-leak"]
    expected_null_muts = {
        "C05-nullable-anyof",
        "C11-optional-vs-nullable",
        "C13-nullable-object-and-array",
        "R06-nullable-ref",
    } & loaded_ids
    got_null_muts = {
        f["id"] for f in nullable["fixtures"] if f["verdict"] == "FAIL_SILENT_MUTATION"
    }
    if expected_null_muts and (nullable["core_pass"] or got_null_muts != expected_null_muts):
        errors.append(
            f"buggy-anthropic-nullable-leak expected FAIL_SILENT_MUTATION on {sorted(expected_null_muts)}, "
            f"got {sorted(got_null_muts)} (core_pass={nullable['core_pass']})"
        )

    if errors:
        for err in errors:
            sys.stderr.write(f"demo assertion failed: {err}\n")
        return 1
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description="Grade a Platform schema adapter against ucp-tool-core/v1.")
    ap.add_argument("input", nargs="?", help="Adapter output JSON file (reads stdin if omitted).")
    ap.add_argument("--fixtures-dir", type=Path, default=DEFAULT_FIXTURES_DIR)
    ap.add_argument("--corpus", choices=(*CORPUS_ORDER, "all"), default="all")
    ap.add_argument("--provider", choices=("generic", "anthropic", "gemini", "openai"), default="generic")
    ap.add_argument("--json", action="store_true", help="Emit machine-readable JSON report.")
    ap.add_argument("--demo", action="store_true", help="Run 3 built-in offline demo adapters and assert outcomes.")
    ap.add_argument("--dump-fixtures", action="store_true", help="Print combined fixtures JSON to stdout.")
    args = ap.parse_args()

    try:
        fixtures = load_fixtures(args.fixtures_dir, args.corpus)
    except (FileNotFoundError, ValueError) as exc:
        sys.stderr.write(f"error: {exc}\n")
        return 2
    if args.dump_fixtures:
        print(
            json.dumps(
                {"profile": "ucp-tool-core", "profile_version": "ucp-tool-core/v1", "fixtures": fixtures},
                ensure_ascii=False,
            )
        )
        return 0
    if args.demo:
        return _run_demo(fixtures)

    raw_text = Path(args.input).read_text(encoding="utf-8") if args.input else sys.stdin.read()
    report = evaluate_submission(fixtures, json.loads(raw_text), args.provider)
    if args.json:
        print(json.dumps(report, indent=2, ensure_ascii=False))
    else:
        print_report(report)
    return 0 if report["conformance_pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
