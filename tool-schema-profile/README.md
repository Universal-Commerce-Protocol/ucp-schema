# UCP Tool Schema Profile (`ucp-tool-core/v1`, DRAFT) & Platform Conformance Kit

> **Status: Draft** — active opt-in profile and conformance kit maintained in `ucp-schema`.

**An opt-in, versioned JSON Schema subset for portable LLM tool calls — plus a zero-dependency conformance kit that catches silent field drops across real Platforms and agent harnesses.**

UCP schemas are authored in full JSON Schema Draft 2020-12 so **Businesses** and extensions can compose open-world commerce contracts cleanly (`1 + N` capabilities, `allOf` overlays, `if`/`then` open discriminated unions, `ucp_request`/`ucp_response` slicing). **LLM Platforms and agent harnesses (MCP clients, Code Mode runtimes, and model provider APIs) cannot safely consume raw Draft 2020-12.** This directory defines the versioned, opt-in portable baseline profile (**`ucp-tool-core/v1`**) that Businesses and REST-to-LLM bridges compile down to alongside exact Draft 2020-12 wire validation, the reciprocal contract for Platforms, and turnkey tools to test both sides in minutes.

---

## Example: What Breaks (Before vs. After)

Consider a valid Draft 2020-12 MCP tool schema for a delivery method that closes unexpected keys via `unevaluatedProperties: false` and conditionally accepts `destinations` when `mode == "express"`:

### Before (raw Draft 2020-12 sent over `tools/list`)

```json
{
  "type": "object",
  "required": ["mode"],
  "unevaluatedProperties": false,
  "properties": {
    "mode": {
      "type": "string",
      "description": "Delivery mode (express, standard, or extension)."
    },
    "group_id": { "type": "string" }
  },
  "allOf": [
    {
      "if": {
        "properties": { "mode": { "const": "express" } },
        "required": ["mode"]
      },
      "then": {
        "properties": {
          "destinations": {
            "type": "array",
            "items": {
              "type": "object",
              "properties": {
                "street": { "type": "string" },
                "postal_code": { "type": "string" }
              }
            }
          }
        }
      }
    }
  ]
}
```

**Where it silently breaks across real Platforms today:**

- **MCP normalizers without `if`/`then` or `unevaluatedProperties` (e.g. `openai/codex` `codex-tools`):** `if`/`then` is ignored — **`destinations` is silently deleted**, so the model never knows it can pass an address.
- **Code Mode TypeScript renderers (`openai/codex`, `Pi`):** Early-return on `allOf` before inspecting sibling `properties` — **silently dropping `mode` and `group_id` too** (the object collapses to `unknown`).
- **Google Gemini (`parametersJsonSchema`):** Does not document `allOf`, `const`, `unevaluatedProperties`, or `if`/`then` — unsupported keywords are silently ignored.
- **Anthropic (`strict: true`) & OpenAI (`strict: true`):** Reject `if`/`then`, `unevaluatedProperties`, and general `allOf` outright with `400`.

### After (illustrative sound widening to `ucp-tool-core/v1`)

```json
{
  "type": "object",
  "required": ["mode"],
  "properties": {
    "mode": {
      "type": "string",
      "description": "Delivery mode (express, standard, or extension)."
    },
    "group_id": { "type": "string" },
    "destinations": {
      "type": "array",
      "description": "Delivery addresses (for express mode only).",
      "items": {
        "type": "object",
        "properties": {
          "street": { "type": "string" },
          "postal_code": { "type": "string" }
        }
      }
    }
  }
}
```

**Result:** Every valid payload accepted by `Before` is still accepted by `After` ($\text{Valid}(\text{Before}) \subseteq \text{Valid}(\text{After})$, **sound widening**), and every field name (`mode`, `group_id`, `destinations`, `street`, `postal_code`) survives **100% intact** across non-strict OpenAI, Anthropic, Google Gemini, Pi, OpenCode, and Hermes routes — while the Business keeps the original lossless Draft 2020-12 schema in its server-side wire validator to enforce exact conditional rules before any side effect. _(When a source schema omits `unevaluatedProperties: false` and leaves the root open, automated compilers widen conditionally introduced properties further toward `{}` to preserve soundness.)_

