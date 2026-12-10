#!/usr/bin/env bash
# Replays DTO decoding and exact-schema encoding; every failure is fatal.
set -euo pipefail
cd "$(dirname "$0")/../.."
: "${UCP_COMPILER_CORPUS:?Set to a local spec source directory (containing schemas/)}"
work=$(mktemp -d)
# macOS /tmp is a symlink, intentionally rejected by the schema writer.
work=$(cd "$work" && pwd -P)
if [[ -n "${UCP_CONSUMER_VENV:-}" ]]; then
  venv="$UCP_CONSUMER_VENV"
else
  "${UCP_CONSUMER_PYTHON:-python3}" -m venv "$work/venv"
  venv="$work/venv"
  "$venv/bin/pip" install -r tests/consumer/requirements.txt
fi
"$venv/bin/python" -VV
"$venv/bin/python" -m pip freeze
"$venv/bin/python" -c 'from importlib.metadata import version; assert all(version(p)==v for p,v in [("datamodel-code-generator","0.33.0"),("pydantic","2.11.7"),("jsonschema","4.25.1")])'
echo "Consumer evidence: $work"
UCP_LAYERED_SYNTHETIC_OUTPUT="$work/synthetic" cargo test --locked --offline --test compiler_layered_test complete_singleton_required_and_checked_reuse
UCP_LAYERED_AP2_OUTPUT="$work/ap2" cargo test --locked --offline --test compiler_layered_test real_ap2_complete_whole_base_boundary -- --ignored --nocapture
for fixture in synthetic ap2; do
  "$venv/bin/datamodel-codegen" --input "$work/$fixture/dto-view/schemas" --input-file-type jsonschema --output "$work/$fixture/dto" --output-model-type pydantic_v2.BaseModel --target-python-version 3.13 --use-standard-collections --use-union-operator --disable-timestamp
  "$venv/bin/python" -m compileall -q "$work/$fixture/dto"
done
"$venv/bin/python" tests/consumer/probe.py "$work"
