"""Shared stdlib JSON Schema helpers for `tool-schema-profile` verification tools."""
from __future__ import annotations

import json
from pathlib import Path
from typing import Any, Iterator
from urllib.parse import unquote

CORPUS_ORDER = ("core", "probe-compat", "probe-hazard", "probe-budget")
DEFAULT_FIXTURES_DIR = Path(__file__).parent / "fixtures"

_SCHEMA_MAP_KEYS = ("properties", "$defs", "definitions", "patternProperties", "dependentSchemas")
_SCHEMA_LIST_KEYS = ("allOf", "anyOf", "oneOf", "prefixItems")
_SCHEMA_SINGLE_KEYS = (
    "items",
    "not",
    "if",
    "then",
    "else",
    "additionalProperties",
    "unevaluatedProperties",
    "unevaluatedItems",
    "contains",
    "propertyNames",
)
_INSTANCE_DATA_KEYS = frozenset({"const", "enum", "default", "examples"})


def escape_pointer_token(token: str) -> str:
    return token.replace("~", "~0").replace("/", "~1")


def _is_rfc6901_array_index(token: str) -> bool:
    return token == "0" or (token.isascii() and token.isdigit() and not token.startswith("0"))


def load_fixtures(fixtures_dir: Path = DEFAULT_FIXTURES_DIR, corpus: str = "all") -> list[dict[str, Any]]:
    """Load fixtures from `fixtures/<corpus>.json` in deterministic corpus order.

    Fails closed (`FileNotFoundError` / `ValueError`) if any requested corpus file is missing or empty.
    """
    corpora = CORPUS_ORDER if corpus == "all" else (corpus,)
    loaded: list[dict[str, Any]] = []
    for name in corpora:
        path = fixtures_dir / f"{name}.json"
        if not path.exists():
            raise FileNotFoundError(f"missing fixture corpus file: {path}")
        doc = json.loads(path.read_text(encoding="utf-8"))
        items = doc.get("fixtures") if isinstance(doc, dict) else None
        if not isinstance(items, list) or not items:
            raise ValueError(f"fixture corpus file has no fixtures: {path}")
        loaded.extend(items)
    return loaded


def resolve_ptr(doc: Any, ptr: str) -> tuple[bool, Any]:
    """Resolve a strict RFC 6901 JSON Pointer inside *doc* (`""` is root; `"/"` selects key `""`)."""
    if ptr == "":
        return True, doc
    if not ptr.startswith("/"):
        return False, None
    cur = doc
    for raw_token in ptr[1:].split("/"):
        token = raw_token.replace("~1", "/").replace("~0", "~")
        if isinstance(cur, dict) and token in cur:
            cur = cur[token]
        elif isinstance(cur, list) and _is_rfc6901_array_index(token):
            idx = int(token)
            if idx < len(cur):
                cur = cur[idx]
            else:
                return False, None
        else:
            return False, None
    return True, cur


def resolve_schema_ptr(root: dict[str, Any], ptr: str) -> tuple[bool, Any]:
    """Navigate a schema path like `/properties/header/properties/id`, dereferencing local `$ref`s
    at intermediate nodes when an adapter hoists a subschema into `$defs`."""
    if ptr == "":
        return True, root
    if not ptr.startswith("/"):
        return False, None
    cur: Any = root
    for raw_token in ptr[1:].split("/"):
        token = raw_token.replace("~1", "/").replace("~0", "~")
        if isinstance(cur, dict) and token not in cur and "$ref" in cur:
            cur = deref_node(root, cur)
        if isinstance(cur, dict) and token in cur:
            cur = cur[token]
        elif isinstance(cur, list) and _is_rfc6901_array_index(token):
            idx = int(token)
            if idx < len(cur):
                cur = cur[idx]
            else:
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
    ok, target = resolve_ptr(root, unquote(ref[1:]))
    if not ok or not isinstance(target, dict):
        return node
    merged = dict(deref_node(root, target, depth + 1))
    if "description" in node:
        merged["description"] = node["description"]
    if "nullable" in node:
        merged["nullable"] = node["nullable"]
    return merged