---

## How to Use This Kit (30-Second Guide)

### Directory layout

| Path                                   | Role                                                                                                                                                                  |
| -------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `README.md`                            | Profile definition (`ucp-tool-core/v1`), rationale, step-by-step usage guide, and Platform wishlist.                                                                  |
| `fixtures/core.json`                   | 19 `ucp-tool-core/v1` baseline fixtures (`13` flat + `6` bounded local `$defs`) with JSON Pointer assertions and Draft 2020-12 valid/invalid call witnesses.          |
| `fixtures/probe-compat.json`           | 9 compatibility probes (`const`, `type: [T, "null"]`, legacy `definitions`, sub-property `$ref`, `allOf`/`oneOf`/`not`).                                              |
| `fixtures/probe-hazard.json`           | 5 hazard probes (root combinators, sibling `properties` beside `anyOf`/`allOf`, raw `if`/`then`, colliding 65-char keys).                                             |
| `fixtures/probe-budget.json`           | 3 deep-nesting budget probes (4.7 KB, 6.4 KB, and 8.6 KB / 10-level linear TS accounting).                                                                            |
| `verify.py`                            | Zero-dependency Python 3 white-box grader (`--demo`, `--dump-fixtures`, stdin pipe + `--provider anthropic\|gemini\|openai`).                                         |
| `serve_mcp.py`                         | Zero-dependency black-box MCP stdio server (`prompts/get` `audit` + `check_observed_tools`) for testing any unmodified MCP client with zero glue code.                |
| `_schema.py`                           | Shared stdlib JSON Pointer and fixture-loading helpers used by `verify.py` and `serve_mcp.py`.                                                                        |
| `../tests/tool_schema_profile_test.rs` | Rust CI self-test compiling all 36 fixtures under Draft 2020-12, running every valid/invalid witness, validating the `ucp-tool-core/v1` linter, and mutation-testing. |

### Path 1 — See the grader in action (offline, 50 ms)

```bash
python3 tool-schema-profile/verify.py --demo
```

Runs three built-in synthetic adapters (`faithful-passthrough`, `buggy-sibling-dropper`, and `buggy-anthropic-nullable-leak`) against all 36 fixtures, prints the 5-outcome scoreboard with exact failure diagnostics, and asserts all expected outcomes (exiting non-zero on regression).

### Path 2 — Interactive black-box smoke test on ANY unmodified MCP client (zero code)

Add `serve_mcp.py` to your MCP client config (works on closed-source and open-source clients alike — Claude Code, Claude Desktop, OpenAI Codex, Gemini CLI, OpenCode, Pi, Hermes, Cursor, etc.):

```json
{
  "mcpServers": {
    "ucp-tool-profile": {
      "command": "python3",
      "args": ["path/to/tool-schema-profile/serve_mcp.py", "--corpus", "core"]
    }
  }
}
```

Then either:

- **In interactive chat:** invoke the server's built-in **`audit`** MCP prompt (or paste: _"List the MCP tools exposed by `ucp-tool-profile` excluding `check_observed_tools` with all visible parameter and nested field names and whether any collapsed to empty/unknown despite expecting fields, then pass that array to `check_observed_tools`."_), **or**
- **From the CLI in one command** (e.g. Claude Code):
  ```bash
  claude -p --strict-mcp-config --mcp-config mcp-core.json \
    --allowedTools "mcp__ucp-tool-profile__check_observed_tools" --tools "" \
    -- "List the MCP tools exposed by ucp-tool-profile (excluding check_observed_tools) with all visible parameter/nested field names and whether any collapsed to empty/unknown despite expecting fields, then call check_observed_tools and print its JSON."
  ```

`serve_mcp.py` diffs what actually reached the model against `fixtures/*.json` and replies directly in chat:

