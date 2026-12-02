use super::*;
use pretty_assertions::assert_eq;
use serde_json::json;

#[test]
fn renders_recursive_local_refs_with_escaped_pointer_segments() {
    let schema = json!({
        "type": "object",
        "properties": {
            "clauses": {
                "type": "array",
                "items": { "$ref": "#/$defs/Boolean~1Clause~0v1" }
            }
        },
        "$defs": {
            "Boolean/Clause~v1": {
                "type": "object",
                "properties": {
                    "query": { "$ref": "#/$defs/Query" }
                }
            },
            "Query": {
                "oneOf": [
                    { "type": "string" },
                    {
                        "type": "object",
                        "properties": {
                            "clauses": {
                                "type": "array",
                                "items": { "$ref": "#/$defs/Boolean~1Clause~0v1" }
                            }
                        }
                    }
                ]
            }
        }
    });

    let rendered = render_json_schema_to_typescript(&schema);
    assert!(rendered.contains("clauses?: Array<{ query?: string | { clauses?: Array<{"));
    assert!(rendered.contains("query?: string | { clauses?: Array<unknown>; };"));
}

#[test]
fn renders_ref_siblings_uri_fragments_and_all_of_precedence() {
    assert_eq!(
        render_json_schema_to_typescript(&json!({
            "$ref": "#/$defs/Label",
            "enum": ["A"],
            "$defs": { "Label": { "type": "string" } }
        })),
        r#"(string) & ("A")"#
    );
    assert_eq!(
        render_json_schema_to_typescript(&json!({
            "$ref": "#/$defs/Foo%20Bar",
            "$defs": { "Foo Bar": { "type": "string" } }
        })),
        "string"
    );
    assert_eq!(
        render_json_schema_to_typescript(&json!({
            "allOf": [
                { "$ref": "#/$defs/Choice" },
                { "type": "object", "properties": { "value": { "type": "string" } } }
            ],
            "$defs": {
                "Choice": { "oneOf": [{ "type": "string" }, { "type": "number" }] }
            }
        })),
        "(string | number) & { value?: string; }"
    );
}

#[test]
fn leaves_local_refs_under_nested_schema_resources_unresolved() {
    let schema = json!({
        "$defs": {
            "Choice": { "type": "string" }
        },
        "type": "object",
        "properties": {
            "nested": {
                "$id": "urn:nested",
                "$defs": {
                    "Choice": { "type": "number" }
                },
                "type": "object",
                "properties": {
                    "value": { "$ref": "#/$defs/Choice" }
                }
            }
        }
    });

    assert_eq!(
        render_json_schema_to_typescript(&schema),
        "{ nested?: { value?: unknown; }; }"
    );
}

