//! Whether a call's arguments fit the schema that the model was given for the tool.
//!
//! Only the keywords that say what a value is are checked: type, enum, required, properties, items, minimum, maximum,
//! minItems and maxItems. Others are let through, as are properties that the schema doesn't name: some tools take more
//! than they list, and each refuses the names it doesn't know. A property that is null counts as not used, since models
//! write that.

use serde_json::Value;

/// Says where the value does not fit, for the model.
pub(crate) fn check(schema: &Value, value: &Value) -> Result<(), String> {
    fits(schema, value, "")
}

fn is(value: &Value, kind: &str) -> bool {
    match kind {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "number" => value.is_number(),
        "integer" => value.is_i64() || value.is_u64() || value.as_f64().is_some_and(|n| n.fract() == 0.0),
        _ => true,
    }
}

/// `path` leads to the value, such as `questions[0].options`. It is empty for the arguments themselves.
fn fits(schema: &Value, value: &Value, path: &str) -> Result<(), String> {
    let at = if path.is_empty() { "the arguments" } else { path };
    let kinds: Vec<&str> = match &schema["type"] {
        Value::String(one) => vec![one],
        Value::Array(several) => several.iter().filter_map(Value::as_str).collect(),
        _ => vec![],
    };
    if !kinds.is_empty() && !kinds.iter().any(|k| is(value, k)) {
        return Err(format!("{at} must be of type {}", kinds.join(" or ")));
    }
    if let Some(allowed) = schema["enum"].as_array() {
        if !allowed.contains(value) {
            let list: Vec<_> = allowed.iter().map(Value::to_string).collect();
            return Err(format!("{at} must be one of {}", list.join(", ")));
        }
    }
    if let Some(n) = value.as_f64() {
        if let Some(least) = schema["minimum"].as_f64().filter(|least| n < *least) {
            return Err(format!("{at} must be at least {least}"));
        }
        if let Some(most) = schema["maximum"].as_f64().filter(|most| n > *most) {
            return Err(format!("{at} must be at most {most}"));
        }
    }
    if let Some(list) = value.as_array() {
        let count = list.len() as u64;
        if let Some(least) = schema["minItems"].as_u64().filter(|least| count < *least) {
            return Err(format!("{at} must have {least} or more items"));
        }
        if let Some(most) = schema["maxItems"].as_u64().filter(|most| count > *most) {
            return Err(format!("{at} must have {most} or fewer items"));
        }
        if schema["items"].is_object() {
            for (i, item) in list.iter().enumerate() {
                fits(&schema["items"], item, &format!("{path}[{i}]"))?;
            }
        }
    }
    if let Some(object) = value.as_object() {
        for name in schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            if !object.contains_key(name) {
                return Err(format!("{at} must have {name}"));
            }
        }
        for (name, part) in object.iter().filter(|(_, part)| !part.is_null()) {
            if let Some(rules) = schema["properties"].get(name) {
                let inner = if path.is_empty() { name.clone() } else { format!("{path}.{name}") };
                fits(rules, part, &inner)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::check;
    use serde_json::json;

    fn schema() -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "how": {"type": "string", "enum": ["a", "b"]},
                "n": {"type": "integer", "minimum": 1, "maximum": 3},
                "maybe": {"type": ["string", "null"]},
                "list": {"type": "array", "minItems": 1, "maxItems": 2,
                         "items": {"type": "object", "properties": {"x": {"type": "boolean"}}, "required": ["x"]}}
            },
            "required": ["how"],
            "additionalProperties": false
        })
    }

    #[test]
    fn what_fits_is_let_through() {
        for input in [
            json!({"how": "a"}),
            json!({"how": "b", "n": 3, "maybe": null, "list": [{"x": true}]}),
            // Unused arguments, and ones that a tool takes without listing them.
            json!({"how": "a", "n": null, "unlisted": 7}),
        ] {
            assert_eq!(check(&schema(), &input), Ok(()), "{input}");
        }
    }

    #[test]
    fn what_does_not_fit_is_named() {
        for (input, said) in [
            (json!([]), "the arguments must be of type object"),
            (json!({}), "the arguments must have how"),
            (json!({"how": "c"}), "how must be one of \"a\", \"b\""),
            (json!({"how": "a", "n": "2"}), "n must be of type integer"),
            (json!({"how": "a", "n": 1.5}), "n must be of type integer"),
            (json!({"how": "a", "n": 0}), "n must be at least 1"),
            (json!({"how": "a", "n": 4}), "n must be at most 3"),
            (json!({"how": "a", "maybe": 1}), "maybe must be of type string or null"),
            (json!({"how": "a", "list": []}), "list must have 1 or more items"),
            (json!({"how": "a", "list": [{"x": true}, {"x": true}, {"x": true}]}), "list must have 2 or fewer items"),
            (json!({"how": "a", "list": [[true]]}), "list[0] must be of type object"),
            (json!({"how": "a", "list": [{}]}), "list[0] must have x"),
            (json!({"how": "a", "list": [{"x": true}, {"x": 1}]}), "list[1].x must be of type boolean"),
        ] {
            assert_eq!(check(&schema(), &input), Err(said.to_string()), "{input}");
        }
    }
}