```json
{
  "total_fixtures": 19,
  "clean": 19,
  "missing_tools": [],
  "collapsed_to_unknown": [],
  "missing_keys_by_tool": {},
  "verdict": "PASS"
}
```

Switch `--corpus core` to `--corpus probe-hazard` (or `--corpus all`) to see how your client handles root combinators, sibling properties beside `allOf`/`anyOf`, raw `if`/`then`, 65-character key collisions, and 5–9 KB nested schemas. _(Note: black-box inspection relies on the model accurately reading its own tool declarations, so treat it as an interactive smoke test and use Path 3 for deterministic CI.)_

### Path 3 — Automated white-box CI gate inside your harness (any language)

Write a ~15-line shim that reads `python3 tool-schema-profile/verify.py --dump-fixtures` (or `fixtures/*.json`), runs each `fixture.tool` through your MCP ingestion → sanitizer → provider/Code-Mode adapter, and writes one JSON object to stdout:

```json
{
  "route": "my-platform@1.0 / provider-mode",
  "kind": "json_schema",
  "results": {
    "create_task": { "ok": true, "schema": { "...": "..." } },
    "legacy_search": {
      "ok": false,
      "pointer": "/",
      "reason": "root anyOf rejected"
    }
  }
}
```

_(For Code Mode TypeScript renderers, set `"kind": "typescript"` and return `{ "ok": true, "ts": "...", "signature": "..." }` per tool. Note: `kind: "typescript"` performs lightweight structural property/literal/comment visibility checks without a full TS parser; use `kind: "json_schema"` for full structural and witness verification. Rejections with `"ok": false` MUST include non-empty `"reason"` and `"pointer"` strings matching Platform Rule 1.)_

**Rust example (e.g. `openai/codex`):**

```rust
// python3 tool-schema-profile/verify.py --dump-fixtures > /tmp/fixtures.json
// cargo run -p codex-tools --example ucp_profile -- /tmp/fixtures.json \
//   | python3 tool-schema-profile/verify.py --provider openai
let doc: Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
let mut results = serde_json::Map::new();
for fix in doc["fixtures"].as_array().unwrap() {
    let name = fix["tool"]["name"].as_str().unwrap();
    let raw = &fix["tool"]["inputSchema"];
    let entry = match (parse_tool_input_schema(raw), parse_tool_input_schema_without_compaction(raw)) {
        (Ok(c), Ok(u)) => json!({ "ok": true, "lossy": c != u, "schema": serde_json::to_value(&c)? }),
        (Err(e), _) | (_, Err(e)) => json!({ "ok": false, "pointer": "/", "reason": e.to_string() }),
    };
    results.insert(name.into(), entry);
}
println!("{}", json!({ "route": "codex-tools", "kind": "json_schema", "results": results }));
```

**TypeScript example (e.g. `gemini-cli` / `pi` / `opencode`):**

```ts
// python3 tool-schema-profile/verify.py --dump-fixtures \
//   | node my_adapter.mjs \
//   | python3 tool-schema-profile/verify.py --provider gemini
const { fixtures } = JSON.parse(fs.readFileSync(0, "utf8"));
const results = Object.fromEntries(
  fixtures.map((f) => [
    f.tool.name,
    { ok: true, schema: transformForProvider(f.tool.inputSchema) },
  ]),
);
console.log(
  JSON.stringify({
    route: "my-ts-harness/gemini",
    kind: "json_schema",
    results,
  }),
);
```

`verify.py` exits `0` when all 19 `core` baseline fixtures pass **and** zero fixtures across any corpus fail with `FAIL_SILENT_OMISSION` or `FAIL_SILENT_MUTATION` (probes may return `REJECT_DIAGNOSTIC` with structured `pointer` and `reason`). Pass `--provider anthropic|gemini|openai` for provider-specific static checks, and `--json` for CI artifacts; if Python's `jsonschema` package is installed, `verify.py` automatically runs Draft 2020-12 witness checks too. _(Scope note: `verify.py` currently validates non-strict open-world routes; strict provider bindings (`strict: true`, closing objects and requiring all fields with nullable optionals) are out of scope for `verify.py` in v1 and tracked for a dedicated `--strict` mode.)_

