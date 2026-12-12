//! Explicit, context-bound independent validation; NOT universal separability.
//!
//! L0 is the complete resolved base and Li the complete resolved singleton
//! activation (base + extension i). No fields are subtracted. Each requested
//! ordered activation is composed by the runtime on cached acquired sources,
//! then compared with allOf(L0, requested Li). Only pure allOf association,
//! permutation and identical-conjunct deduplication are admitted. In particular,
//! properties/required are never merged and unions never imply fields.
//!
//! This deliberately incomplete positive acyclic domain trades coverage for an
//! inspectable equality proof. Rejected contexts can use `compile_activation`.
//! Certification costs one runtime compilation per request, not 2^N. Snapshots
//! retain complete raw acquired sources (including dependencies and physical /
//! logical resolution context), plus bundled compilation inputs, not hashes. A frozen Acquirer intentionally does not observe disk edits; use a
//! fresh acquisition context to check newly read sources. Validation of a held
//! certificate performs no acquisition or I/O.
use super::Activation;
use super::{
    error,
    link::{bind, Binder},
    source::NodeId,
    AcquiredDocument, Acquirer, ExactOperation, LinkError, LinkedSchema, SourceStoreBuilder,
};
use crate::{compose_schema_with_loader, Capability, ResolveOptions};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// An opaque proof for exactly one ordered capability/version/source context.
/// There is no public constructor, mutable schema, or caller-set certified flag.
/// All validators enforce format assertions with a deny-all retriever.
pub struct IndependentValidationCertificate {
    capabilities: Vec<Capability>,
    options: ResolveOptions,
    layers: Vec<LinkedSchema>,
    validators: Vec<jsonschema::Validator>,
}
impl IndependentValidationCertificate {
    pub fn capabilities(&self) -> &[Capability] {
        &self.capabilities
    }
    pub fn options(&self) -> &ResolveOptions {
        &self.options
    }
    /// Complete schemas in validation order: B, then requested singletons.
    pub fn layers(&self) -> &[LinkedSchema] {
        &self.layers
    }
    /// Conjunction of the fixed complete layers, justified by this handle only.
    pub fn validate(&self, payload: &Value) -> Result<(), LinkError> {
        for validator in &self.validators {
            if let Some(e) = validator.iter_errors(payload).next() {
                return Err(error(format!("independent validation: {e}")));
            }
        }
        Ok(())
    }
}

struct Snapshot {
    root: AcquiredDocument,
    capabilities: Vec<Capability>,
    sources: BTreeMap<String, (AcquiredDocument, Value)>,
    receipts: BTreeMap<String, super::acquire::SourceReceipt>,
}
impl Snapshot {
    fn capture(acquirer: &Acquirer, activation: &Activation) -> Result<Self, LinkError> {
        let mut sources = BTreeMap::new();
        let mut receipts = BTreeMap::new();
        for (url, doc) in activation.sources() {
            let (bundled, receipt) = acquirer.bundle_snapshot(doc)?;
            sources.insert(url.clone(), (doc.clone(), bundled));
            receipts.insert(url.clone(), receipt);
        }
        Ok(Self {
            root: activation.root().clone(),
            capabilities: activation.capabilities().to_vec(),
            sources,
            receipts,
        })
    }
    fn agrees(&self, other: &Self) -> bool {
        same_document(&self.root, &other.root)
            && same_capabilities(&self.capabilities, &other.capabilities)
            && self.receipts.len() == other.receipts.len()
            && self
                .receipts
                .iter()
                .all(|(url, receipt)| other.receipts.get(url).is_some_and(|r| receipt.agrees(r)))
            && self.sources.len() == other.sources.len()
            && self.sources.iter().all(|(url, (doc, bundled))| {
                other
                    .sources
                    .get(url)
                    .is_some_and(|(d, b)| same_document(doc, d) && bundled == b)
            })
    }
    fn compile(
        &self,
        base_name: &str,
        capabilities: &[Capability],
        options: &ResolveOptions,
    ) -> Result<ExactOperation, LinkError> {
        let composed = compose_schema_with_loader(capabilities, |url| {
            self.sources
                .get(url)
                .map(|(_, b)| b.clone())
                .ok_or_else(|| crate::ComposeError::SchemaFetch {
                    url: url.into(),
                    message: "source outside frozen snapshot".into(),
                })
        })
        .map_err(error)?;
        super::compile_operation(base_name, &composed, options)
    }
}
fn same_document(a: &AcquiredDocument, b: &AcquiredDocument) -> bool {
    a.same_resolution(b) && a.value() == b.value()
}
fn same_capabilities(a: &[Capability], b: &[Capability]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| {
            a.name == b.name
                && a.version == b.version
                && a.schema_url == b.schema_url
                && a.extends == b.extends
        })
}
fn same_options(a: &ResolveOptions, b: &ResolveOptions) -> bool {
    a.direction == b.direction
        && a.operation == b.operation
        && a.strict == b.strict
        && a.include_future == b.include_future
        && a.def_name == b.def_name
}

