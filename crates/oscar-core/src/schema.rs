//! Minimal JSON Schema validation for tool arguments.
//!
//! Covers exactly the subset the tool specs use: `type`, `properties`,
//! `required`, `additionalProperties`, `items`, `enum`. Unknown keywords are
//! ignored. This is deliberately small — the point is that a tool never sees
//! arguments its published schema forbids, not that we implement draft-2020.

#![forbid(unsafe_code)]

use serde_json::Value;

pub fn validate(value: &Value, schema: &Value) -> Result<(), String> {
    if let Some(allowed) = schema.get("enum").and_then(|v| v.as_array())
        && !allowed.contains(value)
    {
        return Err(format!("expected one of {allowed:?}"));
    }

    let kind = schema.get("type").and_then(|v| v.as_str());
    match kind {
        None => Ok(()),
        Some("object") => {
            let object = value
                .as_object()
                .ok_or_else(|| format!("expected object, got {}", type_name(value)))?;

            if let Some(required) = schema.get("required").and_then(|v| v.as_array()) {
                for key in required.iter().filter_map(|v| v.as_str()) {
                    if !object.contains_key(key) {
                        return Err(format!("missing required field '{key}'"));
                    }
                }
            }

            let required_keys: Vec<&str> = schema
                .get("required")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
                .unwrap_or_default();

            let properties = schema.get("properties").and_then(|v| v.as_object());
            for (key, item) in object {
                let declared = properties.map(|p| p.contains_key(key)).unwrap_or(false);
                // OpenAI strict mode and many local models send explicit null
                // for a *declared* optional argument. Treat it as absent, but
                // do not let null smuggle an undeclared key past
                // `additionalProperties: false`.
                if item.is_null() && declared && !required_keys.contains(&key.as_str()) {
                    continue;
                }
                match properties.and_then(|p| p.get(key)) {
                    Some(sub) => {
                        validate(item, sub).map_err(|e| format!("{key}: {e}"))?;
                    }
                    None => match schema.get("additionalProperties") {
                        Some(Value::Bool(false)) => {
                            return Err(format!("unexpected field '{key}'"));
                        }
                        Some(sub) => validate(item, sub).map_err(|e| format!("{key}: {e}"))?,
                        None => {}
                    },
                }
            }
            Ok(())
        }
        Some("array") => {
            let array = value
                .as_array()
                .ok_or_else(|| format!("expected array, got {}", type_name(value)))?;
            if let Some(items) = schema.get("items") {
                for (index, item) in array.iter().enumerate() {
                    validate(item, items).map_err(|e| format!("[{index}]: {e}"))?;
                }
            }
            Ok(())
        }
        Some("string") => require(value.is_string(), "string", value),
        Some("boolean") => require(value.is_boolean(), "boolean", value),
        Some("integer") => require(
            value.is_i64()
                || value.is_u64()
                || value.as_f64().map(|f| f.fract() == 0.0).unwrap_or(false),
            "integer",
            value,
        ),
        Some("number") => require(value.is_number(), "number", value),
        Some("null") => require(value.is_null(), "null", value),
        Some(other) => Err(format!("unsupported schema type '{other}'")),
    }
}

/// `value` with what models often write as text turned into what `schema`
/// asks for: `"900"` where a number is asked, `"true"` or `"false"` where
/// a boolean is, in the arguments and in their objects and lists. Only a
/// plain number or exactly `true`/`false` turns; a text the schema also
/// allows stays text, and anything else stays as it is for [`validate`]
/// to name. `None`: nothing to change.
pub fn coerce(value: &Value, schema: &Value) -> Option<Value> {
    match value {
        Value::String(text) => from_text(text, schema),
        Value::Object(object) => {
            let properties = schema.get("properties").and_then(|v| v.as_object());
            let rest = schema.get("additionalProperties").filter(|v| v.is_object());
            let mut changed = None::<serde_json::Map<String, Value>>;
            for (key, item) in object {
                let Some(sub) = properties.and_then(|p| p.get(key)).or(rest) else {
                    continue;
                };
                if let Some(new) = coerce(item, sub) {
                    changed
                        .get_or_insert_with(|| object.clone())
                        .insert(key.clone(), new);
                }
            }
            changed.map(Value::Object)
        }
        Value::Array(items) => {
            let sub = schema.get("items").filter(|v| v.is_object())?;
            let mut changed = None::<Vec<Value>>;
            for (index, item) in items.iter().enumerate() {
                if let Some(new) = coerce(item, sub) {
                    changed.get_or_insert_with(|| items.clone())[index] = new;
                }
            }
            changed.map(Value::Array)
        }
        _ => None,
    }
}

/// `text` as the number or boolean `schema` asks for, when it is one.
fn from_text(text: &str, schema: &Value) -> Option<Value> {
    let types: Vec<&str> = match schema.get("type")? {
        Value::String(one) => vec![one.as_str()],
        Value::Array(many) => many.iter().filter_map(|v| v.as_str()).collect(),
        _ => return None,
    };
    let wants = |kind: &str| types.contains(&kind);
    if wants("string") {
        return None;
    }
    let text = text.trim();
    let turned = if wants("boolean") && (text == "true" || text == "false") {
        Value::Bool(text == "true")
    } else if !(wants("integer") || wants("number")) || !plain_number(text) {
        return None;
    } else if let Ok(n) = text.parse::<i64>() {
        Value::from(n)
    } else if let Ok(n) = text.parse::<u64>() {
        Value::from(n)
    } else if wants("number") {
        let n = text.parse::<f64>().ok().filter(|n| n.is_finite())?;
        Value::Number(serde_json::Number::from_f64(n)?)
    } else {
        // An integer asked for and `"1.5"` given: stays text, and
        // `validate` names it.
        return None;
    };
    // A value outside the enum stays the model's, for `validate` to name.
    match schema.get("enum").and_then(|v| v.as_array()) {
        Some(allowed) if !allowed.contains(&turned) => None,
        _ => Some(turned),
    }
}

