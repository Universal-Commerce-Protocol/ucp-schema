//! Exact OpenRPC transport adaptation. No DTO normalization or schema subtraction.
mod discovery;
pub use crate::compiler::{discover_directory, discover_profile};
pub use discovery::{generate_directory, generate_profile};

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde_json::{json, Value};

use crate::{
    compiler::{
        compact_schema, compile_operation,
        link::{self, ReferenceTarget},
        normalize_uri_key, AcquiredDocument, Acquirer, CompactOptions, EdgeError, LinkError,
        SourceStoreBuilder,
    },
    compose_schema_with_loader, Direction, ResolveOptions,
};

fn error(message: impl std::fmt::Display) -> LinkError {
    crate::compiler::error(message)
}

/// Compatibility re-export; the shared source model belongs to the compiler.
pub use crate::compiler::Activation;

/// Explicit operation context; arbitrary operation names are supported.
#[derive(Clone, Debug)]
pub struct MethodContext {
    pub operation: String,
    pub strict: bool,
    pub include_future: bool,
}

#[derive(Clone, Debug)]
pub struct GenerateMcpOptions {
    pub omit_meta: bool,
    pub include_output_schemas: bool,
    pub compact: bool,
}
impl Default for GenerateMcpOptions {
    fn default() -> Self {
        Self {
            omit_meta: false,
            include_output_schemas: false,
            compact: true,
        }
    }
}

/// Opt-in projection envelope. Each report entry pairs an exact schema with
/// its advertised JSON pointer and local diagnostics. This does not install a
/// runtime validator or authorize executing generated calls.
pub fn project_tool_core_tools(mut exact: Value) -> Result<Value, LinkError> {
    let tools = exact
        .get_mut("tools")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| error("tool-core: tools must be an array"))?;
    let mut report = Vec::new();
    let mut names = BTreeSet::new();
    for (i, tool) in tools.iter_mut().enumerate() {
        let name = tool
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| error("tool-core: tool requires a name"))?;
        if !names.insert(name.to_owned()) || tool.get("inputSchema").is_none() {
            return Err(error(format!(
                "tool-core {name}: duplicate name or missing inputSchema"
            )));
        }
        let mut entry = json!({"tool":name});
        for key in ["inputSchema", "outputSchema"] {
            if let Some(schema) = tool.get(key) {
                let mut store = SourceStoreBuilder::new();
                let source = store.add_document("exact MCP schema", schema.clone());
                store.register_schema(
                    source,
                    "",
                    "https://ucp-schema.invalid/exact-tool/root.json",
                );
                let store = store.build()?;
                let linked = crate::compiler::link(store.select(source, "")?)?;
                let mut projection = crate::compiler::project_tool_core(&linked)?;
                if linked.as_value() != schema {
                    // Relinking may rename pools or relocate source scopes. The
                    // report pairs the original exact value, not that relinked
                    // coordinate space; do not guess a precise correspondence.
                    for diagnostic in &mut projection.diagnostics {
                        diagnostic.pointer.clear();
                        diagnostic.keyword = "*".into();
                        diagnostic.reason = format!(
                            "whole paired exact root coverage (relinked coordinates): {}",
                            diagnostic.reason
                        );
                    }
                }
                entry[key] = json!({
                    "exact":schema,
                    "advertisedPointer":format!("/tools/{i}/{key}"),
                    "diagnostics":projection.diagnostics
                });
                tool[key] = projection.advertised;
            }
        }
        report.push(entry);
    }
    exact["compilationReport"] = json!({
        "toolProfile":"ucp-tool-core",
        "exactValidation":"External exact wire validation required before side effects; advertised acceptance is not execution safety.",
        "schemas":report
    });
    Ok(exact)
}