---

## Why This Profile Exists

When a Business sends raw Draft 2020-12 schemas over MCP `tools/list`, three structural mismatches collide across OpenAI, Anthropic, Google, and open-source Platforms:

1. **Constrained decoding cannot compile full validation algebra.** Provider strict modes (OpenAI `strict: true`, Anthropic `strict: true`, Google Gemini `VALIDATED` / Structured Outputs) compile tool schemas into finite-state machines (FSMs) or context-free grammars (CFGs) to mask invalid tokens during generation. Plain objects, arrays, primitives, enums, and simple `anyOf` unions compile into compact grammars; boolean negation (`not`), conditionals (`if`/`then`/`else`), `oneOf` exact-one exclusion, `dependentRequired`, `uniqueItems`, `contains`, `propertyNames`, and general `allOf` intersection cause exponential state explosion (CFG complementation is literally undecidable in general). That is why Anthropic and Google return `400: Schema is too complex for compilation` or explicitly state _"the model ignores unsupported properties"_ — and why excluding those validation-algebra keywords from the advertised wire projection is a permanent architectural boundary, not a temporary workaround.
2. **Code Mode / TypeScript renderers hit the same wall — plus a convergent parser bug.** TypeScript has no type syntax for `if`/`then`, `not`, `dependentRequired`, or `propertyNames`. Worse, hand-rolled JSON Schema → TypeScript renderers frequently write an `if / else if` dispatch ladder (`$ref` → `const` → `enum` → `anyOf`/`oneOf` → `allOf` → `properties`), treating JSON Schema like a sum type instead of a conjunctive bag of applicators — silently dropping every `properties` map beside `allOf` or `anyOf`.
3. **Token cliffs trigger silent emergency truncation.** Platforms protect context windows with hard per-tool budgets (for example, `openai/codex` runs progressively lossy compaction above `5,000 B` normalized UTF-8, stripping descriptions, dropping `$defs`, collapsing deep objects, and pruning compositions; some clients retry API-refused tools with zero parameters). Raw composed schemas easily exceed those cliffs and silently lose load-bearing fields.

**The solution is not to dumb down UCP's source schemas.** Keep full Draft 2020-12 as the **Authoring IR** and as the **Business's authoritative wire validator** (enforced before any side effect), and offer **`ucp-tool-core/v1`** as an **opt-in** portable projection for LLM tool surfaces (exact Draft 2020-12 remains the default compiler output):

```text
UCP Source Schemas (full Draft 2020-12, 1 + N extensions, if/then, ucp_request)
        │
        ├──▶ Authoritative Wire Validation Schema (lossless Draft 2020-12, enforced by Business before side effects)
        │
        └──▶ Advertised Tool Schema (`ucp-tool-core/v1` — opt-in portable structural tree sent to Platforms)
```

### Profile Versioning & Graduation

`ucp-tool-core/v1` intentionally separates two distinct layers so UCP is never locked into today's smallest common denominator:

- **Durable architectural boundary:** Excluding validation-algebra keywords (`if`/`then`/`else`, `not`, `oneOf`, `unevaluatedProperties`, `dependentRequired`, `contains`, `propertyNames`) from advertised tool projections is a durable FSM/CFG boundary; those constraints belong on the Business's authoritative Draft 2020-12 wire validator.
- **Versioned host compatibility constraints:** Restrictions driven by current provider and harness limitations (`allOf`, `$ref` siblings, `anyOf` isolation, `const`, `type: [T, "null"]`, Rule 6 key length, nested `required: []`, `<= 16` `$ref` / chain-depth `<= 2` budgets, stripped annotations, and `4,900 B` compaction cliffs) live in `ucp-tool-core/v1` and are tracked in `probe-compat` / `probe-budget`. A constraint becomes eligible to graduate in `ucp-tool-core/v2+` once its tracking probe reaches `ACCEPT_EXACT` across target frontier and open-source routes, while **Platform Rule 1 ("no silent drops + loud structured diagnostics")** remains the permanent conformance floor across every version.

