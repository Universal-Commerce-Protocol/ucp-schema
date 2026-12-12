# Schema compiler contracts and evidence

This compiler shares source acquisition and static reference binding across downstream targets while keeping `src/codegen/` untouched as the existing flat DTO/OpenAPI backend. It does not implement general JSON Schema implication or claim a formal proof of the whole runtime. The preservation arguments below are conditional on the admitted language, the implementation of the checkers, and the named dependencies.

## Architecture (Foundation)

```text
Authorized source acquisition + effective namespace admission
                         |
Declaration-preserving static address relocation
                         |
Runtime composition -> UCP resolution -> operation selection
                         |
              Checked static operation graph
              /                            \
         export CLI/API             exact compaction
                                  (graph::equivalent gate)
```

### What each foundation boundary promises

| Boundary                          | Promise                                                                                                         | Not promised                                                                                |
| --------------------------------- | --------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------- |
| Acquisition and `Activation::new` | Authorized sources; effective HTTP namespace admission; immutable source metadata and ownership                 | Composition/version compatibility, universal ancestry or separability                       |
| Static linking/export             | Bound static edges to owned schema nodes, with assertion/applicator scopes preserved                            | Arbitrary dialects, dynamic scope, custom applicator vocabularies, identical error paths    |
| Exact operation                   | Runtime compose → resolve → select ordering before final linking                                                | Proof that all pre-existing runtime semantics match every interpretation of authored source |
| Exact compaction                  | Two conservative, context-preserving rewrites, with strict serialized-byte descent and `graph::equivalent` gate | Minimum-size output, arbitrary host compatibility, 5 KB compliance                          |

## Sources, authority, and identity

`AcquisitionPolicy` defines authorized canonical local roots, optional HTTP(S) mirrors (matched longest-prefix-first after HTTP host normalization), and whether remote retrieval is enabled. `Acquirer::acquire` is for caller-selected roots; `acquire_relative` preserves the parent document's origin and authority for derived references. An HTTP-origin profile, including a locally mirrored one, cannot gain file access through capability or schema references. Namespace checks use effective resolved HTTP URLs before child acquisition; changing an absolute URL to a relative spelling, uppercase scheme, or leading-whitespace variant cannot bypass them.

A mapping miss and an access denial are distinct. A denied mirror/path does not become permission for a remote or raw-file fallback. Per-edge crawl provenance (`Origin::File` vs `Origin::Http`) is verified order-independently across `allOf` branches so remote documents never inherit local `$id` directory relocation, while `$id`-less relocated local children retain sibling relocation within `policy.roots`. Local containment checks account for canonical targets and symlinks. This is a **stable-workspace contract**, not a concurrent hostile-filesystem sandbox or a complete network SSRF policy.

Parsed values are cached by physical source; cache publication validates HTTP `file:` rules before mutating `claims` and derives identity claims from the winning cached value. Resolved compilations additionally depend on the logical retrieval base and origin class: the same physical helper reached through two URL bases may have different relative-reference targets. Different sources claiming one resolved identity fail rather than depending on registration order.

`Activation` has private fields, a checked constructor and immutable getters. Its constructor checks unique declarations, source presence, effective namespace binding, `schema_url`-to-document correspondence, source-name agreement when declared, and base ownership. `discover_profile` and `discover_directory` produce deterministic, per-root pruned `Activation`s.

## One static binder, two emission policies

`SourceStoreBuilder` owns documents and explicitly registers schema regions (plus optional retrieval-URI aliases). `SourceId` belongs to its builder. A `SelectedEntry` borrows its store; selecting below a root does not detach the value from its original resolution scope. Logical resource identity, physical retrieval location, source coordinate and emitted name are separate concepts.

The shared binder uses `referencing` for URI resolution. It indexes an isolated copy with private coordinate markers and normalized absolute resource IDs. Authored pointers are checked against original registered coordinates, so synthetic indexing locations cannot become invented reference targets. Non-schema keyword data (`$`-prefixed core/meta keywords, `ucp_*`, `dependentRequired`, `requires`, `example`, and `const`/`enum`/`default`/`examples`) is classified uniformly across carrier discovery and dereference masking. Retrieval during linking is denied.

Two policies use this binder:

- **Runtime relocation** preserves public declarations and UCP carrier entrypoints. It assigns referenced nodes stable slots in a private `definitions` arena before materialization. Generated slots do not change public container dispatch. Recursive references keep their original target, not the eventual composition or selection wrapper.
- **Final linking/export** visits selected entries and reachable static references, emits one local `$defs` pool, and removes unused declarations and reference-addressing metadata. Names never determine binding.