def json_strict_eq(a: Any, b: Any) -> bool:
    """JSON-type-aware deep equality (distinguishes `bool` from `int`, unlike Python's `1 == True`)."""
    if type(a) is not type(b):
        return False
    if isinstance(a, dict):
        return len(a) == len(b) and all(k in b and json_strict_eq(v, b[k]) for k, v in a.items())
    if isinstance(a, list):
        return len(a) == len(b) and all(json_strict_eq(x, y) for x, y in zip(a, b))
    return a == b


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
            ok, target = resolve_ptr(root, unquote(ref[1:]))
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


def iter_property_keys(doc: Any) -> Iterator[tuple[str, str]]:
    """Yield `(json_pointer, property_key)` for every `properties` entry at any nesting depth."""

    def walk(node: Any, path: str) -> Iterator[tuple[str, str]]:
        if not isinstance(node, dict):
            return
        props = node.get("properties")
        if isinstance(props, dict):
            for pk, pv in props.items():
                prop_path = f"{path}/properties/{escape_pointer_token(pk)}"
                yield prop_path, pk
                yield from walk(pv, prop_path)
        for key, sub in node.items():
            if key == "properties" or key in _INSTANCE_DATA_KEYS:
                continue
            if key in _SCHEMA_MAP_KEYS and isinstance(sub, dict):
                for mk, mv in sub.items():
                    yield from walk(mv, f"{path}/{key}/{escape_pointer_token(mk)}")
            elif key in _SCHEMA_LIST_KEYS and isinstance(sub, list):
                for idx, item in enumerate(sub):
                    yield from walk(item, f"{path}/{key}/{idx}")
            elif key in _SCHEMA_SINGLE_KEYS and isinstance(sub, dict):
                yield from walk(sub, f"{path}/{key}")

    yield from walk(doc, "")


def collect_literal_values(
    val: Any,
    out: list[Any],
    root: Any = None,
    seen_refs: frozenset[str] = frozenset(),
) -> None:
    """Collect every `const` and `enum` literal value reachable from *val* (following local `$ref`s)."""
    if root is None:
        root = val
    if isinstance(val, dict):
        ref = val.get("$ref")
        if isinstance(ref, str) and ref.startswith("#/") and ref not in seen_refs:
            ok, target = resolve_ptr(root, unquote(ref[1:]))
            if ok:
                collect_literal_values(target, out, root, seen_refs | {ref})
        if "const" in val:
            out.append(val["const"])
        if isinstance(val.get("enum"), list):
            out.extend(val["enum"])
        for key, sub in val.items():
            if key in _INSTANCE_DATA_KEYS or key in ("$defs", "definitions"):
                continue
            if key in _SCHEMA_MAP_KEYS and isinstance(sub, dict):
                for inner in sub.values():
                    collect_literal_values(inner, out, root, seen_refs)
            elif key in _SCHEMA_LIST_KEYS and isinstance(sub, list):
                for item in sub:
                    collect_literal_values(item, out, root, seen_refs)
            elif key in _SCHEMA_SINGLE_KEYS and isinstance(sub, dict):
                collect_literal_values(sub, out, root, seen_refs)
    elif isinstance(val, list):
        for item in val:
            collect_literal_values(item, out, root, seen_refs)


def find_dangling_refs(doc: Any) -> list[str]:
    """Return every `$ref` in *doc* that does not resolve to an existing local target."""
    dangling: list[str] = []

    def walk(node: Any) -> None:
        if isinstance(node, dict):
            ref = node.get("$ref")
            if isinstance(ref, str):
                if ref.startswith("#/"):
                    ok, _ = resolve_ptr(doc, unquote(ref[1:]))
                    if not ok:
                        dangling.append(ref)
                elif ref != "#":
                    dangling.append(ref)
            for key, sub in node.items():
                if key in _SCHEMA_MAP_KEYS and isinstance(sub, dict):
                    for inner in sub.values():
                        walk(inner)
                elif key in _INSTANCE_DATA_KEYS:
                    continue
                else:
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
                    walk(pv, f"{path}/{key}/{escape_pointer_token(pk)}")
            elif key in _SCHEMA_LIST_KEYS and isinstance(sub, list):
                for idx, item in enumerate(sub):
                    walk(item, f"{path}/{key}/{idx}")
            elif key in _SCHEMA_SINGLE_KEYS and isinstance(sub, dict):
                walk(sub, f"{path}/{key}")

    walk(doc, "")
    return hits
