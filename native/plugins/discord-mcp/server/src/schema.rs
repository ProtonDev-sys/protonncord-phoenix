//! What each tool takes, as the JSON Schema an AI tool is shown, and the
//! check of what it then sends against it. Nothing reaches a tool's code,
//! or Discord, that its schema does not allow: an ID is digits, a count is
//! within its range, and no argument goes unnoticed.

use serde_json::{Map, Value, json};

/// The pattern of an ID, as schemas give it.
const ID_PATTERN: &str = "^\\d{15,20}$";

/// An ID: `what` it is the ID of.
pub fn id(what: &str) -> Value {
    json!({ "type": "string", "pattern": ID_PATTERN, "description": what })
}

pub fn channel() -> Value {
    id("A channel's ID: a server channel, a thread, a DM or a group DM")
}

pub fn server() -> Value {
    id("A server's ID")
}

pub fn user() -> Value {
    id("A user's ID")
}

pub fn message() -> Value {
    id("A message's ID")
}

pub fn role() -> Value {
    id("A role's ID")
}

/// Text of any length.
pub fn text(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}

/// Text of at most `max` characters.
pub fn short(description: &str, max: u64) -> Value {
    json!({ "type": "string", "description": description, "maxLength": max })
}

pub fn flag(description: &str) -> Value {
    json!({ "type": "boolean", "description": description })
}

/// A whole number from `min` to `max`.
pub fn count(description: &str, min: i64, max: i64) -> Value {
    json!({ "type": "integer", "description": description, "minimum": min, "maximum": max })
}

/// [`count`], saying what it is when left out.
pub fn count_or(description: &str, min: i64, max: i64, default: i64) -> Value {
    json!({ "type": "integer", "description": description, "minimum": min, "maximum": max, "default": default })
}

/// A list of at most `max` of `items`.
pub fn list(items: Value, description: &str, max: u64) -> Value {
    json!({ "type": "array", "items": items, "description": description, "maxItems": max })
}

/// One of `options`.
pub fn choice(options: &[&str]) -> Value {
    json!({ "type": "string", "enum": options })
}

/// [`choice`], saying which it is when left out.
pub fn choice_or(options: &[&str], default: &str) -> Value {
    json!({ "type": "string", "enum": options, "default": default })
}

/// `schema` with another description.
pub fn described(mut schema: Value, description: &str) -> Value {
    schema["description"] = json!(description);
    schema
}

/// A tool's whole schema: an object of `properties`, of which `required`
/// must be given.
pub fn object(properties: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": properties, "required": required, "additionalProperties": false })
}

fn kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "nothing",
        Value::Bool(_) => "true or false",
        Value::Number(_) => "a number",
        Value::String(_) => "text",
        Value::Array(_) => "a list",
        Value::Object(_) => "an object",
    }
}

