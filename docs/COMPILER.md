# Schema compiler

The static linker is followed by contained acquisition and runtime operation
APIs. Runtime bundling now relocates raw resource identities before
materialization and preserves assertion-bearing reference conjunctions. This
corrects legacy validation behavior; it is not a byte-compatible runtime change.
The bounded checkout corpus checks below pass, including strict variants; they
are not a universal equivalence proof.

## Boundary and APIs

The static-linker API links static Draft 2020-12 schemas only. It does **not**
compose UCP activations, resolve annotations, compile operations, adapt
OpenRPC/MCP, normalize DTOs, compact, or retrieve sources. Its input must already
be at the appropriate pipeline stage. The separate runtime operation APIs below
use composition, resolution, selection and the corrected bundling boundary.

- `compiler::SourceStoreBuilder::add_document(location, Value) -> SourceId` owns
  a document. The location is diagnostic provenance, never a reference base.
- `register_schema(source, pointer, logical_uri)` explicitly registers a schema
  region. The pointer is RFC 6901 syntax, not a URI fragment. The logical retrieval
  URI must be absolute and fragment-free. Root `$id` is resolved against that URI;
  nested IDs are resolved against their enclosing resource. Container documents
  are not crawled for schemas: an OpenRPC adapter must explicitly register schema
  paths, rather than registering the OpenRPC root as a schema.
- `build() -> Result<SourceStore, LinkError>` freezes values, indexes standard
  schema positions and rejects conflicting logical resource/anchor identities
  before handing anything to the resolver. Equal contents do not merge identities.
  Overlapping registrations are rejected; there is no alias-registration API yet.
- `store.select(source, pointer) -> Result<SelectedEntry<'_>, LinkError>` admits
  only indexed schema coordinates and keeps the owning store borrowed. It does
  not detach the selected value from its original resource base.
- `compiler::link(entry) -> Result<LinkedSchema, LinkError>` constructs the checked
  static output. `LinkedSchema::{as_value,into_value}` expose the JSON value.
  Constructors for selection, identities, and linked output are private.
- `export_schema(&Value)` is the thin one-document/root-selection facade. It uses
  a fixed synthetic logical retrieval URI for relative root IDs.

`ucp-schema export input.json [-o output.json] [--pretty]` reads **one local
file**, using its canonical file URI as logical retrieval base unless `--base-uri`
is supplied. `--pointer` selects below the registered root. `--schema-pointer`
registers an explicit schema region in a container (and is the default selection
when present). Both pointers are source-document-relative RFC 6901 pointers.
No URL input, automatic bundling, or discovery occurs. Other sources can be
supplied through the API, not yet through this CLI.

## Resolution and emission contract

Identity is `(owning source, source JSON pointer)`, with a separate logical URI
scope. No basename, type name, content-equality heuristic, or memory address
participates in binding. Definition names `d0`, `d1`, etc. follow deterministic
reference discovery order; physical location renaming does not affect output.
These names are stable for fixed input traversal, not permanent cross-edit IDs.

The registry indexes a temporary copy with static refs and dialect/dynamic
keywords removed. Schema nodes carry collision-free private coordinate markers;
boolean schemas become marker-only objects **in this indexing copy only**.
This avoids the resolver's eager retrieval of unreachable declarations. The
retriever returns an error for every request, never a permissive placeholder.
`referencing` owns URI resolution, anchor lookup and JSON Pointer decoding. Its
current lookup dispatch tests for `/` before percent decoding; the sole reference
resolution boundary substitutes only an encoded leading slash (`#%2F` -> `#/`),
leaving every other decoding step to the library.

The linker traverses original values and resolves references against each node's
original resource scope. The indexing copy is not emitted or validated as the
source. Ref targets without a registered schema coordinate are rejected (including
instance-valued data). Reachable `$schema` declarations other than Draft 2020-12,
custom `$vocabulary`, and dynamic/recursive scope keywords are rejected, including
unsupported enclosing schema scope for a selected or pointer-reached descendant.
There is no full schema meta-validation step: valid standard-keyword shapes are
an input precondition; indexed schema nodes must still be objects or booleans.

Emission retains applicator structure and `$ref` siblings, drops resource IDs,
anchors, and unused declaration pools, and rewrites reachable refs into one root
`$defs` pool. A reference back to the selected root stays `#`. A reference from a
selection to its original source root gets a separate definition, not `#`.
There is no flattening, subtree deduplication or constraint rewriting. Schema
positions follow standard Draft 2020-12 vocabularies (plus legacy `definitions`);
unknown annotations and instance-valued `const`, `default`, and `examples` are
opaque. Custom applicator vocabularies are not supported. Declaration-only
subtrees are unreachable unless referenced; applicator children are conservatively
visited even if an instance or another keyword could make a branch inactive.

The preservation argument is structural: keep evaluation structure and assertions,
replace static edges with edges to copies of the same owned schema nodes, and
remove only reference-addressing metadata and unreachable declarations. This
relies on `serde_json`, `referencing`, the standard schema-position table, and the
validator; it is not a theorem about arbitrary JSON Schema extensions, annotations
reported by validators, or authored fidelity of the existing runtime transforms.

## Evidence map and limitations

`tests/export_test.rs` and `tests/compiler_source_test.rs` include:

| Failure family / eliminated mechanism             | Regression evidence                                                                                                        |
| ------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------- |
| Name-based ownership / pointer-address keys       | Same-basename distinct sources; physical-renaming metamorphism; duplicate ID and anchor rejection                          |
| Detached selected entry loses base                | Deep escaped selection; outer pointer entering embedded ID; selection recursively reaching original root                   |
| Eager external crawling / permissive placeholders | Unreachable external declarations tolerated; reachable HTTP/file refs denied; output validators have a panicking retriever |
| URI dispatch and pointer escaping                 | Encoded leading slash (both cases), escaped slash/tilde, empty pointer tokens, nested IDs, root/embedded anchors           |
| Recursion and evaluation-effect loss              | Root recursion; independent `allOf -> properties{x:true}` under `unevaluatedProperties:false` witness                      |
| Vacuous equivalence test                          | Witness explicitly accepts `{x:1}`, rejects `{y:1}`; replacing its referenced target with `true` rejects `{x:1}`           |
| Schema-looking instance data rewritten            | `const/default/examples` preserved; marker-like data cannot impersonate a schema target                                    |
| Raw transport interpreted as schema               | Explicit OpenRPC schema-region registration; container root and unregistered component cannot be selected                  |
| Dialect/dynamic guessing                          | Reachable legacy dialect through resource URI and outer pointer rejected; dynamic/recursive keywords rejected              |
| Accidental optimization in exact export           | Repeated subtrees remain repeated; representative exports replay to structurally identical output                          |

The encoded-leading-slash regression was also executed with its dispatch workaround
disabled: it failed with `Anchor '%2F$defs...' does not exist`; restoring the
boundary fix restored the passing test. The independent evaluation witness executes
its `true`-target mutation in the test itself.

Historical static-linker gates (before the runtime relocation correction):
format, default full tests (525 passing), both
feature-mode all-target clippy checks, and pre-commit passed. No-default library
plus new tests passed (250 tests). An unfiltered no-default suite failed four
existing CLI remote-expectation tests; rerunning with exactly those four excluded
passed 513 tests. The exclusions were `remote::resolve_from_url`,
`remote::resolve_url_404`, `remote::validate_with_remote_schema`, and
`url_mapping::resolve_bundle_absolute_url_without_mapping_uses_remote_fallback`.
Those tests were not modified; the unfiltered no-default suite is not a pass.

