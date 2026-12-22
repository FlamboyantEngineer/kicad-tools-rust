//! The check of a call's arguments against the schema of its tool, at every level.
//!
//! The schemas use a part of JSON Schema: `type`, `enum`, `properties`, `required`, `items` and
//! `additionalProperties`, which is the schema of members whose names are free.

use serde_json::{Map, Value as Json, json};

use super::{ApiError, invalid};

/// More than any length in millimetres, angle or share, and far from where nanometres overflow.
const MOST: f64 = 1e6;

/// Whole numbers beyond this are not exact in JSON.
const MOST_WHOLE: f64 = 9_007_199_254_740_992.0;

/// Says in the schema that objects with named members have no others.
pub(super) fn close(schema: &mut Json) {
    let Some(map) = schema.as_object_mut() else {
        return;
    };
    if let Some(Json::Object(properties)) = map.get_mut("properties") {
        properties.values_mut().for_each(close);
        map.entry("additionalProperties").or_insert(json!(false));
    }
    for key in ["items", "additionalProperties"] {
        if let Some(inner) = map.get_mut(key) {
            close(inner);
        }
    }
}

/// Checks the arguments of the tool `name`.
pub(super) fn check(name: &str, schema: &Json, given: &Map<String, Json>) -> Result<(), ApiError> {
    members(schema, given, &|key| match key {
        Member::Of(key) => key.to_owned(),
        Member::Unknown(key) => format!("{name} takes no argument {key}"),
        Member::Missing(key) => format!("{name} needs the argument {key}"),
    })
}

/// What a member of an object is asked about, for the text of an error.
enum Member<'a> {
    Of(&'a str),
    Unknown(&'a str),
    Missing(&'a str),
}

fn members(
    schema: &Json,
    given: &Map<String, Json>,
    text: &dyn Fn(Member) -> String,
) -> Result<(), ApiError> {
    let required = schema["required"].as_array().into_iter().flatten();
    for key in required.filter_map(Json::as_str) {
        if given.get(key).is_none_or(Json::is_null) {
            return Err(invalid(text(Member::Missing(key))));
        }
    }
    let properties = schema["properties"].as_object();
    for (key, value) in given {
        if let Some(schema) = properties.and_then(|p| p.get(key)) {
            // Null is as good as not given.
            if !value.is_null() {
                fits(schema, value, &text(Member::Of(key)))?;
            }
            continue;
        }
        match schema.get("additionalProperties") {
            None => {}
            Some(Json::Bool(false)) => return Err(invalid(text(Member::Unknown(key)))),
            Some(others) => fits(others, value, &text(Member::Of(key)))?,
        }
    }
    Ok(())
}

/// Checks a value; `path` is how an error calls it, such as `changes[2].side`.
fn fits(schema: &Json, value: &Json, path: &str) -> Result<(), ApiError> {
    if let Some(allowed) = schema["enum"].as_array() {
        // 90.0 is 90.
        let same = |a: &Json| a == value || a.is_number() && a.as_f64() == value.as_f64();
        if !allowed.iter().any(same) {
            let allowed = allowed.iter().map(|a| match a {
                Json::String(text) => text.clone(),
                other => other.to_string(),
            });
            let allowed: Vec<_> = allowed.collect();
            return Err(invalid(format!(
                "{path} cannot be {value}; it is one of {}",
                allowed.join(", ")
            )));
        }
    }
    let wrong = |what: &str| Err(invalid(format!("{path} is not {what}")));
    let range = |number: f64, most: f64| {
        if number.abs() <= most {
            return Ok(());
        }
        Err(invalid(format!("{path} is {value}: out of range")))
    };
    match schema["type"].as_str() {
        Some("string") if !value.is_string() => wrong("a text"),
        Some("boolean") if !value.is_boolean() => wrong("true or false"),
        Some("number") => match value.as_f64() {
            Some(number) => range(number, MOST),
            None => wrong("a number"),
        },
        Some("integer") => match value.as_f64() {
            Some(number) if number.fract() == 0.0 => range(number, MOST_WHOLE),
            _ => wrong("a whole number"),
        },
        Some("array") => match value {
            Json::Array(list) => {
                for (index, one) in list.iter().enumerate() {
                    fits(&schema["items"], one, &format!("{path}[{index}]"))?;
                }
                Ok(())
            }
            // One text alone is a list of one.
            Json::String(_) if of_texts(&schema["items"]) => fits(&schema["items"], value, path),
            _ => wrong("a list"),
        },
        Some("object") => match value {
            Json::Object(given) => members(schema, given, &|key| match key {
                Member::Of(key) => format!("{path}.{key}"),
                Member::Missing(key) => format!("{path} needs the member {key}"),
                Member::Unknown(key) => {
                    let names = schema["properties"].as_object();
                    let names: Vec<_> = names.into_iter().flat_map(Map::keys).collect();
                    let names: Vec<_> = names.into_iter().map(String::as_str).collect();
                    let names = names.join(", ");
                    format!("{path} has no member {key}; it can have {names}")
                }
            }),
            _ => wrong("an object"),
        },
        _ => Ok(()),
    }
}

fn of_texts(items: &Json) -> bool {
    items["type"] == "string" || items["enum"][0].is_string()
}
