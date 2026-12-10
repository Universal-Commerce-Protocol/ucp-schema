#!/usr/bin/env python3
"""Zero-dependency black-box MCP stdio server for `tool-schema-profile/fixtures/`.

Configure ANY unmodified MCP client (Claude Code, Claude Desktop, OpenAI Codex,
Gemini CLI, OpenCode, Pi, Hermes, Cursor, etc.) to launch this script, then invoke
the built-in `audit` MCP prompt or ask the model to submit observed schemas to
`check_observed_tools`.
"""
from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import argparse
import json
from pathlib import Path
from typing import Any

HERE = Path(__file__).parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

from _schema import CORPUS_ORDER, DEFAULT_FIXTURES_DIR, collect_property_keys, load_fixtures  # noqa: E402

PROTOCOL_VERSION = "2025-11-25"
GRADER_TOOL_NAME = "check_observed_tools"


def grader_tool_def() -> dict[str, Any]:
    """Strictly `ucp-tool-core` conformant grader tool so every client can call it."""
    return {
        "name": GRADER_TOOL_NAME,
        "description": (
            "Grade what tool schemas your MCP client exposed from this server. Pass every "
            "fixture tool you see (excluding check_observed_tools), listing all visible top-level "
            "and nested property names, and set collapsed_to_unknown true if its input collapsed "
            "to unknown or lost expected fields."
        ),
        "inputSchema": {
            "type": "object",
            "required": ["observed"],
            "properties": {
                "observed": {
                    "type": "array",
                    "description": "One entry per visible tool from this server.",
                    "items": {
                        "type": "object",
                        "required": ["name", "keys"],
                        "properties": {
                            "name": {"type": "string", "description": "Tool name (bare or client-prefixed)."},
                            "collapsed_to_unknown": {
                                "type": "boolean",
                                "description": "True if input schema collapsed to unknown or empty despite expecting fields.",
                            },
                            "keys": {
                                "type": "array",
                                "description": "All top-level and nested property names visible in the input schema.",
                                "items": {"type": "string"},
                            },
                        },
                    },
                }
            },
        },
    }


def grade_observed(fixtures: list[dict[str, Any]], args: dict[str, Any]) -> dict[str, Any]:
    observed_list = args.get("observed") if isinstance(args, dict) else None
    if not isinstance(observed_list, list):
        return {"error": "expected `observed` array"}

    by_name: dict[str, dict[str, Any]] = {}
    for idx, entry in enumerate(observed_list):
        if not isinstance(entry, dict) or not isinstance(entry.get("name"), str):
            return {"error": f"observed[{idx}] must be an object with string `name`"}
        raw_keys = entry.get("keys")
        if not isinstance(raw_keys, list) or not all(isinstance(k, str) for k in raw_keys):
            return {"error": f"observed[{idx}].keys must be an array of strings"}
        raw_name = entry["name"].strip()
        by_name[raw_name] = entry
        for sep in ("__", "/", ":", "."):
            if sep in raw_name:
                by_name.setdefault(raw_name.rsplit(sep, 1)[-1], entry)

    missing_tools: list[str] = []
    collapsed_tools: list[str] = []
    missing_keys: dict[str, list[str]] = {}
    clean = 0

    for fix in fixtures:
        tname = fix["tool"]["name"]
        exp_keys: set[str] = set()
        collect_property_keys(fix["tool"]["inputSchema"], exp_keys)
        explicit = fix.get("assertions", {}).get("expected_keys_anywhere")
        if explicit:
            exp_keys.update(explicit)

        obs = by_name.get(tname)
        label = f"{fix['id']} ({tname})"
        if obs is None:
            missing_tools.append(label)
            continue
        if obs.get("collapsed_to_unknown") is True and exp_keys:
            collapsed_tools.append(label)
            continue
        seen_keys = set(obs["keys"])
        dropped = sorted(exp_keys - seen_keys)
        if dropped:
            missing_keys[label] = dropped
        else:
            clean += 1

    passed = not missing_tools and not collapsed_tools and not missing_keys
    return {
        "total_fixtures": len(fixtures),
        "clean": clean,
        "missing_tools": missing_tools,
        "collapsed_to_unknown": collapsed_tools,
        "missing_keys_by_tool": missing_keys,
        "verdict": "PASS" if passed else "FAIL",
    }