Trade-off: this design optimizes inspectable static ownership and fail-closed
resolution, at the cost of a temporary indexing copy, repeated value copying and
conservative rejection. It has no measured memory/throughput claim and no hostile
input depth/size budget yet. Choose a different representation if profiling shows
copying is material; do not introduce address-based public identities to save it.
The linker does no I/O. CLI local-file reading does not yet implement the later
stable-workspace containment boundary, and claims no concurrent hostile-filesystem
protection. Do not reuse it as an authorization boundary for remote discovery.

## Next-grain APIs: contained acquisition and runtime operations

- `AcquisitionPolicy::new(roots, remote)` canonicalizes explicit local roots.
  Empty roots deny local reads; `remote=false` denies unmapped network retrieval.
  `with_mirror(prefix, directory)` installs an origin/path-segment mapping inside
  those roots. Paths are URL-normalized, decoded, canonicalized, and checked for
  containment (including symlinks). `Mapping::NotApplicable` and
  `Mapping::AccessDenied` are distinct: denial never enables another retriever.
- `Acquirer::acquire(source)` owns and caches parsed JSON by private canonical
  physical identity. `AcquiredDocument::{value,logical_uri}` keeps the logical
  retrieval base separate. This method admits explicit caller-selected roots,
  not URLs advertised by untrusted documents. Repeated aliases reuse cached JSON;
  distinct physical root documents claiming the same `$id` fail, even with equal
  JSON. Use one acquirer per compilation.
- `Acquirer::acquire_relative(parent, reference)` resolves advertised URLs against
  an acquired document's logical retrieval URI and retains its file authorization.
  Local profiles may advertise relative local capabilities within allowed roots.
  HTTP profiles, including mirrors with remote retrieval disabled, may derive only
  HTTP/mirrored capabilities, never local file access (even cached, in-root files).
  Services and later OpenRPC adapters must use this derived boundary too; no such
  adapter or service-discovery engine is implemented yet.
- `Acquirer::bundle(document)` runs the shared runtime bundler through a checked
  retriever, binding raw resources before materializing reference targets. Local `$id`-directory relocation is contained; explicit mappings take
  precedence and cannot be bypassed by relocation. HTTP documents cannot acquire
  file permission via child references, including mirrored HTTP resources.
  After the crawl, registry preparation/dereferencing uses a denying retriever.
- `compose_schema_with_loader(capabilities, callback)` extracts only the existing
  composer loading seam. Authority/active-parent checks remain before callback
  invocation; version checks and contribution selection are unchanged.
  `capabilities_from_profile(&Value)` parses already acquired profile metadata.
  Legacy `compose_schema` still supplies the existing loader/session.
- `compile_activation(acquirer, capabilities, identity, options)` uses that seam,
  then runtime resolve -> select -> static link. `compile_profile` acquires one
  cached profile and uses `acquire_relative` for its capability URLs, preserving
  the profile's retrieval base and authority rather than admitting fresh roots. `compile_operation(identity, composed, options)`
  accepts an already composed in-memory schema and **does not link before
  resolve**. No DTO normalizer or independent-layer assumption is involved.
- `ExactOperation::{identity,options,schema}` exposes the retained operation
  identity, full `ResolveOptions`, and checked `LinkedSchema`. Construction is
  private. Operations are not dispatched through a fixed name allowlist.

Containment assumes a stable workspace: no claim of protection against concurrent
hostile replacement of files/symlinks. No new HTTP client or dependency is added.
The cache serializes reads and clones JSON values; this favors deterministic,
inspectable compilation over memory minimization or concurrent fetching. There
are no measured throughput claims. Choose handle-based I/O for a hostile mutable
filesystem and a more elaborate resource representation only with evidence.

### Runtime correction and bounded evidence

`tests/compiler_exact_test.rs` currently has twelve passing self-contained tests
and one explicitly opt-in real-corpus test:

| Family            | Evidence                                                                                                                                                                                                                                         |
| ----------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| F13 stage order   | Cross-branch optional integer `x` plus `omit`: runtime and exact accept string `x`; independently resolved base rejects the same witness. Composed-stage shape is asserted. Strict closure admits both branches' fields, rejects unknown fields. |
| F12 selection     | Arbitrary `lookup` container shape, explicit selection and missing-operation error; fixture corpus direction/strictness differential.                                                                                                            |
| F17 DTO isolation | Date-time `Z$` pattern, `contains`, and `additionalProperties:false` retain rejecting witnesses.                                                                                                                                                 |
| F01 source/cache  | Relative, absolute and mapped aliases have identical verdicts; profile survives on-disk corruption after first acquisition; service uses same boundary; in-root symlink alias and distinct-source duplicate `$id` checks.                        |
| F19 authority     | Authority/orphan checks make zero loader calls; parent/file/transitive/symlink escapes and URL origin/prefix/encoded traversal denials; mirror denial with network enabled never falls through.                                                  |
| Offline oracle    | Every successfully emitted test schema compiles with format assertions and a counting retriever that errors on every request; zero calls required.                                                                                               |

Previously, checkout response compilation failed on duplicate logical identity
`https://ucp.dev/schemas/common/types/constraint_expression.json`. Legacy
materialization produced multiple copies claiming that ID, including a copy
contaminated by a use-site `minProperties:1`. This was not just duplicate equal
JSON. The runtime boundary now:

- Crawls raw resources with lexical ID scope, then uses the static linker's
  shared Binder to assign each referenced owned node one canonical slot under
  `#/definitions/<fresh-key>/$defs`. Slots are not keyed by basename or contents;
  conflicting identities remain errors. Authored `definitions` keys are retained.
- Rewrites static refs before dereferencing. Non-root IDs/schema declarations
  and anchors are removed only after binding; root declarations, operation
  `$defs`, capability FQDN entries, and default-open runtime carriers remain.
- Collapses only validation-transparent one-branch wrappers. Assertion-bearing
  `$ref` conjunctions remain separate: a target with `additionalProperties:false`
  cannot see sibling `properties:{x:true}`, and rejects `{x:1}`. Legacy admits it.
  Target-local `unevaluatedProperties`/`unevaluatedItems` likewise cannot borrow
  use-site evaluations; outer unevaluated closure still receives target effects.
- Resolves property/annotation surfaces through bounded one-branch `allOf` chains
  without merging assertions. Use-site visibility overrides target visibility.
  Selection carries `definitions` so recursive slots remain in scope, without
  the private arena making a root body look like an operation container.

`tests/runtime_boundary_test.rs`: **14 passing tests**, covering unconstrained
versus constrained recursive occurrences, nested target references, closed-ref
siblings, evaluation effects in both directions, nested IDs/anchors with network
acquisition disabled, deep same-basename resources, duplicate IDs, source
unchanged on failure, root/body/container dispatch, retained operation/FQDN/feed
carriers, annotation inheritance/overrides, optional-integer cross-branch omission
including strict mode, wrapped-target annotation collection/injection precedence,
visibility-driven outer required relaxation, and a non-vacuous format assertion. Output validators use
an erroring counting retriever and require zero retrievals.

Replay (evidence directory should be empty before a new run):

```sh
UCP_RUNTIME_EVIDENCE=/tmp/ucp-runtime-evidence \
UCP_LEGACY_BINARY=/tmp/ucp-legacy-target/release/ucp-schema \
  cargo test --locked --offline --test runtime_boundary_test -- --nocapture
UCP_COMPILER_CORPUS=/Users/igrigorik/cortex/ucp/spec/source \
UCP_RUNTIME_EVIDENCE=/tmp/ucp-runtime-evidence \
  cargo test --locked --offline --test compiler_exact_test real_corpus -- --ignored --nocapture
/tmp/ucp-runtime-boundary-validator/bin/python \
  tests/independent_runtime_oracle.py /tmp/ucp-runtime-evidence
```