/// Explicit standard UCP naming adapter. Unknown names never become `read`.
/// Container selection clues are checked independently by the compiler.
pub fn ucp_method_context(name: &str) -> Result<MethodContext, LinkError> {
    let operation = if name == "ask_business" {
        "ask"
    } else if name == "get_product" {
        "get_product"
    } else if matches!(
        name,
        "get_checkout" | "get_cart" | "get_order" | "get_booking" | "get_booking_session"
    ) {
        "read"
    } else {
        let (verb, _) = name
            .split_once('_')
            .ok_or_else(|| error("method requires explicit context"))?;
        if !matches!(
            verb,
            "create" | "update" | "complete" | "cancel" | "search" | "lookup"
        ) {
            return Err(error(format!(
                "unknown UCP method {name}; supply explicit context"
            )));
        }
        verb
    };
    Ok(MethodContext {
        operation: operation.into(),
        strict: false,
        include_future: false,
    })
}

fn escape(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

/// Compile each method's complete argument/result graph with the shared static
/// linker. OpenRPC components are registered as schema regions, never flattened.
/// Capability references bind by canonical acquired identity, not display names.
/// Auxiliary resources are acquired through the service's derived authority.
pub fn compile_service(
    acquirer: &Acquirer,
    service: &AcquiredDocument,
    activations: &[Activation],
    contexts: &BTreeMap<String, MethodContext>,
    options: &GenerateMcpOptions,
) -> Result<Value, LinkError> {
    compile_service_with(
        acquirer,
        service,
        activations,
        |name| {
            contexts
                .get(name)
                .cloned()
                .ok_or_else(|| error(format!("missing operation context for {name}")))
        },
        options,
    )
}

pub(crate) fn compile_service_with(
    acquirer: &Acquirer,
    service: &AcquiredDocument,
    activations: &[Activation],
    resolve_context: impl FnMut(&str) -> Result<MethodContext, LinkError>,
    options: &GenerateMcpOptions,
) -> Result<Value, LinkError> {
    let mut builds = BuildCache::default();
    compile_service_with_cache(
        acquirer,
        service,
        activations,
        resolve_context,
        options,
        &mut builds,
    )
}

pub(super) fn compile_service_with_cache(
    acquirer: &Acquirer,
    service: &AcquiredDocument,
    activations: &[Activation],
    mut resolve_context: impl FnMut(&str) -> Result<MethodContext, LinkError>,
    options: &GenerateMcpOptions,
    builds: &mut BuildCache,
) -> Result<Value, LinkError> {
    let methods = service.value()["methods"]
        .as_array()
        .ok_or_else(|| error("OpenRPC methods must be an array"))?;
    let mut names = BTreeSet::new();
    let mut tools = Vec::new();
    for (index, method) in methods.iter().enumerate() {
        let name = method["name"]
            .as_str()
            .ok_or_else(|| error("method has no name"))?;
        if !names.insert(name) {
            return Err(error(format!("duplicate method {name}")));
        }
        // Inspect both directions before omitting anything or resolving standard
        // UCP method naming. Inactive is not an error-recovery path: unknown,
        // denied and invalid fragment refs still fail, while inactive capability
        // methods with custom names omit cleanly.
        let components = service
            .value()
            .pointer("/components/schemas")
            .and_then(Value::as_object)
            .map(|m| {
                m.keys()
                    .map(|k| format!("/components/schemas/{}", escape(k)))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let mut regions = components.clone();
        for (p, _) in method["params"]
            .as_array()
            .ok_or_else(|| error("method params must be an array"))?
            .iter()
            .enumerate()
        {
            regions.push(format!("/methods/{index}/params/{p}/schema"));
        }
        regions.push(format!("/methods/{index}/result/schema"));
        let mut inactive = false;
        for (_, reference) in reachable_entries(
            service.value(),
            service.logical_uri(),
            &regions,
            components.len(),
        )? {
            if let Some(ReferenceTarget::MissingExternal(reference)) = reference {
                inactive |= inspect_top_reference(acquirer, service, &reference, activations)?;
            }
        }
        if inactive {
            continue;
        }
        let context = resolve_context(name)?;
        if context.operation.is_empty() {
            return Err(error("empty operation context"));
        }
        let mut tool = json!({"name": name});
        if let Some(description) = method.get("description").or_else(|| method.get("summary")) {
            tool["description"] = description.clone();
        }
        for direction in [Direction::Request, Direction::Response] {
            if direction == Direction::Response && !options.include_output_schemas {
                continue;
            }
            let mut document = service.value().clone();
            let mut builder = SourceStoreBuilder::new();
            let components = document
                .pointer("/components/schemas")
                .and_then(Value::as_object)
                .map(|m| m.keys().cloned().collect::<Vec<_>>())
                .unwrap_or_default();
            // Rewrite only schema positions. Opaque annotation/instance data stays untouched.
            let mut regions = components
                .iter()
                .map(|k| format!("/components/schemas/{}", escape(k)))
                .collect::<Vec<_>>();
            let params = method["params"]
                .as_array()
                .ok_or_else(|| error("method params must be an array"))?;
            if direction == Direction::Request {
                for (p, param) in params.iter().enumerate() {
                    if options.omit_meta && param["name"] == "meta" {
                        continue;
                    }
                    regions.push(format!("/methods/{index}/params/{p}/schema"));
                }
            } else {
                regions.push(format!("/methods/{index}/result/schema"));
            }
            let reachable =
                reachable_entries(&document, service.logical_uri(), &regions, components.len())?;
            // Resolved auxiliary bodies are scoped to this method/context and
            // direction (operation, strictness, future visibility included).
            // Within that scope, identity includes physical source, logical
            // resolution base and selection fragment, never physical source alone.
            let mut external = BTreeMap::new();
            let mut external_documents = Vec::new();
            for (pointer, reference) in reachable {
                // Classification comes from the shared binder. Owned URI-spelled
                // references stay owned through adaptation, just like fragments.
                let Some(ReferenceTarget::MissingExternal(reference)) = reference else {
                    continue;
                };
                let schema = document
                    .pointer_mut(&pointer)
                    .ok_or_else(|| error(format!("missing schema {pointer}")))?;
                adapt_schema(
                    schema,
                    &reference,
                    acquirer,
                    service,
                    activations,
                    &context,
                    direction,
                    &mut builder,
                    &mut external,
                    &mut external_documents,
                    builds,
                )?;
            }
            let transport = builder.add_document(service.logical_uri(), document);
            for pointer in regions {
                builder.register_schema(transport, pointer, service.logical_uri());
            }
            let root = if direction == Direction::Request {
                let mut properties = serde_json::Map::new();
                let mut required = Vec::new();
                for (p, param) in params.iter().enumerate() {
                    let key = param["name"]
                        .as_str()
                        .ok_or_else(|| error("parameter has no name"))?;
                    if options.omit_meta && key == "meta" {
                        continue;
                    }
                    if properties.contains_key(key) {
                        return Err(error("duplicate parameter name"));
                    }
                    properties.insert(key.into(), json!({"$ref": format!("{}#/methods/{index}/params/{p}/schema", service.logical_uri())}));
                    if param["required"] == true {
                        required.push(key);
                    }
                }
                json!({"type":"object", "properties": properties, "required": required})
            } else {
                json!({"$ref": format!("{}#/methods/{index}/result/schema", service.logical_uri())})
            };
            let root_id = builder.add_document("MCP envelope", root);
            builder.register_schema(
                root_id,
                "",
                "https://ucp-schema.invalid/mcp-envelope/root.json",
            );
            let store = builder.build()?;
            let linked = link::link(store.select(root_id, "")?)?;
            let mut value = if options.compact {
                compact_schema(&linked, CompactOptions::default())?.schema
            } else {
                linked.into_value()
            };
            if direction == Direction::Response {
                if !type_admits_object(&value) || !object_only(&value, &value, &mut BTreeSet::new())
                {
                    return Err(error(format!(
                        "{name}: output root object semantics cannot be established"
                    )));
                }
                value
                    .as_object_mut()
                    .ok_or_else(|| error("output root is not a schema object"))?
                    .insert("type".into(), json!("object"));
            }
            tool[if direction == Direction::Request {
                "inputSchema"
            } else {
                "outputSchema"
            }] = value;
        }
        tools.push(tool);
    }
    Ok(json!({"tools":tools}))
}

type BuildKey = (usize, bool, String, bool, bool, Option<String>);
#[derive(Default)]
pub(super) struct BuildCache {
    operations: BTreeMap<BuildKey, Value>,
    pub(super) compositions: BTreeMap<usize, Value>,
}

pub(super) fn compose_activation(
    acquirer: &Acquirer,
    activation: &Activation,
) -> Result<Value, LinkError> {
    compose_schema_with_loader(activation.capabilities(), |source| {
        activation
            .sources()
            .get(source)
            .ok_or_else(|| crate::ComposeError::SchemaFetch {
                url: source.into(),
                message: "activation source not acquired".into(),
            })
            .and_then(|doc| {
                acquirer
                    .bundle(doc)
                    .map_err(|e| crate::ComposeError::SchemaFetch {
                        url: source.into(),
                        message: e.to_string(),
                    })
            })
    })
    .map_err(error)
}

#[derive(Default)]
struct AuxiliaryInspect {
    seen: Vec<(AcquiredDocument, String)>,
    standalone_uris: HashSet<String>,
    embedded: HashMap<String, (AcquiredDocument, String)>,
    deferred: Vec<(String, LinkError)>,
}

fn inspect_top_reference(
    acquirer: &Acquirer,
    service: &AcquiredDocument,
    reference: &str,
    activations: &[Activation],
) -> Result<bool, LinkError> {
    let (target, fragment) = acquirer.acquire_schema_reference(service, reference)?;
    let pointer = resolve_fragment_pointer(&target, &fragment)?;
    let inactive = capability_status(&target, activations)?;
    let active = activations
        .iter()
        .any(|a| a.root().same_bundle_node(&target));
    if inactive || active {
        return Ok(inactive);
    }
    let mut state = AuxiliaryInspect::default();
    let mut inactive =
        inspect_auxiliary_node(acquirer, &target, &pointer, activations, &mut state)?;
    while !state.deferred.is_empty() {
        let batch = std::mem::take(&mut state.deferred);
        let mut unresolved = Vec::new();
        let mut progressed = false;
        for (missing_ref, err) in batch {
            let (missing_base, _) = missing_ref
                .split_once('#')
                .unwrap_or((missing_ref.as_str(), ""));
            let missing_norm = normalize_uri_key(missing_base)?;
            if state.standalone_uris.contains(missing_base)
                || state.standalone_uris.contains(&missing_norm)
            {
                return Err(err);
            }
            let Some((owner_doc, declared_uri)) = state
                .embedded
                .get(missing_base)
                .or_else(|| state.embedded.get(&missing_norm))
                .cloned()
            else {
                unresolved.push((missing_ref, err));
                continue;
            };
            progressed = true;
            let pointer =
                resolve_embedded_pointer(&owner_doc, missing_base, &declared_uri, &missing_ref)?;
            inactive |=
                inspect_auxiliary_node(acquirer, &owner_doc, &pointer, activations, &mut state)?;
        }
        if !progressed {
            return Err(unresolved
                .into_iter()
                .next()
                .expect("non-empty batch without progress")
                .1);
        }
        unresolved.extend(std::mem::take(&mut state.deferred));
        state.deferred = unresolved;
    }
    Ok(inactive)
}

fn inspect_auxiliary_node(
    acquirer: &Acquirer,
    target: &AcquiredDocument,
    pointer: &str,
    activations: &[Activation],
    state: &mut AuxiliaryInspect,
) -> Result<bool, LinkError> {
    let inactive = capability_status(target, activations)?;
    let active = activations
        .iter()
        .any(|a| a.root().same_bundle_node(target));
    if active {
        return Err(error(
            "capability reference through auxiliary schema is unsupported; reference its activation root directly",
        ));
    }
    if inactive {
        return Ok(true);
    }
    register_auxiliary_identities(target, state)?;
    if state
        .seen
        .iter()
        .any(|(d, p)| d.same_resolution(target) && p == pointer)
    {
        return Ok(false);
    }
    state.seen.push((target.clone(), pointer.to_owned()));
    let mut any_inactive = false;
    for (_, reference) in reachable_entries_from(
        target.value(),
        target.logical_uri(),
        &[String::new()],
        0,
        Some(pointer),
    )? {
        if let Some(ReferenceTarget::MissingExternal(reference)) = reference {
            match acquirer.acquire_auxiliary_edge(target, &reference) {
                Ok((child, child_frag)) => {
                    let child_pointer = resolve_fragment_pointer(&child, &child_frag)?;
                    any_inactive |= inspect_auxiliary_node(
                        acquirer,
                        &child,
                        &child_pointer,
                        activations,
                        state,
                    )?;
                }
                Err(EdgeError::Terminal(e)) => return Err(e),
                Err(EdgeError::MissingResource(e)) => state.deferred.push((reference, e)),
            }
        }
    }
    Ok(any_inactive)
}

fn register_auxiliary_identities(
    doc: &AcquiredDocument,
    state: &mut AuxiliaryInspect,
) -> Result<(), LinkError> {
    state.standalone_uris.insert(doc.logical_uri().to_owned());
    state.standalone_uris.insert(doc.effective_id().to_owned());
    let mut builder = SourceStoreBuilder::new().with_carriers();
    let id = builder.add_document(doc.logical_uri(), doc.value().clone());
    builder.register_schema(id, "", doc.logical_uri());
    let store = builder.build()?;
    for (uri, (_, ptr)) in &store.resources {
        if !ptr.is_empty() {
            let norm = normalize_uri_key(uri)?;
            if let Some((existing, _)) = state.embedded.get(&norm) {
                if !existing.same_resource(doc) {
                    return Err(error(format!(
                        "distinct schema documents claim the same canonical $id {norm}"
                    )));
                }
            } else {
                state.embedded.insert(norm, (doc.clone(), uri.clone()));
            }
            state
                .embedded
                .entry(uri.clone())
                .or_insert_with(|| (doc.clone(), uri.clone()));
        }
    }
    Ok(())
}

fn resolve_embedded_pointer(
    owner: &AcquiredDocument,
    missing_base: &str,
    declared_uri: &str,
    missing_ref: &str,
) -> Result<String, LinkError> {
    let mut builder = SourceStoreBuilder::new().with_carriers();
    let id = builder.add_document(owner.logical_uri(), owner.value().clone());
    builder.register_schema(id, "", owner.logical_uri());
    if missing_base != declared_uri {
        builder.register_alias(missing_base.to_owned(), declared_uri.to_owned());
    }
    let store = builder.build()?;
    crate::compiler::link::bind(&store, |binder| {
        let node = binder.resolve(store.select(id, "")?.node, missing_ref)?;
        Ok(store.nodes[node.0].pointer.clone())
    })
}

fn resolve_fragment_pointer(
    target: &AcquiredDocument,
    fragment: &str,
) -> Result<String, LinkError> {
    if fragment.is_empty() {
        return Ok(String::new());
    }
    let mut builder = SourceStoreBuilder::new();
    let id = builder.add_document(target.logical_uri(), target.value().clone());
    builder.register_schema(id, "", target.logical_uri());
    let store = builder.build()?;
    crate::compiler::link::bind(&store, |binder| {
        let node = binder.resolve(store.select(id, "")?.node, &format!("#{fragment}"))?;
        Ok(store.nodes[node.0].pointer.clone())
    })
}

// True means a known, acquired capability not declared active. Active names
// with a different resource identity must never borrow another origin's activation.
fn capability_status(
    target: &AcquiredDocument,
    activations: &[Activation],
) -> Result<bool, LinkError> {
    if let Some(name) = target.value().get("name").and_then(Value::as_str) {
        // Match runtime authority policy: local files have no origin grant.
        if crate::is_url(target.logical_uri()) {
            crate::validate_binding(name, target.logical_uri()).map_err(error)?;
        }
    }
    if activations
        .iter()
        .any(|a| a.root().same_bundle_node(target))
    {
        return Ok(false);
    }
    if activations.iter().any(|a| {
        a.capabilities().iter().any(|c| {
            a.sources()
                .get(&c.schema_url)
                .is_some_and(|d| d.same_bundle_node(target))
        })
    }) {
        return Err(error(
            "direct reference to active extension is unsupported; reference its activation root",
        ));
    }
    if let Some(name) = target.value().get("name").and_then(Value::as_str) {
        if activations
            .iter()
            .any(|a| a.capabilities().iter().any(|c| c.name == name))
        {
            return Err(error(
                "capability name matches active declaration but acquired resource identity differs",
            ));
        }
        return Ok(true);
    }
    if activations
        .iter()
        .any(|a| a.sources().values().any(|d| d.same_resource(target)))
    {
        return Err(error("known capability is not an admitted activation root"));
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
fn adapt_schema(
    schema: &mut Value,
    reference: &str,
    acquirer: &Acquirer,
    service: &AcquiredDocument,
    activations: &[Activation],
    context: &MethodContext,
    direction: Direction,
    builder: &mut SourceStoreBuilder,
    external: &mut BTreeMap<String, String>,
    documents: &mut Vec<AcquiredDocument>,
    builds: &mut BuildCache,
) -> Result<(), LinkError> {
    let (target, fragment) = acquirer.acquire_schema_reference(service, reference)?;
    let coordinate = if let Some(index) = documents.iter().position(|d| d.same_resolution(&target))
    {
        index
    } else {
        documents.push(target.clone());
        documents.len() - 1
    };
    let key = format!("{coordinate}#{fragment}");
    let uri = if let Some(uri) = external.get(&key) {
        uri.clone()
    } else {
        let uri = format!(
            "https://ucp-schema.invalid/mcp-external/{}/root.json",
            external.len()
        );
        let matching = activations
            .iter()
            .filter(|a| a.root().same_bundle_node(&target))
            .collect::<Vec<_>>();
        if matching.len() > 1 {
            return Err(error("ambiguous capability activation"));
        }
        let value = if let Some(activation) = matching.first() {
            let mut opts = ResolveOptions::new(direction, &context.operation)
                .strict(context.strict)
                .include_future(context.include_future);
            if !fragment.is_empty() {
                // Standard container adapter deliberately admits only operation/direction entries.
                let suffix = match direction {
                    Direction::Request => "_request",
                    Direction::Response => "_response",
                };
                let entry = fragment.strip_prefix("/$defs/").and_then(|s| s.strip_suffix(suffix)).ok_or_else(|| error("unsupported capability selection; expected /$defs/{operation}_{direction}"))?;
                if entry != context.operation {
                    return Err(error(format!(
                        "conflicting operation clue {fragment} versus {}",
                        context.operation
                    )));
                }
                opts.def_name = Some(format!("{entry}{suffix}"));
            }
            let activation_index = activations
                .iter()
                .position(|a| std::ptr::eq(a, *activation))
                .unwrap();
            let key = (
                activation_index,
                direction == Direction::Request,
                context.operation.clone(),
                context.strict,
                context.include_future,
                opts.def_name.clone(),
            );
            if let Some(value) = builds.operations.get(&key) {
                let id = builder.add_document(target.logical_uri(), value.clone());
                builder.register_schema(id, "", &uri);
                external.insert(format!("{coordinate}#{fragment}"), uri.clone());
                schema["$ref"] = json!(uri);
                return Ok(());
            }
            if let std::collections::btree_map::Entry::Vacant(entry) =
                builds.compositions.entry(activation_index)
            {
                entry.insert(compose_activation(acquirer, activation)?);
            }
            let composed = &builds.compositions[&activation_index];
            let value = compile_operation(&context.operation, composed, &opts)?
                .schema()
                .as_value()
                .clone();
            builds.operations.insert(key, value.clone());
            value
        } else {
            if target.value().get("name").and_then(Value::as_str).is_some()
                || activations
                    .iter()
                    .any(|a| a.sources().values().any(|d| d.same_resource(&target)))
            {
                return Err(error("known capability is not an admitted activation root"));
            }
            let bundled = acquirer.bundle_selection(&target, &fragment)?;
            let opts = ResolveOptions::new(direction, &context.operation)
                .strict(context.strict)
                .include_future(context.include_future);
            // Auxiliary schemas need the same annotation interpretation
            // as operation bodies, without capability/container selection.
            crate::resolve(&bundled, &opts).map_err(error)?
        };
        let id = builder.add_document(target.logical_uri(), value);
        builder.register_schema(id, "", &uri);
        external.insert(key, uri.clone());
        uri
    };
    schema["$ref"] = json!(uri);
    Ok(())
}

fn reachable_entries(
    document: &Value,
    uri: &str,
    regions: &[String],
    start: usize,
) -> Result<Vec<(String, Option<ReferenceTarget>)>, LinkError> {
    reachable_entries_from(document, uri, regions, start, None)
}

fn reachable_entries_from(
    document: &Value,
    uri: &str,
    regions: &[String],
    start: usize,
    entry_pointer: Option<&str>,
) -> Result<Vec<(String, Option<ReferenceTarget>)>, LinkError> {
    use crate::compiler::{link::bind, source::NodeId};
    let mut builder = if entry_pointer.is_some() {
        SourceStoreBuilder::new().with_carriers()
    } else {
        SourceStoreBuilder::new()
    };
    let source = builder.add_document(uri, document.clone());
    for pointer in regions {
        builder.register_schema(source, pointer, uri);
    }
    let store = builder.build()?;
    bind(&store, |binder| {
        let mut pending = if let Some(pointer) = entry_pointer {
            vec![store.select(source, pointer)?.node]
        } else {
            regions[start..]
                .iter()
                .map(|p| store.select(source, p).map(|e| e.node))
                .collect::<Result<Vec<_>, _>>()?
        };
        let mut seen = BTreeSet::new();
        let mut output = Vec::new();
        while let Some(node) = pending.pop() {
            let NodeId(index) = node;
            if !seen.insert(index) {
                continue;
            }
            binder.check(node)?;
            let value = store.value(node);
            let mut external = None;
            if let Some(reference) = value.get("$ref").and_then(Value::as_str) {
                let target = binder.classify(node, reference)?;
                if let ReferenceTarget::Owned(target) = &target {
                    pending.push(*target);
                }
                external = Some(target);
            }
            output.push((store.nodes[index].pointer.clone(), external));
            for child in store.children(value) {
                if child.starts_with("/$defs/") || child.starts_with("/definitions/") {
                    continue;
                }
                pending.push(store.coordinate(node, &child)?);
            }
        }
        Ok(output)
    })
}

fn type_admits_object(schema: &Value) -> bool {
    match schema.get("type") {
        None => true,
        Some(Value::String(s)) => s == "object",
        Some(Value::Array(items)) => {
            items.iter().all(Value::is_string) && items.iter().any(|v| v.as_str() == Some("object"))
        }
        Some(_) => false,
    }
}

// Conservative sufficient proof: intersections need one object-only conjunct;
// unions need every branch object-only. Nodes whose own `type` excludes
// `"object"` cannot establish object output semantics.
fn object_only(schema: &Value, root: &Value, visiting: &mut BTreeSet<String>) -> bool {
    if !type_admits_object(schema) {
        return false;
    }
    if schema.get("type") == Some(&json!("object")) {
        return true;
    }
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        if let Some(pointer) = reference.strip_prefix('#') {
            if visiting.insert(pointer.into()) {
                let proved = root
                    .pointer(pointer)
                    .is_some_and(|s| object_only(s, root, visiting));
                visiting.remove(pointer);
                if proved {
                    return true;
                }
            }
        }
    }
    if schema
        .get("allOf")
        .and_then(Value::as_array)
        .is_some_and(|a| a.iter().any(|s| object_only(s, root, visiting)))
    {
        return true;
    }
    ["anyOf", "oneOf"].iter().any(|k| {
        schema
            .get(k)
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty() && a.iter().all(|s| object_only(s, root, visiting)))
    })
}
