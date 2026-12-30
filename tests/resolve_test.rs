//! Integration tests for schema resolution.

use serde_json::{json, Value};
use ucp_schema::{resolve, Direction, ResolveError, ResolveOptions};

// === Visibility Parsing Tests ===

mod visibility_parsing {
    use super::*;

    #[test]
    fn shorthand_string() {
        let schema = json!({
            "type": "object",
            "properties": {
                "status": { "type": "string", "ucp_request": "omit" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        assert!(result["properties"].get("status").is_none());
    }

    #[test]
    fn object_form() {
        let schema = json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "ucp_request": {
                        "create": "omit",
                        "update": "required"
                    }
                }
            }
        });

        // For create: id should be omitted
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();
        assert!(result["properties"].get("id").is_none());

        // For update: id should be required
        let options = ResolveOptions::new(Direction::Request, "update");
        let result = resolve(&schema, &options).unwrap();
        assert!(result["properties"].get("id").is_some());
        assert!(result["required"]
            .as_array()
            .unwrap()
            .contains(&json!("id")));
    }

    #[test]
    fn missing_annotation_defaults_to_include() {
        let schema = json!({
            "type": "object",
            "required": ["name"],
            "properties": {
                "name": { "type": "string" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        // Field should be included, required preserved
        assert!(result["properties"].get("name").is_some());
        assert!(result["required"]
            .as_array()
            .unwrap()
            .contains(&json!("name")));
    }

    #[test]
    fn missing_operation_defaults_to_include() {
        let schema = json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "ucp_request": { "create": "omit" }
                }
            }
        });

        // "read" not in dict, should default to include
        let options = ResolveOptions::new(Direction::Request, "read");
        let result = resolve(&schema, &options).unwrap();
        assert!(result["properties"].get("id").is_some());
    }

    #[test]
    fn both_request_and_response_annotations() {
        let schema = json!({
            "type": "object",
            "properties": {
                "context": {
                    "type": "object",
                    "ucp_request": "optional",
                    "ucp_response": "omit"
                }
            }
        });

        // Request: should be present
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();
        assert!(result["properties"].get("context").is_some());

        // Response: should be omitted
        let options = ResolveOptions::new(Direction::Response, "create");
        let result = resolve(&schema, &options).unwrap();
        assert!(result["properties"].get("context").is_none());
    }
}

// === Error Handling Tests ===

mod error_handling {
    use super::*;

    #[test]
    fn invalid_annotation_type_errors() {
        let schema = json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "ucp_request": 123 }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options);

        assert!(matches!(
            result,
            Err(ResolveError::InvalidAnnotationType { .. })
        ));
    }

    #[test]
    fn unknown_visibility_errors() {
        let schema = json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "ucp_request": "readonly" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options);

        assert!(matches!(
            result,
            Err(ResolveError::UnknownVisibility { value, .. }) if value == "readonly"
        ));
    }

    #[test]
    fn unknown_visibility_in_dict_errors() {
        let schema = json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "ucp_request": { "create": "maybe" }
                }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options);

        assert!(matches!(
            result,
            Err(ResolveError::UnknownVisibility { value, .. }) if value == "maybe"
        ));
    }
}

// === Operation Normalization Tests ===

mod operation_normalization {
    use super::*;

    #[test]
    fn operations_are_case_insensitive() {
        let schema = json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "ucp_request": { "create": "omit" }
                }
            }
        });

        // "Create" should match "create"
        let options = ResolveOptions::new(Direction::Request, "Create");
        let result = resolve(&schema, &options).unwrap();
        assert!(result["properties"].get("id").is_none());

        // "CREATE" should also match
        let options = ResolveOptions::new(Direction::Request, "CREATE");
        let result = resolve(&schema, &options).unwrap();
        assert!(result["properties"].get("id").is_none());
    }
}

// === Transformation Tests ===

mod transformation {
    use super::*;

    #[test]
    fn omit_removes_field_from_properties() {
        let schema = json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "ucp_request": "omit" },
                "name": { "type": "string" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        assert!(result["properties"].get("id").is_none());
        assert!(result["properties"].get("name").is_some());
    }

