use serde_json::Value as JsonValue;
use std::collections::BTreeMap;

use crate::description::normalize_code_mode_identifier;

// Expose one nested recursive shape, then fall back to `unknown` on the next
// occurrence so generated tool declarations remain finite.
const MAX_LOCAL_REF_EXPANSIONS_PER_PATH: usize = 2;
// Bound repeated refs and DAG fan-out separately from cycle depth so one
// compact schema cannot expand into an arbitrarily large model-visible item.
const MAX_TOTAL_LOCAL_REF_EXPANSIONS: usize = 32;
// Bound individual schema rendering before assembling the final declaration.
pub const DEFAULT_INPUT_SCHEMA_MAX_BYTES: usize = 16_000;
// Bound total bytes written (including discarded intermediate clauses) so
// repeated local refs or pruned intersections cannot spend unbounded work
// before the final rendered-size cap runs.
const RENDER_WORK_MULTIPLIER: usize = 4;

pub fn render_json_schema_to_typescript(schema: &JsonValue) -> String {
    render_json_schema_to_typescript_with_budget(schema, DEFAULT_INPUT_SCHEMA_MAX_BYTES)
}

pub(crate) fn render_json_schema_to_typescript_with_budget(
    schema: &JsonValue,
    max_bytes: usize,
) -> String {
    let rendered = JsonSchemaTypeRenderer::new(schema, max_bytes).render(schema);
    if rendered.len() > max_bytes {
        "unknown".to_string()
    } else {
        rendered
    }
}

struct JsonSchemaTypeRenderer<'a> {
    root: &'a JsonValue,
    nested_schema_resource_depth: usize,
    active_local_ref_expansions: BTreeMap<String, usize>,
    remaining_local_ref_expansions: usize,
    remaining_render_work_bytes: usize,
    render_work_budget_exhausted: bool,
    output: String,
}

impl<'a> JsonSchemaTypeRenderer<'a> {
    fn new(root: &'a JsonValue, max_bytes: usize) -> Self {
        Self {
            root,
            nested_schema_resource_depth: 0,
            active_local_ref_expansions: BTreeMap::new(),
            remaining_local_ref_expansions: MAX_TOTAL_LOCAL_REF_EXPANSIONS,
            remaining_render_work_bytes: max_bytes.saturating_mul(RENDER_WORK_MULTIPLIER),
            render_work_budget_exhausted: false,
            output: String::new(),
        }
    }

    fn render(&mut self, schema: &JsonValue) -> String {
        self.output.clear();
        self.render_into(schema);
        if self.render_work_budget_exhausted {
            self.output.clear();
            "unknown".to_string()
        } else {
            std::mem::take(&mut self.output)
        }
    }

    fn render_into(&mut self, schema: &JsonValue) {
        if self.render_work_budget_exhausted {
            return;
        }

        // A nested `$id` starts a new schema resource. Fragment-only refs below
        // it are scoped to that resource, not to the outer document root.
        let enters_nested_schema_resource = !std::ptr::eq(schema, self.root)
            && schema
                .as_object()
                .is_some_and(|map| map.contains_key("$id"));
        if enters_nested_schema_resource {
            self.nested_schema_resource_depth += 1;
        }

        match schema {
            JsonValue::Bool(true) => {
                self.write_str("unknown");
            }
            JsonValue::Bool(false) => {
                self.write_str("never");
            }
            JsonValue::Object(map) => self.render_map(map),
            _ => {
                self.write_str("unknown");
            }
        }
        if enters_nested_schema_resource {
            self.nested_schema_resource_depth -= 1;
        }
    }

