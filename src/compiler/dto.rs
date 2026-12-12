//! Explicit third-party DTO view, never an exact graph/certificate input.
use super::{
    layered::{LayeredSchemas, ReuseReceipt},
    source::child_paths,
    LinkError,
};
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::Path};

/// The only DTO rewrite: every anyOf branch accepts all JSON and evaluates no locations.
pub const DTO_NEUTRAL_ANY_OF_RULE: &str = "remove-all-neutral-anyOf-v1";

#[derive(Clone, Debug, serde::Serialize)]
pub struct DtoRemoval {
    pub document: String,
    /// RFC 6901 pointer in the exact emitted document, before adaptation.
    pub pointer: String,
    pub rule: &'static str,
}

#[derive(Debug)]
pub struct DtoSchemas {
    documents: BTreeMap<String, Value>,
    pub receipts: Vec<ReuseReceipt>,
    pub removals: Vec<DtoRemoval>,
}
impl DtoSchemas {
    pub fn documents(&self) -> &BTreeMap<String, Value> {
        &self.documents
    }
    pub fn write(&self, directory: &Path) -> Result<(), LinkError> {
        LayeredSchemas::from_parts(self.documents.clone(), self.receipts.clone()).write_with_report(
            directory,
            json!({
                "view": "dto",
                "rule": DTO_NEUTRAL_ANY_OF_RULE,
                "count": self.removals.len(),
                "removals": self.removals
            }),
        )
    }
}

fn neutral(value: &Value) -> bool {
    value == &Value::Bool(true)
        || value.as_object().is_some_and(|o| {
            o.is_empty()
                || (o.len() == 1
                    && o.get("properties")
                        .is_some_and(|p| p.as_object().is_some_and(|p| p.is_empty())))
        })
}

fn adapt(value: &mut Value, document: &str, pointer: &str, removals: &mut Vec<DtoRemoval>) {
    // Bottom-up so nested neutral unions (`{"anyOf": [{"anyOf": [{}, true]}, {}]}`)
    // collapse idempotently in a single pass.
    for path in child_paths(value) {
        if let Some(child) = value.pointer_mut(&path) {
            adapt(child, document, &format!("{pointer}{path}"), removals);
        }
    }
    let remove = value
        .get("anyOf")
        .and_then(Value::as_array)
        .is_some_and(|branches| !branches.is_empty() && branches.iter().all(neutral));
    if remove {
        if let Some(obj) = value.as_object_mut() {
            obj.remove("anyOf");
            removals.push(DtoRemoval {
                document: document.into(),
                pointer: format!("{pointer}/anyOf"),
                rule: DTO_NEUTRAL_ANY_OF_RULE,
            });
        }
    }
}

/// Copy exact documents and reuse receipts, applying only the syntactic neutral whitelist.
/// No field subtraction, flattening, format removal, or constraint widening.
pub fn dto_view(exact: &LayeredSchemas) -> DtoSchemas {
    let mut documents = exact.documents().clone();
    let mut removals = Vec::new();
    for (path, value) in &mut documents {
        adapt(value, path, "", &mut removals);
    }
    DtoSchemas {
        documents,
        receipts: exact.receipts.clone(),
        removals,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn standalone_and_contextual_effects_and_nonneutral_mutation() {
        for union in [json!([{},true,{"properties":{}}]), json!([{}, {}])] {
            for context in [
                json!({"anyOf":union}),
                json!({"allOf":[{"anyOf":union}],"unevaluatedProperties":false}),
                json!({"allOf":[{"anyOf":union}],"unevaluatedItems":false}),
            ] {
                let mut projected = context.clone();
                let mut changes = Vec::new();
                adapt(&mut projected, "test", "", &mut changes);
                assert_eq!(changes.len(), 1);
                let a = jsonschema::validator_for(&context).unwrap();
                let b = jsonschema::validator_for(&projected).unwrap();
                for instance in [
                    json!(null),
                    json!(1),
                    json!("s"),
                    json!({}),
                    json!({"x":1}),
                    json!([]),
                    json!([1]),
                ] {
                    assert_eq!(
                        a.is_valid(&instance),
                        b.is_valid(&instance),
                        "{context} {instance}"
                    );
                }
            }
        }
        // Nested neutral unions collapse idempotently in a single bottom-up pass.
        let mut nested = json!({"anyOf": [{"anyOf": [{}, true]}, {}]});
        let mut nested_changes = Vec::new();
        adapt(&mut nested, "test", "", &mut nested_changes);
        assert_eq!(nested, json!({}));
        assert_eq!(nested_changes.len(), 2);

        let original = json!({"allOf":[{"anyOf":[{}, {"properties":{"x":true}}]}],"unevaluatedProperties":false});
        let mut projected = original.clone();
        let mut changes = Vec::new();
        adapt(&mut projected, "test", "", &mut changes);
        assert!(changes.is_empty());
        assert_eq!(projected, original);
        assert!(jsonschema::validator_for(&original)
            .unwrap()
            .is_valid(&json!({"x":1})));
        assert!(
            !jsonschema::validator_for(&json!({"allOf":[{}],"unevaluatedProperties":false}))
                .unwrap()
                .is_valid(&json!({"x":1}))
        );
        for branch in [
            json!({"description":"annotation"}),
            json!({"properties":{},"required":[]}),
            json!({"additionalProperties":true}),
            json!({"items":true}),
            json!({"unevaluatedProperties":true}),
        ] {
            let mut v = json!({"anyOf":[true,branch]});
            adapt(&mut v, "test", "", &mut changes);
            assert!(v.get("anyOf").is_some());
        }
        let mut opaque = json!({"const":{"anyOf":[{},true]},"examples":[{"anyOf":[{},{}]}]});
        let before = opaque.clone();
        adapt(&mut opaque, "test", "", &mut changes);
        assert_eq!(opaque, before);
    }
}