/// Fixed 1+N complete layers for one source universe and one EXACT option set.
/// Preparing layers does not certify any subset, even the empty subset.
/// The universe must contain one owned base capability and unique direct
/// single-parent extensions. Indirect ancestry and strict=true are unsupported.
pub struct IndependentLayers {
    snapshot: Snapshot,
    base_index: usize,
    options: ResolveOptions,
    schemas: Vec<LinkedSchema>,
    normals: Vec<BTreeSet<String>>,
    certificates: Vec<IndependentValidationCertificate>,
}
pub fn compile_independent_layers(
    acquirer: &Acquirer,
    activation: &Activation,
    options: &ResolveOptions,
) -> Result<IndependentLayers, LinkError> {
    if options.strict {
        return Err(error(
            "independent certificate domain does not support strict=true",
        ));
    }
    let bases: Vec<usize> = activation
        .capabilities()
        .iter()
        .enumerate()
        .filter(|(_, c)| c.extends.is_none())
        .map(|(i, _)| i)
        .collect();
    if bases.len() != 1 {
        return Err(error(
            "independent layers require exactly one base capability",
        ));
    }
    let base_index = bases[0];
    let base = &activation.capabilities()[base_index];
    if !activation
        .sources()
        .get(&base.schema_url)
        .is_some_and(|d| same_document(d, activation.root()))
    {
        return Err(error(
            "independent layers require an activation root owning the declared base",
        ));
    }
    let mut names = HashSet::new();
    for (i, cap) in activation.capabilities().iter().enumerate() {
        if !names.insert(&cap.name)
            || (i != base_index && cap.extends.as_ref() != Some(&vec![base.name.clone()]))
        {
            return Err(error(
                "independent domain rejects duplicate, multi-parent or indirect ancestry",
            ));
        }
        if !activation.sources().contains_key(&cap.schema_url) {
            return Err(error("capability source not acquired"));
        }
    }
    let snapshot = Snapshot::capture(acquirer, activation)?;
    let mut schemas = Vec::new();
    let mut normals = Vec::new();
    for i in 0..activation.capabilities().len() {
        let caps = if i == base_index {
            vec![base.clone()]
        } else {
            vec![base.clone(), activation.capabilities()[i].clone()]
        };
        let exact = snapshot.compile(&base.name, &caps, options)?;
        normals.push(normal_form(exact.schema())?);
        schemas.push(exact.schema().clone());
    }
    Ok(IndependentLayers {
        snapshot,
        base_index,
        options: options.clone(),
        schemas,
        normals,
        certificates: Vec::new(),
    })
}
impl IndependentLayers {
    fn context(
        &self,
        acquirer: &Acquirer,
        universe: &Activation,
        capabilities: &[Capability],
        options: &ResolveOptions,
    ) -> Result<Vec<usize>, LinkError> {
        if !same_options(&self.options, options) {
            return Err(error("independent certificate options mismatch"));
        }
        if !self
            .snapshot
            .agrees(&Snapshot::capture(acquirer, universe)?)
        {
            return Err(error(
                "independent certificate source/universe snapshot mismatch",
            ));
        }
        let mut indices = Vec::new();
        for cap in capabilities {
            let i = self
                .snapshot
                .capabilities
                .iter()
                .position(|c| same_capabilities(std::slice::from_ref(c), std::slice::from_ref(cap)))
                .ok_or_else(|| error("unknown capability/version/source context"))?;
            if indices.contains(&i) {
                return Err(error("duplicate requested capability"));
            }
            indices.push(i);
        }
        if indices.first() != Some(&self.base_index) {
            return Err(error("requested activation must be base-first"));
        }
        Ok(indices)
    }
    /// Certify ONLY this caller-requested ordered activation. Reordering is a
    /// distinct request, not an alias. The actual runtime result must equal the
    /// pure-allOf normal form of the selected fixed layers before issuance.
    pub fn certify(
        &mut self,
        acquirer: &Acquirer,
        universe: &Activation,
        capabilities: &[Capability],
        options: &ResolveOptions,
    ) -> Result<&IndependentValidationCertificate, LinkError> {
        let indices = self.context(acquirer, universe, capabilities, options)?;
        if let Some(pos) = self.certificates.iter().position(|c| {
            same_capabilities(&c.capabilities, capabilities) && same_options(&c.options, options)
        }) {
            return Ok(&self.certificates[pos]);
        }
        let base_name = &self.snapshot.capabilities[self.base_index].name;
        let actual = self.snapshot.compile(base_name, capabilities, options)?;
        let actual_normal = normal_form(actual.schema())?;
        let expected: BTreeSet<_> = indices
            .iter()
            .flat_map(|i| self.normals[*i].iter().cloned())
            .collect();
        if actual_normal != expected {
            return Err(error(
                "independent certificate rejected: rooted pure-allOf structure/binding mismatch",
            ));
        }
        let layers: Vec<_> = indices.iter().map(|i| self.schemas[*i].clone()).collect();
        let validators = layers
            .iter()
            .map(|s| {
                jsonschema::options()
                    .with_draft(jsonschema::Draft::Draft202012)
                    .should_validate_formats(true)
                    .with_retriever(Deny)
                    .build(s.as_value())
                    .map_err(error)
            })
            .collect::<Result<_, _>>()?;
        self.certificates.push(IndependentValidationCertificate {
            capabilities: capabilities.to_vec(),
            options: options.clone(),
            layers,
            validators,
        });
        Ok(self.certificates.last().expect("just inserted"))
    }
    /// Exact-context lookup, NOT implicit certification. Unknown subsets,
    /// reordered requests, changed options or newly acquired changed sources fail.
    pub fn certificate_for(
        &self,
        acquirer: &Acquirer,
        universe: &Activation,
        capabilities: &[Capability],
        options: &ResolveOptions,
    ) -> Result<&IndependentValidationCertificate, LinkError> {
        self.context(acquirer, universe, capabilities, options)?;
        self.certificates
            .iter()
            .find(|c| {
                same_capabilities(&c.capabilities, capabilities)
                    && same_options(&c.options, options)
            })
            .ok_or_else(|| error("ordered activation has not been explicitly certified"))
    }
}
struct Deny;
impl jsonschema::Retrieve for Deny {
    fn retrieve(
        &self,
        uri: &jsonschema::Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Err(format!("independent validation is closed; retrieval denied: {uri}").into())
    }
}