    fn render_map(&mut self, map: &serde_json::Map<String, JsonValue>) {
        if self.render_work_budget_exhausted {
            return;
        }

        if map.contains_key("$ref") {
            self.render_ref(map);
            return;
        }

        if let Some(value) = map.get("const") {
            self.write_literal(value);
            return;
        }

        if let Some(values) = map.get("enum").and_then(JsonValue::as_array)
            && !values.is_empty()
        {
            for (index, value) in values.iter().enumerate() {
                if index > 0 && !self.write_str(" | ") {
                    return;
                }
                if !self.write_literal(value) {
                    return;
                }
            }
            return;
        }

        let intersection_start = self.output.len();
        let mut concrete_count = 0usize;
        let mut first_clause_end = intersection_start;

        for key in ["anyOf", "oneOf"] {
            if let Some(variants) = map.get(key).and_then(JsonValue::as_array)
                && !variants.is_empty()
            {
                self.render_intersection_clause(
                    intersection_start,
                    &mut concrete_count,
                    &mut first_clause_end,
                    |renderer| renderer.render_union(variants),
                );
                if self.render_work_budget_exhausted {
                    return;
                }
            }
        }

        if let Some(variants) = map.get("allOf").and_then(JsonValue::as_array) {
            for variant in variants {
                self.render_intersection_clause(
                    intersection_start,
                    &mut concrete_count,
                    &mut first_clause_end,
                    |renderer| renderer.render_into(variant),
                );
                if self.render_work_budget_exhausted {
                    return;
                }
            }
        }

        if concrete_count == 0 || has_sibling_structural_keywords(map) {
            self.render_intersection_clause(
                intersection_start,
                &mut concrete_count,
                &mut first_clause_end,
                |renderer| {
                    if !renderer.render_structural_keywords(map) {
                        renderer.write_str("unknown");
                    }
                },
            );
            if self.render_work_budget_exhausted {
                return;
            }
        }

        if concrete_count == 0 {
            self.write_str("unknown");
        }
    }

    fn render_union(&mut self, variants: &[JsonValue]) {
        for (index, variant) in variants.iter().enumerate() {
            if index > 0 && !self.write_str(" | ") {
                return;
            }
            self.render_into(variant);
            if self.render_work_budget_exhausted {
                return;
            }
        }
    }

    /// Append one clause to an intersection rooted at `intersection_start`, dropping `"unknown"`
    /// identity clauses and parenthesizing union clauses only when intersected with another clause.
    fn render_intersection_clause<F>(
        &mut self,
        intersection_start: usize,
        concrete_count: &mut usize,
        first_clause_end: &mut usize,
        render_clause: F,
    ) where
        F: FnOnce(&mut Self),
    {
        let sep_start = self.output.len();
        if *concrete_count > 0 && !self.write_str(" & ") {
            return;
        }
        let clause_start = self.output.len();
        render_clause(self);
        if self.render_work_budget_exhausted {
            return;
        }

        if &self.output[clause_start..] == "unknown" {
            self.output.truncate(sep_start);
            return;
        }

        if *concrete_count == 0 {
            *first_clause_end = self.output.len();
            *concrete_count = 1;
            return;
        }

        let mut current_start = clause_start;
        if *concrete_count == 1
            && self.output[intersection_start..*first_clause_end].contains(" | ")
        {
            if !self.consume_render_work(2) {
                return;
            }
            self.output.insert(intersection_start, '(');
            self.output.insert(*first_clause_end + 1, ')');
            *first_clause_end += 2;
            current_start += 2;
        }

        if self.output[current_start..].contains(" | ") {
            if !self.consume_render_work(2) {
                return;
            }
            self.output.insert(current_start, '(');
            self.output.push(')');
        }

        *concrete_count += 1;
    }

    fn render_structural_keywords(&mut self, map: &serde_json::Map<String, JsonValue>) -> bool {
        if let Some(schema_type) = map.get("type") {
            if let Some(types) = schema_type.as_array() {
                let mut wrote_any = false;
                for schema_type in types.iter().filter_map(JsonValue::as_str) {
                    if wrote_any && !self.write_str(" | ") {
                        return true;
                    }
                    self.render_type_keyword(map, schema_type);
                    if self.render_work_budget_exhausted {
                        return true;
                    }
                    wrote_any = true;
                }
                if wrote_any {
                    return true;
                }
            }

            if let Some(schema_type) = schema_type.as_str() {
                self.render_type_keyword(map, schema_type);
                return true;
            }
        }

        if map.contains_key("properties")
            || map.contains_key("additionalProperties")
            || map.contains_key("required")
        {
            self.render_object(map);
            return true;
        }

        if map.contains_key("items") || map.contains_key("prefixItems") {
            self.render_array(map);
            return true;
        }

        false
    }