The real checkout test passes request/response × create/read/complete ×
strict false/true: **12 variants, five payloads each**, including an asserted
positive per variant. Request positives are hand-derived from checkout's authored
requirements: create via `cart_id`, read via `line_items:[]`, complete via
`payment:{}`. Responses use the valid checkout fixture. The ordinary exact test
suite also passes **12 tests**, with the corpus replay opt-in. This corpus test
checks runtime-selected versus compiled output, not full authored-source equivalence.

Independent Python `jsonschema==4.26.0` replay: **244 verdicts, 34 bundles,
zero failures**. Runtime witnesses compare raw sources (with explicitly registered
resources and retrieval bases) against bundles. Annotation witnesses compare
hand-derived standard schemas against resolved output, because JSON Schema
validators do not implement UCP annotation resolution. Corpus witnesses compare
resolved runtime targets against exact output; their expected verdicts come from
the runtime Rust validator and are not an independent proof of UCP transforms.
Python uses a denying registry and `FormatChecker`; the built-in `date` witness
rejects `2026-02-30`. This minimal environment has **no `date-time` checker**
(optional dependency absent), so Python corpus replay does not independently
check those formats. Rust exact tests separately exercise date-time assertions.
No dependency was installed for this replay.

Mutation control: the legacy binary's closed-target output fails the same Python
witness (`{x:1}` expected false, actual true; source passes). The repaired output
passes. Legacy behavior is not used as truth for the other cases.

### Independent-review blocker regressions

Each regression was added and executed before its implementation fix:

| Blocker                                          | Before fix                                                                                                                                                                                                          | After fix                                                                                                                                                                                                                                                                        |
| ------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Wrapped target annotation collection/injection   | `wrapped_annotation` filter: **2 failed**; collection rejected `{"x":"s"}`, injection admitted `{}` despite target `required`. Independent Python replay: **3 output verdict failures**, standard baselines passed. | **2 passed**; both propagation and existing-annotation precedence use the effective annotation surface.                                                                                                                                                                          |
| Required stranded outside retained wrapper       | `wrapped_target_visibility` filter: **1 failed**, rejecting `{"v":{}}` after target `x` omission. Independent Python replay: **1 output verdict failure**, standard baseline passed.                                | **1 passed**, exercising omit/optional/required/include. Only visibility-driven outer required removal crosses the wrapper; validation scopes remain separate.                                                                                                                   |
| Profile origin dropped on capability acquisition | `profile_derived` filter: **3 failed**; mirrored and loopback-HTTP profiles admitted in-root local capabilities, and local relative capabilities resolved against the working directory.                            | **3 passed**; raw absolute paths and file URLs cannot gain file authority from HTTP profiles; local and mirrored relative capabilities use the profile base. Mirrored denials cover remote on/off and a pre-cached local target. Existing recursive `$ref` guards are unchanged. |

Red commands were `cargo test --locked --offline --test runtime_boundary_test
wrapped_annotation -- --nocapture`, the same command with
`wrapped_target_visibility`, and `cargo test --locked --offline --test
compiler_exact_test profile_derived -- --nocapture`. Runtime evidence was emitted
before assertions and independently replayed with the Python command above. The
passing replay includes all new runtime witnesses and all twelve corpus variants.

Current checks:

- `cargo test --locked --offline`: **557 passed, one ignored** (the separately
  executed real-corpus test: **12 variants × five witnesses**, passed).
- `cargo test --locked --offline --no-default-features`: **fails the same four
  existing CLI remote-expectation tests named above**; not a full-suite pass.
  Rerunning with exactly those four `--skip` filters: **544 passed, one ignored**,
  including all new feature-applicable regressions and the final linker tests.
- Both `cargo clippy --locked --offline --all-targets -- -D warnings` and the
  same command with `--no-default-features`: passed.
- `cargo fmt --all -- --check` and pre-commit on all changed/untracked files:
  passed, with no hooks disabled. Required formatting-only fallout is limited to
  `src/compiler/relocate.rs`, `src/loader.rs`, `src/validator.rs`, and
  `tests/cli_test.rs`; their implementation was not changed.

The derived acquisition correction optimizes least-authority loading and explicit
retrieval bases over compatibility with working-directory-relative profile URLs.
It adds one URI join per derived acquisition, no dependency or extra retrieval
layer, and no measured performance claim. Use root `acquire`/`compile_activation`
only for explicit trusted caller inputs; do not use them to bypass a document's
origin restrictions.

This evidence optimizes inspectable, falsifiable semantic coverage over a broad
random search. It sacrifices exhaustive instance/keyword coverage and adds no
performance or allocation benchmark. Runtime relocation itself favors canonical
scope correctness over byte/shape compatibility and pays for raw/indexing copies
and retained recursive slots; no resource-budget guarantee is claimed. Choose a
more compact representation only after profiling, and a broader conformance suite
before claiming more dialect/vocabulary coverage. Default-open runtime carriers
are a UCP compatibility rule, not standard custom-vocabulary support in the static
linker. No universal equivalence proof, layered factorization,
hostile-filesystem protection, or hostile-input size/depth budget is supplied.
Optional lossless compaction and the MCP adapter are described below.

## Commit 2: optional conservative compaction

Public APIs in `compiler`:

- `compact_schema(&LinkedSchema, CompactOptions) -> Result<CompactResult, LinkError>`
  accepts the shared linker's checked output, including multi-source selections.
- `compact_mcp_schema(&Value, CompactOptions) -> Result<CompactResult, LinkError>`
  is the single-document convenience facade, using export's synthetic logical
  base. Despite its forward-compatible name, it does **not** adapt an MCP argument
  envelope, prove root-object compatibility, or insert `type:object`.
- Options `share_subtrees` and `inline_single_use` default to true. Linking still
  happens with both disabled. `CompactResult` exposes `schema: Value` and
  `disposition: CompactDisposition::{Compacted, Unchanged}`. Unchanged is exact
  JSON-value identity; Compacted requires strictly fewer compact UTF-8 JSON bytes
  than the caller's input, including all declarations and refs.

Both APIs use the shared static linker, including on subsequent optimization
rounds. Reachable unsupported dialect/dynamic/custom-vocabulary features are
**errors** in this implementation; there is no unsupported passthrough mode and
no catch-all export-failure fallback. Dangling, unauthorized, conflicting-identity
and non-schema reference targets remain errors. Unreachable declarations follow
export's reachability policy. Like the linker, this API assumes valid standard
keyword shapes, a static Draft 2020-12 dialect, and that unknown keywords are
opaque annotations, not undeclared custom applicators. It is not meta-validation
of arbitrary invalid JSON Schema. A `LinkedSchema` is an enforced boundary for
static binding, not a universal semantic theorem.

### Exact whitelist and local preservation argument

The compactor operates only after references have been bound and rewritten to
`#` or root-pool definition references. Resource metadata and nested declaration
pools have already been handled by the linker. The shared `source::child_paths`
table is the only schema-position walker; no pass recursively scans generic JSON
objects. `const`, `default`, `examples`, unknown annotation values and data maps
such as `dependentRequired` remain opaque. Property names including `default`
and `$id` are ordinary map tokens, not keyword dispatch positions.

Only these two rewrites are admitted:

1. **Share exact, reference-free proper schema subtrees.** Serialize the entire
   subtree, including assertions, applicators, description and other annotations;
   group only identical serializations. Replace occurrences by pure static refs
   to one fresh root definition containing the complete original subtree. This
   is deliberately narrower than all structurally equal graphs: differing object
   member order may prevent sharing, and subtrees containing any schema `$ref`
   are excluded. The selected document root is never a candidate. In the
   canonical no-resource scope, the added static edge evaluates the same subtree
   at the same instance location and returns its evaluated-property/item effects
   to the original enclosing applicator. Nothing is merged with the target or
   a use site's sibling context. The complete annotation values survive; absolute
   keyword/error locations and annotation reporting paths may change, just as
   with linking. This is not an annotation-output-path fidelity guarantee.
