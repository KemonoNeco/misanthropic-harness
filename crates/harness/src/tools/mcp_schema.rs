//! Repairs the schemas of tools that others wrote, such as those of MCP servers.
//!
//! Services hold every schema to JSON Schema 2020-12, all the way down. One mistake in it, and they refuse each request that has the tool. Many
//! servers speak older drafts, and some none. What an older draft says is said in the new way here, and what is not valid at all is told in
//! words where it stood, so that nothing is lost. A schema that is right stays as it is.

use super::mcp::json_text;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};

/// What stands under a word of JSON Schema, if that is more schemas.
enum Below {
    One,
    List,
    Named,
}

fn below(key: &str) -> Option<Below> {
    Some(match key {
        "items" | "contains" | "not" | "if" | "then" | "else" | "propertyNames" | "contentSchema" => Below::One,
        "additionalItems" | "additionalProperties" | "unevaluatedItems" | "unevaluatedProperties" => Below::One,
        "allOf" | "anyOf" | "oneOf" | "prefixItems" => Below::List,
        "properties" | "patternProperties" | "$defs" | "definitions" | "dependentSchemas" | "dependencies" => Below::Named,
        _ => return None,
    })
}

/// Does this with the schema and then with each one in it. They come with the way that leads to them in a `$ref`.
fn each(schema: &mut Value, at: &str, f: &mut dyn FnMut(&mut Value, &str)) {
    f(schema, at);
    let Some(all) = schema.as_object_mut() else { return };
    for (key, v) in all {
        match (below(key), v) {
            (Some(Below::One), v) => each(v, &format!("{at}/{key}"), f),
            (Some(Below::List), Value::Array(list)) => list.iter_mut().enumerate().for_each(|(i, v)| each(v, &format!("{at}/{key}/{i}"), f)),
            (Some(Below::Named), Value::Object(all)) => {
                // Those of an older draft can also name other arguments.
                for (name, v) in all.iter_mut().filter(|(_, v)| key != "dependencies" || !is_names(v)) {
                    each(v, &format!("{at}/{key}/{}", name.replace('~', "~0").replace('/', "~1")), f);
                }
            }
            _ => {}
        }
    }
}

/// Whether all of these are texts, each only once.
fn is_names(v: &Value) -> bool {
    let mut seen = HashSet::new();
    v.as_array().is_some_and(|all| all.iter().all(|n| n.as_str().is_some_and(|n| seen.insert(n))))
}

/// Whether this can be a pattern for texts, as far as that shows without knowing which kind of patterns the service has. A common mistake is
/// one for the names of files, such as `*.txt`.
fn is_pattern(text: &str) -> bool {
    // What a `*` or `+` repeats is still missing at the start, and after these.
    let (mut open, mut in_class, mut nothing, mut again) = (0, false, true, false);
    // The last sign in a class, if it can begin a range.
    let mut before = None;
    let mut all = text.chars();
    while let Some(c) = all.next() {
        match c {
            '\\' if all.next().is_none() => return false,
            ']' if in_class => in_class = false,
            '-' if in_class => {
                let next = all.clone().next().filter(char::is_ascii_alphanumeric);
                if before.zip(next).is_some_and(|(a, b)| a > b) {
                    return false;
                }
            }
            _ if in_class => {}
            '[' => in_class = true,
            '*' | '+' | '?' if nothing => return false,
            '*' if again => return false,
            '{' => {
                let sizes = all.as_str().split('}').next().and_then(|s| s.split_once(','));
                let sizes = sizes.and_then(|(a, b)| Some((a.parse::<u64>().ok()?, b.parse::<u64>().ok()?)));
                if sizes.is_some_and(|(least, most)| least > most) {
                    return false;
                }
            }
            '(' => {
                open += 1;
                // Such as `(?:a)` and `(?=a)`.
                if all.as_str().starts_with('?') {
                    all.next();
                }
            }
            ')' if open == 0 => return false,
            ')' => open -= 1,
            _ => {}
        }
        nothing = matches!(c, '(' | '|' | '^') && !in_class;
        again = matches!(c, '*' | '+' | '?') && !in_class;
        before = Some(c).filter(|c| in_class && c.is_ascii_alphanumeric());
    }
    open == 0 && !in_class
}