    fn render_ref(&mut self, map: &serde_json::Map<String, JsonValue>) {
        let ref_start = self.output.len();
        let resolved = if self.nested_schema_resource_depth > 0 {
            false
        } else if let Some(pointer) = map
            .get("$ref")
            .and_then(JsonValue::as_str)
            .and_then(local_json_pointer)
        {
            let active_expansions = self
                .active_local_ref_expansions
                .get(&pointer)
                .copied()
                .unwrap_or_default();
            if active_expansions >= MAX_LOCAL_REF_EXPANSIONS_PER_PATH
                || self.remaining_local_ref_expansions == 0
            {
                false
            } else {
                let target = if pointer.is_empty() {
                    Some(self.root)
                } else {
                    self.root.pointer(&pointer)
                };
                if let Some(target) = target {
                    self.remaining_local_ref_expansions -= 1;
                    self.active_local_ref_expansions
                        .insert(pointer.clone(), active_expansions + 1);
                    self.render_into(target);
                    if active_expansions == 0 {
                        self.active_local_ref_expansions.remove(&pointer);
                    } else {
                        self.active_local_ref_expansions
                            .insert(pointer, active_expansions);
                    }
                    true
                } else {
                    false
                }
            }
        } else {
            false
        };

        if !resolved {
            self.write_str("unknown");
        }
        if self.render_work_budget_exhausted {
            return;
        }

        let siblings = map
            .iter()
            .filter(|(key, _)| !matches!(key.as_str(), "$ref" | "$defs" | "definitions"))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        if !has_renderable_schema_keywords(&siblings) {
            return;
        }

        let ref_is_unknown = &self.output[ref_start..] == "unknown";
        if ref_is_unknown {
            self.output.truncate(ref_start);
            self.render_map(&siblings);
            return;
        }

        let ref_end = self.output.len();
        if !self.write_str(") & (") {
            return;
        }
        let sibling_start = self.output.len();
        self.render_map(&siblings);
        if self.render_work_budget_exhausted {
            return;
        }

        if &self.output[sibling_start..] == "unknown" {
            self.output.truncate(ref_end);
            return;
        }

        if !self.consume_render_work(2) {
            return;
        }
        self.output.insert(ref_start, '(');
        self.output.push(')');
    }

    fn render_type_keyword(&mut self, map: &serde_json::Map<String, JsonValue>, schema_type: &str) {
        match schema_type {
            "string" => {
                self.write_str("string");
            }
            "number" | "integer" => {
                self.write_str("number");
            }
            "boolean" => {
                self.write_str("boolean");
            }
            "null" => {
                self.write_str("null");
            }
            "array" => self.render_array(map),
            "object" => self.render_object(map),
            _ => {
                self.write_str("unknown");
            }
        }
    }

    fn render_array(&mut self, map: &serde_json::Map<String, JsonValue>) {
        if let Some(items) = map.get("items") {
            if !self.write_str("Array<") {
                return;
            }
            self.render_into(items);
            if self.render_work_budget_exhausted {
                return;
            }
            self.write_str(">");
            return;
        }

        if let Some(items) = map.get("prefixItems").and_then(JsonValue::as_array)
            && !items.is_empty()
        {
            if !self.write_str("[") {
                return;
            }
            for (index, item) in items.iter().enumerate() {
                if index > 0 && !self.write_str(", ") {
                    return;
                }
                self.render_into(item);
                if self.render_work_budget_exhausted {
                    return;
                }
            }
            self.write_str("]");
            return;
        }

        self.write_str("unknown[]");
    }

    fn write_additional_properties(
        &mut self,
        map: &serde_json::Map<String, JsonValue>,
        properties: &serde_json::Map<String, JsonValue>,
        prefix: &str,
    ) -> bool {
        if let Some(additional_properties) = map.get("additionalProperties") {
            match additional_properties {
                JsonValue::Bool(true) => {
                    self.write_str(prefix) && self.write_str("[key: string]: unknown;")
                }
                JsonValue::Bool(false) => true,
                value => {
                    if !self.write_str(prefix) || !self.write_str("[key: string]: ") {
                        return false;
                    }
                    self.render_into(value);
                    !self.render_work_budget_exhausted && self.write_str(";")
                }
            }
        } else if properties.is_empty() {
            self.write_str(prefix) && self.write_str("[key: string]: unknown;")
        } else {
            true
        }
    }

