use std::{future::Future, pin::Pin, time::Duration};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    sync::watch,
    time::{Instant, timeout},
};

pub(crate) const INPUT_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) static AWAITING_FORM: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
const MAX_FORM_BYTES: usize = 16 * 1024;
const MAX_ANSWER_BYTES: usize = 8 * 1024;
const MAX_FORM_INVOCATION: Duration = Duration::from_secs(90);

#[derive(Clone)]
pub(crate) struct FormClock(watch::Sender<bool>);

impl Default for FormClock {
    fn default() -> Self {
        Self(watch::channel(false).0)
    }
}

impl FormClock {
    pub(crate) fn subscribe(&self) -> watch::Receiver<bool> {
        self.0.subscribe()
    }

    pub(crate) fn pause(&self) -> Pause<'_> {
        self.0.send_replace(true);
        Pause(&self.0)
    }

    pub(crate) async fn deadline(&self, mut active: Duration) {
        let mut paused = self.subscribe();
        let _ = timeout(MAX_FORM_INVOCATION, async {
            loop {
                if *paused.borrow_and_update() {
                    if paused.changed().await.is_err() {
                        return;
                    }
                } else {
                    let start = Instant::now();
                    if !matches!(timeout(active, paused.changed()).await, Ok(Ok(()))) {
                        return;
                    }
                    active = active.saturating_sub(start.elapsed());
                    if active.is_zero() {
                        return;
                    }
                }
            }
        })
        .await;
    }
}

pub(crate) struct Pause<'a>(&'a watch::Sender<bool>);

impl Drop for Pause<'_> {
    fn drop(&mut self) {
        self.0.send_replace(false);
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FormError {
    Unavailable,
    InvalidSchema,
    InvalidResponse,
    Interrupted,
}

impl FormError {
    pub(crate) fn reply(self) -> Value {
        json!({"error":self})
    }
}

#[derive(Deserialize, Serialize, Clone)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum Answer {
    Accept { content: Value },
    Decline,
    Cancel,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Prompt {
    mode: Mode,
    pub message: String,
    pub requested_schema: Value,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Form,
}

impl Prompt {
    pub(crate) fn parse(value: Value) -> Result<Self, FormError> {
        let schema_error = FormError::InvalidSchema;
        if value.to_string().len() > MAX_FORM_BYTES {
            return Err(schema_error);
        }
        let mut prompt: Self = serde_json::from_value(value).map_err(|_| schema_error)?;
        let schema = prompt
            .requested_schema
            .as_object_mut()
            .ok_or(schema_error)?;
        if prompt.message.trim().is_empty()
            || prompt.message.len() > 2_000
            || schema.get("type").and_then(Value::as_str) != Some("object")
            || schema.keys().any(|key| {
                !matches!(
                    key.as_str(),
                    "type"
                        | "properties"
                        | "required"
                        | "title"
                        | "description"
                        | "$schema"
                        | "additionalProperties"
                )
            })
        {
            return Err(schema_error);
        }
        let properties = schema
            .get("properties")
            .and_then(Value::as_object)
            .ok_or(schema_error)?;
        if properties.len() > 32
            || properties
                .iter()
                .any(|(name, property)| name.is_empty() || name.len() > 100 || !primitive(property))
        {
            return Err(schema_error);
        }
        if schema.get("required").is_some_and(|required| {
            required.as_array().is_none_or(|required| {
                required.iter().any(|field| {
                    field
                        .as_str()
                        .is_none_or(|field| !properties.contains_key(field))
                })
            })
        }) {
            return Err(schema_error);
        }
        schema.insert("additionalProperties".into(), Value::Bool(false));
        validator(&prompt.requested_schema).map_err(|_| schema_error)?;
        prompt.wire_schema()?;
        Ok(prompt)
    }

    pub(crate) fn check(&self, answer: &Answer) -> Result<(), FormError> {
        let Answer::Accept { content } = answer else {
            return Ok(());
        };
        if content.to_string().len() > MAX_ANSWER_BYTES
            || !validator(&self.requested_schema).is_ok_and(|schema| schema.is_valid(content))
        {
            return Err(FormError::InvalidResponse);
        }
        Ok(())
    }

    pub(crate) fn wire_schema(&self) -> Result<rmcp::model::ElicitationSchema, FormError> {
        serde_json::from_value(self.requested_schema.clone()).map_err(|_| FormError::InvalidSchema)
    }
}

fn validator(
    schema: &Value,
) -> Result<jsonschema::Validator, jsonschema::ValidationError<'static>> {
    jsonschema::options()
        .offline()
        .should_validate_formats(true)
        .build(schema)
}

fn primitive(property: &Value) -> bool {
    let Some(field) = property.as_object() else {
        return false;
    };
    if field.keys().any(|key| {
        !matches!(
            key.as_str(),
            "type"
                | "title"
                | "description"
                | "default"
                | "minLength"
                | "maxLength"
                | "format"
                | "enum"
                | "enumNames"
                | "oneOf"
                | "anyOf"
                | "minimum"
                | "maximum"
                | "minItems"
                | "maxItems"
                | "items"
        )
    }) {
        return false;
    }
    let enumerated = |value: &Value| {
        value.as_object().is_some_and(|value| {
            value
                .keys()
                .all(|key| matches!(key.as_str(), "type" | "enum" | "enumNames" | "anyOf"))
                && (value.get("enum").is_some_and(strings)
                    || value.get("anyOf").is_some_and(choices))
        })
    };
    match field.get("type").and_then(Value::as_str) {
        Some("string") => {
            field.get("format").is_none_or(|format| {
                matches!(
                    format.as_str(),
                    Some("email" | "uri" | "date" | "date-time")
                )
            }) && field.get("enum").is_none_or(strings)
                && field.get("oneOf").is_none_or(choices)
                && !field.contains_key("items")
                && !field.contains_key("anyOf")
        }
        Some("number" | "integer" | "boolean") => ["items", "oneOf", "anyOf", "enum", "format"]
            .iter()
            .all(|key| !field.contains_key(*key)),
        Some("array") => {
            field.get("items").is_some_and(enumerated)
                && ["oneOf", "anyOf", "enum", "format"]
                    .iter()
                    .all(|key| !field.contains_key(*key))
        }
        _ => false,
    }
}

fn strings(value: &Value) -> bool {
    value.as_array().is_some_and(|values| {
        !values.is_empty() && values.len() <= 64 && values.iter().all(Value::is_string)
    })
}

fn choices(value: &Value) -> bool {
    value.as_array().is_some_and(|choices| {
        !choices.is_empty()
            && choices.len() <= 64
            && choices.iter().all(|choice| {
                choice.as_object().is_some_and(|choice| {
                    choice
                        .keys()
                        .all(|key| matches!(key.as_str(), "const" | "title"))
                        && choice.get("const").is_some_and(Value::is_string)
                })
            })
    })
}

pub(crate) type WaitForInput<'a> =
    Pin<Box<dyn Future<Output = Result<Answer, FormError>> + Send + 'a>>;

pub(crate) trait FormDelivery: Send + Sync {
    fn ask(&self, prompt: Prompt) -> WaitForInput<'_>;
}