2. **Inline a reference-free root-pool target with exactly one schema ref use,
   at a pure `$ref` object only.** Remove that declaration and copy its entire
   target to the use site, preserving the instance location and evaluation
   structure. Reference-free implies acyclic; no bindings or declaration
   coordinates move inside the target. A use site with any sibling (including
   an annotation) is excluded, rather than merging, overriding or discarding it.
   Root refs with the declaration pool as a sibling are conservatively retained.

No subset factoring, generic field subtraction, additionalProperties merge,
conditional lowering, oneOf/anyOf algebra, number comparison/conversion, or
Boolean-equivalent substitution exists. For example, `additionalProperties:true`
and `{}` accept the same standalone instances, but only the former contributes
property evaluation under outer `unevaluatedProperties:false`. The analogous
`items:true` witness matters for arrays. Neither can be replaced by the other.
The substitution claim is about acceptance **and evaluated-location effects** in
these supported contexts, not merely standalone Boolean acceptance.

Recursive `#` edges are never renamed to a new shared definition: reference-bearing
subtrees cannot move, and the selected root cannot be shared. The linker, not the
compactor, distinguishes a selected root from a selection's original source root
or an embedded resource's recursive root. Frozen resource bindings precede
content comparison, so identical unresolved text in distinct resources does not
imply interchangeable edges.

Every individual rewrite must strictly reduce total serialized size, including
pool overhead. Each outer round starts from the current value, links it, attempts
the whitelist, and adopts it only on strict total byte descent. Equal-byte changes
are discarded, not treated as proof of structural equality. Thus rounds terminate
and repeating this deterministic function with the same options returns the same
JSON value: the stopping test replays the same candidate from the same input.
No iteration cap hides unfinished work; this is a greedy fixed point of the
implemented transition, not a minimum-size schema or every possible rewrite.

### Counterexample trace and falsification evidence

The turn's `counterexample-matrix.md` is the source of these family IDs. Existing
linker regressions continue to own binding, while compaction adds contextual and
size/fixed-point checks in `tests/compiler_compact_test.rs`:

| Family  | Eliminated guard-bug mechanism and executable evidence                                                                                                                                                                                                                                                                                                                                           |
| ------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| F02–F03 | Bind before comparison; same unresolved helper text in distinct resource aliases keeps string/integer witnesses distinct. Physical-source renaming leaves typed compaction unchanged. Recursive document and embedded resource roots retain independent acceptance.                                                                                                                              |
| F04     | Link before structural motion: deep/empty/escaped/percent-encoded defs retain their reachable edges. Encoded-leading-slash variants replay the known canonical link and compile offline. Existing source/link regression tests cover selection back to original source roots and deep hidden IDs/anchors. Non-indexed opaque targets still error, rather than guessing a custom carrier grammar. |
| F05–F06 | Shared schema-position table preserves keyword-named properties and ref-like const/default/examples data. Invalid refs, non-schema data targets, duplicate IDs, dynamic refs, custom vocabulary and enclosing legacy dialects remain errors.                                                                                                                                                     |
| F07     | Nullable/untyped scalar and contradictory-discriminator witnesses survive; no object injection or conditional lowering is implemented.                                                                                                                                                                                                                                                           |
| F08     | Hand-derived object/array evaluation witnesses explicitly kill Boolean-only substitution. Two-successful-branch anyOf with evaluated closure is generated; target-local closed/evaluated scopes cannot borrow sibling evaluations. Pure-reference guard preserves use-site assertions/annotations.                                                                                               |
| F09     | Large adjacent integer bounds, sibling-local prefixItems/items, Boolean schemas, 2/9/10/11/17 definitions, deterministic byte output and non-vacuous shrink/fixed-point checks. No numeric algebra is needed.                                                                                                                                                                                    |

Generated tests exhaust a bounded product of **8 semantic leaves × 5 logical
contexts × 2 placements = 80 variants**, each evaluated against 20 schema-guided
positive/negative candidate instances (wrapped for nested placement). Leaves
cover scalar integer/format constraints, closed/evaluated properties, evaluated
items and contains; contexts include identity, anyOf, oneOf, not and if/then/else.
Each variant asserts at least one actual positive, one actual negative, strict
shrink, idempotence and deterministic serialization. Another bounded product
covers **3 empty/escaped/encoded pointer tokens × 3 declaration depths = 9 variants**
with independent document/resource recursion, pointer/anchor aliases and ref-like
const/default data under keyword-named properties. Its five witnesses per variant
include nested positives and negatives. Hand-written tests supplement these
products; they are not arbitrary generated graphs. No random dependency or
shrinker is added.
Failures print the source, output and concrete witness for deterministic replay.
All output oracles use Draft 2020-12, format assertions enabled and a retriever
that panics on **every** request. A valid date accepts and an impossible date
rejects explicitly. This is a genuinely offline closed oracle, not a `true`
retrieval placeholder.

Mutation executed (then restored byte-identically): change the inliner's
`use_site.as_object().is_none_or(|o| o.len() != 1)` guard to only reject non-objects.
`cargo test --locked --offline --test compiler_compact_test
f08_inline_requires_a_pure_reference_use_site` fails with source false / output
true for `{"v":{}}`: target copying drops the use site's `minProperties:1` (and
its description). Restoring the guard makes it pass. The separate evaluation
witness also performs its Boolean-equivalent fragment mutation inside the test
and requires rejection. These are falsification controls, not universal proofs.

### Size, complexity and remaining gaps

The design optimizes a small auditable semantic surface and exact annotations,
not a promised MCP size budget. Repeated large descriptions can now be shared;
unused declaration/resource metadata removal comes from the shared linker.
Compared with #116's broader compactor, this retains conditionals, union branches,
all assertion-bearing `$ref` siblings, differing annotations and any repeated
reference-bearing trees. In particular, no 5 KB-all-tools claim is made. No
controlled old-versus-new tool-corpus size benchmark was run in this grain, and
old compactor output is not an equivalence oracle. The retained-size cost of
omitting its algebra is intentionally unquantified rather than estimated as a
semantic guarantee. The printable test example shares three identical described
string properties: **1,309 → 536 bytes** (59.1% smaller), retaining the full
description once. This synthetic result is not a tool-corpus size estimate.

Cost: cloning/linking and serializing trial candidates repeatedly, ordered
serialization groups, and repeated schema walks favor inspectability over CPU
and allocation efficiency. There is no measured throughput/memory claim or
hostile-input depth/size/work budget. Choose a graph-indexed implementation only
if profiling shows this optional compilation step is material; expand the rewrite
surface only with a named contextual preservation argument and killed mutations.
No I/O, runtime, DTO, MCP transport or tool-profile behavior is changed. Independent
review remains a caller acceptance gate; this seat did not delegate. These Rust
checks share serde/jsonschema/referencing with the implementation: no new
independent-validator or old-compactor corpus replay was performed for commit 2.
The bounded witnesses do not exhaust arbitrary schemas, instances or annotation
reporting behavior.

Commit 2 final checks (no commit created):

- `cargo test --locked --offline`: **569 passed, one ignored** (the existing
  opt-in real-corpus replay was not rerun for this grain).
- `cargo test --locked --offline --no-default-features`: fails the same four
  existing CLI remote-expectation tests listed above; not a full-suite pass.
  Rerun with exactly those four `--skip` filters: **556 passed, one ignored**.
- `cargo test --locked --offline --test compiler_compact_test -- --nocapture`:
  **12 passed**, including all 89 generated variants and the size example.
- `cargo clippy --locked --offline --all-targets -- -D warnings` and the same
  command with `--no-default-features`: passed.