    #[test]
    fn omit_removes_field_from_required() {
        let schema = json!({
            "type": "object",
            "required": ["id", "name"],
            "properties": {
                "id": { "type": "string", "ucp_request": "omit" },
                "name": { "type": "string" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        let required = result["required"].as_array().unwrap();
        assert!(!required.contains(&json!("id")));
        assert!(required.contains(&json!("name")));
    }

    #[test]
    fn required_adds_to_required_array() {
        let schema = json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "ucp_request": "required" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        let required = result["required"].as_array().unwrap();
        assert!(required.contains(&json!("id")));
    }

    #[test]
    fn optional_removes_from_required_array() {
        let schema = json!({
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": { "type": "string", "ucp_request": "optional" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        let required = result["required"].as_array().unwrap();
        assert!(!required.contains(&json!("id")));
    }

    #[test]
    fn include_preserves_original_state() {
        let schema = json!({
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": { "type": "string" },
                "name": { "type": "string" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        // Both fields present
        assert!(result["properties"].get("id").is_some());
        assert!(result["properties"].get("name").is_some());

        // Required preserved
        let required = result["required"].as_array().unwrap();
        assert!(required.contains(&json!("id")));
        assert!(!required.contains(&json!("name")));
    }

    #[test]
    fn all_fields_omitted_yields_empty_schema() {
        let schema = json!({
            "type": "object",
            "required": ["id"],
            "properties": {
                "id": { "type": "string", "ucp_request": "omit" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        assert_eq!(result["properties"], json!({}));
        assert_eq!(result["required"], json!([]));
    }

    #[test]
    fn instance_data_preserves_annotation_like_field_names() {
        let schema = json!({
            "type": "object",
            "ucp_request": "required",
            "properties": {
                "id": { "type": "string", "ucp_request": "required" }
            },
            "default": { "ucp_request": "business-value" },
            "const": { "ucp_response": "business-value" },
            "examples": [{ "ucp_request": "business-value" }],
            "enum": [{ "ucp_response": "business-value" }]
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        assert!(result.get("ucp_request").is_none());
        assert!(result["properties"]["id"].get("ucp_request").is_none());
        assert_eq!(result["default"]["ucp_request"], json!("business-value"));
        assert_eq!(result["const"]["ucp_response"], json!("business-value"));
        assert_eq!(
            result["examples"][0]["ucp_request"],
            json!("business-value")
        );
        assert_eq!(result["enum"][0]["ucp_response"], json!("business-value"));
    }

    #[test]
    fn annotations_stripped_from_output() {
        let schema = json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "ucp_request": "required",
                    "ucp_response": "omit"
                }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        // All UCP annotations should be stripped
        assert!(result["properties"]["id"].get("ucp_request").is_none());
        assert!(result["properties"]["id"].get("ucp_response").is_none());
    }
}

// === Required Array Tests ===

mod required_array {
    use super::*;

    #[test]
    fn omitted_field_removed_from_required() {
        let schema = json!({
            "type": "object",
            "required": ["id", "name", "email"],
            "properties": {
                "id": { "type": "string", "ucp_request": "omit" },
                "name": { "type": "string" },
                "email": { "type": "string" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        let required = result["required"].as_array().unwrap();
        assert!(!required.contains(&json!("id")));
        assert!(required.contains(&json!("name")));
        assert!(required.contains(&json!("email")));
    }

    #[test]
    fn required_field_added_to_required() {
        let schema = json!({
            "type": "object",
            "required": ["name"],
            "properties": {
                "id": { "type": "string", "ucp_request": "required" },
                "name": { "type": "string" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        let required = result["required"].as_array().unwrap();
        assert!(required.contains(&json!("id")));
        assert!(required.contains(&json!("name")));
    }

    #[test]
    fn unrelated_required_fields_preserved() {
        let schema = json!({
            "type": "object",
            "required": ["name", "email"],
            "properties": {
                "id": { "type": "string", "ucp_request": "omit" },
                "name": { "type": "string" },
                "email": { "type": "string" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        let required = result["required"].as_array().unwrap();
        assert!(required.contains(&json!("name")));
        assert!(required.contains(&json!("email")));
    }
}

// === Recursion Tests (Phase 2) ===

mod recursion {
    use super::*;

    #[test]
    fn nested_properties() {
        let schema = json!({
            "type": "object",
            "properties": {
                "buyer": {
                    "type": "object",
                    "properties": {
                        "email": {
                            "type": "string",
                            "ucp_request": { "create": "required" }
                        },
                        "phone": {
                            "type": "string",
                            "ucp_request": { "create": "omit" }
                        }
                    }
                }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        // Nested email should be present and required
        assert!(result["properties"]["buyer"]["properties"]
            .get("email")
            .is_some());
        let buyer_required = result["properties"]["buyer"]["required"]
            .as_array()
            .unwrap();
        assert!(buyer_required.contains(&json!("email")));

        // Nested phone should be omitted
        assert!(result["properties"]["buyer"]["properties"]
            .get("phone")
            .is_none());
    }

    #[test]
    fn array_items() {
        let schema = json!({
            "type": "object",
            "properties": {
                "line_items": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "sku": { "type": "string", "ucp_request": "required" },
                            "price": { "type": "number", "ucp_request": "omit" }
                        }
                    }
                }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        // sku in items should be present and required
        assert!(result["properties"]["line_items"]["items"]["properties"]
            .get("sku")
            .is_some());

        // price in items should be omitted
        assert!(result["properties"]["line_items"]["items"]["properties"]
            .get("price")
            .is_none());
    }

    #[test]
    fn defs() {
        let schema = json!({
            "type": "object",
            "$defs": {
                "address": {
                    "type": "object",
                    "properties": {
                        "street": { "type": "string" },
                        "internal_id": { "type": "string", "ucp_request": "omit" }
                    }
                }
            },
            "properties": {
                "shipping": { "$ref": "#/$defs/address" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        // $defs should be transformed
        assert!(result["$defs"]["address"]["properties"]
            .get("street")
            .is_some());
        assert!(result["$defs"]["address"]["properties"]
            .get("internal_id")
            .is_none());
    }

    #[test]
    fn deep_nesting_five_levels() {
        let schema = json!({
            "type": "object",
            "properties": {
                "level1": {
                    "type": "object",
                    "properties": {
                        "level2": {
                            "type": "object",
                            "properties": {
                                "level3": {
                                    "type": "object",
                                    "properties": {
                                        "level4": {
                                            "type": "object",
                                            "properties": {
                                                "level5": {
                                                    "type": "string",
                                                    "ucp_request": "omit"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        // Deep nested field should be omitted
        assert!(
            result["properties"]["level1"]["properties"]["level2"]["properties"]["level3"]
                ["properties"]["level4"]["properties"]
                .get("level5")
                .is_none()
        );
    }
}

// === Composition Tests (Phase 2) ===

mod composition {
    use super::*;

    #[test]
    fn allof_transforms_each_branch() {
        let schema = json!({
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "ucp_request": "omit" }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "ucp_request": "required" }
                    }
                }
            ]
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        // First branch: id should be omitted
        assert!(result["allOf"][0]["properties"].get("id").is_none());

        // Second branch: name should be required
        assert!(result["allOf"][1]["properties"].get("name").is_some());
        assert!(result["allOf"][1]["required"]
            .as_array()
            .unwrap()
            .contains(&json!("name")));
    }

    #[test]
    fn allof_tighten_omit_to_required() {
        // Base has omit, extension adds required - should result in required (D2)
        let schema = json!({
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "ucp_request": { "create": "omit" } }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "ucp_request": { "create": "required" } }
                    }
                }
            ]
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        // First branch: id omitted
        assert!(result["allOf"][0]["properties"].get("id").is_none());

        // Second branch: id required - this "tightens" the constraint
        assert!(result["allOf"][1]["properties"].get("id").is_some());
        assert!(result["allOf"][1]["required"]
            .as_array()
            .unwrap()
            .contains(&json!("id")));
    }

    #[test]
    fn allof_loosen_required_to_omit_base_wins() {
        // Base has required, extension has omit - base wins (D2 limitation)
        let schema = json!({
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "ucp_request": { "create": "required" } }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "ucp_request": { "create": "omit" } }
                    }
                }
            ]
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        // First branch: id required (this wins due to JSON Schema allOf semantics)
        assert!(result["allOf"][0]["properties"].get("id").is_some());
        assert!(result["allOf"][0]["required"]
            .as_array()
            .unwrap()
            .contains(&json!("id")));

        // Second branch: id omitted from this branch
        assert!(result["allOf"][1]["properties"].get("id").is_none());

        // Note: JSON Schema validation will require id because allOf is conjunctive
    }

    #[test]
    fn anyof_transforms_each_branch() {
        let schema = json!({
            "anyOf": [
                {
                    "type": "object",
                    "properties": {
                        "card": { "type": "object", "ucp_request": "required" }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "token": { "type": "string", "ucp_request": "required" }
                    }
                }
            ]
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        // Both branches should be transformed
        assert!(result["anyOf"][0]["properties"].get("card").is_some());
        assert!(result["anyOf"][1]["properties"].get("token").is_some());
    }

    #[test]
    fn oneof_transforms_each_branch() {
        let schema = json!({
            "oneOf": [
                {
                    "type": "object",
                    "properties": {
                        "type": { "const": "credit_card" },
                        "number": { "type": "string", "ucp_request": "required" }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "type": { "const": "bank_account" },
                        "routing": { "type": "string", "ucp_request": "required" }
                    }
                }
            ]
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        // Both branches transformed
        assert!(result["oneOf"][0]["properties"].get("number").is_some());
        assert!(result["oneOf"][1]["properties"].get("routing").is_some());
    }
}

// === allOf Annotation Propagation Tests ===

mod allof_propagation {
    use super::*;

    // --- Core propagation ---

    #[test]
    fn extension_annotation_propagates_to_base() {
        // Extension (allOf[1]) annotates "id" as omit; base (allOf[0]) has "id"
        // without annotation. After propagation, base's "id" should be omitted.
        let schema = json!({
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "ucp_response": "omit" }
                    }
                }
            ]
        });
        let options = ResolveOptions::new(Direction::Response, "search");
        let result = resolve(&schema, &options).unwrap();

        // Base branch: id omitted via propagation
        assert!(result["allOf"][0]["properties"].get("id").is_none());
        // Extension branch: id omitted (own annotation)
        assert!(result["allOf"][1]["properties"].get("id").is_none());
    }

    #[test]
    fn per_operation_propagation() {
        // Extension annotates with per-op: search=omit, get_product=required.
        // Base should receive the annotation for each operation.
        let schema = json!({
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "expensive": { "type": "string" }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "expensive": {
                            "type": "string",
                            "ucp_response": { "search": "omit", "get_product": "required" }
                        }
                    }
                }
            ]
        });

        // search: omitted
        let opts = ResolveOptions::new(Direction::Response, "search");
        let result = resolve(&schema, &opts).unwrap();
        assert!(result["allOf"][0]["properties"].get("expensive").is_none());

        // get_product: required
        let opts = ResolveOptions::new(Direction::Response, "get_product");
        let result = resolve(&schema, &opts).unwrap();
        assert!(result["allOf"][0]["properties"].get("expensive").is_some());
        assert!(result["allOf"][0]["required"]
            .as_array()
            .unwrap()
            .contains(&json!("expensive")));
    }

    #[test]
    fn last_writer_wins_across_branches() {
        // Three branches all annotate "status". Last branch's annotation wins.
        // Note: per-branch results can be JSON Schema-contradictory, but this is
        // academic since UCP allOf is always 2-branch (base + extension).
        let schema = json!({
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "status": { "type": "string" }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "status": { "type": "string", "ucp_response": "required" }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "status": { "type": "string", "ucp_response": "omit" }
                    }
                }
            ]
        });
        let opts = ResolveOptions::new(Direction::Response, "search");
        let result = resolve(&schema, &opts).unwrap();

        // Last writer (branch 2) says omit — propagates to branch 0
        assert!(result["allOf"][0]["properties"].get("status").is_none());
    }

    // --- Injection guards ---

    #[test]
    fn own_annotation_not_overwritten() {
        // Base already has its own annotation — propagation should NOT overwrite it.
        let schema = json!({
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "ucp_response": "required" }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "ucp_response": "omit" }
                    }
                }
            ]
        });
        let opts = ResolveOptions::new(Direction::Response, "search");
        let result = resolve(&schema, &opts).unwrap();

        // Base keeps its own "required" annotation
        assert!(result["allOf"][0]["properties"].get("id").is_some());
        assert!(result["allOf"][0]["required"]
            .as_array()
            .unwrap()
            .contains(&json!("id")));
        // Extension omits
        assert!(result["allOf"][1]["properties"].get("id").is_none());
    }

    #[test]
    fn no_annotations_no_propagation() {
        // Neither branch has annotations — nothing to propagate.
        let schema = json!({
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "tag": { "type": "string" }
                    }
                }
            ]
        });
        let opts = ResolveOptions::new(Direction::Response, "search");
        let result = resolve(&schema, &opts).unwrap();

        assert!(result["allOf"][0]["properties"].get("name").is_some());
        assert!(result["allOf"][1]["properties"].get("tag").is_some());
    }

    // --- Monotonicity enforcement ---

    #[test]
    fn monotonicity_required_to_omit_rejected() {
        // Base declares "id" as required. Extension tries to omit it. Should error.
        let schema = json!({
            "allOf": [
                {
                    "type": "object",
                    "required": ["id"],
                    "properties": {
                        "id": { "type": "string" }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "ucp_response": "omit" }
                    }
                }
            ]
        });
        let opts = ResolveOptions::new(Direction::Response, "search");
        let result = resolve(&schema, &opts);
        assert!(matches!(
            result,
            Err(ResolveError::MonotonicityViolation { .. })
        ));
    }

    #[test]
    fn monotonicity_required_to_optional_rejected() {
        let schema = json!({
            "allOf": [
                {
                    "type": "object",
                    "required": ["id"],
                    "properties": {
                        "id": { "type": "string" }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "ucp_response": "optional" }
                    }
                }
            ]
        });
        let opts = ResolveOptions::new(Direction::Response, "search");
        let result = resolve(&schema, &opts);
        assert!(matches!(
            result,
            Err(ResolveError::MonotonicityViolation { .. })
        ));
    }

    #[test]
    fn monotonicity_required_to_required_ok() {
        // Strengthening required → required is a no-op (allowed).
        let schema = json!({
            "allOf": [
                {
                    "type": "object",
                    "required": ["id"],
                    "properties": {
                        "id": { "type": "string" }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "ucp_response": "required" }
                    }
                }
            ]
        });
        let opts = ResolveOptions::new(Direction::Response, "search");
        let result = resolve(&schema, &opts).unwrap();

        assert!(result["allOf"][0]["properties"].get("id").is_some());
        assert!(result["allOf"][0]["required"]
            .as_array()
            .unwrap()
            .contains(&json!("id")));
    }

    #[test]
    fn monotonicity_optional_to_omit_ok() {
        // Narrowing optional → omit is allowed (field not in required).
        let schema = json!({
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "tag": { "type": "string" }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "tag": { "type": "string", "ucp_response": "omit" }
                    }
                }
            ]
        });
        let opts = ResolveOptions::new(Direction::Response, "search");
        let result = resolve(&schema, &opts).unwrap();

        assert!(result["allOf"][0]["properties"].get("tag").is_none());
    }

    #[test]
    fn monotonicity_per_op_some_ok_some_not() {
        // Per-op annotation: search=omit (would violate for required field),
        // get_product=required (fine). Should error because search violates.
        let schema = json!({
            "allOf": [
                {
                    "type": "object",
                    "required": ["id"],
                    "properties": {
                        "id": { "type": "string" }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "id": {
                            "type": "string",
                            "ucp_response": {
                                "search": "omit",
                                "get_product": "required"
                            }
                        }
                    }
                }
            ]
        });

        // search triggers violation
        let opts = ResolveOptions::new(Direction::Response, "search");
        assert!(matches!(
            resolve(&schema, &opts),
            Err(ResolveError::MonotonicityViolation { .. })
        ));

        // get_product is fine
        let opts = ResolveOptions::new(Direction::Response, "get_product");
        assert!(resolve(&schema, &opts).is_ok());
    }

    // --- Type conflict detection ---

    #[test]
    fn type_conflict_detected() {
        let schema = json!({
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "count": { "type": "string" }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "count": { "type": "number" }
                    }
                }
            ]
        });
        let opts = ResolveOptions::new(Direction::Response, "search");
        assert!(matches!(
            resolve(&schema, &opts),
            Err(ResolveError::TypeConflict { .. })
        ));
    }

    #[test]
    fn array_form_types_use_json_schema_intersection_semantics() {
        let resolve_types = |base_type: Value, ext_type: Value| {
            let schema = json!({
                "allOf": [
                    { "properties": { "value": { "type": base_type } } },
                    { "properties": { "value": { "type": ext_type } } }
                ]
            });
            resolve(&schema, &ResolveOptions::new(Direction::Response, "search"))
        };

        assert!(matches!(
            resolve_types(json!(["string", "null"]), json!("number")),
            Err(ResolveError::TypeConflict { .. })
        ));
        assert!(resolve_types(json!(["string", "null"]), json!("string")).is_ok());
        assert!(resolve_types(json!("number"), json!("integer")).is_ok());
    }

    #[test]
    fn same_type_no_conflict() {
        let schema = json!({
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "ucp_response": "omit" }
                    }
                }
            ]
        });
        let opts = ResolveOptions::new(Direction::Response, "search");
        assert!(resolve(&schema, &opts).is_ok());
    }

    #[test]
    fn disjoint_properties_no_conflict() {
        let schema = json!({
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "count": { "type": "number" }
                    }
                }
            ]
        });
        let opts = ResolveOptions::new(Direction::Response, "search");
        assert!(resolve(&schema, &opts).is_ok());
    }

    // --- Edge cases ---

    #[test]
    fn branch_without_properties_is_skipped() {
        // One branch is a $ref or has no properties — should not break propagation.
        let schema = json!({
            "allOf": [
                { "$ref": "#/$defs/base" },
                {
                    "type": "object",
                    "properties": {
                        "extra": { "type": "string", "ucp_response": "omit" }
                    }
                }
            ]
        });
        let opts = ResolveOptions::new(Direction::Response, "search");
        let result = resolve(&schema, &opts).unwrap();

        // $ref branch passes through unchanged
        assert!(result["allOf"][0].get("$ref").is_some());
        // Extension: extra omitted
        assert!(result["allOf"][1]["properties"].get("extra").is_none());
    }

    #[test]
    fn single_branch_allof() {
        // Single-branch allOf — edge case, no propagation needed.
        let schema = json!({
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "ucp_response": "omit" }
                    }
                }
            ]
        });
        let opts = ResolveOptions::new(Direction::Response, "search");
        let result = resolve(&schema, &opts).unwrap();

        assert!(result["allOf"][0]["properties"].get("id").is_none());
    }

    #[test]
    fn non_object_property_in_branch_skipped() {
        // If properties contains a non-object value, skip gracefully.
        let schema = json!({
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "id": "not_an_object"
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "ucp_response": "omit" }
                    }
                }
            ]
        });
        let opts = ResolveOptions::new(Direction::Response, "search");
        // Should not crash; non-object property is untouched
        let result = resolve(&schema, &opts).unwrap();
        assert_eq!(
            result["allOf"][0]["properties"]["id"],
            json!("not_an_object")
        );
    }

    #[test]
    fn ghost_field_annotation_ignored() {
        // Extension annotates a field that doesn't exist in base — no injection needed.
        let schema = json!({
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "phantom": { "type": "string", "ucp_response": "omit" }
                    }
                }
            ]
        });
        let opts = ResolveOptions::new(Direction::Response, "search");
        let result = resolve(&schema, &opts).unwrap();

        // Base unaffected (phantom doesn't exist there)
        assert!(result["allOf"][0]["properties"].get("id").is_some());
        assert!(result["allOf"][0]["properties"].get("phantom").is_none());
        // Extension: phantom omitted
        assert!(result["allOf"][1]["properties"].get("phantom").is_none());
    }

    // --- Coverage gaps ---

    #[test]
    fn per_op_split_across_branches() {
        // One op in base, different op in extension for same field.
        let schema = json!({
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "data": {
                            "type": "string",
                            "ucp_response": { "search": "omit" }
                        }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "data": {
                            "type": "string",
                            "ucp_response": { "lookup": "omit" }
                        }
                    }
                }
            ]
        });

        // search: base has own annotation → omit
        let opts = ResolveOptions::new(Direction::Response, "search");
        let result = resolve(&schema, &opts).unwrap();
        assert!(result["allOf"][0]["properties"].get("data").is_none());

        // lookup: extension annotation propagates to base
        let opts = ResolveOptions::new(Direction::Response, "lookup");
        let result = resolve(&schema, &opts).unwrap();
        // Base has own annotation for search, but the merged annotation from extension
        // (which covers lookup) does NOT overwrite base's own annotation
        // So base's annotation {"search":"omit"} stands — lookup defaults to include
        assert!(result["allOf"][0]["properties"].get("data").is_some());
    }

    #[test]
    fn nested_objects_not_propagated() {
        // Propagation is shallow — only top-level properties of each allOf branch.
        // Nested objects within a branch are resolved normally, not propagated across.
        let schema = json!({
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "inner": {
                            "type": "object",
                            "properties": {
                                "deep": { "type": "string" }
                            }
                        }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "inner": {
                            "type": "object",
                            "properties": {
                                "deep": { "type": "string", "ucp_response": "omit" }
                            }
                        }
                    }
                }
            ]
        });
        let opts = ResolveOptions::new(Direction::Response, "search");
        let result = resolve(&schema, &opts).unwrap();

        // Base's inner.deep is NOT affected (no cross-branch nesting propagation)
        assert!(result["allOf"][0]["properties"]["inner"]["properties"]
            .get("deep")
            .is_some());
        // Extension's inner.deep IS omitted (own annotation)
        assert!(result["allOf"][1]["properties"]["inner"]["properties"]
            .get("deep")
            .is_none());
    }
}