#[test]
fn bounds_expansions_without_charging_dangling_refs() {
    let mut properties = (0..MAX_TOTAL_LOCAL_REF_EXPANSIONS)
        .map(|index| {
            (
                format!("a_missing_{index}"),
                json!({ "$ref": format!("#/$defs/Missing{index}") }),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    properties.insert("z_valid".to_string(), json!({ "$ref": "#/$defs/Valid" }));
    let schema = json!({
        "type": "object",
        "properties": properties,
        "$defs": { "Valid": { "type": "string" } }
    });

    let rendered = render_json_schema_to_typescript(&schema);
    assert!(rendered.contains("z_valid?: string;"));

    let properties = (0..MAX_TOTAL_LOCAL_REF_EXPANSIONS + 2)
        .map(|index| {
            (
                format!("property_{index}"),
                json!({ "$ref": "#/$defs/Item" }),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    let rendered = render_json_schema_to_typescript(&json!({
        "type": "object",
        "properties": properties,
        "$defs": { "Item": { "type": "string" } }
    }));
    assert_eq!(
        rendered.matches("string").count(),
        MAX_TOTAL_LOCAL_REF_EXPANSIONS
    );
    assert_eq!(rendered.matches("unknown").count(), 2);
}

#[test]
fn repeated_large_ref_expansions_exhaust_render_work_budget() {
    let properties = (0..MAX_TOTAL_LOCAL_REF_EXPANSIONS)
        .map(|index| {
            (
                format!("property_{index}"),
                json!({ "$ref": "#/$defs/Item" }),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    let schema = json!({
        "type": "object",
        "properties": properties,
        "$defs": {
            "Item": {
                "type": "object",
                "properties": {
                    "value": {
                        "type": "string",
                        "description": "x".repeat(DEFAULT_INPUT_SCHEMA_MAX_BYTES / 2)
                    }
                }
            }
        }
    });

    let mut renderer = JsonSchemaTypeRenderer::new(&schema, DEFAULT_INPUT_SCHEMA_MAX_BYTES);
    assert_eq!(renderer.render(&schema), "unknown");
    assert!(renderer.render_work_budget_exhausted);
}

#[test]
fn oversized_ref_literal_exhausts_render_work_budget() {
    let schema = json!({
        "$ref": "#/$defs/Value",
        "$defs": {
            "Value": {
                "const": "x".repeat(DEFAULT_INPUT_SCHEMA_MAX_BYTES * RENDER_WORK_MULTIPLIER)
            }
        }
    });

    let mut renderer = JsonSchemaTypeRenderer::new(&schema, DEFAULT_INPUT_SCHEMA_MAX_BYTES);
    assert_eq!(renderer.render(&schema), "unknown");
    assert!(renderer.render_work_budget_exhausted);
}

#[test]
fn rendered_schema_has_a_hard_size_cap() {
    let description = "x".repeat(DEFAULT_INPUT_SCHEMA_MAX_BYTES);
    let schema = json!({
        "type": "object",
        "properties": {
            "value": { "type": "string", "description": description }
        }
    });

    assert_eq!(render_json_schema_to_typescript(&schema), "unknown");
}

#[test]
fn intersects_all_of_with_sibling_properties_and_required() {
    let schema = json!({
        "type": "object",
        "additionalProperties": true,
        "allOf": [
            {
                "type": "object",
                "properties": {
                    "base": { "type": "string" }
                }
            }
        ],
        "properties": {
            "mode": {
                "type": "string",
                "enum": ["auto", "manual"]
            }
        },
        "required": ["mode"]
    });

    assert_eq!(
        render_json_schema_to_typescript(&schema),
        r#"{ base?: string; } & ({ mode: "auto" | "manual"; [key: string]: unknown; })"#
    );

    // Bare `type: "object"` beside `allOf` with no sibling properties/required adds no noise.
    let plain_composition = json!({
        "type": "object",
        "additionalProperties": true,
        "allOf": [
            { "type": "object", "properties": { "a": { "type": "string" } } },
            { "type": "object", "properties": { "b": { "type": "number" } } }
        ]
    });
    assert_eq!(
        render_json_schema_to_typescript(&plain_composition),
        "{ a?: string; } & { b?: number; }"
    );
}

#[test]
fn intersects_one_of_and_any_of_with_sibling_properties_and_required_only_branches() {
    // Reproduces openai/codex#42283: root-level `oneOf` with `required`-only branches beside
    // sibling `properties` and `additionalProperties: false`.
    let one_of_schema = json!({
        "type": "object",
        "properties": {
            "field_a": { "type": "object", "additionalProperties": false },
            "field_n": { "type": "object", "additionalProperties": false }
        },
        "oneOf": [
            { "required": ["field_a"] },
            { "required": ["field_n"] }
        ],
        "additionalProperties": false
    });
    assert_eq!(
        render_json_schema_to_typescript(&one_of_schema),
        "({ field_a: unknown; [key: string]: unknown; } | { field_n: unknown; [key: string]: unknown; }) & { field_a?: {}; field_n?: {}; }"
    );

    // Same pattern with `anyOf` (e.g., query-or-reference inputs beside filter properties).
    let any_of_schema = json!({
        "type": "object",
        "properties": {
            "query": { "type": "string" },
            "reference": { "type": "string" },
            "filters": { "type": "object", "properties": { "tags": { "type": "array", "items": { "type": "string" } } } }
        },
        "anyOf": [
            { "required": ["query"] },
            { "required": ["reference"] }
        ]
    });
    assert_eq!(
        render_json_schema_to_typescript(&any_of_schema),
        "({ query: unknown; [key: string]: unknown; } | { reference: unknown; [key: string]: unknown; }) & { filters?: { tags?: Array<string>; }; query?: string; reference?: string; }"
    );
}

#[test]
fn omits_unknown_all_of_members_and_falls_back_to_sibling_type_or_properties() {
    // Reproduces openai/codex#64554: sibling `type: "string"` beside an untyped `allOf` member.
    let refined_string = json!({
        "type": "string",
        "pattern": "^[0-9a-f-]{36}$",
        "allOf": [{ "pattern": "^[^A-Z]*$" }]
    });
    assert_eq!(render_json_schema_to_typescript(&refined_string), "string");

    // Unhandled `not` and `if`/`then` `allOf` members do not pollute or hide sibling object fields.
    let conditional_object = json!({
        "type": "object",
        "properties": {
            "kind": { "type": "string" },
            "value": { "type": "integer" }
        },
        "required": ["kind", "value"],
        "allOf": [
            { "if": { "properties": { "kind": { "const": "summary" } } }, "then": { "required": ["value"] } },
            { "not": { "required": ["internal"] } }
        ]
    });
    assert_eq!(
        render_json_schema_to_typescript(&conditional_object),
        "{ kind: string; value: number; }"
    );
}

#[test]
fn deeply_nested_schema_within_max_bytes_does_not_exhaust_work_budget() {
    // Build an 8-level nested object whose final TypeScript rendering is ~7 KiB
    // (well below the 16 KiB output cap). Bottom-up O(depth * size) work accounting
    // charged each leaf at every ancestor and collapsed this to `unknown`.
    let mut leaf_props = serde_json::Map::new();
    for i in 0..20 {
        leaf_props.insert(
            format!("field_{i:02}"),
            json!({
                "type": "string",
                "description": "Concise field description explaining expected input value and format for the caller."
            }),
        );
    }
    let mut current = json!({
        "type": "object",
        "properties": leaf_props
    });
    for depth in 0..8 {
        current = json!({
            "type": "object",
            "properties": {
                format!("level_{depth}"): {
                    "allOf": [current]
                }
            }
        });
    }

    let mut renderer = JsonSchemaTypeRenderer::new(&current, DEFAULT_INPUT_SCHEMA_MAX_BYTES);
    let rendered = renderer.render(&current);
    assert!(!renderer.render_work_budget_exhausted);
    assert!(rendered.len() < DEFAULT_INPUT_SCHEMA_MAX_BYTES);
    assert!(rendered.contains("field_00?: string;"));
    assert!(rendered.contains("field_19?: string;"));
}

#[test]
fn truncated_unknown_clauses_still_count_toward_work_budget() {
    // Even though `"unknown"` clauses are truncated out of intersections, their
    // bytes remain charged so pathological schemas cannot bypass the work budget.
    let budget = 256;
    let schema = json!({
        "allOf": (0..200).map(|_| json!({ "not": { "required": ["x"] } })).collect::<Vec<_>>()
    });
    let mut renderer = JsonSchemaTypeRenderer::new(&schema, budget);
    assert_eq!(renderer.render(&schema), "unknown");
    assert!(renderer.render_work_budget_exhausted);
}
