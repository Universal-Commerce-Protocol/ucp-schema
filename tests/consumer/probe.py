"""Measured DTO gate, not a universal generator correctness claim."""
import importlib
import json
import platform
import sys
from pathlib import Path

from jsonschema import Draft202012Validator
from pydantic import ValidationError
from referencing import Registry, Resource

work = Path(sys.argv[1])
print(f"Python {platform.python_version()}; explicit all-neutral anyOf DTO view")
for fixture in ["synthetic", "ap2"]:
    print(f"{fixture} adapter report: {json.loads((work / fixture / 'dto-view' / 'manifest.json').read_text())['report']}")


def load(fixture, module):
    sys.path.insert(0, str(work / fixture))
    # Isolate identical package names between fixtures, not singleton views.
    if getattr(load, "fixture", None) != fixture:
        for name in list(sys.modules):
            if name == "dto" or name.startswith("dto."):
                del sys.modules[name]
        load.fixture = fixture
    return importlib.import_module(f"dto.extensions.{module}").Complete


def validator(fixture, filename):
    root = work / fixture / "schemas"
    registry = Registry()
    for path in root.rglob("*.json"):
        registry = registry.with_resource(
            path.as_uri(), Resource.from_contents(json.loads(path.read_text()))
        )
    path = root / "extensions" / filename
    return Draft202012Validator(
        {"$ref": path.as_uri() + "#/$defs/Complete"},
        registry=registry,
        format_checker=Draft202012Validator.FORMAT_CHECKER,
    )


def rejects(model, value):
    try:
        model.model_validate(value)
    except ValidationError:
        return True
    return False


synthetic = load("synthetic", "dev_test_ext")
valid = {"id": "x", "token": "t", "helper": {"nested": "n"}}
assert rejects(synthetic, {"token": "t", "helper": {"nested": "n"}})
assert rejects(synthetic, {"id": "x", "token": "t", "helper": {}})
second = load("synthetic", "dev_test_ext2")
base = importlib.import_module("dto.base.types").Complete
assert issubclass(synthetic, base) and issubclass(second, base)
assert synthetic.__bases__ == second.__bases__ == (base,)
assert rejects(second, {"token": "t", "helper": {"nested": "n"}})
encoded = synthetic.model_validate(valid).model_dump(mode="json", by_alias=True, exclude_unset=True)
validator("synthetic", "dev.test.ext.json").validate(encoded)
print("Synthetic: inherited id and nested requirement enforced; encode sample valid")

ap2 = load("ap2", "dev_ucp_common_payment_ap2_mandate")
ap2_base = importlib.import_module("dto.base.types").Complete
assert issubclass(ap2, ap2_base) and ap2.__bases__ == (ap2_base,)
assert len(json.loads((work / "ap2" / "dto-view" / "manifest.json").read_text())["reuse"]) == 1
exact = validator("ap2", "dev.ucp.common.payment.ap2_mandate.json")
valid = {"payment": {}, "ap2": {"checkout_mandate": "a.b.c"}}
exact.validate(valid)
missing_payment = {"ap2": {"checkout_mandate": "a.b.c"}}
assert not exact.is_valid(missing_payment)
print(f"AP2 DTO fields: {sorted(ap2.model_fields)}")
print(f"AP2 DTO rejects missing payment: {rejects(ap2, missing_payment)}")
for missing in [missing_payment, {"payment": {}}, {"payment": {}, "ap2": {}}]:
    assert not exact.is_valid(missing)
    assert rejects(ap2, missing), f"DTO accepted required-field omission: {missing}"
assert {"payment", "ap2"} <= set(ap2.model_fields)
encoded = ap2.model_validate(valid).model_dump(mode="json", by_alias=True, exclude_unset=True)
assert encoded["payment"] == {} and encoded["ap2"]["checkout_mandate"] == "a.b.c"
assert "attribution" not in encoded and "signals" not in encoded
print(f"AP2 encoded sample accepted by exact schema: {exact.is_valid(encoded)}")
assert rejects(ap2, missing_payment), "consumer dropped inherited required payment"
assert exact.is_valid(encoded), "consumer encode does not satisfy exact schema"
print("PASS: synthetic nested overlays, two singleton views share one base class; AP2 decode and exact encode")