// === Additional Properties Tests (Phase 2) ===

mod additional_properties {
    use super::*;

    #[test]
    fn false_preserved_after_filtering() {
        let schema = json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "id": { "type": "string", "ucp_request": "omit" },
                "name": { "type": "string" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        // additionalProperties should remain false
        assert_eq!(result["additionalProperties"], json!(false));

        // id should be omitted
        assert!(result["properties"].get("id").is_none());
    }

    #[test]
    fn true_becomes_false_in_strict_mode() {
        // Strict mode changes true to false to reject unknown fields
        let schema = json!({
            "type": "object",
            "additionalProperties": true,
            "properties": {
                "id": { "type": "string", "ucp_request": "omit" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create").strict(true);
        let result = resolve(&schema, &options).unwrap();

        assert_eq!(result["additionalProperties"], json!(false));
    }

    #[test]
    fn true_unchanged_in_non_strict_mode() {
        // Non-strict mode preserves original additionalProperties
        let schema = json!({
            "type": "object",
            "additionalProperties": true,
            "properties": {
                "id": { "type": "string", "ucp_request": "omit" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create").strict(false);
        let result = resolve(&schema, &options).unwrap();

        assert_eq!(result["additionalProperties"], json!(true));
    }

    #[test]
    fn schema_form_transformed() {
        let schema = json!({
            "type": "object",
            "additionalProperties": {
                "type": "object",
                "properties": {
                    "internal": { "type": "string", "ucp_request": "omit" }
                }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        // The schema inside additionalProperties should be transformed
        assert!(result["additionalProperties"]["properties"]
            .get("internal")
            .is_none());
    }
}

// === Integration with real-world schema ===

mod integration {
    use super::*;
    use std::fs;
    use std::path::Path;

    fn load_fixture(name: &str) -> Value {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name);
        let content = fs::read_to_string(&path)
            .unwrap_or_else(|_| panic!("Failed to read fixture: {}", path.display()));
        serde_json::from_str(&content).expect("Failed to parse fixture JSON")
    }

    #[test]
    fn checkout_create_request() {
        let schema = load_fixture("checkout.json");
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        // id should be omitted for create
        assert!(result["properties"].get("id").is_none());

        // line_items should be required
        assert!(result["properties"].get("line_items").is_some());
        assert!(result["required"]
            .as_array()
            .unwrap()
            .contains(&json!("line_items")));

        // buyer should be optional (present but not required)
        assert!(result["properties"].get("buyer").is_some());
        assert!(!result["required"]
            .as_array()
            .unwrap()
            .contains(&json!("buyer")));

        // status should be omitted
        assert!(result["properties"].get("status").is_none());

        // totals should be omitted
        assert!(result["properties"].get("totals").is_none());
    }

    #[test]
    fn checkout_update_request() {
        let schema = load_fixture("checkout.json");
        let options = ResolveOptions::new(Direction::Request, "update");
        let result = resolve(&schema, &options).unwrap();

        // id should be required for update
        assert!(result["properties"].get("id").is_some());
        assert!(result["required"]
            .as_array()
            .unwrap()
            .contains(&json!("id")));

        // line_items should be optional for update
        assert!(result["properties"].get("line_items").is_some());
        assert!(!result["required"]
            .as_array()
            .unwrap()
            .contains(&json!("line_items")));
    }

    #[test]
    fn checkout_read_request() {
        let schema = load_fixture("checkout.json");
        let options = ResolveOptions::new(Direction::Request, "read");
        let result = resolve(&schema, &options).unwrap();

        // id should be required for read
        assert!(result["properties"].get("id").is_some());
        assert!(result["required"]
            .as_array()
            .unwrap()
            .contains(&json!("id")));

        // line_items should be omitted for read request
        assert!(result["properties"].get("line_items").is_none());

        // buyer should be omitted for read request
        assert!(result["properties"].get("buyer").is_none());
    }

    #[test]
    fn checkout_response() {
        let schema = load_fixture("checkout.json");
        let options = ResolveOptions::new(Direction::Response, "create");
        let result = resolve(&schema, &options).unwrap();

        // Response should include most fields (no ucp_response annotations except on some)
        assert!(result["properties"].get("id").is_some());
        assert!(result["properties"].get("status").is_some());
        assert!(result["properties"].get("totals").is_some());
    }

    #[test]
    fn invalid_annotation_type_from_file() {
        let schema = load_fixture("invalid/bad_annotation_type.json");
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options);

        assert!(matches!(
            result,
            Err(ResolveError::InvalidAnnotationType { .. })
        ));
    }

    #[test]
    fn unknown_visibility_from_file() {
        let schema = load_fixture("invalid/unknown_visibility.json");
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options);

        assert!(matches!(
            result,
            Err(ResolveError::UnknownVisibility { .. })
        ));
    }
}

// === Strict Mode Tests ===

mod strict_mode {
    use super::*;

    #[test]
    fn default_is_not_strict() {
        // Default options should have strict=false (respects schema extensibility)
        let schema = json!({
            "type": "object",
            "properties": {
                "name": { "type": "string" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create");
        let result = resolve(&schema, &options).unwrap();

        // Should NOT have additionalProperties: false added
        assert!(result.get("additionalProperties").is_none());
    }

    #[test]
    fn injects_additional_properties_false() {
        // Object schemas without additionalProperties get false added in strict mode
        let schema = json!({
            "type": "object",
            "properties": {
                "name": { "type": "string" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create").strict(true);
        let result = resolve(&schema, &options).unwrap();

        assert_eq!(result["additionalProperties"], json!(false));
    }

    #[test]
    fn preserves_explicit_false() {
        // Already false should stay false in strict mode
        let schema = json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "name": { "type": "string" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create").strict(true);
        let result = resolve(&schema, &options).unwrap();

        assert_eq!(result["additionalProperties"], json!(false));
    }

    #[test]
    fn preserves_custom_schema() {
        // Custom additionalProperties schema should be preserved even in strict mode
        let schema = json!({
            "type": "object",
            "additionalProperties": { "type": "string" },
            "properties": {
                "name": { "type": "string" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create").strict(true);
        let result = resolve(&schema, &options).unwrap();

        // Should preserve the schema, not replace with false
        assert_eq!(result["additionalProperties"], json!({ "type": "string" }));
    }

    #[test]
    fn applies_to_nested_objects() {
        // Nested objects should also get additionalProperties: false in strict mode
        let schema = json!({
            "type": "object",
            "properties": {
                "address": {
                    "type": "object",
                    "properties": {
                        "city": { "type": "string" }
                    }
                }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create").strict(true);
        let result = resolve(&schema, &options).unwrap();

        // Root level
        assert_eq!(result["additionalProperties"], json!(false));
        // Nested object
        assert_eq!(
            result["properties"]["address"]["additionalProperties"],
            json!(false)
        );
    }

    #[test]
    fn applies_to_array_items() {
        // Object items in arrays should also get additionalProperties: false in strict mode
        let schema = json!({
            "type": "array",
            "items": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" }
                }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create").strict(true);
        let result = resolve(&schema, &options).unwrap();

        // Array itself doesn't need additionalProperties
        assert!(result.get("additionalProperties").is_none());
        // But items do
        assert_eq!(result["items"]["additionalProperties"], json!(false));
    }

    #[test]
    fn applies_to_defs() {
        // Definitions should also be closed in strict mode
        let schema = json!({
            "type": "object",
            "properties": {
                "name": { "type": "string" }
            },
            "$defs": {
                "Address": {
                    "type": "object",
                    "properties": {
                        "city": { "type": "string" }
                    }
                }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create").strict(true);
        let result = resolve(&schema, &options).unwrap();

        assert_eq!(
            result["$defs"]["Address"]["additionalProperties"],
            json!(false)
        );
    }

    #[test]
    fn uses_unevaluated_for_allof() {
        // allOf schemas use unevaluatedProperties (not additionalProperties) because
        // unevaluatedProperties looks across all subschemas, allowing $ref inheritance
        // to work correctly while still rejecting unknown properties.
        let schema = json!({
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" }
                    }
                }
            ]
        });
        let options = ResolveOptions::new(Direction::Request, "create").strict(true);
        let result = resolve(&schema, &options).unwrap();

        // Top level should have unevaluatedProperties: false (for composition)
        assert_eq!(result["unevaluatedProperties"], json!(false));
        // Branches should NOT have additionalProperties injected
        assert!(result["allOf"][0].get("additionalProperties").is_none());
        assert!(result["allOf"][1].get("additionalProperties").is_none());
    }

    #[test]
    fn removes_explicit_true_from_allof_branches() {
        let schema = json!({
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" }
                    },
                    "additionalProperties": true
                },
                {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" }
                    }
                }
            ]
        });
        let options = ResolveOptions::new(Direction::Request, "create").strict(true);
        let result = resolve(&schema, &options).unwrap();

        assert_eq!(result["unevaluatedProperties"], json!(false));
        assert!(result["allOf"][0].get("additionalProperties").is_none());
        assert!(result["allOf"][1].get("additionalProperties").is_none());

        let validator = jsonschema::validator_for(&result).unwrap();
        assert!(validator.is_valid(&json!({ "id": "id_1", "name": "Ada" })));
        assert!(!validator.is_valid(&json!({
            "id": "id_1",
            "name": "Ada",
            "unexpected": true
        })));
    }

    #[test]
    fn removes_explicit_true_from_composition_parent() {
        let schema = json!({
            "type": "object",
            "additionalProperties": true,
            "allOf": [
                {
                    "type": "object",
                    "additionalProperties": true,
                    "properties": {
                        "id": { "type": "string" }
                    }
                },
                {
                    "type": "object",
                    "additionalProperties": true,
                    "properties": {
                        "name": { "type": "string" }
                    }
                }
            ]
        });
        let options = ResolveOptions::new(Direction::Request, "create").strict(true);
        let result = resolve(&schema, &options).unwrap();

        assert_eq!(result["unevaluatedProperties"], json!(false));
        assert!(result.get("additionalProperties").is_none());
        assert!(result["allOf"][0].get("additionalProperties").is_none());
        assert!(result["allOf"][1].get("additionalProperties").is_none());

        let validator = jsonschema::validator_for(&result).unwrap();
        assert!(validator.is_valid(&json!({ "id": "id_1", "name": "Ada" })));
        assert!(!validator.is_valid(&json!({
            "id": "id_1",
            "name": "Ada",
            "unexpected": true
        })));
    }

    #[test]
    fn non_strict_mode_skips_injection() {
        // With strict=false, additionalProperties should not be touched
        let schema = json!({
            "type": "object",
            "properties": {
                "name": { "type": "string" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create").strict(false);
        let result = resolve(&schema, &options).unwrap();

        // Should not have additionalProperties added
        assert!(result.get("additionalProperties").is_none());
    }

    #[test]
    fn non_strict_mode_preserves_true() {
        // With strict=false, explicit true should remain
        let schema = json!({
            "type": "object",
            "additionalProperties": true,
            "properties": {
                "name": { "type": "string" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create").strict(false);
        let result = resolve(&schema, &options).unwrap();

        assert_eq!(result["additionalProperties"], json!(true));
    }

    #[test]
    fn detects_object_by_properties_key() {
        // Even without "type": "object", presence of "properties" should trigger strict mode
        let schema = json!({
            "properties": {
                "name": { "type": "string" }
            }
        });
        let options = ResolveOptions::new(Direction::Request, "create").strict(true);
        let result = resolve(&schema, &options).unwrap();

        assert_eq!(result["additionalProperties"], json!(false));
    }

    #[test]
    fn strict_allof_shared_object_property_empty_base_and_extended_branch() {
        // Exact repro from #143: base declares display as {"type": "object"} with no
        // properties, extension declares display.brand / last_digits / description.
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "allOf": [
                {
                    "type": "object",
                    "required": ["id", "handler_id", "type"],
                    "properties": {
                        "id": { "type": "string" },
                        "handler_id": { "type": "string" },
                        "type": { "type": "string" },
                        "display": { "type": "object" }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "type": { "const": "card" },
                        "display": {
                            "type": "object",
                            "properties": {
                                "brand": { "type": "string" },
                                "last_digits": { "type": "string" },
                                "description": { "type": "string" }
                            }
                        }
                    }
                }
            ]
        });

        let strict_opts = ResolveOptions::new(Direction::Response, "read").strict(true);
        let resolved = resolve(&schema, &strict_opts).unwrap();
        let validator = jsonschema::validator_for(&resolved).unwrap();

        assert!(validator.is_valid(&json!({
            "id": "pi_1",
            "handler_id": "gpay_1234",
            "type": "card",
            "display": {
                "brand": "mastercard",
                "last_digits": "5678",
                "description": "Google Pay 5678"
            }
        })));

        assert!(!validator.is_valid(&json!({
            "id": "pi_1",
            "handler_id": "gpay_1234",
            "type": "card",
            "display": {
                "brand": "mastercard",
                "last_digits": "5678",
                "description": "Google Pay 5678",
                "rich_text_description": "<b>5678</b>"
            }
        })));

        assert!(!validator.is_valid(&json!({
            "id": "pi_1",
            "handler_id": "gpay_1234",
            "type": "card",
            "display": { "brand": "mastercard" },
            "unexpected": true
        })));

        // Non-strict mode must leave the schema completely untouched
        let non_strict_opts = ResolveOptions::new(Direction::Response, "read").strict(false);
        let non_strict = resolve(&schema, &non_strict_opts).unwrap();
        assert_eq!(non_strict, schema);

        // Resolving strict output a second time must be idempotent
        let resolved_twice = resolve(&resolved, &strict_opts).unwrap();
        assert_eq!(resolved_twice, resolved);
    }

    #[test]
    fn strict_allof_shared_object_property_union_of_both_branches() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "display": {
                            "type": "object",
                            "required": ["description"],
                            "properties": {
                                "description": { "type": "string" }
                            }
                        }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "display": {
                            "type": "object",
                            "properties": {
                                "brand": { "type": "string" },
                                "last_digits": { "type": "string" }
                            }
                        }
                    }
                }
            ]
        });

        let opts = ResolveOptions::new(Direction::Response, "read").strict(true);
        let resolved = resolve(&schema, &opts).unwrap();
        let validator = jsonschema::validator_for(&resolved).unwrap();

        assert!(validator.is_valid(&json!({
            "display": {
                "description": "Primary card",
                "brand": "visa",
                "last_digits": "4242"
            }
        })));
        assert!(!validator.is_valid(&json!({
            "display": { "brand": "visa" }
        })));
        assert!(!validator.is_valid(&json!({
            "display": {
                "description": "Primary card",
                "brand": "visa",
                "extra": 1
            }
        })));
    }

    #[test]
    fn strict_nested_allof_and_deeply_nested_shared_object_properties() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "allOf": [
                {
                    "allOf": [
                        {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string" },
                                "display": {
                                    "type": "object",
                                    "properties": {
                                        "label": { "type": "string" },
                                        "meta": {
                                            "type": "object",
                                            "properties": {
                                                "locale": { "type": "string" }
                                            }
                                        }
                                    }
                                }
                            }
                        },
                        {
                            "type": "object",
                            "properties": {
                                "display": {
                                    "type": "object",
                                    "properties": {
                                        "brand": { "type": "string" }
                                    }
                                }
                            }
                        }
                    ]
                },
                {
                    "type": "object",
                    "properties": {
                        "display": {
                            "type": "object",
                            "properties": {
                                "last_digits": { "type": "string" },
                                "meta": {
                                    "type": "object",
                                    "properties": {
                                        "network": { "type": "string" }
                                    }
                                }
                            }
                        }
                    }
                }
            ]
        });

        let opts = ResolveOptions::new(Direction::Response, "read").strict(true);
        let resolved = resolve(&schema, &opts).unwrap();
        let validator = jsonschema::validator_for(&resolved).unwrap();

        assert!(validator.is_valid(&json!({
            "id": "pi_1",
            "display": {
                "label": "Personal",
                "brand": "visa",
                "last_digits": "4242",
                "meta": {
                    "locale": "en-US",
                    "network": "visa"
                }
            }
        })));
        assert!(!validator.is_valid(&json!({
            "id": "pi_1",
            "display": {
                "label": "Personal",
                "meta": {
                    "locale": "en-US",
                    "network": "visa",
                    "unknown_meta": true
                }
            }
        })));
        assert!(!validator.is_valid(&json!({
            "id": "pi_1",
            "display": {
                "label": "Personal",
                "unknown_display": true
            }
        })));
        assert_eq!(resolve(&resolved, &opts).unwrap(), resolved);
    }

    #[test]
    fn strict_parent_properties_and_allof_branch_preserves_parent_property_in_place() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "display": {
                    "$anchor": "ParentDisplay",
                    "type": "object",
                    "properties": {
                        "brand": { "type": "string" }
                    }
                },
                "brand_copy": {
                    "$ref": "#/properties/display/properties/brand"
                },
                "parent_display_ref": {
                    "$ref": "#ParentDisplay"
                }
            },
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "display": {
                            "type": "object",
                            "properties": {
                                "description": { "type": "string" }
                            }
                        }
                    }
                }
            ]
        });

        let opts = ResolveOptions::new(Direction::Response, "read").strict(true);
        let resolved = resolve(&schema, &opts).unwrap();
        let validator = jsonschema::validator_for(&resolved).unwrap();

        assert!(validator.is_valid(&json!({
            "display": { "brand": "visa", "description": "Card" },
            "brand_copy": "visa",
            "parent_display_ref": { "brand": "visa" }
        })));
        assert!(!validator.is_valid(&json!({
            "display": { "brand": "visa", "description": "Card", "extra": 1 }
        })));
        // JSON Pointer into parent.properties.display.properties.brand still resolves
        assert!(!validator.is_valid(&json!({
            "brand_copy": 123
        })));
        assert_eq!(resolve(&resolved, &opts).unwrap(), resolved);
    }

    #[test]
    fn strict_oneof_branches_stay_isolated_while_inner_allof_merges() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "oneOf": [
                {
                    "allOf": [
                        {
                            "type": "object",
                            "properties": {
                                "kind": { "const": "card" },
                                "display": { "type": "object" }
                            }
                        },
                        {
                            "type": "object",
                            "properties": {
                                "display": {
                                    "type": "object",
                                    "properties": { "brand": { "type": "string" } }
                                }
                            }
                        }
                    ]
                },
                {
                    "type": "object",
                    "properties": {
                        "kind": { "const": "bank" },
                        "display": {
                            "type": "object",
                            "properties": { "iban_last4": { "type": "string" } }
                        }
                    }
                }
            ]
        });

        let opts = ResolveOptions::new(Direction::Response, "read").strict(true);
        let resolved = resolve(&schema, &opts).unwrap();
        let validator = jsonschema::validator_for(&resolved).unwrap();

        assert!(validator.is_valid(&json!({
            "kind": "card",
            "display": { "brand": "visa" }
        })));
        assert!(validator.is_valid(&json!({
            "kind": "bank",
            "display": { "iban_last4": "1234" }
        })));
        assert!(!validator.is_valid(&json!({
            "kind": "card",
            "display": { "brand": "visa", "iban_last4": "1234" }
        })));
    }

    #[test]
    fn strict_allof_shared_object_respects_explicit_additional_properties() {
        let opts = ResolveOptions::new(Direction::Response, "read").strict(true);

        // 1. additionalProperties: true on a branch's nested object is stripped in strict mode
        let schema_open = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "display": {
                            "type": "object",
                            "additionalProperties": true,
                            "properties": { "a": { "type": "string" } }
                        }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "display": {
                            "type": "object",
                            "properties": { "b": { "type": "string" } }
                        }
                    }
                }
            ]
        });
        let resolved_open = resolve(&schema_open, &opts).unwrap();
        let validator_open = jsonschema::validator_for(&resolved_open).unwrap();
        assert!(validator_open.is_valid(&json!({ "display": { "a": "1", "b": "2" } })));
        assert!(!validator_open.is_valid(&json!({ "display": { "a": "1", "b": "2", "c": "3" } })));

        // 2. Custom additionalProperties schema on a branch's nested object is preserved
        let schema_custom = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "display": {
                            "type": "object",
                            "properties": { "a": { "type": "integer" } },
                            "additionalProperties": { "type": "string" }
                        }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "display": {
                            "type": "object",
                            "properties": { "b": { "type": "string" } }
                        }
                    }
                }
            ]
        });
        let resolved_custom = resolve(&schema_custom, &opts).unwrap();
        let validator_custom = jsonschema::validator_for(&resolved_custom).unwrap();
        assert!(validator_custom.is_valid(&json!({
            "display": { "a": 1, "b": "ok", "extra": "allowed_string" }
        })));
        assert!(!validator_custom.is_valid(&json!({
            "display": { "a": 1, "b": "ok", "extra": 999 }
        })));

        // 3. Explicit additionalProperties: false on a branch keeps display valid
        let schema_closed_branch = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "allOf": [
                {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "id": { "type": "string" },
                        "display": { "type": "object" }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "display": {
                            "type": "object",
                            "properties": { "brand": { "type": "string" } }
                        }
                    }
                }
            ]
        });
        let resolved_cb = resolve(&schema_closed_branch, &opts).unwrap();
        let validator_cb = jsonschema::validator_for(&resolved_cb).unwrap();
        assert!(validator_cb.is_valid(&json!({
            "id": "1",
            "display": { "brand": "visa" }
        })));
        assert!(!validator_cb.is_valid(&json!({
            "id": "1",
            "display": { "brand": "visa", "unknown": 1 }
        })));

        // 4. Explicit additionalProperties: false on parent without display in
        // parent.properties must not be bypassed by hoisting (and remains idempotent)
        let schema_closed_parent = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "properties": { "id": { "type": "string" } },
            "allOf": [
                {
                    "type": "object",
                    "properties": { "display": { "type": "object" } }
                },
                {
                    "type": "object",
                    "properties": {
                        "display": {
                            "type": "object",
                            "properties": { "brand": { "type": "string" } }
                        }
                    }
                }
            ]
        });
        let resolved_cp = resolve(&schema_closed_parent, &opts).unwrap();
        let validator_cp = jsonschema::validator_for(&resolved_cp).unwrap();
        assert!(validator_cp.is_valid(&json!({ "id": "1" })));
        assert!(!validator_cp.is_valid(&json!({ "id": "1", "display": { "brand": "visa" } })));
        assert_eq!(resolve(&resolved_cp, &opts).unwrap(), resolved_cp);
    }

    #[test]
    fn strict_allof_preserves_pointer_refs_anchors_nested_ids_and_closes_nested_defs() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.test/schemas/card.json",
            "allOf": [
                {
                    "$id": "sub/base.json",
                    "$defs": {
                        "Badge": {
                            "type": "object",
                            "properties": { "code": { "type": "string" } }
                        }
                    },
                    "type": "object",
                    "properties": {
                        "display": {
                            "type": "object",
                            "$anchor": "BaseDisplay",
                            "x-custom": { "$ref": "#untouched", "$id": "untouched" },
                            "properties": {
                                "badge": { "$ref": "#/$defs/Badge" },
                                "inline_only_base": {
                                    "type": "object",
                                    "properties": { "tag": { "type": "string" } }
                                },
                                "icon": {
                                    "$id": "icon.json",
                                    "$defs": {
                                        "Glyph": {
                                            "type": "object",
                                            "required": ["src"],
                                            "properties": {
                                                "src": { "type": "string", "minLength": 1 }
                                            }
                                        }
                                    },
                                    "$ref": "#/$defs/Glyph"
                                }
                            }
                        }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "display": {
                            "type": "object",
                            "properties": {
                                "brand": { "type": "string" }
                            }
                        },
                        "fallback_display": {
                            "$ref": "#/allOf/1/properties/display"
                        },
                        "anchor_ref": {
                            "$ref": "sub/base.json#BaseDisplay"
                        },
                        "icon_ref": {
                            "$ref": "sub/icon.json"
                        },
                        "inline_nested_ref": {
                            "$ref": "#/allOf/0/properties/display/properties/inline_only_base"
                        }
                    }
                }
            ]
        });

        let opts = ResolveOptions::new(Direction::Response, "read").strict(true);
        let resolved = resolve(&schema, &opts).unwrap();
        let validator = jsonschema::validator_for(&resolved).unwrap();

        assert!(validator.is_valid(&json!({
            "display": {
                "badge": { "code": "gold" },
                "icon": { "src": "https://example.test/i.png" },
                "brand": "visa"
            },
            "fallback_display": { "brand": "visa" },
            "anchor_ref": { "badge": { "code": "silver" } },
            "icon_ref": { "src": "https://example.test/j.png" }
        })));
        // JSON Pointer ref into branch property still enforces brand's type
        assert!(!validator.is_valid(&json!({
            "fallback_display": { "brand": 123 }
        })));
        // $anchor ref into original branch property still resolves and enforces Badge
        assert!(!validator.is_valid(&json!({
            "anchor_ref": { "badge": { "code": 42 } }
        })));
        // Nested $id resource's $defs/Glyph stays closed both via display.icon and direct ref
        assert!(!validator.is_valid(&json!({
            "display": { "icon": { "src": "ok", "extra": 1 } }
        })));
        assert!(!validator.is_valid(&json!({
            "icon_ref": { "src": "ok", "extra": 1 }
        })));
        // Non-shared inline nested object inside a skipped branch copy stays closed via pointer ref
        assert!(validator.is_valid(&json!({
            "inline_nested_ref": { "tag": "primary" }
        })));
        assert!(!validator.is_valid(&json!({
            "inline_nested_ref": { "tag": "primary", "extra": 1 }
        })));
        // Vendor x-custom metadata inside cloned schema is not altered
        assert_eq!(
            resolved["properties"]["display"]["allOf"][0]["x-custom"],
            json!({ "$ref": "#untouched", "$id": "untouched" })
        );
    }

    #[test]
    fn strict_allof_relative_root_id_does_not_double_base_uri() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "schemas/card.json",
            "allOf": [
                {
                    "$id": "base.json",
                    "$defs": {
                        "Badge": {
                            "type": "object",
                            "properties": { "code": { "type": "string" } }
                        }
                    },
                    "type": "object",
                    "properties": {
                        "display": {
                            "type": "object",
                            "properties": {
                                "badge": { "$ref": "#/$defs/Badge" }
                            }
                        }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "display": {
                            "type": "object",
                            "properties": {
                                "brand": { "type": "string" }
                            }
                        }
                    }
                }
            ]
        });

        let opts = ResolveOptions::new(Direction::Response, "read").strict(true);
        let resolved = resolve(&schema, &opts).unwrap();
        assert_eq!(
            resolved["properties"]["display"]["allOf"][0]["properties"]["badge"]["$ref"],
            json!("base.json#/$defs/Badge")
        );
        let validator = jsonschema::options()
            .with_base_uri("https://example.test/")
            .build(&resolved)
            .unwrap();

        assert!(validator.is_valid(&json!({
            "display": { "badge": { "code": "gold" }, "brand": "visa" }
        })));
        assert!(!validator.is_valid(&json!({
            "display": { "badge": { "code": 1 }, "brand": "visa" }
        })));
        assert!(!validator.is_valid(&json!({
            "display": { "badge": { "code": "gold", "extra": 1 }, "brand": "visa" }
        })));
    }

    #[test]
    fn strict_allof_ucp_visibility_omit_propagates_before_closing() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "secret": {
                            "type": "object",
                            "ucp_request": "omit",
                            "properties": { "a": { "type": "string" } }
                        }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "secret": {
                            "type": "object",
                            "properties": { "b": { "type": "string" } }
                        }
                    }
                }
            ]
        });

        let opts = ResolveOptions::new(Direction::Request, "create").strict(true);
        let resolved = resolve(&schema, &opts).unwrap();
        assert!(resolved["allOf"][0]["properties"].get("secret").is_none());
        assert!(resolved["allOf"][1]["properties"].get("secret").is_none());
        assert!(resolved.get("properties").is_none());

        let validator = jsonschema::validator_for(&resolved).unwrap();
        assert!(!validator.is_valid(&json!({ "secret": { "b": "y" } })));
    }

    #[test]
    fn strict_allof_preserves_single_branch_objects_and_non_object_shared_props() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "allOf": [
                {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "only_base": {
                            "type": "object",
                            "properties": { "x": { "type": "string" } }
                        }
                    }
                },
                {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "minLength": 3 }
                    }
                }
            ]
        });

        let opts = ResolveOptions::new(Direction::Response, "read").strict(true);
        let resolved = resolve(&schema, &opts).unwrap();
        assert!(resolved.get("properties").is_none());

        let validator = jsonschema::validator_for(&resolved).unwrap();
        assert!(validator.is_valid(&json!({ "id": "abc", "only_base": { "x": "ok" } })));
        assert!(!validator.is_valid(&json!({ "id": "ab", "only_base": { "x": "ok" } })));
        assert!(!validator.is_valid(&json!({
            "id": "abc",
            "only_base": { "x": "ok", "unexpected": 1 }
        })));
    }
}
