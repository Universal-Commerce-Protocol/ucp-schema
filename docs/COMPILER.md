# Schema compiler contracts and evidence

This compiler shares source acquisition and static reference binding, then separates exact operation schemas, portable tool advertisements, and DTO-facing documents. It does not implement general JSON Schema implication or claim a formal proof of the whole runtime. The preservation arguments below are conditional on the admitted language, the implementation of the checkers, and the named dependencies.

## Architecture

```text
Authorized source acquisition + effective namespace admission
                         |
Declaration-preserving static address relocation
                         |
Runtime composition -> UCP resolution -> operation selection
                         |
              Checked static operation graph
              /             |                \
     exact MCP/export   tool-core lowering   layered complete views
     + exact compact    + loss report        + whole-base reuse
                             |                    |
                       exact wire pairing   optional DTO view
```

`src/codegen/` remains the existing flat DTO/OpenAPI backend. Neither exact MCP nor the new layered compiler calls its normalizers or field-subtraction logic. `Activation` lives in `compiler`, with a compatibility re-export from `mcp`.

### What each boundary promises

| Boundary                          | Promise                                                                                                               | Not promised                                                                                |
| --------------------------------- | --------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------- |
| Acquisition and `Activation::new` | Authorized sources; effective HTTP namespace admission; immutable source metadata and ownership                       | Composition/version compatibility, universal ancestry or separability                       |
| Static linking/export             | Bound static edges to owned schema nodes, with assertion/applicator scopes preserved                                  | Arbitrary dialects, dynamic scope, custom applicator vocabularies, identical error paths    |
| Exact operation                   | Runtime compose → resolve → select ordering before final linking                                                      | Proof that all pre-existing runtime semantics match every interpretation of authored source |
| Exact compaction                  | Two conservative, context-preserving rewrites, with strict serialized-byte descent                                    | Minimum-size output, arbitrary host compatibility, 5 KB compliance                          |
| Tool-core projection              | Conservative advertised superset in the supported target language, explicit loss diagnostics and exact-schema pairing | That an advertised-valid call is wire-valid or safe to execute                              |
| Exact layered views               | Complete base/singleton views, checked whole-subtree sharing and emitted-graph roundtrip                              | Minimal residual deltas or universal independent layering                                   |
| Independent certificate           | One explicitly checked ordered activation/options/source snapshot in a restricted domain                              | Approval of unrequested subsets or all future versions of the same names                    |
| DTO view and consumer             | One effect-free schema adaptation and executable pinned-consumer acceptance samples                                   | Universal generator correctness or arbitrary multiple-inheritance composition               |

## Sources, authority, and identity

`AcquisitionPolicy` defines authorized canonical local roots, optional HTTP(S) mirrors, and whether remote retrieval is enabled. `Acquirer::acquire` is for caller-selected roots; `acquire_relative` preserves the parent document's origin and authority for derived references. An HTTP-origin profile, including a locally mirrored one, cannot gain file access through capability or schema references. Namespace checks use effective resolved HTTP URLs before child acquisition; changing an absolute URL to a relative spelling cannot bypass them.

A mapping miss and an access denial are distinct. A denied mirror/path does not become permission for a remote or raw-file fallback. Local containment checks account for canonical targets and symlinks. This is a **stable-workspace contract**, not a concurrent hostile-filesystem sandbox or a complete network SSRF policy.

Parsed values are cached by physical source. Resolved compilations additionally depend on the logical retrieval base: the same physical helper reached through two URL bases may have different relative-reference targets. Root identity claims are checked on cache hits as well as misses. Different sources claiming one resolved identity fail rather than depending on registration order.

`Activation` has private fields, a checked constructor and immutable getters. Its constructor checks unique declarations, source presence, effective namespace binding, source-name agreement when declared, and base ownership. Composition still checks active parents and version constraints; independent certificates have a further, narrower admission gate. Compile-fail tests prevent external raw construction or getter mutation.

## One static binder, two emission policies

`SourceStoreBuilder` owns documents and explicitly registers schema regions. `SourceId` belongs to its builder. A `SelectedEntry` borrows its store; selecting below a root does not detach the value from its original resolution scope. Logical resource identity, physical retrieval location, source coordinate and emitted name are separate concepts.

The shared binder uses `referencing` for URI resolution. It indexes an isolated copy with private coordinate markers and normalized absolute resource IDs. Authored pointers are checked against original registered coordinates, so synthetic indexing locations cannot become invented reference targets. The only percent-encoding compatibility boundary handles dependency dispatch limitations; instance data is never reinterpreted as references. Retrieval during linking is denied.