/// Whether what stands under this word is of a kind that may. Words that JSON Schema does not know can hold anything.
fn fits(key: &str, v: &Value) -> bool {
    let kind = |v: &Value| {
        v.as_str().is_some_and(|k| ["array", "boolean", "integer", "null", "number", "object", "string"].contains(&k))
    };
    let is_address = |t: &str| url::Url::parse(t).is_ok();
    match key {
        "type" => kind(v) || (is_names(v) && v.as_array().is_some_and(|all| !all.is_empty() && all.iter().all(kind))),
        // None at all would be valid, but then nothing could be given, and some services refuse it.
        "enum" => v.as_array().is_some_and(|all| !all.is_empty()),
        "examples" => v.is_array(),
        "required" => is_names(v),
        "dependentRequired" => v.as_object().is_some_and(|all| all.values().all(is_names)),
        "multipleOf" => v.as_f64().is_some_and(|n| n > 0.0),
        "minimum" | "maximum" | "exclusiveMinimum" | "exclusiveMaximum" => v.is_number(),
        "minLength" | "maxLength" | "minItems" | "maxItems" | "minContains" | "maxContains" | "minProperties" | "maxProperties" => {
            v.as_f64().is_some_and(|n| n >= 0.0 && n.fract() == 0.0)
        }
        "uniqueItems" | "deprecated" | "readOnly" | "writeOnly" => v.is_boolean(),
        "title" | "description" | "$comment" | "format" | "contentEncoding" | "contentMediaType" | "$ref" | "$dynamicRef"
        | "$recursiveRef" => v.is_string(),
        "$schema" => v.as_str().is_some_and(is_address),
        "pattern" => v.as_str().is_some_and(is_pattern),
        "patternProperties" => v.as_object().is_some_and(|all| all.keys().all(|k| is_pattern(k))),
        "$id" => v.as_str().is_some_and(|t| t.find('#').is_none_or(|at| at + 1 == t.len())),
        "$anchor" | "$dynamicAnchor" | "$recursiveAnchor" => v.as_str().is_some_and(|t| {
            t.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && t.chars().all(|c| c.is_ascii_alphanumeric() || "-._".contains(c))
        }),
        "$vocabulary" => v.as_object().is_some_and(|all| all.iter().all(|(k, v)| is_address(k) && v.is_boolean())),
        key => match below(key) {
            // What is in there is looked at by itself.
            None | Some(Below::One) => true,
            Some(Below::List) => v.as_array().is_some_and(|all| !all.is_empty()),
            Some(Below::Named) => v.is_object(),
        },
    }
}

/// Adds to what a schema says of itself.
fn tell(all: &mut Map<String, Value>, text: &str) {
    let own = all.get("description").and_then(Value::as_str).filter(|d| !d.is_empty()).map(|d| format!("{d} ")).unwrap_or_default();
    all.insert("description".into(), format!("{own}{text}").into());
}

fn tell_odd(all: &mut Map<String, Value>, odd: Map<String, Value>) {
    if !odd.is_empty() {
        tell(all, &format!("The server also says of this: {}", json_text(&odd.into())));
    }
}

/// What older drafts say in another way. Says whether there was anything.
fn renew(all: &mut Map<String, Value>) -> bool {
    let before = all.clone();
    // Up to draft 4, these said whether the limit itself is left out.
    for (key, limit) in [("exclusiveMinimum", "minimum"), ("exclusiveMaximum", "maximum")] {
        match all.get(key).and_then(Value::as_bool) {
            Some(true) if all.get(limit).is_some_and(Value::is_number) => {
                let limit = all.shift_remove(limit).unwrap_or_default();
                all.insert(key.into(), limit);
            }
            Some(false) => _ = all.shift_remove(key),
            _ => {}
        }
    }
    // Up to 2019-09, a list here was for the items one by one, and the rest had another word.
    if let Some(list) = all.get("items").and_then(Value::as_array).filter(|_| !all.contains_key("prefixItems")).cloned() {
        let mut rest = all.shift_remove("additionalItems").unwrap_or(json!({}));
        if rest == false {
            let most = all.get("maxItems").and_then(Value::as_u64).map_or(list.len() as u64, |m| m.min(list.len() as u64));
            all.insert("maxItems".into(), most.into());
            rest = json!({});
        }
        all.insert("items".into(), rest);
        if !list.is_empty() {
            all.insert("prefixItems".into(), list.into());
        }
    }
    // Up to draft 3, each argument said for itself whether it is needed.
    let mut needed = vec![];
    for (name, v) in all.get_mut("properties").and_then(Value::as_object_mut).into_iter().flatten() {
        let Some(is_needed) = v.get("required").and_then(Value::as_bool) else { continue };
        v.as_object_mut().map(|v| v.shift_remove("required"));
        needed.extend(is_needed.then(|| Value::from(name.as_str())));
    }
    if !needed.is_empty() {
        if let Some(Value::Array(list)) = all.get_mut("required") {
            list.extend(needed);
        } else if let Some(was) = all.insert("required".into(), needed.into()) {
            tell_odd(all, Map::from_iter([("required".into(), was)]));
        }
    }
    *all != before
}

