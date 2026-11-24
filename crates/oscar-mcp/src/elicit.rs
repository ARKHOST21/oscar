//! MCP elicitation forms: what a server asks the user (`elicitation/create`)
//! read into a form, and the user's answers checked against the schema it
//! sent before anything goes back.
//!
//! The protocol allows a flat object of primitive fields: text (with
//! `minLength`, `maxLength` and the formats `email`, `uri`, `date`,
//! `date-time`), numbers and integers (with `minimum` and `maximum`),
//! booleans, and choices (`enum`, with `enumNames` as labels). Anything
//! else (nested objects, arrays, a schema that is not an object) is not a
//! form Oscar shows: the request is declined. Answers are parsed per field
//! and the whole result is validated again before it is sent, so a server
//! never gets a value its own schema refuses.
//!
//! Who asks, and where, is up to the surface (see `ClientHandler::elicit`):
//! the terminal chats ask in the conversation; chat gateways and runs
//! nobody watches decline and pass the question to the model.

#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};

/// Most fields one form may have; a longer one is declined.
pub const MAX_FIELDS: usize = 20;
/// Longest text shown for a message, a title or a description.
const MAX_TEXT: usize = 500;
/// Longest text answer accepted when the schema sets no `maxLength`.
pub const MAX_ANSWER: usize = 4_000;

/// A `format` a text field may have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Email,
    Uri,
    Date,
    DateTime,
}

impl Format {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "email" => Some(Self::Email),
            "uri" => Some(Self::Uri),
            "date" => Some(Self::Date),
            "date-time" => Some(Self::DateTime),
            _ => None,
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::Email => "an email address",
            Self::Uri => "a URL",
            Self::Date => "a date (YYYY-MM-DD)",
            Self::DateTime => "a date and time (RFC 3339, e.g. 2026-11-23T14:00:00Z)",
        }
    }

    fn check(self, text: &str) -> bool {
        match self {
            Self::Email => {
                let mut parts = text.split('@');
                match (parts.next(), parts.next(), parts.next()) {
                    (Some(local), Some(domain), None) => {
                        !local.is_empty()
                            && domain.contains('.')
                            && !domain.starts_with('.')
                            && !domain.ends_with('.')
                            && !text.chars().any(char::is_whitespace)
                    }
                    _ => false,
                }
            }
            Self::Uri => reqwest::Url::parse(text).is_ok(),
            Self::Date => chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").is_ok(),
            Self::DateTime => chrono::DateTime::parse_from_rfc3339(text).is_ok(),
        }
    }
}

/// What a field takes.
#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Text {
        min_len: Option<usize>,
        max_len: Option<usize>,
        format: Option<Format>,
    },
    Number {
        integer: bool,
        min: Option<f64>,
        max: Option<f64>,
    },
    Boolean,
    /// One of `values` (shown as `labels`).
    Choice {
        values: Vec<String>,
        labels: Vec<String>,
    },
}

/// One field of a form.
#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    /// The property name the answer goes under.
    pub name: String,
    /// What to show: the title, else the name.
    pub label: String,
    pub description: Option<String>,
    pub kind: Kind,
    pub required: bool,
    /// The schema's `default`, used when the answer is left empty.
    pub default: Option<Value>,
}

/// Text from a server, made safe to show: no control characters, no
/// bidirectional overrides, at most [`MAX_TEXT`] characters.
pub fn shown(text: &str) -> String {
    let clean: String = text
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(*c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200b}'..='\u{200f}')
        })
        .take(MAX_TEXT)
        .collect();
    clean.trim().to_string()
}

impl Field {
    /// What the field takes, in words, for the question.
    pub fn hint(&self) -> String {
        let mut hint = match &self.kind {
            Kind::Text {
                min_len,
                max_len,
                format,
            } => {
                let mut h = format
                    .map(|f| f.hint().to_string())
                    .unwrap_or_else(|| "text".into());
                match (min_len, max_len) {
                    (Some(a), Some(b)) => h.push_str(&format!(", {a} to {b} characters")),
                    (Some(a), None) => h.push_str(&format!(", at least {a} characters")),
                    (None, Some(b)) => h.push_str(&format!(", at most {b} characters")),
                    (None, None) => {}
                }
                h
            }
            Kind::Number { integer, min, max } => {
                let mut h = if *integer {
                    "a whole number"
                } else {
                    "a number"
                }
                .to_string();
                match (min, max) {
                    (Some(a), Some(b)) => h.push_str(&format!(" from {a} to {b}")),
                    (Some(a), None) => h.push_str(&format!(", at least {a}")),
                    (None, Some(b)) => h.push_str(&format!(", at most {b}")),
                    (None, None) => {}
                }
                h
            }
            Kind::Boolean => "yes or no".into(),
            Kind::Choice { .. } => "one of the choices".into(),
        };
        if !self.required {
            hint.push_str("; optional, leave empty to skip");
        }
        if let Some(default) = &self.default {
            hint.push_str(&format!(" (default {})", shown(&value_text(default))));
        }
        hint
    }