---

## The Baseline Profile: `ucp-tool-core/v1`

The key words "MUST", "MUST NOT", "REQUIRED", "SHALL", "SHALL NOT", "SHOULD", "SHOULD NOT", "RECOMMENDED", "NOT RECOMMENDED", "MAY", and "OPTIONAL" in this document are to be interpreted as described in BCP 14 (RFC 2119, RFC 8174) when, and only when, they appear in all capitals, as shown here.

Think of `ucp-tool-core/v1` as the **clean, TypeScript-shaped subset of JSON Schema** that every modern non-strict frontier provider API (OpenAI Responses/Chat, Anthropic Messages, Google Gemini `parametersJsonSchema`) and every modern Platform understands faithfully without guessing or silently dropping fields. The rules below apply identically to both `inputSchema` and `outputSchema` tool definitions.

### Business / Producer Rules

1. **Always a plain Draft 2020-12 object at the root.** Root tool schemas MUST be `{ "type": "object", "properties": { ... } }` (even `{}` for argument-free tools). If root `"$schema"` is present, it MUST be `"https://json-schema.org/draft/2020-12/schema"` (with or without trailing `#`); nested `"$schema"` is forbidden. Never put `allOf`, `anyOf`, `oneOf`, `not`, `enum`, `const`, `$ref`, or `if`/`then`/`else` at the root — Anthropic's Messages API rejects root combinators with HTTP `400`.
2. **Basic structural building blocks only:**
   - `type`: single primitive string (`"object"`, `"array"`, `"string"`, `"integer"`, `"number"`, `"boolean"`, `"null"`).
   - `properties`: map of field names to `ucp-tool-core/v1` subschemas.
   - `required`: array of unique strings (empty `[]` allowed at root only; omit when empty on nested objects). Every listed key MUST appear in the sibling `properties` map of the same object.
   - `items`: single `ucp-tool-core/v1` subschema (no draft-07 tuple arrays or `prefixItems`).
   - `enum`: non-empty array of typed non-null JSON scalars (string, integer, number, boolean). Single-value literals MUST use `"enum": ["v1"]` rather than `const`; nullable enums MUST use Rule 3's canonical `anyOf` wrapper rather than placing `null` inside `enum`.
   - `additionalProperties`: boolean (`true` or `false`) or omitted (default open). Schema-valued `additionalProperties` is outside baseline and lowered by widening to an open object (`additionalProperties` omitted or `true`).
   - `description`: concise UTF-8 string guidance for the model.
   - **Open/any-value subschemas:** `{}` (or `{ "description": "..." }`) is the allowed object-form open schema replacing banned boolean `true`.
3. **Isolated nested unions & canonical nullability:** `anyOf` (≥ 2 branches) is permitted anywhere nested (in `properties`, `items`, root `$defs`, or nested inside another `anyOf`, such as a nullable wrapper around a tagged union), and **must stand alone** on its schema object (only `description` is allowed as a sibling; no sibling `type`, `properties`, `required`, `items`, or `enum`). Nullable unions MUST use the exact 2-branch canonical order `{ "anyOf": [<non-null schema>, { "type": "null" }] }` — no null-first order, no `$ref`-to-null branch, no 3+ branches containing null, no `type: ["string", "null"]`, and no OpenAPI `nullable: true`.
4. **Bounded local `#/$defs/<Name>` reuse (with legacy disclaimer):** Producers MAY define reusable `ucp-tool-core/v1` subschemas (objects, unions, enums, or scalars) in root `"$defs"` under non-empty keys and reference them via direct local URI-fragment pointers `"$ref": "#/$defs/<rfc6901-escaped-Name>"` (percent-decoded once before RFC 6901 `~0`/`~1` unescaping) under strict guardrails:
   - Acyclic only; finite budget (`<= 16` `$ref` occurrences per tool; max schema nesting depth `<= 128`; max `$defs` ref-chain depth `<= 2` counting `$defs` nodes — `A -> B` passes with depth `2`, `A -> B -> C` fails with depth `3`).
   - Direct `#/$defs/<Name>` only — no legacy `definitions`, no external URLs (per MCP `2026-07-28`), no empty `#/$defs/`, no sub-property pointers (`#/$defs/User/properties/email`).
   - Zero validation siblings beside `$ref` (`description` only; never `allOf` wrapping `$ref`, never `default` beside `$ref`).
   - **Description precedence:** Use-site `description` overrides definition-site `description`; if the `$ref` site has no `description`, the definition-site `description` applies.
   - _Legacy disclaimer:_ Every modern provider API (OpenAI, Anthropic, Google `parametersJsonSchema`) supports local `$defs` natively, giving real wire savings on repeated structs (especially `outputSchema`s). Deprecated legacy OpenAPI 3.0 Google `parameters` adapters strip `$defs` or leave `$ref`s dangling, and Code Mode renderers expand `$ref` back inline before inference. Producers explicitly targeting legacy OpenAPI 3.0 adapters should inline `$defs`.