/// `value` as `schema` wants it: the value itself, or what is plainly
/// meant by it (a number written as text, `"true"`). An error says what is
/// wrong with `name`.
fn fitted(name: &str, schema: &Value, value: &Value) -> Result<Value, String> {
    let wanted: Vec<&str> = match &schema["type"] {
        Value::String(one) => vec![one.as_str()],
        Value::Array(several) => several.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    let wrong = |wanted: &str| Err(format!("{name} must be {wanted}, not {}.", kind(value)));
    let fitted = match wanted.as_slice() {
        ["string"] => match value {
            Value::String(_) => value.clone(),
            // An ID written as a number has already lost its last digits.
            Value::Number(_) if schema["pattern"] == ID_PATTERN => {
                return Err(format!("{name} must be written as text, in quotes: an ID is too long for a number."));
            }
            Value::Number(number) => json!(number.to_string()),
            _ => return wrong("text"),
        },
        ["integer"] => match value {
            Value::Number(number) if number.is_i64() || number.is_u64() => value.clone(),
            Value::Number(number) if number.as_f64().is_some_and(|float| float.fract() == 0.0 && float.abs() < 9e15) => {
                json!(number.as_f64().unwrap_or_default() as i64)
            }
            Value::String(written) => match written.trim().parse::<i64>() {
                Ok(number) => json!(number),
                Err(_) => return wrong("a whole number"),
            },
            _ => return wrong("a whole number"),
        },
        ["boolean"] => match value {
            Value::Bool(_) => value.clone(),
            Value::String(written) if written == "true" => json!(true),
            Value::String(written) if written == "false" => json!(false),
            _ => return wrong("true or false"),
        },
        ["array"] => match value {
            Value::Array(items) => {
                let fitted: Result<Vec<Value>, String> =
                    items.iter().enumerate().map(|(index, item)| fitted(&format!("{name}[{index}]"), &schema["items"], item)).collect();
                Value::Array(fitted?)
            }
            _ => return wrong("a list"),
        },
        ["object"] => match value {
            Value::Object(_) => value.clone(),
            _ => return wrong("an object"),
        },
        // One of several kinds, or any.
        kinds => {
            let fits = kinds.is_empty()
                || kinds.iter().any(|kind| match *kind {
                    "object" => value.is_object(),
                    "array" => value.is_array(),
                    "string" => value.is_string(),
                    "boolean" => value.is_boolean(),
                    "integer" | "number" => value.is_number(),
                    _ => false,
                });
            if !fits {
                return wrong(&format!("one of {}", kinds.join(", ")));
            }
            value.clone()
        }
    };
    if let Some(text) = fitted.as_str() {
        if schema["pattern"] == ID_PATTERN && !((15..=20).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_digit())) {
            return Err(format!("{name} must be an ID: 15 to 20 digits. Find it with the list and search tools; never guess one."));
        }
        if let Some(max) = schema["maxLength"].as_u64()
            && text.chars().count() as u64 > max
        {
            return Err(format!("{name} is {} characters; at most {max} fit.", text.chars().count()));
        }
    }
    if let Some(number) = fitted.as_i64() {
        if let Some(min) = schema["minimum"].as_i64()
            && number < min
        {
            return Err(format!("{name} must be at least {min}."));
        }
        if let Some(max) = schema["maximum"].as_i64()
            && number > max
        {
            return Err(format!("{name} must be at most {max}."));
        }
    }
    if let Some(options) = schema["enum"].as_array()
        && !options.contains(&fitted)
    {
        let listed: Vec<String> = options.iter().map(|option| option.as_str().map_or_else(|| option.to_string(), str::to_owned)).collect();
        return Err(format!("{name} must be one of: {}.", listed.join(", ")));
    }
    if let (Some(items), Some(max)) = (fitted.as_array(), schema["maxItems"].as_u64())
        && items.len() as u64 > max
    {
        return Err(format!("{name} has {} items; at most {max} fit.", items.len()));
    }
    Ok(fitted)
}