    /// The choices to offer (labels), when the field has a fixed set.
    pub fn choices(&self) -> Vec<String> {
        match &self.kind {
            Kind::Boolean => vec!["yes".into(), "no".into()],
            Kind::Choice { labels, .. } => labels.clone(),
            _ => Vec::new(),
        }
    }

    /// The value of one typed answer: `Ok(None)` when it is left empty (and
    /// that is allowed), an error saying what is wrong otherwise.
    pub fn parse_answer(&self, raw: &str) -> Result<Option<Value>, String> {
        let text = raw.trim();
        if text.is_empty() {
            return match (&self.default, self.required) {
                (Some(default), _) => Ok(Some(default.clone())),
                (None, false) => Ok(None),
                (None, true) => Err(format!("{} is required", self.label)),
            };
        }
        let value = match &self.kind {
            Kind::Text { .. } => Value::String(text.to_string()),
            Kind::Number { integer: true, .. } => text
                .parse::<i64>()
                .map(|n| json!(n))
                .map_err(|_| format!("{}: `{}` is not a whole number", self.label, shown(text)))?,
            Kind::Number { integer: false, .. } => text
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .and_then(|n| serde_json::Number::from_f64(n).map(Value::Number))
                .ok_or_else(|| format!("{}: `{}` is not a number", self.label, shown(text)))?,
            Kind::Boolean => match text.to_ascii_lowercase().as_str() {
                "y" | "yes" | "true" | "1" | "on" => Value::Bool(true),
                "n" | "no" | "false" | "0" | "off" => Value::Bool(false),
                _ => return Err(format!("{}: answer yes or no", self.label)),
            },
            Kind::Choice { values, labels } => {
                // A choice by its label or its value (any case).
                let lower = text.to_lowercase();
                let at = labels
                    .iter()
                    .position(|l| l.to_lowercase() == lower)
                    .or_else(|| values.iter().position(|v| v.to_lowercase() == lower));
                match at {
                    Some(i) => Value::String(values[i].clone()),
                    None => {
                        return Err(format!("{}: pick one of {}", self.label, labels.join(", ")));
                    }
                }
            }
        };
        self.check(&value)?;
        Ok(Some(value))
    }

    /// Whether `value` fits the field's schema.
    pub fn check(&self, value: &Value) -> Result<(), String> {
        let label = &self.label;
        match (&self.kind, value) {
            (
                Kind::Text {
                    min_len,
                    max_len,
                    format,
                },
                Value::String(text),
            ) => {
                let n = text.chars().count();
                if min_len.is_some_and(|min| n < min) {
                    return Err(format!(
                        "{label}: at least {} characters",
                        min_len.unwrap_or(0)
                    ));
                }
                let max = max_len.unwrap_or(MAX_ANSWER).min(MAX_ANSWER);
                if n > max {
                    return Err(format!("{label}: at most {max} characters"));
                }
                if text
                    .chars()
                    .any(|c| c.is_control() && c != '\n' && c != '\t')
                {
                    return Err(format!("{label}: control characters are not allowed"));
                }
                if let Some(format) = format
                    && !format.check(text)
                {
                    return Err(format!("{label}: expected {}", format.hint()));
                }
                Ok(())
            }
            (Kind::Number { integer, min, max }, Value::Number(n)) => {
                let x = n.as_f64().unwrap_or(f64::NAN);
                if *integer && n.as_i64().is_none() {
                    return Err(format!("{label}: a whole number"));
                }
                if min.is_some_and(|m| x < m) || max.is_some_and(|m| x > m) || !x.is_finite() {
                    return Err(format!("{label}: out of range"));
                }
                Ok(())
            }
            (Kind::Boolean, Value::Bool(_)) => Ok(()),
            (Kind::Choice { values, .. }, Value::String(v)) if values.contains(v) => Ok(()),
            _ => Err(format!("{label}: not a valid value")),
        }
    }
}

/// A server's question, as a form.
#[derive(Debug, Clone, PartialEq)]
pub struct Form {
    /// What the server says it needs (made safe to show).
    pub message: String,
    pub fields: Vec<Field>,
}

fn value_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn text_of(schema: &Map<String, Value>, key: &str) -> Option<String> {
    schema
        .get(key)
        .and_then(Value::as_str)
        .map(shown)
        .filter(|s| !s.is_empty())
}

fn size_of(schema: &Map<String, Value>, key: &str) -> Option<usize> {
    schema
        .get(key)
        .and_then(Value::as_u64)
        .map(|n| n.min(usize::MAX as u64) as usize)
}