    fn write_object_property(
        &mut self,
        prefix: &str,
        name: &str,
        value: &JsonValue,
        required: &[&str],
    ) -> bool {
        if name.len() > self.remaining_render_work_bytes {
            self.render_work_budget_exhausted = true;
            return false;
        }
        let optional = if required.iter().any(|required_name| required_name == &name) {
            ""
        } else {
            "?"
        };
        let property_name = render_json_schema_property_name(name);
        if !self.write_str(prefix)
            || !self.write_str(&property_name)
            || !self.write_str(optional)
            || !self.write_str(": ")
        {
            return false;
        }
        self.render_into(value);
        !self.render_work_budget_exhausted && self.write_str(";")
    }

    fn render_object(&mut self, map: &serde_json::Map<String, JsonValue>) {
        let required = map
            .get("required")
            .and_then(JsonValue::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(JsonValue::as_str)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let empty_properties = serde_json::Map::new();
        let properties = map
            .get("properties")
            .and_then(JsonValue::as_object)
            .unwrap_or(&empty_properties);

        let mut sorted_properties = properties.iter().collect::<Vec<_>>();
        sorted_properties.sort_unstable_by_key(|(name_a, _)| *name_a);
        let mut undeclared_required = required
            .iter()
            .copied()
            .filter(|name| !properties.contains_key(*name))
            .collect::<Vec<_>>();
        undeclared_required.sort_unstable();
        undeclared_required.dedup();

        if sorted_properties
            .iter()
            .any(|(_, value)| has_property_description(value))
        {
            if !self.write_str("{") {
                return;
            }
            for (name, value) in sorted_properties {
                if let Some(description) = value.get("description").and_then(JsonValue::as_str) {
                    for description_line in description
                        .lines()
                        .map(str::trim)
                        .filter(|line| !line.is_empty())
                    {
                        if description_line.len().saturating_add(6)
                            > self.remaining_render_work_bytes
                            || !self.write_str("\n  // ")
                            || !self.write_str(description_line)
                        {
                            self.render_work_budget_exhausted = true;
                            return;
                        }
                    }
                }

                if !self.write_object_property("\n  ", name, value, &required) {
                    return;
                }
            }
            for name in undeclared_required {
                if name.len() > self.remaining_render_work_bytes {
                    self.render_work_budget_exhausted = true;
                    return;
                }
                let property_name = render_json_schema_property_name(name);
                if !self.write_str("\n  ")
                    || !self.write_str(&property_name)
                    || !self.write_str(": unknown;")
                {
                    return;
                }
            }

            if !self.write_additional_properties(map, properties, "\n  ") {
                return;
            }
            self.write_str("\n}");
            return;
        }

        let has_additional = match map.get("additionalProperties") {
            Some(JsonValue::Bool(false)) => false,
            Some(_) => true,
            None => properties.is_empty(),
        };
        if sorted_properties.is_empty() && undeclared_required.is_empty() && !has_additional {
            self.write_str("{}");
            return;
        }

        if !self.write_str("{ ") {
            return;
        }
        let mut wrote_any = false;
        for (name, value) in sorted_properties {
            let prefix = if wrote_any { " " } else { "" };
            if !self.write_object_property(prefix, name, value, &required) {
                return;
            }
            wrote_any = true;
        }
        for name in undeclared_required {
            if name.len() > self.remaining_render_work_bytes {
                self.render_work_budget_exhausted = true;
                return;
            }
            let prefix = if wrote_any { " " } else { "" };
            let property_name = render_json_schema_property_name(name);
            if !self.write_str(prefix)
                || !self.write_str(&property_name)
                || !self.write_str(": unknown;")
            {
                return;
            }
            wrote_any = true;
        }

        let additional_prefix = if wrote_any { " " } else { "" };
        if !self.write_additional_properties(map, properties, additional_prefix) {
            return;
        }
        self.write_str(" }");
    }

    fn write_literal(&mut self, value: &JsonValue) -> bool {
        if json_literal_serialization_upper_bound(value) > self.remaining_render_work_bytes {
            self.render_work_budget_exhausted = true;
            false
        } else {
            let literal = render_json_schema_literal(value);
            self.write_str(&literal)
        }
    }

    fn write_str(&mut self, text: &str) -> bool {
        if !self.consume_render_work(text.len()) {
            return false;
        }
        self.output.push_str(text);
        true
    }

    fn consume_render_work(&mut self, rendered_bytes: usize) -> bool {
        if rendered_bytes > self.remaining_render_work_bytes {
            self.render_work_budget_exhausted = true;
            false
        } else {
            self.remaining_render_work_bytes -= rendered_bytes;
            true
        }
    }
}

fn has_sibling_structural_keywords(map: &serde_json::Map<String, JsonValue>) -> bool {
    map.get("properties")
        .and_then(JsonValue::as_object)
        .is_some_and(|properties| !properties.is_empty())
        || map
            .get("required")
            .and_then(JsonValue::as_array)
            .is_some_and(|required| !required.is_empty())
        || map
            .get("additionalProperties")
            .is_some_and(JsonValue::is_object)
        || map.contains_key("items")
        || map.contains_key("prefixItems")
}

fn local_json_pointer(reference: &str) -> Option<String> {
    let fragment = reference.strip_prefix('#')?;
    let pointer = percent_decode_uri_fragment(fragment)?;
    if pointer.is_empty() || pointer.starts_with('/') {
        Some(pointer)
    } else {
        None
    }
}

fn percent_decode_uri_fragment(fragment: &str) -> Option<String> {
    let bytes = fragment.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = decode_hex_digit(*bytes.get(index + 1)?)?;
            let low = decode_hex_digit(*bytes.get(index + 2)?)?;
            decoded.push((high << 4) | low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

fn decode_hex_digit(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        b'A'..=b'F' => Some(digit - b'A' + 10),
        _ => None,
    }
}

fn has_renderable_schema_keywords(map: &serde_json::Map<String, JsonValue>) -> bool {
    [
        "const",
        "enum",
        "anyOf",
        "oneOf",
        "allOf",
        "type",
        "properties",
        "additionalProperties",
        "required",
        "items",
        "prefixItems",
    ]
    .iter()
    .any(|key| map.contains_key(*key))
}

fn has_property_description(value: &JsonValue) -> bool {
    value
        .get("description")
        .and_then(JsonValue::as_str)
        .is_some_and(|description| !description.is_empty())
}

fn render_json_schema_property_name(name: &str) -> String {
    if normalize_code_mode_identifier(name) == name {
        name.to_string()
    } else {
        serde_json::to_string(name).unwrap_or_else(|_| format!("\"{}\"", name.replace('"', "\\\"")))
    }
}

fn render_json_schema_literal(value: &JsonValue) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "unknown".to_string())
}

fn json_literal_serialization_upper_bound(value: &JsonValue) -> usize {
    match value {
        JsonValue::Null => 4,
        JsonValue::Bool(false) => 5,
        JsonValue::Bool(true) => 4,
        JsonValue::Number(number) => number.to_string().len(),
        // JSON escaping can expand one UTF-8 byte to at most one six-byte
        // Unicode escape, so this bounds allocation before serialization.
        JsonValue::String(string) => string.len().saturating_mul(6).saturating_add(2),
        JsonValue::Array(values) => values.iter().fold(2, |size, value| {
            size.saturating_add(1)
                .saturating_add(json_literal_serialization_upper_bound(value))
        }),
        JsonValue::Object(map) => map.iter().fold(2, |size, (key, value)| {
            size.saturating_add(4)
                .saturating_add(key.len().saturating_mul(6))
                .saturating_add(json_literal_serialization_upper_bound(value))
        }),
    }
}

#[cfg(test)]
#[path = "json_schema_types_tests.rs"]
mod tests;