// Normal forms are structural atoms with recursively normalized schema children.
// Bound refs are transparent; recursion is rejected rather than coinductively
// compared. Memoization avoids repeatedly expanding shared acyclic subgraphs.
fn normal_form(schema: &LinkedSchema) -> Result<BTreeSet<String>, LinkError> {
    let mut builder = SourceStoreBuilder::new();
    let id = builder.add_document("certificate candidate", schema.as_value().clone());
    builder.register_schema(id, "", "https://ucp-schema.invalid/certificate/root.json");
    let store = builder.build()?;
    bind(&store, |binder| {
        normal(
            binder,
            store.select(id, "")?.node,
            &mut HashSet::new(),
            &mut HashMap::new(),
        )
    })
}
fn storage(key: &str) -> bool {
    matches!(key, "$id" | "$anchor" | "$schema" | "$defs" | "definitions")
}
fn normal(
    binder: &Binder<'_, '_>,
    node: NodeId,
    visiting: &mut HashSet<NodeId>,
    memo: &mut HashMap<NodeId, BTreeSet<String>>,
) -> Result<BTreeSet<String>, LinkError> {
    if let Some(n) = memo.get(&node) {
        return Ok(n.clone());
    }
    if !visiting.insert(node) {
        return Err(error("independent domain rejects recursive graphs"));
    }
    binder.check(node)?;
    let value = binder.store.value(node);
    let obj = value
        .as_object()
        .ok_or_else(|| error("independent domain requires object schemas"))?;
    let semantic: Vec<_> = obj.keys().filter(|k| !storage(k)).collect();
    let result = if let Some(r) = obj.get("$ref") {
        if semantic.len() != 1 {
            return Err(error("independent domain rejects $ref siblings"));
        }
        let target = binder.resolve(node, r.as_str().ok_or_else(|| error("invalid $ref"))?)?;
        normal(binder, target, visiting, memo)?
    } else if let Some(conjuncts) = obj.get("allOf") {
        if semantic.len() != 1 {
            return Err(error("independent domain requires PURE allOf"));
        }
        let conjuncts = conjuncts
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or_else(|| error("invalid allOf"))?;
        let mut result = BTreeSet::new();
        for i in 0..conjuncts.len() {
            result.extend(normal(
                binder,
                binder.store.coordinate(node, &format!("/allOf/{i}"))?,
                visiting,
                memo,
            )?);
        }
        result
    } else {
        let mut atom = BTreeMap::new();
        for key in semantic {
            let v = &obj[key];
            match key.as_str() {
                "properties" => {
                    let props = v.as_object().ok_or_else(|| error("invalid properties"))?;
                    let mut children = BTreeMap::new();
                    for name in props.keys() {
                        let child = binder.store.coordinate(
                            node,
                            &format!("/properties/{}", super::source::escape(name)),
                        )?;
                        children.insert(name, normal(binder, child, visiting, memo)?);
                    }
                    atom.insert(key, json!(children));
                }
                "items" => {
                    let child = binder.store.coordinate(node, "/items")?;
                    atom.insert(key, json!(normal(binder, child, visiting, memo)?));
                }
                "type"
                    if v.as_str().is_some_and(|t| {
                        matches!(
                            t,
                            "object"
                                | "array"
                                | "string"
                                | "integer"
                                | "number"
                                | "boolean"
                                | "null"
                        )
                    }) =>
                {
                    atom.insert(key, v.clone());
                }
                "required" | "minimum" | "maximum" | "exclusiveMinimum" | "exclusiveMaximum"
                | "multipleOf" | "minLength" | "maxLength" | "pattern" | "format" | "title"
                | "description" | "$comment" | "default" | "examples" | "deprecated"
                | "readOnly" | "writeOnly" | "name" => {
                    atom.insert(key, sorted_value(v));
                }
                "const" if !v.is_object() && !v.is_array() => {
                    atom.insert(key, v.clone());
                }
                "enum"
                    if v.as_array()
                        .is_some_and(|a| a.iter().all(|v| !v.is_object() && !v.is_array())) =>
                {
                    atom.insert(key, v.clone());
                }
                _ => {
                    return Err(error(format!(
                        "independent certificate domain rejects keyword {key}"
                    )))
                }
            }
        }
        BTreeSet::from([serde_json::to_string(&atom).map_err(error)?])
    };
    visiting.remove(&node);
    memo.insert(node, result.clone());
    Ok(result)
}
fn sorted_value(v: &Value) -> Value {
    match v {
        Value::Object(o) => json!(o
            .iter()
            .map(|(k, v)| (k, sorted_value(v)))
            .collect::<BTreeMap<_, _>>()),
        Value::Array(a) => Value::Array(a.iter().map(sorted_value).collect()),
        _ => v.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn form(v: Value) -> Result<BTreeSet<String>, LinkError> {
        let exact = super::super::compile_operation(
            "normal-form test",
            &v,
            &ResolveOptions::new(crate::Direction::Request, "complete"),
        )?;
        normal_form(exact.schema())
    }
    #[test]
    fn pure_allof_association_order_and_identical_dedup_only() {
        let a = json!({"type":"object","properties":{"id":{"type":"string"}},"required":["id"]});
        let b =
            json!({"type":"object","properties":{"token":{"type":"string"}},"required":["token"]});
        assert_eq!(
            form(json!({"allOf":[a.clone(),{"allOf":[b.clone(),a.clone()]}]})).unwrap(),
            form(json!({"allOf":[b,a.clone()]})).unwrap()
        );
        assert_eq!(
            form(a.clone()).unwrap(),
            form(json!({"allOf":[a]})).unwrap()
        );
        // Both of these pairs are logically equivalent in the open positive
        // domain, but accepting them would require unauthorized field merging.
        assert_ne!(
            form(json!({"allOf":[{"properties":{"id":{"type":"string"}}},{"properties":{"token":{"type":"string"}}}]})).unwrap(),
            form(json!({"properties":{"id":{"type":"string"},"token":{"type":"string"}}})).unwrap()
        );
        assert_ne!(
            form(json!({"properties":{"nested":{"allOf":[{"required":["country"]},{"required":["note"]}]}}})).unwrap(),
            form(json!({"allOf":[{"properties":{"nested":{"required":["country"]}}},{"properties":{"nested":{"required":["note"]}}}]})).unwrap()
        );
    }
    #[test]
    fn compare_bound_helpers_not_reference_text_or_display_keys() {
        let a = json!({"properties":{"x":{"$ref":"#/$defs/helper"}},"$defs":{"helper":{"type":"string"}}});
        let alpha = json!({"properties":{"x":{"$ref":"#/$defs/renamed"}},"$defs":{"renamed":{"type":"string"}}});
        let changed = json!({"properties":{"x":{"$ref":"#/$defs/helper"}},"$defs":{"helper":{"type":"integer"}}});
        assert_eq!(form(a.clone()).unwrap(), form(alpha).unwrap());
        assert_ne!(form(a).unwrap(), form(changed).unwrap());
    }
}