- `cargo fmt --all -- --check`, `git diff --check`, and
  `pre-commit run --files src/compiler/mod.rs src/compiler/compact.rs
tests/compiler_compact_test.rs docs/COMPILER.md`: passed after formatter fixes.
- The mutation's failing exit was **101**; `cmp` verified restoration. The final
  implementation snapshot before/after mutation had SHA-256
  `aa0c05afd169efe25c0dab4c36990441db7b0678e07483f71250b288ef2929de`.

## Commit 3: exact MCP adapter

`mcp::compile_service` accepts an acquired OpenRPC service, explicit per-method
`MethodContext` values, and admitted `Activation` values. Arbitrary operation
names are supported; an absent/empty context is an error. An activation retains
its acquired root, capability declarations, and acquired sources. Root matching
uses `AcquiredDocument::same_resource`, not a filename or inferred type name.
`generate_profile` acquires advertised capabilities/services relative to the
profile through the commit-1 boundary. `generate_directory` discovers canonical
`schemas/{vertical,common}` source declarations and
`services/{vertical,common}/mcp.openrpc.json`.

```sh
ucp-schema generate-mcp --profile profile.json --omit-meta -o tools.json
ucp-schema generate-mcp --schema-dir /path/to/spec/source --vertical shopping \
  --schema-local-base /path/to/spec/source --schema-remote-base https://ucp.dev/ \
  --include-output-schemas --no-compact -o tools.json
```

The modes are mutually exclusive. Directory selectors `--capability` and
`--extension` use exact declared names. Directory identity comes from source
`name`; extension ancestry comes from capability-named `$defs` entries other
than the source's own name. This is an explicit source-declaration convention,
not namespace authority evidence. Unversioned directory declarations use an
empty version, not an invented negotiated version. Runtime version checks may
reject them. Default directory discovery excludes extensions without an active
root path; explicitly selected orphan extensions and profile orphans fail.
Every admitted activation goes through the runtime composer, including active
alternative ancestry and version checks, even if no argument references it.

`ucp_method_context` is an explicit naming adapter: create/update/complete/cancel,
search/lookup, `ask_business`, `get_product`, and known read methods
(get checkout/cart/order/booking session). Unknown methods require API context,
never silently become read. Capability container fragments must match the
explicit operation and direction; conflicts are errors. Non-conventional
capability fragments are currently unsupported. This restriction does not
apply to OpenRPC component pointers, whose decoding remains in the shared binder.

The adapter registers components, selected params, and selected results as
explicit schema regions. Multiple disjoint regions of one owned container can
now share a retrieval URI. The closed registry indexes their original pointers
and adds standard-vocabulary discovery copies for IDs/anchors. Both copies have
the same private owned coordinate; neither is emitted. Unregistered container
fields remain non-schema targets. Distinct-source identity conflicts and
registration overlap remain errors. This corrects the previous single-region
container limitation; the initial shopping run failed with duplicate OpenRPC
retrieval identity before this change.

Reachability is computed through that binder before adaptation. Unused
components do not cause retrieval. Capability refs become exact runtime
compose → resolve → select → link bodies; auxiliary refs use contained bundling
and retain fragment lookup through the same linker. Auxiliary sources are cached
by canonical acquired resource, separately from fragment selection. Each final
argument/result graph uses the same linker; inline declarations, ref siblings,
recursive roots, descriptions, and evaluation scopes are not flattened or
subtracted. `--omit-meta` removes the transport argument, not a body field.
The synthetic argument root is an open object: the adapter does not invent
`additionalProperties:false` absent a transport closure contract. Nested source
closures remain exact. Output roots require a
conservative object-only proof: an existing object type, an object-only reference
or intersection conjunct, or all branches of a union. Cycles alone do not prove
object semantics. Only after proof is `type:object` made explicit. Untyped or
nonobject unions receive a diagnostic rather than narrowing.
`--no-compact` disables optional compaction; otherwise only commit 2's two
proven rules are used.

### Evidence and remaining gaps

The focused tests are `compiler_mcp_test`, `compiler_mcp_boundary_test`, and
`compiler_mcp_alias_test`. They cover paired profile/directory output, raw/compact
runtime verdicts with format assertions, required negotiated fields, annotation
interaction, integer bounds, date/pattern, contains, nested closure, relative CLI
paths in a child process, escaped/deep/encoded component pointers versus literal
slash keys, inline declarations, recursion, output ref siblings, explicit custom
contexts, nonobject-output rejection, same-basename auxiliary resources,
absolute/relative aliases, multi-fragment resource collisions, unknown selectors,
and direct/transitive denied local escapes. The offline MCP oracle panics on
retrieval. Existing linker/operation boundary tests remain authoritative for
mapped aliases, URL-origin authority, symlinks and ancestry/version cases.

Bounded #116 reproducer families were inspected from `02107c0` without importing
its implementation: `mcp_guards_fragment_stem_misbinding_output_siblings_and_template_path_traversal`
and `generate_mcp_preserves_component_siblings_recursion_auxiliary_types_and_offline_fallback`.
The new focused tests replay their pointer/stem/sibling/recursion/escape mechanisms;
the historical test files were not compiled wholesale against the replacement API.
No old fallback or layered tool tables are imported.

The opt-in `real_corpus_inputs_outputs_compile_offline` test was executed against
`/Users/igrigorik/cortex/ucp/spec/source` in **release mode**, with `omit_meta:true`
and outputs enabled: shopping **16 tools**, lodging **8**, food **8**, including
three common tools per vertical. All **64 schemas per mode** have explicit object
roots and compile offline with format assertions and a denying retriever. All
**640 paired validator verdicts** agree (ten deterministic scalar/object/array
witnesses per schema). These witnesses are not exhaustive or necessarily positive
for each real schema; the synthetic runtime and compound-rewrite tests explicitly
require positive/negative witnesses and actual shrink.

Final replay (wall elapsed seconds; no build time in individual measurements):

| Vertical | Raw generation | Compact generation | Paired oracle | Schema bytes raw → compact |
| -------- | -------------: | -----------------: | ------------: | -------------------------: |
| shopping |          8.516 |             11.912 |         0.125 |      7,262,980 → 2,475,856 |
| lodging  |          1.192 |              2.766 |         0.049 |      2,752,217 → 1,010,377 |
| food     |          0.896 |              2.167 |         0.039 |        2,122,615 → 894,303 |

Test elapsed **27.68s**, passed, under a 120s command bound (release rebuild
10.50s separately). Total compact JSON schema-body bytes **12,137,812 → 4,380,536**
(**63.9% reduction**); not a 5 KB-all-tools claim. This is one local replay,
not an isolated throughput benchmark or an old-compactor equivalence comparison.

Separate release CLI invocations, `/usr/bin/time -l`, same options/source, writing
JSON to `/tmp`, each bounded to 120s, all exited zero:

| Vertical | Elapsed raw / compact (s) | Peak RSS raw / compact (bytes) | Peak physical footprint raw / compact (bytes) |
| -------- | ------------------------: | -----------------------------: | --------------------------------------------: |
| shopping |            8.988 / 12.002 |      393,756,672 / 355,368,960 |                     192,676,632 / 172,163,816 |
| lodging  |             1.258 / 2.787 |       114,966,528 / 95,485,952 |                       71,205,440 / 63,259,176 |
| food     |             0.946 / 2.309 |        88,866,816 / 75,563,008 |                       49,283,624 / 45,859,344 |

Repeated output variants still occupy separate tool bodies. The following counts
and compact UTF-8 JSON bytes compare that serialized retained footprint with
unique variants; they are **not** Rust heap-allocation measurements. Process
peaks above include acquisition, composition, caches, linking and JSON writing.
No shared cross-tool output table or DTO factoring was added.