Two policies use this binder:

- **Runtime relocation** preserves public declarations and UCP carrier entrypoints. It assigns referenced nodes stable slots in a private `definitions` arena before materialization. Generated slots do not change public container dispatch. Recursive references keep their original target, not the eventual composition or selection wrapper.
- **Final linking/export** visits selected entries and reachable static references, emits one local `$defs` pool, and removes unused declarations and reference-addressing metadata. Multi-root linking allocates named operation entries before helper names and can emit explicit cross-file references. Names never determine binding.

Supported input is static Draft 2020-12 using standard schema positions, with explicitly registered transport schema regions. Reachable unsupported dialects, dynamic/recursive-reference keywords, or custom vocabularies fail diagnostically. Valid standard-keyword shapes are a precondition; `LinkedSchema` is not a general metaschema validator. The runtime carrier adapter is deliberately broader than the final standard-schema adapter, and unsupported resource scopes in those carriers are rejected rather than guessed.

### Approved runtime boundary corrections

Strict linking exposed an existing bundler defect: dereference duplicated recursive resource identities, sometimes with different occurrence-specific constraints. Runtime relocation now binds addresses before copying, removing those ambiguous identities only after their edges have been accounted for.

Materialization no longer merges assertion-bearing reference conjunctions merely because their keyword names differ. For example, a referenced `additionalProperties:false` schema with no properties must still reject `x`, even when the reference occurrence has sibling `properties.x`. The legacy merge incorrectly admitted it.

Retaining those conjunctions required bounded wrapper-aware UCP annotation handling. Effective target annotations participate in collection and injection precedence across single-`allOf` (`$ref`-with-siblings) wrapper chains, including when outer wrappers also declare sibling `properties`; use-site annotations still win, while multi-branch `allOf` composition scopes stay isolated. Visibility-driven relaxations to enclosing `required` cross both retained single-`allOf` wrappers and multi-branch `allOf` conjunctions (`daily_hour.json`, `exception_hour.json`) without merging validation scopes. Selection carries both declaration pools. These are intentional, tested runtime corrections—not claims of byte-identical historical bundling output.

## Exact operations and MCP

`compile_operation` resolves and selects an already composed runtime schema, then links it. `compile_activation` and `compile_profile` use the runtime composer with the checked acquisition boundary. **Composition precedes resolution.** For an optional integer property, an extension's `omit` annotation can remove the inherited constraint; independently resolving the base first would retain it and reject values the runtime accepts.

The MCP adapter discovers profile/directory sources, binds capabilities by acquired resource identity, and registers OpenRPC components/parameter/result regions explicitly. The binder distinguishes owned references from genuinely external resources before acquisition. An embedded component `$id` therefore wins over an unrelated filesystem decoy. Missing fragments in owned resources are errors, not fetch instructions.

Known inactive capability methods are omitted as whole methods; denied/missing references are not silently classified as inactive. Unknown custom methods require explicit `MethodContext`; standard UCP naming is a documented adapter rather than a fallback to `read`. Exact operation caches include activation identity and all resolution options. Auxiliary caches also include logical base and selection. Auxiliary selection occurs before materialization so anchors and recursive source roots retain meaning.

Synthetic argument envelopes are open by default. Output objectness is established conservatively through resolved assertions; an unproved output root is rejected, not narrowed by injecting `type: object`. Exact output may retain a root `$ref` beside an established object type; portable-profile restrictions are a separate target.

```bash
ucp-schema export resolved.json -o exported.json --pretty
ucp-schema generate-mcp --schema-dir /path/to/spec/source --vertical shopping --omit-meta --include-output-schemas -o exact-tools.json
ucp-schema generate-mcp --profile profile.json --schema-local-base /path/to/spec/source --schema-remote-base https://ucp.dev/ --no-compact
```

Export reads an already self-contained local document; it does not fetch, compose or interpret UCP annotations. `--pointer`, `--schema-pointer`, and `--base-uri` provide explicit selection/registration when needed.

## Exact compaction: local preservation arguments

`compact_schema` accepts a checked link. `compact_mcp_schema` first checks a supplied static schema through the linker. Unsupported or invalid schemas return errors; there is no catch-all fallback. `Unchanged` means the original JSON value is returned unchanged.

Only two rewrites are implemented:

1. **Share identical reference-free proper subtrees.** Every occurrence is replaced by a reference to the same complete schema, including its annotations. The target contains no references or resource scopes to rebind. The substitution preserves assertions and evaluated-location effects.
2. **Inline a reference-free single-use definition at a pure reference site.** No siblings are merged, and no recursive or addressing edge moves. Replacing that reference with the complete target preserves the same evaluation at the same instance location.