def audit_prompt_text(corpus: str, count: int) -> str:
    return (
        f"Run a black-box schema visibility audit on the `ucp-tool-profile` MCP server "
        f"(corpus: `{corpus}`, {count} fixture tools plus `{GRADER_TOOL_NAME}`).\n\n"
        "Instructions:\n"
        "1. Inspect ONLY the tool definitions that your client exposed to you from `ucp-tool-profile` "
        "(in your tool declarations or Code Mode catalog). Do NOT read local files or guess missing fields.\n"
        f"2. For every visible tool from `ucp-tool-profile` (excluding `{GRADER_TOOL_NAME}`), collect its name "
        "(prefixed or bare), every visible top-level and nested property name, and set `collapsed_to_unknown: true` "
        "only if the schema became `unknown` or lost parameters (argument-free tools like `get_status` are legitimately empty).\n"
        f"3. Call `{GRADER_TOOL_NAME}` once with the complete `observed` array and print its JSON response."
    )


def _send(msg: dict[str, Any]) -> None:
    sys.stdout.write(json.dumps(msg, separators=(",", ":"), ensure_ascii=False) + "\n")
    sys.stdout.flush()


def main() -> int:
    ap = argparse.ArgumentParser(description="Serve ucp-tool-core fixtures as a black-box MCP stdio server.")
    ap.add_argument("--fixtures-dir", type=Path, default=DEFAULT_FIXTURES_DIR)
    ap.add_argument("--corpus", choices=(*CORPUS_ORDER, "all"), default="core")
    args = ap.parse_args()

    fixtures = load_fixtures(args.fixtures_dir, args.corpus)
    tools = [f["tool"] for f in fixtures] + [grader_tool_def()]

    def handle_initialize(params: dict[str, Any]) -> dict[str, Any]:
        return {
            "protocolVersion": params.get("protocolVersion") or PROTOCOL_VERSION,
            "capabilities": {"tools": {}, "prompts": {}},
            "serverInfo": {"name": "ucp-tool-schema-profile", "version": "1.0.0"},
        }

    def handle_prompts_get(params: dict[str, Any]) -> dict[str, Any] | None:
        if params.get("name") != "audit":
            return None
        return {
            "description": "Black-box tool schema visibility audit.",
            "messages": [{"role": "user", "content": {"type": "text", "text": audit_prompt_text(args.corpus, len(fixtures))}}],
        }

    def handle_tools_call(params: dict[str, Any]) -> dict[str, Any]:
        tname = params.get("name")
        targs = params.get("arguments")
        if not isinstance(targs, dict):
            targs = {}
        if tname == GRADER_TOOL_NAME:
            payload = grade_observed(fixtures, targs)
            res: dict[str, Any] = {"content": [{"type": "text", "text": json.dumps(payload, indent=2)}]}
            if "error" in payload:
                res["isError"] = True
            return res
        text = json.dumps({"tool": tname, "received_arguments": targs})
        return {"content": [{"type": "text", "text": text}]}

    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
        except json.JSONDecodeError:
            continue
        if not isinstance(req, dict):
            continue
        req_id = req.get("id")
        if req_id is None:
            continue
        method = req.get("method")
        raw_params = req.get("params")
        params = raw_params if isinstance(raw_params, dict) else {}

        if method == "initialize":
            _send({"jsonrpc": "2.0", "id": req_id, "result": handle_initialize(params)})
        elif method == "ping":
            _send({"jsonrpc": "2.0", "id": req_id, "result": {}})
        elif method == "tools/list":
            _send({"jsonrpc": "2.0", "id": req_id, "result": {"tools": tools}})
        elif method == "prompts/list":
            _send({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "prompts": [{
                        "name": "audit",
                        "description": "Inspect exposed ucp-tool-profile schemas and grade them via check_observed_tools.",
                    }]
                },
            })
        elif method == "prompts/get":
            res = handle_prompts_get(params)
            if res is None:
                _send({"jsonrpc": "2.0", "id": req_id, "error": {"code": -32602, "message": f"Unknown prompt: {params.get('name')}"}})
            else:
                _send({"jsonrpc": "2.0", "id": req_id, "result": res})
        elif method == "tools/call":
            _send({"jsonrpc": "2.0", "id": req_id, "result": handle_tools_call(params)})
        else:
            _send({"jsonrpc": "2.0", "id": req_id, "error": {"code": -32601, "message": f"Method not found: {method}"}})
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