| Vertical | Outputs / unique | Raw total / unique bytes | Compact total / unique bytes |
| -------- | ---------------: | -----------------------: | ---------------------------: |
| shopping |           16 / 9 |    6,617,727 / 2,586,539 |          2,230,271 / 948,734 |
| lodging  |            8 / 4 |      2,466,878 / 627,926 |            880,969 / 259,629 |
| food     |            8 / 4 |      1,943,848 / 523,320 |            801,939 / 243,823 |

### Measured compaction cost and unchanged guards

Before optimization, an unoptimized shopping invocation was sampled with macOS
`sample`: 949/3,732 main-thread samples were under compaction and 1,408/3,732
under operation adaptation/building. Compaction repeatedly walked reference-free
subtrees, cloned full trial schemas and serialized both sides for candidate
acceptance. A subsequent sample isolated the inliner's per-definition full-node
reference search (775/1,394 samples under `inline_one`); it now makes one reference
census per pass. Samples diagnose work, not stable CPU percentages.

The two-rule whitelist is unchanged. Sharing computes reference freedom bottom-up
with the shared schema-position table, groups whole exact serializations, and
uses an exact local size bound before moving anything: occurrence savings must
exceed the complete new target/key/pool/comma overhead. Only profitable disjoint
occurrences are replaced; no full-schema trial clone or trial serialization is
needed. Inlining still requires a reference-free target, exactly one reference
use, and a pure reference object. The target bytes move unchanged; deleting the
pure reference plus declaration key (and possibly pool wrapper) strictly shrinks
bytes, so the accepted rewrite moves the target in place. Outer rounds still
relink and require strict total serialized-byte descent; sizes are retained once
per round. No rule precondition, whole-schema semantic fallback, or general
rewrite was introduced. Compound allOf/anyOf/oneOf plus evaluated closure tests
exercise **both** rewrites and assert shrink, verdict agreement and fixed points.

Release compaction adds measured generation time of 3.396s / 1.574s / 1.271s for
the three verticals in the final paired replay. Debug builds remain expensive:
the earlier 120s compact timeout is not reclassified as a pass. Intermediate
debug profiling replays were stopped after sampling; a later debug run measured
shopping raw at 70.414s before being stopped during compaction. No debug compact
completion or hostile-input work bound is claimed. Release results supply the
completed bounded all-32 replay, not a promise about all build profiles.

Subset activations omit a method as a whole when an acquired capability's
exact identity/name is not in the active set. Both parameter and result references
are inspected, even with output emission disabled. Acquisition and fragment
validation precede classification; unknown/denied paths and invalid fragments
remain errors, including on otherwise inactive methods. Equal basenames do not
bind capabilities. A name matching an active declaration at a different acquired
resource is an error. HTTP namespace authority is checked before classification.
Direct references to active extension resources receive an explicit diagnostic:
reference their activation root instead; they are never loaded as plain data.
Auxiliary dependency inspection follows reachable schema references through the
same binder, with cycle detection by acquired identity, logical base and fragment.
It also filters transitive inactive capabilities and diagnoses active extension
references. An active base referenced through an auxiliary schema is explicitly
unsupported rather than silently bundled raw; reference its activation root
directly from the transport. This is inspection/diagnosis, not another rewrite.
Directory root and extension selectors independently restrict their declared
sets. An unrelated active extension contributes only to its own activation.

The per-service build cache is scoped to the immutable acquired activation slice.
Its key includes activation identity (and thus the exact extension set), direction,
operation, strictness, future visibility, and explicit definition selection.
Compositions are cached per activation; exact compiled operation bodies are
reused for repeated bindings. Synthetic tests compare shared-cache results with
isolated builds across operation/options/direction changes. No global or
cross-profile cache, DTO dependency, or new linker is introduced.

Remaining gaps: directory source ancestry is a documented convention, not a
complete declaration parser; non-conventional capability selection fragments
are rejected; exhaustive profile/version/mapped-alias MCP metamorphisms and
independent non-Rust MCP validator replay have not been added. No fresh
independent review was available (no delegation requested). Tool-core, layered
DTOs, and host-portable output profiles remain later work. Root `$ref` alongside
proved `type:object` is deliberately retained as exact JSON Schema.

Trade-off: the design optimizes fail-closed binding, exact runtime semantics and
avoiding repeated builds, at the cost of retaining composed/compiled bodies for
the service's lifetime. Transport/indexing copies and shared-linker work remain.
Choose a bounded/evicting cache only with evidence that retained memory dominates;
choose a richer declaration adapter when directory conventions are insufficient.
No new dependency, network client, hostile-input work budget, or concurrent-
filesystem sandbox is introduced.

Commit 3 checks (no commit created):

- `cargo fmt --all -- --check` and `git diff --check`: passed.
- `cargo test --locked --offline`: **581 passed, two ignored**; the MCP
  real-corpus test was separately executed in release mode as described above.
- `cargo test --locked --offline --no-default-features`: the same four existing
  CLI remote-expectation failures listed earlier; not a full-suite pass.
- The no-default suite rerun with exactly those four `--skip` filters:
  **568 passed, two ignored**.
- Both `cargo clippy --locked --offline --all-targets -- -D warnings` and its
  `--no-default-features` variant: passed.
- Scoped `pre-commit run --files` over all changed/new paths: passed,
  without disabled hooks. Focused MCP suites: **ten passed, one ignored**;
  compactor: **14 passed**.
- Corpus command: `UCP_COMPILER_CORPUS=/Users/igrigorik/cortex/ucp/spec/source
cargo test --locked --offline --release --test compiler_mcp_test real_corpus --
--ignored --nocapture`: **one passed**, 16/8/8 tools, 64 offline schemas per mode.

## Commit 4: sound `ucp-tool-core` advertisement

- `compiler::project_tool_core(&LinkedSchema) -> Result<ToolCoreProjection, LinkError>`
  returns `advertised: Value` and `diagnostics: Vec<ProjectionDiagnostic>`.
  Each diagnostic has `pointer`, `keyword`, and `reason`. Pointers identify the
  linked exact schema; expanded references report their use-site expansion and
  target-local losses. `keyword:"*"` covers **every constraint in that region**,
  not merely its immediate children. Repeated target diagnostics are intentional.
- `compiler::validate_tool_core(&Value) -> Vec<String>` is a positive checker,
  independent of lowering. It checks root object/properties, keyword shapes,
  portable keys, declared required keys, scalar enums, isolated nested unions,
  null-branch ordering, direct escaped local refs, description-only ref siblings,
  acyclicity, 16 ref occurrences and ref-chain depth 2. Empty nested `{}` is valid.
  Draft keyword compilation uses a denying retriever, never network fallback.
- `mcp::project_tool_core_tools(Value) -> Result<Value, LinkError>` accepts exact
  generated tools and returns the opt-in envelope. It relinks each complete schema,
  projects atomically, and pairs exact schemas with advertised JSON pointers.

```sh
ucp-schema generate-mcp --schema-dir "$SOURCE" --vertical shopping \
  --omit-meta --include-output-schemas --tool-profile ucp-tool-core -o tools.json
```

The existing top-level `tools` output is retained. With `--tool-profile
ucp-tool-core` only, `compilationReport` additionally contains `toolProfile`,
`exactValidation`, and `schemas`. Each `schemas` entry names the tool and pairs
its `inputSchema`/optional `outputSchema` with `{exact, advertisedPointer,
diagnostics}`. Exact generation bypasses optional compaction in this mode, so the
report retains the exact pre-projection linked schema. Without the flag, the
exact MCP output and compaction default are unchanged. No version suffix,
profile registry, cross-tool table, report sidecar, or byte-budget clipping exists.
This report **does not install a validator or prove execution safety**: external
exact wire validation is required before side effects.

### Local containment arguments

