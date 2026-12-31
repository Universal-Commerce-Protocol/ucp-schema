"""Replay Rust-emitted runtime witnesses with an independent Draft 2020-12 engine.

Usage: /tmp/ucp-runtime-boundary-validator/bin/python \
    tests/independent_runtime_oracle.py /tmp/ucp-runtime-evidence
No network retrieval or dependency installation is permitted.
"""

import importlib.metadata
import json
from pathlib import Path
import sys

from jsonschema import Draft202012Validator, FormatChecker
from referencing import Registry, Resource
from referencing.jsonschema import DRAFT202012


def deny(uri):
    raise AssertionError(f"outbound retrieval forbidden: {uri}")


def main():
    assert importlib.metadata.version("jsonschema") == "4.26.0"
    checker = FormatChecker()
    assert not checker.conforms("2026-02-30", "date"), "format assertions inactive"
    print(f"Installed format checkers: {', '.join(sorted(checker.checkers))}")
    if "date-time" not in checker.checkers:
        print("LIMITATION: date-time optional dependency absent; those formats are unchecked")
    paths = sorted(Path(sys.argv[1]).glob("*.json"))
    assert paths, "no witness files"
    checks = 0
    failures = []
    for path in paths:
        case = json.loads(path.read_text())
        registry = Registry(retrieve=deny)
        documents = [(case["base"], case["source"])] + [
            (resource["uri"], resource["schema"])
            for resource in case["resources"]
        ]
        for uri, schema in documents:
            registry = registry.with_resource(
                uri, Resource.from_contents(schema, default_specification=DRAFT202012)
            )
        registry = registry.crawl()
        # Root reference supplies a retrieval base even when source has no $id.
        validators = {
            "source": Draft202012Validator(
                {"$ref": case["base"]}, registry=registry,
                format_checker=checker,
            ),
            "output": Draft202012Validator(
                case["output"], registry=Registry(retrieve=deny),
                format_checker=checker,
            ),
        }
        for instance, expected in case["cases"]:
            for stage, validator in validators.items():
                actual = validator.is_valid(instance)
                checks += 1
                if actual != expected:
                    failures.append(
                        f"{case['name']} {stage}: {instance!r}: "
                        f"expected={expected}, actual={actual}"
                    )
        print(f"{case['name']}: {len(case['cases'])} witnesses, source + output")
    for failure in failures:
        print(f"FAIL: {failure}", file=sys.stderr)
    print(f"jsonschema 4.26.0, format checker enabled: {checks} verdicts, "
          f"{len(paths)} bundles, {len(failures)} failures")
    return bool(failures)


if __name__ == "__main__":
    sys.exit(main())