Both require strict total serialized-byte reduction. Repeating deterministic transitions reaches a byte-descent fixed point, not a globally minimal representation. Before returning, the serialized-and-reparsed output is structurally checked against the input graph via `graph::equivalent`, rejecting direct `$ref` cycles (including annotated or sibling-bearing `$ref` loops) and any rewrite that changes labels, applicator positions, or resolved reference targets. Optimized accounting avoids whole-document trial cloning when the exact savings calculation rejects a candidate. No general `allOf` flattening, conditional lowering, field subtraction, metadata diet or object-type injection is performed.

## Portable `ucp-tool-core`

`project_tool_core(&LinkedSchema)` returns advertised JSON and `ProjectionDiagnostic`s. `validate_tool_core` is a separate positive-language checker. The CLI opt-in retains `tools` and adds `compilationReport`, containing paired exact schemas, advertised pointers and diagnostics. Default exact MCP remains unchanged.

```bash
ucp-schema generate-mcp --schema-dir /path/to/spec/source --vertical shopping --tool-profile ucp-tool-core --omit-meta -o portable-tools.json
```

The checker covers root object shape, nested isolated unions, typed literals, portable names, and bounded acyclic local references. Fixture copies record provenance from #117; this compiler does not depend on that PR's code being merged.

The containment arguments are local and context-sensitive:

- Positive unions remain unions; exclusive unions become positive unions **before** weakening branches, and any branch declaring `type: "null"` canonicalizes to `[non_null_schema, {"type": "null"}]` (or a single `{"type": "null"}` schema—preserving `description` when a sole null branch carries no other keywords—when all branches are null) with an explicit diagnostic when branch metadata or extra constraints are dropped.
- Negation, conditional predicates, dependencies and counting regions are omitted as regions rather than independently weakening negative operands.
- Conditional-only fields across `then`, `else`, and `dependentSchemas` subschemas (including `$ref` and `allOf` targets) can be exposed as optional unconstrained structural guidance; trigger keys in `dependentSchemas` are never treated as property definitions. Conditional fields are not given unconditional types: a source-valid pickup with `destinations:42` must remain advertised-valid.
- Omitting `prefixItems` also widens its local tail `items`; otherwise the tail rule would newly constrain prefix positions.
- Omitting `patternProperties` also widens its local `additionalProperties:false`; otherwise matched names would become forbidden extras. Independent-conjunct constraints remain independent.
- Object hulls include unconstrained values for fields allowed arbitrarily by another open branch. Contradictory or unrepresentable conjunction detail is conservatively weakened with diagnostics.
- Bounded expansion widens positive subtrees at documented depth/work limits; it never silently selects one recursive branch. Nonportable property names fail rather than being renamed.

All diagnostics point into the paired exact document. When relinking or derived intersection bookkeeping prevents precise attribution, a whole-region `*` diagnostic is used at an existing scope instead of inventing a pointer. This is not an exhaustive pinpoint provenance system.

The Business must validate calls against the paired exact schema **before side effects**. Conformance does not imply a real provider accepted the schema, that all generated calls are valid, or that a byte budget has been met.

## Layered output and DTO consumer

`compile_layered` / `compile_layered_roots` compile complete base and singleton-extension operation views with explicit `OperationKey`s. Supported layered activations are direct-parent views; unsupported transitive ancestry diagnoses rather than guessing. `ShareDisposition::NoShare` is explicit when no complete base copy can be reused.

Whole-base sharing compares a candidate from its complete owning graph only against its declared parent operation. It does not select owners by basename, PascalCase, arbitrary matching content or historical source guesses. The labeled graph checker follows pure reference indirection, compares assertions, annotations and child positions, and rejects reference-only cycles. Checked dialect metadata is treated as an envelope; assertion-bearing siblings remain distinct. Every emitted operation is re-registered and graph-compared against its original complete singleton view.

Output layout is `manifest.json` outside `schemas/base/types.json` and `schemas/extensions/...json`. Multiple roots use explicit capability-qualified entries and parent-qualified extension views. Ambiguous generated filenames are rejected before insertion or writing. The writer preflights final and intermediate paths, case collisions and reserved filenames; requires a fresh/empty destination; writes the manifest last; and performs no stale-file deletion. It is not transactional or protected against concurrent hostile filesystem changes.