The target is `Valid(exact) ⊆ Valid(advertised)`, with an object root. These are
acceptance arguments, not evaluated-location or annotation-output equivalence:
all evaluation-sensitive closure/conditional constraints are either retained in
an unchanged local primitive context or explicitly omitted as whole regions.

| Rewrite                        | Local argument and deliberate loss                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| ------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Unsupported validation algebra | Drop the whole `not`, `if`/`then`/`else`, dependencies, `contains`/`minContains`/`maxContains`, pattern/evaluated closure, uniqueness or tuple region. Deletion widens only when surviving siblings keep their application domains (see the scope-dependency table below). Tuple omission also omits local tail `items`; pattern omission also omits local `additionalProperties:false`. Never independently weaken a child under a negative, conditional or counting operator. Unknown annotations are also diagnosed and omitted; custom dialects/vocabularies remain linker errors. |
| Positive union                 | Abstract every branch, preserving their union. Replace `oneOf` with `anyOf` **before** weakening branches: a source-valid exact-one witness can satisfy several weakened branches. Never keep weakened branches under unchanged `oneOf`. Singleton unions unwrap; direct null branches are grouped last in a two-branch nullable union.                                                                                                                                                                                                                                                |
| Positive intersection          | Merge property maps, recursively intersect same-property projections, union required keys, and merge item constraints. Missing required-only properties become `{}`. Conflicting scalar constraints retain one operand, diagnosing the other: the intersection is contained in either operand. Adding property declarations can only widen retained `additionalProperties:false` closure, not narrow it. Schema-valued additional properties are dropped wholesale.                                                                                                                    |
| Union with siblings            | Description-only siblings attach to the isolated union. With an explicit object conjunct, use an object hull. Otherwise retain one whole conjunct and diagnose omission of the other, avoiding distributive expansion. Branch properties are never interpreted as unconditional typed assertions.                                                                                                                                                                                                                                                                                      |
| Root object hull               | First prove the exact root object-only. Hull fields are optional unless required in every branch. Each property's alternatives include `{}` when a branch permits an undeclared arbitrary value; closed branches that prohibit it contribute no alternative. Closure is retained only if every branch is closed. All other branch constraints are diagnosed as region loss.                                                                                                                                                                                                            |
| Conditional field visibility   | Expose branch-only properties as optional top values, retaining descriptions and directly authored nested `properties`/`items` paths with top descendants. These annotation-only shapes accept **every JSON value**, including scalars. Do not attach branch-only type/enum/required/bounds. Thus `mode:"pickup", destinations:42` remains accepted. Conditional refs or other applicator-only descendants are not exhaustively surfaced.                                                                                                                                              |
| Literals                       | Scalar `const` becomes singleton enum, preserving JSON numbers, booleans, null and strings without coercion. Structured enums/consts are diagnosed and dropped wholesale. Root enum constraints are omitted.                                                                                                                                                                                                                                                                                                                                                                           |
| Recursion and limits           | Expand positive references and schema nodes with a depth limit of 12 and a shared 100,000-node visit budget. At exhaustion emit top with a whole-region diagnostic. No truncation occurs under negative/conditional/counting operators: those regions were already dropped. The root object proof separately has depth 128 / 100,000 visits; failure rejects. Syntactic source depth over 128 and nonportable property keys anywhere in the linked graph reject, including conditionals.                                                                                               |

#### Scope-dependency rules for omission

Deletion is **not** deletion of an independent conjunct when a sibling's application
domain changes. These rules run on each source object before intersection/union
lowering, not on a flattened output. No arbitrary single-key deletion is justified
without classifying its scope dependencies here; unknown keywords are assumed
opaque annotations, never custom applicators.

| Omitted region                                                                                                        | Scope dependencies / surviving constraint policy                                                                                                                                                                                                                                                                                  |
| --------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `prefixItems`                                                                                                         | Local `items` applies only after the prefix in the source. Removing the prefix would make retained tail constraints apply to all positions. Omit both, even for Boolean tails, diagnosing each existing keyword. Keep local `minItems`/`maxItems`: array length domains do not change. Do not remove `items` in another conjunct. |
| `patternProperties`                                                                                                   | Local `additionalProperties` excludes pattern matches. Omit local `additionalProperties:false` with the patterns; `true` can stay, schema-valued AP is already omitted wholesale. Keep explicit `properties` and `required`. Do not remove closure in another conjunct.                                                           |
| `contains`, `minContains`, `maxContains`                                                                              | Omit the entire counting region. No weakened child is evaluated under a retained count.                                                                                                                                                                                                                                           |
| `not`, `if`/`then`/`else`, `dependentSchemas`, `dependentRequired`                                                    | Omit whole negative/conditional/dependency assertions. Only annotation-like optional top shapes are exposed. Do not retain typed conditional children as unconditional restrictions.                                                                                                                                              |
| `unevaluatedProperties`, `unevaluatedItems`                                                                           | Omit evaluated-location closure rather than preserving it after changing evaluation effects in any sibling.                                                                                                                                                                                                                       |
| `propertyNames`, `minProperties`/`maxProperties`, uniqueness, structured/root literals, schema-valued AP, annotations | No surviving primitive's application domain depends on these regions. Omit whole regions; preserve scalar literal JSON types via enum conversion.                                                                                                                                                                                 |
| Positive intersections/unions, refs, budget exhaustion                                                                | Use the local rules above before merging. Diagnose omitted conjuncts/hulls/expanded exhausted subtrees as whole source regions; never invent projected keyword coordinates.                                                                                                                                                       |

Meet diagnostics use `keyword:"*"` at the existing source schema scope supplied to
that meet, including recursive child meets. A projected `p/type` or `p/minimum`
is not an origin when the authored constraint lived at `p/allOf/i`. Hull/root
literal losses likewise use whole-region coverage. If the MCP report's relinking
changes coordinates, all its diagnostics explicitly cover the original paired
exact root (pointer `""`, keyword `"*"`); the exact value is not replaced with the
relinked value. This deliberately sacrifices pinpoint attribution, without
claiming that every covered constraint was lost. No provenance framework is added.

The soundness claim assumes static Draft 2020-12 and the linked schema boundary.
Input keyword compilation rejects invalid recognized shapes; this is not a new
full JSON Schema meta-validator or an undeclared custom-applicator interpreter.
The budgets bound the abstraction/proof traversals, **not** linker/indexing,
input validator compilation, preflight breadth, serialization or total process
memory. Unsupported binding, dialect, shape, root proof and identifier failures
never return a successful narrower advertisement.

### Evidence, size and trade-offs

`tests/compiler_tool_core_test.rs` uses 34 bounded fixture copies under
`tests/fixtures/tool-core/`, sourced read-only from #117's profile kit. All 17 core
fixtures (including five local-def fixtures) and three size probes pass the native
checker; all 14 compatibility/hazard fixtures fail it. Negative mutations include
invalid bounds/items/required/description/union/ref shapes, root combinators,
validation siblings, dangling/cyclic/over-budget refs and nonportable keys.
Core fixtures are also projected and their source-valid witnesses replayed.

Hand-derived source-valid witnesses cover negation, exact-one branch overlap
introduced by weakening, conditional pickup with scalar destinations, dependencies,
contains maximum counting, schema-valued additional properties, evaluated closure,
JSON-typed literals, nullable unions, recursive and 20-level trees, and open root
unions. CLI tests verify opt-in behavior, exact pairing and the safety notice.
The corpus test refuses vacuous witness sets, requiring at least one exact-valid
witness for **each** of 32 real tools' input and output schemas:

```sh
UCP_COMPILER_CORPUS="$SOURCE" UCP_TOOL_CORE_EVIDENCE=/tmp/tool-core-evidence \
  cargo test --locked --offline --release --test compiler_tool_core_test all_32 \
  -- --ignored --nocapture
UCP_TOOL_CORE_KIT_SUBMISSION=/tmp/tool-core-submission.json \
  cargo test --locked --offline --test compiler_tool_core_test
python3 -B "$PROFILE_KIT/verify.py" --corpus core --provider anthropic \
  /tmp/tool-core-submission.json
```