/// Digits, with a minus before them and a fraction after them if any:
/// `900`, `-3`, `2.5`, `0.5`. Not `1e3`, `0x10`, `inf` or `NaN`, and not
/// with a leading zero (`0644`, `007`): a mode or a code, whose meaning a
/// number would lose.
fn plain_number(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, "0"));
    let all_digits = |part: &str| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit());
    all_digits(whole) && all_digits(fraction) && (whole == "0" || !whole.starts_with('0'))
}

fn require(ok: bool, expected: &str, value: &Value) -> Result<(), String> {
    if ok {
        Ok(())
    } else {
        Err(format!("expected {expected}, got {}", type_name(value)))
    }
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema() -> Value {
        json!({
            "type":"object",
            "properties":{
                "path":{"type":"string"},
                "limit":{"type":"integer"},
                "mode":{"type":"string","enum":["a","b"]}
            },
            "required":["path"],
            "additionalProperties":false
        })
    }

    #[test]
    fn accepts_a_conforming_object() {
        validate(&json!({"path":"x"}), &schema()).unwrap();
        validate(&json!({"path":"x","limit":3}), &schema()).unwrap();
        validate(&json!({"path":"x","mode":"b"}), &schema()).unwrap();
    }

    #[test]
    fn rejects_unexpected_fields() {
        let err = validate(&json!({"path":"x","command":"true"}), &schema()).unwrap_err();
        assert!(err.contains("unexpected field 'command'"), "{err}");
    }

    #[test]
    fn rejects_missing_required_and_wrong_types() {
        assert!(
            validate(&json!({}), &schema())
                .unwrap_err()
                .contains("missing required")
        );
        assert!(
            validate(&json!({"path":1}), &schema())
                .unwrap_err()
                .contains("path: expected string")
        );
        assert!(
            validate(&json!({"path":"x","limit":"many"}), &schema())
                .unwrap_err()
                .contains("integer")
        );
    }

    #[test]
    fn rejects_values_outside_enum() {
        assert!(validate(&json!({"path":"x","mode":"z"}), &schema()).is_err());
    }

    #[test]
    fn numbers_and_booleans_written_as_text_take_the_asked_type() {
        let schema = json!({
            "type":"object",
            "properties":{
                "timeout":{"type":"integer"},
                "ratio":{"type":"number"},
                "all":{"type":"boolean"},
                "id":{"type":["integer","null"]},
                "name":{"type":"string"},
                "either":{"type":["string","integer"]},
                "level":{"type":"integer","enum":[1,2]},
                "ids":{"type":"array","items":{"type":"integer"}},
                "inner":{"type":"object","properties":{"n":{"type":"integer"}}}
            },
            "additionalProperties":false
        });
        let given = json!({
            "timeout":"900", "ratio":"2.5", "all":"true", "id":" 42 ",
            "name":"7", "either":"8", "level":"2",
            "ids":["1", 2, "3"], "inner":{"n":"-4"}
        });
        let turned = coerce(&given, &schema).unwrap();
        assert_eq!(
            turned,
            json!({
                "timeout":900, "ratio":2.5, "all":true, "id":42,
                "name":"7", "either":"8", "level":2,
                "ids":[1, 2, 3], "inner":{"n":-4}
            })
        );
        validate(&turned, &schema).unwrap();
        assert_eq!(
            coerce(&json!({"timeout":"0", "ratio":"0.5"}), &schema),
            Some(json!({"timeout":0, "ratio":0.5}))
        );
        // A big one that fits no i64 still turns.
        assert_eq!(
            coerce(&json!({"timeout":"18446744073709551615"}), &schema).unwrap()["timeout"],
            json!(18446744073709551615u64)
        );
    }

    #[test]
    fn text_that_is_no_plain_number_or_boolean_stays_for_validate_to_name() {
        let schema = json!({
            "type":"object",
            "properties":{
                "timeout":{"type":"integer"},
                "ratio":{"type":"number"},
                "all":{"type":"boolean"},
                "level":{"type":"integer","enum":[1,2]}
            }
        });
        for given in [
            json!({"timeout":"many"}),
            json!({"timeout":"1.5"}),
            json!({"timeout":"1e3"}),
            json!({"timeout":"0x10"}),
            json!({"timeout":""}),
            json!({"timeout":"5."}),
            json!({"timeout":"0644"}),
            json!({"timeout":"007"}),
            json!({"ratio":"inf"}),
            json!({"ratio":"NaN"}),
            json!({"all":"yes"}),
            json!({"all":"True"}),
            json!({"all":"1"}),
            json!({"level":"3"}),
            json!({"timeout":900}),
            json!({"unknown":"900"}),
        ] {
            assert_eq!(coerce(&given, &schema), None, "{given}");
        }
        assert!(
            validate(&json!({"timeout":"1.5"}), &schema)
                .unwrap_err()
                .contains("timeout: expected integer, got string")
        );
    }

    #[test]
    fn arrays_validate_items() {
        let schema = json!({"type":"array","items":{"type":"string"}});
        validate(&json!(["a", "b"]), &schema).unwrap();
        assert!(validate(&json!(["a", 1]), &schema).is_err());
    }
}