```bash
ucp-schema generate-types --layered --profile profile.json --op complete --request --entry Complete --out-dir /safe/fresh/exact
ucp-schema generate-types --layered --schema-dir /path/to/spec/source --vertical shopping --capability dev.ucp.shopping.checkout --extension dev.ucp.common.payment.ap2_mandate --schema-local-base /path/to/spec/source --schema-remote-base https://ucp.dev/ --op complete --request --entry Complete --dto-view --out-dir /safe/fresh/dto
```

The CLI selects one operation per root and one direction per invocation. Heterogeneous profiles can repeat `--op CAPABILITY=OP` and `--def CAPABILITY=DEFINITION`. Library callers can supply multiple explicit operations. Existing flat `generate-types` and its normalizer are unchanged.

`dto_view` is a separate terminal adapter. Its only rule removes an `anyOf` when **every** branch is exactly `{}`, `true`, or `{"properties":{}}`. Each admitted branch accepts all values and evaluates no locations, so the union is effect-free even under outer unevaluated closure. A union merely containing `true` is not removable: another successful branch may evaluate locations. Exact documents and reuse receipts are unchanged; the DTO manifest records each removal.

This rule has a concrete consumer justification. The pinned generator converted a vacuous checkout union to a `RootModel` and generated an AP2 class that lost inherited `payment`. The adapter restores inheritance without copying or subtracting fields. The executable consumer tests use Python 3.13, `datamodel-code-generator==0.33.0`, `pydantic==2.11.7`, and `jsonschema==4.25.1`.

```bash
UCP_COMPILER_CORPUS=/path/to/spec/source tests/consumer/replay.sh
# Reuse an environment only after the script verifies the package pins:
UCP_CONSUMER_VENV=/path/to/venv UCP_COMPILER_CORPUS=/path/to/spec/source tests/consumer/replay.sh
```

The tests generate/import packages, enforce inherited/nested required fields, verify two singleton classes share one base class, and serialize valid AP2 payment+mandate samples back through the original exact validator. Use `model_dump(mode='json', by_alias=True, exclude_unset=True)` to avoid adding nulls for absent optional values. This demonstrates those consumer cases, not universal decode/encode fidelity, preservation of every unknown field, or arbitrary multi-extension Python inheritance.

## Independent validation certificates

`compile_independent_layers` prepares complete B and singleton layers but certifies **no** subsets. Call `IndependentLayers::certify` for an explicit ordered subset and exact options; `certificate_for` is lookup, not implicit issuance. `IndependentValidationCertificate::validate` uses immutable precompiled validators with format assertions and no retrieval.

The gate recompiles that activation with runtime compose → resolve → select and compares it with the proposed conjunction using a conservative structural normal form. Only pure `allOf` association/order and duplicate-identical-conjunct elimination are admitted. There is no property merging, union-branch implication, or general constraint subtraction.

The certificate domain is acyclic, positive and open, with supported structural/scalar assertions. Strict closure, unions, conditionals, negative/counting applicators, indirect ancestry and unsupported features reject certification. Exact specialization remains available; rejection is not proof that no factorization exists. Monotonicity alone is not a separability theorem.

Receipts bind ordered declarations, versions, resolution options, complete raw acquired source/dependency values, physical identities and logical resolution bases—not only bundled output or hashes. A fresh acquisition context detects even an unused dependency-definition change; unrelated cached documents do not invalidate the receipt. A frozen Acquirer intentionally retains its snapshot, and a held certificate validates without I/O. No certificate covers a different unrequested subset, ordering, options or source snapshot.

## Evidence: what would catch or prevent the #116 churn