One measured release replay (raw generation + projection + validators):

| Vertical | Tools / schemas | Exact-valid implications | Exact → advertised schema bytes | Elapsed |
| -------- | --------------: | -----------------------: | ------------------------------: | ------: |
| shopping |         16 / 32 |                      117 |             7,262,644 → 204,297 |  9.596s |
| lodging  |          8 / 16 |                       48 |             2,752,049 → 110,656 |  1.643s |
| food     |          8 / 16 |                       49 |             2,122,447 → 106,705 |  1.256s |

These are schema-body bytes, **excluding** retained exact schemas and diagnostics
in the report. They are not lossless savings, per-tool 5 KB compliance, peak-memory
measurements or a throughput benchmark. Independent Python `jsonschema==4.26.0`
with a denying registry replayed all **214** positive implications across 64 schemas.
Its environment lacks the optional date-time checker, as documented above. The
unmodified external #117 verifier, scoped to `core`, passed for anthropic, gemini
and openai static routes: **11 ACCEPT_EXACT + 6 ACCEPT_ALLOWED_TRANSFORM** each.
These are offline kit checks, not actual provider calls or harness fidelity claims.
#117 was not modified; its typed conditional Before/After example was not copied.

This approach optimizes inspectable containment, visible fields and explicit exact
pairing. It sacrifices branch precision, conditional typing, deep recursive detail
and ref-reuse size savings. The report deliberately costs more total bytes than
advertisement alone. No SMT solver, witness-selected lowering, dependency or real
commerce/authentication/collector traffic is added. Choose exact MCP when the
consumer faithfully supports it; choose a more precise abstraction only with
additional local proofs and falsification tests. Independent engineering review
remains a caller gate; no delegation was performed.

Coverage gaps: no exhaustive JSON Schema/instance proof, random graph exploration,
full meta-validation, hostile-process memory bound, or real model/provider tests.
Corpus output positives are primarily the common error envelope; many success
branches and deep optional real fields remain unexercised. Native checker and
lowering share Rust JSON/schema libraries, mitigated but not eliminated by the
independent Python replay and #117 kit.

Commit 4 checks (no commit created):

- `cargo test --locked --offline`: **597 passed, three ignored**. The new ignored
  all-32 projection replay was separately run in release mode: **one passed**,
  64 schemas with 214 positive implications. Focused tool-core suite: **six passed,
  one ignored**.
- `cargo clippy --locked --offline --all-targets -- -D warnings` and the same
  command with `--no-default-features`: passed.
- `cargo test --locked --offline --no-default-features --lib --test
compiler_tool_core_test --test compiler_mcp_test --test
compiler_mcp_boundary_test --test compiler_mcp_alias_test`: **246 passed,
  two ignored**. This is targeted evidence, not a no-default full-suite pass.
- Format, diff whitespace and scoped pre-commit checks cover all changed/new paths.
  No hooks are disabled.

### Commit 4 review repair replay

Regression-first commands, before implementation changes:

```sh
cargo test --locked --offline --test compiler_tool_core_test omission_ -- --nocapture
cargo test --locked --offline --test compiler_tool_core_test meet_diagnostic -- --nocapture
```

Both exited **101**: the first had **two containment failures**, rejecting
source-valid `{"v":["a"]}` after dropping the string prefix but retaining integer
tail items, and `{"v":{"x":1}}` after dropping `^x` patterns but retaining local
closure. The second failed on nonexistent `/properties/v/type`, synthesized from
constraints at `/properties/v/allOf/0` and `/properties/v/allOf/1`. All three now
pass, including the second tuple witness `{"v":["a",2]}`. Independent Python
replayed the two actual serialized failures from the pre-fix log, confirming
source=true / advertisement=false for both. Separate tests retain
independent-conjunct items/closure and check output-scoped original exact pairing
when relinking renames a definition pool. The native positive checker is unchanged.

The generated product is **2 prefix states × 3 tail forms (false/true/integer) ×
4 open/closed, pattern/no-pattern property configurations × 3 min/max pairs ×
5 contexts (direct, allOf, anyOf, oneOf, conditional) = 360 variants**. All 348
satisfiable variants have positives: **2,804 source-valid → advertised-valid
implications**. The other 12 require contradictory object bodies (no prefix,
`items:false`, `minItems:1`) without a nullable alternative; they are not credited
as positive coverage. Independent review caught an earlier test classifying eight
nullable variants as contradictory merely because their object branch was; null
witnesses now check the complete schema rather than that branch. Every generated
and corpus diagnostic pointer resolves in its paired exact schema. This checks
coordinate existence; whole-region diagnostics intentionally provide coarser
coverage, not exact attribution or an exhaustive dropped-constraint census.

Corpus replay remains **32 tools / 64 schemas**, all native-conformant and offline
Draft-2020-12 compilable. Nonempty existing checkout fixtures (priced line items,
totals, links) and derived cart counterparts add **nine success implications**;
all nine are asserted exact-valid, not silently candidate-filtered. Catalog and
location outputs retain empty-result success witnesses. Success-covered outputs
improve **11/32 → 20/32**; **12/32 still only exercise error envelopes**. Nonempty
catalog/location, lodging/food checkout and deep optional success fields remain
gaps, not exhaustive coverage claims.

| Vertical | Implications | Success-covered outputs | Exact → advertised bytes | Elapsed |
| -------- | -----------: | ----------------------: | -----------------------: | ------: |
| shopping |          126 |                   14/16 |      7,262,644 → 204,297 |  9.657s |
| lodging  |           48 |                     3/8 |      2,752,049 → 110,656 |  1.706s |
| food     |           49 |                     3/8 |      2,122,447 → 106,705 |  1.268s |

Advertisement bytes are unchanged on this corpus; it did not expose the blockers.
These elapsed times are one release replay, not a throughput comparison. The
existing report retains exact schemas and has additional diagnostic byte cost;
no total-envelope size or memory reduction is claimed.

Independent replay command:

```sh
/tmp/ucp-runtime-boundary-validator/bin/python \
  tests/independent_tool_core_oracle.py /tmp/ucp-tool-core-final.o6J3jn
```

Python `jsonschema==4.26.0`, denying registry, format assertions: **424 schema
pairs, 3,027 positive implications / 6,054 verdicts, 28,130 resolved diagnostic
pointers**, zero failures. Its optional date-time checker remains absent. Native
checker versus the **17 #117 core fixtures** passes; the unchanged external kit's
static core verifier passes **17/17** for each of anthropic, gemini and openai,
with no silent mutation/drop. No actual provider traffic or other-tree source
paths are embedded in shipping tests.

Repair gates: `cargo test --locked --offline`: **603 passed, three ignored**;
focused tool-core **12 passed, one ignored**; separately executed release corpus
**one passed**. Both feature modes of `cargo clippy --locked --offline
--all-targets -- -D warnings` pass. The targeted `--no-default-features --lib
--test compiler_tool_core_test --test compiler_mcp_test --test
compiler_mcp_boundary_test --test compiler_mcp_alias_test` run passes **252 tests,
two ignored**; no no-default full-suite pass is claimed. Format, whitespace and
scoped pre-commit checks pass without disabled hooks.

This repair optimizes a small context-rule proof and auditability, sacrificing
tuple/tail and pattern-closed object precision and precise meet/report origins.
It adds no dependency, retrieval, whitelist entry or execution authority. Choose
a prefix-and-tail union abstraction only if that precision is worth additional
proof/tests; choose provenance tracking only if coarse existing-scope coverage
is insufficient. Existing hostile-input and exhaustive-semantic limits remain.