5. **Strict keyword allowlist & sound widening:** Only the keywords listed in Rules 1–4 and 7 are permitted on the wire. Compilers targeting `ucp-tool-core/v1` strip authoring/annotation keywords outside the allowlist (`title`, `default`, `deprecated`, `examples`, `x-*`, `ucp_*`, `$comment`, `$id`, `$anchor`, non-root `$schema`) and lower validation-algebra keywords (`allOf`, `oneOf`, `not`, `const`, `if`/`then`/`else`, `dependentRequired`, `dependentSchemas`, `patternProperties`, `propertyNames`, `unevaluatedProperties`, `unevaluatedItems`, `contains`, `uniqueItems`, boolean subschemas `true`/`false`, schema-valued `additionalProperties`) while keeping the original lossless schema in the Business's authoritative wire validator.
   - **Sound widening invariant ($\text{Valid}(\text{wire}) \subseteq \text{Valid}(\text{advertised})$):** Projection MUST be a sound over-approximation so advertised tool schemas never reject valid UCP or extension payloads. Never promote branch-only `required` keys to global `required`, never narrow an open schema by hoisting typed fields without an open fallback, and widen conflicting branch types to `{}` rather than silently picking one branch's type.
6. **Portable identifiers:** Every property key at every depth MUST match `^[a-zA-Z_][a-zA-Z0-9_.-]{0,63}$` (1–64 ASCII characters; hyphens such as `idempotency-key` are preserved verbatim).
7. **Advisory scalar bounds & formats:** `minimum`, `maximum`, `exclusiveMinimum`, `exclusiveMaximum`, `multipleOf` (positive number), `minLength`, `maxLength`, `pattern`, `format`, `minItems`, and `maxItems` (nonnegative integers) MAY appear as model hints, but Platforms and strict modes may strip or ignore them; the Business MUST enforce them before side effects.
8. **Orthogonal size budgets (`compact-host-5k`):** Structural conformance does not depend on byte size. Operationally, tools targeting compact MCP normalizers (`5,000 B` cliff) SHOULD stay `<= 4,900 B` normalized UTF-8 bytes (serialized as compact JSON with no insignificant whitespace) so Platforms never trigger silent lossy truncation. _(Note: larger full-surface UCP operations currently exceed `4,900 B` and require operation-level projection or host budget negotiation.)_

---

## The Platform / Consumer Contract ("UCP-Friendly Platform")

Conformance is always scoped to a concrete **route tuple**, not an entire product brand:
`platform@version × adapter × provider/API × strictness_mode × declared_budgets`