/// Says whether something was said in a newer way.
fn repair(schema: &mut Value, at: &str) -> bool {
    let Some(all) = schema.as_object_mut() else {
        // Yes and no are schemas too. But some services only know the empty one, which means the same as a yes.
        let may_be_yes = ["additionalProperties", "unevaluatedProperties", "additionalItems", "unevaluatedItems"];
        let is_yes = *schema == true && !may_be_yes.iter().any(|k| at.ends_with(&format!("/{k}")));
        if is_yes {
            *schema = json!({});
        } else if !schema.is_boolean() {
            *schema = json!({"description": format!("The server says of this: {}", json_text(schema))});
        }
        return false;
    };
    // Written by programs that have no value for them. For a default it can be one.
    let is_known = |k: &str| below(k).is_some() || (!["default", "const"].contains(&k) && !fits(k, &Value::Null));
    all.retain(|k, v| !v.is_null() || !is_known(k));
    let is_new = renew(all);
    let mut odd = Map::new();
    if let Some(Value::Array(list)) = all.get_mut("required") {
        let mut seen = HashSet::new();
        let no_names: Vec<_> = list.iter().filter(|n| !n.is_string()).cloned().collect();
        list.retain(|n| n.as_str().is_some_and(|n| seen.insert(n.to_string())));
        if !no_names.is_empty() {
            odd.insert("required".into(), no_names.into());
        }
    }
    let wrong: Vec<_> = all.iter().filter(|(k, v)| !fits(k, v)).map(|(k, _)| k.clone()).collect();
    odd.extend(wrong.iter().filter_map(|k| all.shift_remove_entry(k)));
    tell_odd(all, odd);
    let is_list = all.get("type").is_some_and(|t| t == "array" || t.as_array().is_some_and(|t| t.iter().any(|t| t == "array")));
    if is_list && !all.contains_key("items") && !all.contains_key("unevaluatedItems") {
        // It means the same without, but some services want it said.
        all.insert("items".into(), json!({}));
    }
    is_new
}

/// Makes a schema valid, and all that are in it.
pub(super) fn make_valid(schema: &mut Value) {
    let mut is_new = false;
    each(schema, "", &mut |s, at| is_new |= repair(s, at));
    if is_new {
        // It is not valid any more by the older draft that it may name.
        each(schema, "", &mut |s, _| _ = s.as_object_mut().and_then(|s| s.shift_remove("$schema")));
    }
}

/// Tells in words of each `$ref` that leads to no schema in here, or only to itself. Services look for them, and nobody loads one from
/// elsewhere. This comes last, since what a `$ref` leads to can be gone by then.
pub(super) fn drop_loose_ends(schema: &mut Value) {
    const TO: [&str; 2] = ["$ref", "$dynamicRef"];
    // Each place where a schema stands, with where that leads on to, and the names that places have.
    let (mut places, mut names) = (HashMap::new(), HashMap::new());
    each(schema, "", &mut |s, at| {
        places.insert(at.to_string(), s.get("$ref").and_then(Value::as_str).map(String::from));
        let own = ["$anchor", "$dynamicAnchor"].into_iter().filter_map(|k| s.get(k)?.as_str());
        names.extend(own.map(|n| (n.to_string(), at.to_string())));
    });
    let own = schema.get("$id").and_then(Value::as_str).map(|id| id.trim_end_matches('#').to_string()).filter(|id| !id.is_empty());
    let place = |to: &str| -> Option<String> {
        // With the address of the schema itself, it leads to the same place.
        let here = own.as_deref().and_then(|own| to.strip_prefix(own)).filter(|rest| rest.is_empty() || rest.starts_with('#'));
        let to = here.map_or(to, |rest| if rest.is_empty() { "#" } else { rest });
        let to = percent_encoding::percent_decode_str(to.strip_prefix('#')?).decode_utf8().ok()?;
        let at = if to.is_empty() || to.starts_with('/') { to.into_owned() } else { names.get(to.as_ref())?.clone() };
        places.contains_key(&at).then_some(at)
    };
    let leads = |to: &str| {
        let (mut seen, mut next) = (HashSet::new(), place(to));
        if next.is_none() {
            return false;
        }
        while let Some(at) = next {
            if !seen.insert(at.clone()) {
                return false;
            }
            next = places[&at].as_deref().and_then(place);
        }
        true
    };
    each(schema, "", &mut |s, _| {
        let Some(all) = s.as_object_mut() else { return };
        let loose: Vec<_> = TO.into_iter().filter(|k| all.get(*k).and_then(Value::as_str).is_some_and(|to| !leads(to))).collect();
        let odd = loose.into_iter().filter_map(|k| all.shift_remove_entry(k)).collect();
        tell_odd(all, odd);
    });
}