/// The arguments a tool was sent, as its `schema` wants them: every one
/// known and of its kind, the required ones there, and what was sent as
/// nothing left out.
pub fn arguments(schema: &Value, sent: &Value) -> Result<Value, String> {
    let empty = Map::new();
    let sent = match sent {
        Value::Null => &empty,
        Value::Object(sent) => sent,
        other => return Err(format!("A tool's arguments are an object, not {}.", kind(other))),
    };
    let properties = schema["properties"].as_object().unwrap_or(&empty);
    let mut fitting = Map::new();
    for (name, value) in sent {
        let Some(property) = properties.get(name) else {
            let known: Vec<&str> = properties.keys().map(String::as_str).collect();
            return Err(if known.is_empty() {
                format!("This tool takes no arguments, and was given {name}.")
            } else {
                format!("This tool has no argument {name}. It takes: {}.", known.join(", "))
            });
        };
        if !value.is_null() {
            fitting.insert(name.clone(), fitted(name, property, value)?);
        }
    }
    for name in schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if !fitting.contains_key(name) {
            return Err(format!("{name} is needed."));
        }
    }
    Ok(Value::Object(fitting))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema() -> Value {
        object(
            json!({
                "channel_id": channel(),
                "content": short("The text", 5),
                "limit": count_or("How many", 1, 100, 50),
                "silent": flag("Quietly"),
                "ids": list(user(), "Users", 2),
                "kind": choice(&["a", "b"]),
                "hours": json!({ "type": "integer", "enum": [1, 24] }),
                "body": json!({ "type": ["object", "array"] }),
            }),
            &["channel_id"],
        )
    }

    const ID: &str = "123456789012345678";

    #[test]
    fn what_fits_is_passed_on_as_meant() {
        let sent = json!({"channel_id": ID, "content": "hello", "limit": "7", "silent": "true", "ids": [ID], "kind": "b", "hours": 24.0, "body": [1]});
        assert_eq!(
            arguments(&schema(), &sent).unwrap(),
            json!({"channel_id": ID, "content": "hello", "limit": 7, "silent": true, "ids": [ID], "kind": "b", "hours": 24, "body": [1]})
        );
        // Nothing sent for an argument is the argument left out.
        assert_eq!(arguments(&schema(), &json!({"channel_id": ID, "limit": null})).unwrap(), json!({"channel_id": ID}));
        assert_eq!(arguments(&object(json!({}), &[]), &Value::Null).unwrap(), json!({}));
    }

    #[test]
    fn what_does_not_fit_is_refused_with_the_reason() {
        let refused = |sent: Value| arguments(&schema(), &sent).unwrap_err();
        assert_eq!(refused(json!({})), "channel_id is needed.");
        assert_eq!(refused(json!({"channel_id": null})), "channel_id is needed.");
        assert!(refused(json!({"channel_id": "12/../3"})).contains("must be an ID"));
        assert!(refused(json!({"channel_id": "123"})).contains("must be an ID"));
        assert!(refused(json!({"channel_id": 123_456_789_012_345_678u64})).contains("in quotes"));
        assert_eq!(refused(json!({"channel_id": ID, "content": "too long"})), "content is 8 characters; at most 5 fit.");
        assert_eq!(refused(json!({"channel_id": ID, "limit": 0})), "limit must be at least 1.");
        assert_eq!(refused(json!({"channel_id": ID, "limit": 101})), "limit must be at most 100.");
        assert_eq!(refused(json!({"channel_id": ID, "limit": 1.5})), "limit must be a whole number, not a number.");
        assert_eq!(refused(json!({"channel_id": ID, "silent": 1})), "silent must be true or false, not a number.");
        assert!(refused(json!({"channel_id": ID, "ids": [ID, "x"]})).starts_with("ids[1] must be an ID"));
        assert_eq!(refused(json!({"channel_id": ID, "ids": [ID, ID, ID]})), "ids has 3 items; at most 2 fit.");
        assert_eq!(refused(json!({"channel_id": ID, "ids": ID})), "ids must be a list, not text.");
        assert_eq!(refused(json!({"channel_id": ID, "kind": "c"})), "kind must be one of: a, b.");
        assert_eq!(refused(json!({"channel_id": ID, "hours": 2})), "hours must be one of: 1, 24.");
        assert_eq!(refused(json!({"channel_id": ID, "body": "x"})), "body must be one of object, array, not text.");
        assert_eq!(arguments(&schema(), &json!([1])).unwrap_err(), "A tool's arguments are an object, not a list.");
        assert_eq!(arguments(&object(json!({}), &[]), &json!({"x": 1})).unwrap_err(), "This tool takes no arguments, and was given x.");
        // An argument the tool does not have is refused even with nothing in it.
        assert!(refused(json!({"channel_id": ID, "extra": null})).starts_with("This tool has no argument extra. It takes: body, channel_id"));
    }
}
