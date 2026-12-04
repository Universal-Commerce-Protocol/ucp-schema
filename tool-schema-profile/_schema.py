"""Shared stdlib JSON Schema helpers for `tool-schema-profile` verification tools."""
from __future__ import annotations

import json
from pathlib import Path
from typing import Any

CORPUS_ORDER = ("core", "probe-compat", "probe-hazard", "probe-budget")
DEFAULT_FIXTURES_DIR = Path(__file__).parent / "fixtures"

_SCHEMA_MAP_KEYS = ("properties", "$defs", "definitions", "patternProperties", "dependentSchemas")
_SCHEMA_LIST_KEYS = ("allOf", "anyOf", "oneOf", "prefixItems")
_SCHEMA_SINGLE_KEYS = ("items", "not", "if", "then", "else", "additionalProperties")
_INSTANCE_DATA_KEYS = frozenset({"const", "enum", "default", "examples"})


def load_fixtures(fixtures_dir: Path = DEFAULT_FIXTURES_DIR, corpus: str = "all") -> list[dict[str, Any]]:
    """Load fixtures from `fixtures/<corpus>.json` in deterministic corpus order."""
    corpora = CORPUS_ORDER if corpus == "all" else (corpus,)
    loaded: list[dict[str, Any]] = []
    for name in corpora:
        path = fixtures_dir / f"{name}.json"
        if not path.exists():
            continue
        doc = json.loads(path.read_text(encoding="utf-8"))
        loaded.extend(doc.get("fixtures", []))
    return loaded


def resolve_ptr(doc: Any, ptr: str) -> tuple[bool, Any]:
    """Resolve an RFC 6901 JSON Pointer inside *doc*."""
    if ptr in ("", "/"):
        return True, doc
    cur = doc
    for raw_token in ptr.lstrip("/").split("/"):
        token = raw_token.replace("~1", "/").replace("~0", "~")
        if isinstance(cur, dict) and token in cur:
            cur = cur[token]
        elif isinstance(cur, list):
            try:
                cur = cur[int(token)]
            except (ValueError, IndexError):
                return False, None
        else:
            return False, None
    return True, cur


def deref_node(root: dict[str, Any], node: Any, depth: int = 0) -> Any:
    """Follow local `#/...` `$ref` chains, letting use-site `description` override def-site."""
    if depth > 8 or not isinstance(node, dict) or "$ref" not in node:
        return node
    ref = node["$ref"]
    if not isinstance(ref, str) or not ref.startswith("#/"):
        return node
    ok, target = resolve_ptr(root, ref[1:])
    if not ok or not isinstance(target, dict):
        return node
    merged = dict(deref_node(root, target, depth + 1))
    if "description" in node:
        merged["description"] = node["description"]
    return merged


def collect_property_keys(
    val: Any,
    out: set[str],
    root: Any = None,
    seen_refs: frozenset[str] = frozenset(),
) -> None:
    """Collect every property name reachable from *val*, following acyclic local `$ref`s."""
    if root is None:
        root = val
    if isinstance(val, dict):
        ref = val.get("$ref")
        if isinstance(ref, str) and ref.startswith("#/") and ref not in seen_refs:
            ok, target = resolve_ptr(root, ref[1:])
            if ok:
                collect_property_keys(target, out, root, seen_refs | {ref})
        props = val.get("properties")
        if isinstance(props, dict):
            for key, sub in props.items():
                out.add(key)
                collect_property_keys(sub, out, root, seen_refs)
        for key, sub in val.items():
            if key in ("properties", "$defs", "definitions") or key in _INSTANCE_DATA_KEYS:
                continue
            if key in ("patternProperties", "dependentSchemas") and isinstance(sub, dict):
                for inner in sub.values():
                    collect_property_keys(inner, out, root, seen_refs)
            else:
                collect_property_keys(sub, out, root, seen_refs)
    elif isinstance(val, list):
        for item in val:
            collect_property_keys(item, out, root, seen_refs)


def find_dangling_refs(doc: Any) -> list[str]:
    """Return every `$ref` in *doc* that does not resolve to an existing local target."""
    dangling: list[str] = []

    def walk(node: Any) -> None:
        if isinstance(node, dict):
            ref = node.get("$ref")
            if isinstance(ref, str):
                if ref.startswith("#/"):
                    ok, _ = resolve_ptr(doc, ref[1:])
                    if not ok:
                        dangling.append(ref)
                elif ref != "#":
                    dangling.append(ref)
            for key, sub in node.items():
                if key not in _INSTANCE_DATA_KEYS:
                    walk(sub)
        elif isinstance(node, list):
            for item in node:
                walk(item)

    walk(doc)
    return dangling


def find_keywords(doc: Any, targets: set[str]) -> list[tuple[str, str]]:
    """Return `(json_pointer, keyword)` pairs for schema-position occurrences of *targets*."""
    hits: list[tuple[str, str]] = []

    def walk(node: Any, path: str) -> None:
        if not isinstance(node, dict):
            return
        for key in targets:
            if key in node:
                hits.append((path or "/", key))
        for key, sub in node.items():
            if key in _SCHEMA_MAP_KEYS and isinstance(sub, dict):
                for pk, pv in sub.items():
                    walk(pv, f"{path}/{key}/{pk}")
            elif key in _SCHEMA_LIST_KEYS and isinstance(sub, list):
                for idx, item in enumerate(sub):
                    walk(item, f"{path}/{key}/{idx}")
            elif key in _SCHEMA_SINGLE_KEYS:
                walk(sub, f"{path}/{key}")

    walk(doc, "")
    return hits
