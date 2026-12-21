"""Replay generated/corpus tool-core evidence with independent Draft 2020-12.

Usage: python tests/independent_tool_core_oracle.py EVIDENCE_DIRECTORY
Requires jsonschema==4.26.0; denies retrieval and installs no dependencies.
"""

import importlib.metadata
import json
from pathlib import Path
import sys

from jsonschema import Draft202012Validator, FormatChecker
from referencing import Registry


def deny(uri):
    raise AssertionError(f"outbound retrieval forbidden: {uri}")


def resolve(document, pointer):
    assert pointer == "" or pointer.startswith("/"), pointer
    value = document
    if pointer:
        for token in pointer[1:].split("/"):
            token = token.replace("~1", "/").replace("~0", "~")
            value = value[int(token)] if isinstance(value, list) else value[token]
    return value


def main():
    assert importlib.metadata.version("jsonschema") == "4.26.0"
    checker = FormatChecker()
    assert not checker.conforms("2026-02-30", "date")
    if "date-time" not in checker.checkers:
        print("LIMITATION: optional date-time checker absent")
    paths = sorted(Path(sys.argv[1]).glob("*.json"))
    assert paths, "no evidence"
    schemas = positives = pointers = empty = success_outputs = outputs = 0
    for path in paths:
        cases = json.loads(path.read_text())
        assert cases, f"empty evidence: {path}"
        count = 0
        for case in cases:
            validators = []
            for key in ("exact", "advertised"):
                Draft202012Validator.check_schema(case[key])
                validators.append(Draft202012Validator(
                    case[key], registry=Registry(retrieve=deny), format_checker=checker,
                ))
            for diagnostic in case["diagnostics"]:
                resolve(case["exact"], diagnostic["pointer"])
                pointers += 1
            for witness in case["valid"]:
                for key, validator in zip(("exact", "advertised"), validators):
                    assert validator.is_valid(witness), (
                        path.name, case.get("tool"), key, witness,
                    )
                count += 1
            if not case["valid"]:
                # Only the complete non-nullable impossible regions are contradictory.
                assert path.name == "generated.json"
                empty += 1
            if case.get("direction") == "outputSchema":
                outputs += 1
                success_outputs += any(
                    w.get("ucp", {}).get("status") != "error" for w in case["valid"]
                )
        schemas += len(cases)
        positives += count
        print(f"{path.name}: {len(cases)} schemas, {count} positive implications")
    assert empty == 12, f"expected exactly 12 contradictory generated cases: {empty}"
    print(f"jsonschema 4.26.0: {schemas} schema pairs, {positives} implications "
          f"({positives * 2} verdicts), {pointers} resolved diagnostic pointers")
    print(f"Corpus success coverage: {success_outputs}/{outputs} outputs; "
          "this does not exhaust success branches or optional fields")


if __name__ == "__main__":
    main()