impl Form {
    /// The form of an `elicitation/create` request, or why Oscar does not
    /// show it (the request is then declined).
    pub fn parse(params: &Value) -> Result<Self, String> {
        let message = params
            .get("message")
            .and_then(Value::as_str)
            .map(shown)
            .filter(|m| !m.is_empty())
            .ok_or("the request has no message")?;
        let schema = params
            .get("requestedSchema")
            .and_then(Value::as_object)
            .ok_or("the request has no requestedSchema")?;
        if schema.get("type").and_then(Value::as_str) != Some("object") {
            return Err("requestedSchema is not an object schema".into());
        }
        let required: Vec<&str> = schema
            .get("required")
            .and_then(Value::as_array)
            .map(|names| names.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let empty = Map::new();
        let properties = match schema.get("properties") {
            None => &empty,
            Some(Value::Object(p)) => p,
            Some(_) => return Err("requestedSchema.properties is not an object".into()),
        };
        if properties.len() > MAX_FIELDS {
            return Err(format!(
                "the form has {} fields; at most {MAX_FIELDS} are shown",
                properties.len()
            ));
        }
        let mut fields = Vec::new();
        for (name, property) in properties {
            let property = property
                .as_object()
                .ok_or_else(|| format!("field `{}` has no schema", shown(name)))?;
            let kind = match (
                property.get("type").and_then(Value::as_str),
                property.get("enum"),
            ) {
                (Some("string") | None, Some(Value::Array(items))) => {
                    let values: Vec<String> = items
                        .iter()
                        .map(|v| v.as_str().map(str::to_string))
                        .collect::<Option<_>>()
                        .ok_or_else(|| {
                            format!("field `{}`: enum values must be text", shown(name))
                        })?;
                    if values.is_empty() {
                        return Err(format!("field `{}`: enum is empty", shown(name)));
                    }
                    let labels: Vec<String> =
                        match property.get("enumNames").and_then(Value::as_array) {
                            Some(names) if names.len() == values.len() => names
                                .iter()
                                .zip(&values)
                                .map(|(n, v)| n.as_str().map(shown).unwrap_or_else(|| shown(v)))
                                .collect(),
                            _ => values.iter().map(|v| shown(v)).collect(),
                        };
                    Kind::Choice { values, labels }
                }
                (Some("string"), None) => {
                    let format = match property.get("format").and_then(Value::as_str) {
                        None => None,
                        Some(f) => Some(Format::parse(f).ok_or_else(|| {
                            format!(
                                "field `{}`: format `{}` is not supported",
                                shown(name),
                                shown(f)
                            )
                        })?),
                    };
                    Kind::Text {
                        min_len: size_of(property, "minLength"),
                        max_len: size_of(property, "maxLength"),
                        format,
                    }
                }
                (Some(t @ ("number" | "integer")), None) => Kind::Number {
                    integer: t == "integer",
                    min: property.get("minimum").and_then(Value::as_f64),
                    max: property.get("maximum").and_then(Value::as_f64),
                },
                (Some("boolean"), None) => Kind::Boolean,
                (other, _) => {
                    return Err(format!(
                        "field `{}` is of type {}, which a form cannot ask",
                        shown(name),
                        other.unwrap_or("(none)")
                    ));
                }
            };
            let mut field = Field {
                name: name.clone(),
                label: text_of(property, "title").unwrap_or_else(|| shown(name)),
                description: text_of(property, "description"),
                kind,
                required: required.contains(&name.as_str()),
                default: None,
            };
            // A default the field itself refuses is ignored.
            if let Some(default) = property.get("default")
                && field.check(default).is_ok()
            {
                field.default = Some(default.clone());
            }
            fields.push(field);
        }
        Ok(Self { message, fields })
    }

    /// The `content` of an `accept` from parsed answers (field name to
    /// value; a skipped optional field is absent), validated against the
    /// whole schema once more.
    pub fn content(&self, answers: &[(String, Value)]) -> Result<Value, String> {
        let mut content = Map::new();
        for field in &self.fields {
            match answers.iter().find(|(name, _)| *name == field.name) {
                Some((_, value)) => {
                    field.check(value)?;
                    content.insert(field.name.clone(), value.clone());
                }
                None if field.required => return Err(format!("{} is required", field.label)),
                None => {}
            }
        }
        if let Some((name, _)) = answers
            .iter()
            .find(|(name, _)| !self.fields.iter().any(|f| f.name == *name))
        {
            return Err(format!("`{}` is not a field of the form", shown(name)));
        }
        Ok(Value::Object(content))
    }
}

/// The result of an accepted form.
pub fn accept(content: Value) -> Value {
    json!({"action": "accept", "content": content})
}

/// The result when the user declines.
pub fn decline() -> Value {
    json!({"action": "decline"})
}

/// The result when the user dismisses the form without choosing.
pub fn cancel() -> Value {
    json!({"action": "cancel"})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form() -> Form {
        Form::parse(&json!({
            "message": "Which repository should I open?\u{1b}[2J",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "repo": {"type": "string", "title": "Repository", "minLength": 3, "maxLength": 50},
                    "email": {"type": "string", "format": "email"},
                    "count": {"type": "integer", "minimum": 1, "maximum": 10, "default": 3},
                    "ratio": {"type": "number", "maximum": 1.5},
                    "private": {"type": "boolean", "default": false},
                    "branch": {"type": "string", "enum": ["main", "dev"], "enumNames": ["Main", "Development"]}
                },
                "required": ["repo", "branch"]
            }
        }))
        .unwrap()
    }

    #[test]
    fn a_flat_schema_becomes_a_form() {
        let form = form();
        assert_eq!(form.message, "Which repository should I open?[2J");
        assert_eq!(form.fields.len(), 6);
        let repo = form.fields.iter().find(|f| f.name == "repo").unwrap();
        assert_eq!(repo.label, "Repository");
        assert!(repo.required);
        let branch = form.fields.iter().find(|f| f.name == "branch").unwrap();
        assert_eq!(branch.choices(), ["Main", "Development"]);
        let count = form.fields.iter().find(|f| f.name == "count").unwrap();
        assert_eq!(count.default, Some(json!(3)));
        assert!(count.hint().contains("from 1 to 10"));
    }

    #[test]
    fn answers_are_checked_against_the_schema() {
        let form = form();
        let field = |name: &str| form.fields.iter().find(|f| f.name == name).unwrap();
        assert!(field("repo").parse_answer("ab").is_err(), "too short");
        assert!(field("repo").parse_answer("").is_err(), "required");
        assert_eq!(
            field("repo").parse_answer(" oscar ").unwrap(),
            Some(json!("oscar"))
        );
        assert!(field("email").parse_answer("not-an-email").is_err());
        assert_eq!(field("email").parse_answer("").unwrap(), None, "optional");
        assert!(field("count").parse_answer("11").is_err());
        assert!(field("count").parse_answer("2.5").is_err());
        assert_eq!(
            field("count").parse_answer("").unwrap(),
            Some(json!(3)),
            "default"
        );
        assert!(field("ratio").parse_answer("2").is_err());
        assert!(field("ratio").parse_answer("NaN").is_err());
        assert_eq!(
            field("private").parse_answer("yes").unwrap(),
            Some(json!(true))
        );
        assert!(field("private").parse_answer("maybe").is_err());
        assert_eq!(
            field("branch").parse_answer("development").unwrap(),
            Some(json!("dev"))
        );
        assert_eq!(
            field("branch").parse_answer("main").unwrap(),
            Some(json!("main"))
        );
        assert!(field("branch").parse_answer("prod").is_err());
    }

    #[test]
    fn the_content_is_validated_whole() {
        let form = form();
        let ok = form
            .content(&[
                ("repo".into(), json!("oscar")),
                ("branch".into(), json!("dev")),
            ])
            .unwrap();
        assert_eq!(ok, json!({"repo": "oscar", "branch": "dev"}));
        assert!(
            form.content(&[("repo".into(), json!("oscar"))]).is_err(),
            "branch is required"
        );
        assert!(
            form.content(&[
                ("repo".into(), json!("oscar")),
                ("branch".into(), json!("prod")),
            ])
            .is_err()
        );
        assert!(
            form.content(&[
                ("repo".into(), json!("oscar")),
                ("branch".into(), json!("dev")),
                ("token".into(), json!("x")),
            ])
            .is_err(),
            "nothing beyond the schema"
        );
    }

    #[test]
    fn schemas_a_form_cannot_ask_are_refused() {
        for params in [
            json!({"requestedSchema": {"type": "object"}}),
            json!({"message": "x", "requestedSchema": {"type": "array"}}),
            json!({"message": "x", "requestedSchema": {"type": "object", "properties": {"a": {"type": "object"}}}}),
            json!({"message": "x", "requestedSchema": {"type": "object", "properties": {"a": {"type": "array"}}}}),
            json!({"message": "x", "requestedSchema": {"type": "object", "properties": {"a": {"type": "string", "format": "ipv4"}}}}),
        ] {
            assert!(Form::parse(&params).is_err(), "{params}");
        }
        let mut many = Map::new();
        for i in 0..=MAX_FIELDS {
            many.insert(format!("f{i}"), json!({"type": "string"}));
        }
        let params =
            json!({"message": "x", "requestedSchema": {"type": "object", "properties": many}});
        assert!(Form::parse(&params).is_err());
    }
}