```bash
ucp-schema export resolved.json -o exported.json --pretty
```

Export reads an already self-contained local document; it does not fetch, compose or interpret UCP annotations. `--pointer`, `--schema-pointer`, and `--base-uri` provide explicit selection/registration when needed.

### Approved runtime boundary corrections

Strict linking exposed an existing bundler defect (`#104`): dereference duplicated recursive resource identities, sometimes with different occurrence-specific constraints. Runtime relocation now binds addresses before copying, removing those ambiguous identities only after their edges have been accounted for.

Materialization no longer merges assertion-bearing reference conjunctions merely because their keyword names differ. Retaining those conjunctions required bounded wrapper-aware UCP annotation handling across single-`allOf` (`$ref`-with-siblings) wrapper chains and visibility-driven `required` relaxation across single- and multi-branch `allOf` conjunctions (`daily_hour.json`, `exception_hour.json`) without merging validation scopes. Selection carries both declaration pools.

## Exact operations and compaction

`compile_operation` resolves and selects an already composed runtime schema, then links it. `compile_activation` and `compile_profile` use the runtime composer with the checked acquisition boundary. **Composition precedes resolution.**

`compact_schema` accepts a checked link; `compact_mcp_schema` first checks a supplied static schema through the linker. Unsupported or invalid schemas return errors; `Unchanged` means the original JSON value is returned unchanged.

Only two rewrites are implemented:

1. **Share identical reference-free proper subtrees** (key-order canonicalized, within parser nesting limits).
2. **Inline a reference-free single-use definition at a pure reference site** (within parser nesting limits).

Both require strict total serialized-byte reduction. Before returning, the serialized-and-reparsed output is structurally checked against the input graph via `graph::equivalent`, rejecting direct `$ref` cycles and any rewrite that changes labels, applicator positions, or resolved reference targets.

## Layered output and DTO consumer

`compile_layered` / `compile_layered_roots` compile complete base and singleton-extension operation views with explicit `OperationKey`s. Supported layered activations are direct-parent views; unsupported transitive ancestry diagnoses rather than guessing. `ShareDisposition::NoShare` is explicit when no complete base copy can be reused.

Whole-base sharing compares a candidate from its complete owning graph only against its declared parent operation via `graph::equivalent`—never by basename, PascalCase, or heuristic field subtraction. Every emitted operation is re-registered and graph-compared against its original complete singleton view.

Output layout is `manifest.json` outside `schemas/base/types.json` and `schemas/extensions/...json`. Multiple roots use capability-qualified entries and parent-qualified extension views. The writer preflights leaf, trailing-slash, and descendant symlinks, case collisions, and reserved filenames before requiring a fresh or empty destination, without walking OS ancestor directories such as `/tmp`.

```bash
ucp-schema generate-types --layered --profile profile.json --op complete --request --entry Complete --out-dir /safe/fresh/exact
ucp-schema generate-types --layered --schema-dir /path/to/spec/source --vertical shopping --capability dev.ucp.shopping.checkout --extension dev.ucp.common.payment.ap2_mandate --schema-local-base /path/to/spec/source --schema-remote-base https://ucp.dev/ --op complete --request --entry Complete --dto-view --out-dir /safe/fresh/dto
```

`dto_view` is a separate terminal adapter whose sole bottom-up rule removes an `anyOf` when **every** branch is `{}`, `true`, or `{"properties":{}}`. Exact documents and `ReuseReceipt`s are preserved in `manifest.json` alongside each recorded DTO removal. Pinned consumer tests (`tests/consumer/replay.sh`) verify Python 3.13 / `datamodel-code-generator==0.33.0` / `pydantic==2.11.7` inheritance and round-trip encoding against `jsonschema==4.25.1` with `FORMAT_CHECKER`.

## Independent validation certificates

`compile_independent_layers` prepares complete base and singleton layers (regardless of base position in `Activation`) without implicitly certifying subsets. `IndependentLayers::certify` issues a snapshot-bound `IndependentValidationCertificate` only for an explicitly requested base-first ordered activation in a conservative positive, acyclic, open domain after proving normal-form equality against runtime specialization, invalidating on any raw dependency change.

## Reproduce verification

```bash
cargo test --locked --offline
cargo test --locked --offline --no-default-features
cargo clippy --locked --offline --all-targets -- -D warnings
cargo clippy --locked --offline --no-default-features --all-targets -- -D warnings
cargo fmt --all -- --check
UCP_COMPILER_CORPUS=/path/to/spec/source cargo test --locked --offline --release -- --ignored --nocapture
```