1. **Atomic Accept-or-Reject (No Silent Drop):** For every tool schema, the route MUST either preserve its structure faithfully (allowing only deterministic declared transforms) **or** refuse/disable the tool atomically with a surfaced structured diagnostic (`{ tool, pointer, keyword, reason, severity }`). It MUST NOT silently delete properties, retry an API-refused tool with an empty parameter schema, or silently drop a tool from `tools/list`.
2. **Faithful Baseline Preservation:** Preserve property paths, types, `required` membership and branch scope, exact JSON types of `enum` literals (never stringify integers/booleans), nested `anyOf` branches, canonical nullability (never leak OpenAPI `nullable: true` into Draft 2020-12 payloads), and exact property names.
3. **Reference & Description Fidelity:** Preserve or faithfully inline acyclic `#/$defs/<Name>` targets while honoring description precedence (use-site overrides def-site; def-site survives when use-site is absent), without dropping root `$defs`, leaving dangling `$ref`s, or fetching external URLs.
4. **Open-Object Preservation (Non-Strict Routes):** Non-strict routes MUST preserve open objects (`additionalProperties: true` or omitted) so extension fields pass through unmodified. Strict provider bindings (`strict: true`, which require `additionalProperties: false` and all-properties-required with nullable optionals) MUST declare themselves separately rather than claiming unmodified open-world baseline fidelity; `verify.py` currently validates non-strict routes only (`--strict` mode is tracked as a follow-up).
5. **Published Deterministic Limits & Legacy Resilience:** Document any byte, character, nesting-depth, ref-expansion, or work limit in explicit units and diagnose exhaustion loudly. When handed an out-of-profile legacy schema (such as `allOf`+sibling `properties` or `if`/`then`), a conformant Platform MUST NOT silently discard sibling assertions — it must either preserve their semantics or explicitly refuse the schema.

Every `fixture × route` run reports one of five verdicts: `ACCEPT_EXACT`, `ACCEPT_ALLOWED_TRANSFORM`, `REJECT_DIAGNOSTIC`, `FAIL_SILENT_MUTATION`, or `FAIL_SILENT_OMISSION`.

---

## Platform Wishlist & Ecosystem Roadmap

`ucp-tool-core` works reliably on **today's** Platforms, while this suite gives the ecosystem a concrete bar to lift the baseline together:

1. **Universal "No-Silent-Drop" Diagnostics:** Replace silent property drops, silent keyword ignoring, silent lossy compaction, and zero-parameter API retries with loud structured diagnostics (`{ tool, pointer, keyword, reason }`).
2. **One Clean Shared Structural Floor Across All 3 Frontier APIs & Adapters:**
   - **Google Gemini (`parametersJsonSchema`):** Officially document/support `const` (or lossless `const` → 1-element `enum` lowering in adapters) and publish clear behavior for unsupported keywords instead of silently ignoring them.
   - **Open-source sanitizers:** Keep JSON Schema nullability intact without leaking OpenAPI 3.0 `nullable: true` into Anthropic/OpenAI payloads or stripping nullability on secondary backends.
   - **Code Mode & provider adapters:** Preserve both definition-site and use-site `description`s across `$ref` resolution and sanitization.
3. **Conjunctive-Applicator Handling & Linear `O(output_size)` Rendering in Code Mode:**
   - Intersect sibling `properties`/`required` with `allOf`/`anyOf`/`oneOf` instead of early-returning (directly tested by `P09`–`P11`).
   - Stream rendered TypeScript into a single bounded buffer charging each emitted byte once (`O(output_size)`), keeping budget caps decoupled from nesting depth (directly tested by `P17`).
4. **MCP Protocol Evolution (future SEP):**
   - A **`tools/list`-level shared `$defs` table** so multi-tool MCP servers stop repeating shared domain types (`PostalAddress`, `Money`, `Context`) across 15–25 tools on the wire.
   - Optional **`clientCapabilities` signaling** for schema profile / per-tool byte budgets so Businesses can negotiate compact vs rich projections dynamically instead of guessing a hardcoded cliff.

---

## Maintainer Self-Checks

```bash
# Verify Draft 2020-12 compilation, all valid/invalid witnesses, core linter, and linter mutation tests
cargo test --test tool_schema_profile_test

# Run Python grader/MCP-server unit tests and offline self-demo
python3 -B -m unittest discover -s tool-schema-profile -p 'test_*.py' -v
python3 -B tool-schema-profile/verify.py --demo
```