| Failure family                                                | Mechanism here                                                                | Executable evidence                                                                                           |
| ------------------------------------------------------------- | ----------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------- |
| Relative paths or mirrored aliases silently losing extensions | Effective-source admission and physical/logical identities                    | `compiler_mcp_alias_test`, `compiler_admission_regression_test`, `compiler_layered_cli_test`                  |
| URI/pointer/name collisions and root recursion rebinding      | One scoped binder, original-coordinate checks, named multi-root emission      | `compiler_source_test`, `compiler_link_regression_test`, `compiler_commit3_regression_test`, graph unit tests |
| Synthetic indexing locations becoming fake schemas            | Original-source target verification                                           | `indexing_carrier_is_not_an_authored_reference_target` regression in `compiler_commit3_regression_test`       |
| Deep pointers causing definition/metadata pruning errors      | Bind edges before layout/compaction; no partial pointer feature-guard lattice | `export_test`, `compiler_compact_test`                                                                        |
| Composition siblings or evaluated-location effects lost       | Preserve conjunction scopes; only two exact compactor rules                   | `runtime_boundary_test`, `compiler_compact_test`, independent Python oracle                                   |
| MCP inheriting lossy DTO rules                                | Exact target has no DTO-normalizer dependency                                 | `f17_exact_not_dto_patterns_contains_and_closed_objects`; unchanged `src/codegen` diff                        |
| Non-monotone omission or union-based field subtraction        | No subtraction engine; explicit certificate-domain/equality gate              | `compiler_layer_certificate_test`, normal-form unit tests                                                     |
| Closed/typed conditional fields silently narrowed             | Whole-region widening with coupled keyword dependencies                       | `compiler_tool_core_test`, independent inclusion replay                                                       |
| Relative HTTP declarations bypassing namespace checks         | Effective URI admission before child I/O and opaque Activation                | Admission regressions and compile-fail documentation tests                                                    |
| Transitive file escapes or denied-load fallback               | Derived acquisition authority and contained retrieval policy                  | `compiler_exact_test`, MCP boundary tests                                                                     |
| Stale cleanup or symlink outputs damaging sources             | No stale deletion; fresh destination and full target preflight                | `compiler_layered_test`, `compiler_layered_cli_test`                                                          |
| Generated names silently overwriting views                    | Checked view-key allocation                                                   | Colliding-view library/CLI admission regressions                                                              |
| Certificate reused after dependency/context changes           | Complete scoped acquisition receipts and exact context lookup                 | `unused_raw_dependency_change_invalidates_receipt_not_bundle`                                                 |
| Schema-valid output producing broken generated DTOs           | Pinned generate/import/decode/encode gate                                     | `tests/consumer/replay.sh`                                                                                    |

Mutation checks are distinct from passing tests. Independent review disabled certificate equality and changed the DTO neutral predicate from `all` to `any` in a scratch copy: both mutations were killed, then restored controls passed. Other regressions were demonstrated failing before their repairs, including the legacy closed-reference merge, logical-base cache aliasing and namespace-relative bypass. These show sensitivity to those defects, not immunity to all future defects.

## Reproduce verification

```bash
cargo test --locked --offline
cargo test --locked --offline --no-default-features
cargo clippy --locked --offline --all-targets -- -D warnings
cargo clippy --locked --offline --no-default-features --all-targets -- -D warnings
cargo fmt --all -- --check
UCP_COMPILER_CORPUS=/path/to/spec/source cargo test --locked --offline --release -- --ignored --nocapture
```

Remote-success CLI tests are feature-gated. The no-remote inverse test requires root and transitive URL rejection and asserts zero mock HTTP requests. The feature matrix is not a run with failing tests filtered out.

Independent Python `jsonschema==4.26.0` replays are emitted by `UCP_RUNTIME_EVIDENCE` and `UCP_TOOL_CORE_EVIDENCE` test variables, then consumed by `tests/independent_runtime_oracle.py` and `tests/independent_tool_core_oracle.py`. Both deny retrieval. The observed Python environment lacked the optional date-time checker; Rust has explicit date-time assertion tests, but Python's absent checker is not credited as independent format evidence.

At the final local acceptance run: **644 default tests passed; 631 no-default tests passed; five opt-in corpus tests ran separately and passed**. The real corpus exercised 32 MCP tools / 64 input-output schemas per mode (33.06 s release exact+compact replay including serialized-output `graph::equivalent` verification, +4.4 s over unchecked compaction), 640 exact/compact paired verdicts, 223 source-valid tool-core implications, representative multi-root layered output and AP2 inheritance. Independent runtime replay checks 372 verdicts across 48 bundles, including combinatorial `$ref`-sibling and multi-`allOf` `required` families. Generated tool-core contexts provide 2,804 positive implications across 348 satisfiable scope-dependency variants (12 contradictory variants identified separately) plus generated `dependentSchemas`/provenance and nullable-union canonicalization families. Independent tool-core replay checks 424 schema pairs, 3,027 implications (6,054 verdicts), and 27,271 resolving diagnostic pointers. Only 20/32 corpus outputs have success-payload witnesses; the other 12 exercise error envelopes only.

The tests and corpus are evidence, not a mechanized universal proof. Remaining trust includes the binder/checker implementations, standard schema-position coverage, `serde_json`, Rust `jsonschema`/`referencing`, runtime UCP semantics and the explicitly pinned consumer. Reference-only cycles, unsupported dynamic/custom dialect semantics, concurrent hostile filesystems, exhaustive success/format coverage, and real-provider interoperability are not certified. Conservative exactness and explicit unsupported outcomes take priority over compression or accepting every input.
