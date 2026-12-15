use std::collections::BTreeMap;

use reqwest::header::HeaderName;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    access::{
        AccountError, Accounts, Caller, HealthCheck, HealthState, LinkedBot, Slot, SlotScope,
    },
    runner::{AccountSlot, ToolDefinition},
};

pub(crate) const MAX_OUTPUT_SCHEMA_BYTES: usize = 64 * 1024;
pub(crate) const MAX_GUIDE_BYTES: usize = 4_000;
pub(crate) const MAX_ACCOUNT_FIELDS: usize = 16;

#[allow(clippy::enum_variant_names)]
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub(crate) enum ManifestError {
    #[error("Tool output schema must be a valid JSON Schema object within 64 KiB")]
    InvalidToolOutput,
    #[error("Account authorization scheme is invalid or unsupported with OAuth")]
    InvalidAuthorization,
    #[error("Account field declaration is invalid")]
    InvalidAccountField,
    #[error("Account auth placement descriptor is invalid")]
    InvalidPlacement,
    #[error("Account setup guide must be clean Markdown within 4000 bytes")]
    InvalidGuide,
    #[cfg(test)]
    #[error("Account slot cannot declare both authorization and placement")]
    ConflictingAuthPlacement,
    #[cfg(test)]
    #[error("Manifest structure is invalid")]
    InvalidManifest,
}

pub(crate) use crate::access::auth_placement::{AccountField, AuthPlacement};

#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AccountSlotMetadata {
    pub authorization: Option<String>,
    pub fields: Option<BTreeMap<String, AccountField>>,
    pub placement: Option<AuthPlacement>,
    pub guide: Option<String>,
    pub has_oauth: bool,
}

const UNSAFE_AUTH_HEADERS: &[&str] = &[
    "connection",
    "content-encoding",
    "content-length",
    "expect",
    "forwarded",
    "host",
    "keep-alive",
    "origin",
    "proxy-authorization",
    "proxy-connection",
    "referer",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-proto",
];

fn is_safe_auth_header(name: &str) -> bool {
    let Ok(parsed) = HeaderName::from_bytes(name.as_bytes()) else {
        return false;
    };
    !UNSAFE_AUTH_HEADERS.contains(&parsed.as_str())
}

fn is_valid_query_param(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn is_valid_field_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (1..=64).contains(&name.len())
        && (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn valid_display_text(value: &str, max_chars: usize) -> bool {
    !value.is_empty()
        && value.trim() == value
        && value.chars().count() <= max_chars
        && !value.chars().any(char::is_control)
}

pub(crate) fn validate_tool_output(schema: &Value) -> Result<(), ManifestError> {
    if !schema.is_object() {
        return Err(ManifestError::InvalidToolOutput);
    }
    let encoded = serde_json::to_vec(schema).map_err(|_| ManifestError::InvalidToolOutput)?;
    if encoded.len() > MAX_OUTPUT_SCHEMA_BYTES {
        return Err(ManifestError::InvalidToolOutput);
    }
    jsonschema::options()
        .offline()
        .build(schema)
        .map_err(|_| ManifestError::InvalidToolOutput)?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn parse_tool_output(definition: &Value) -> Result<Option<Value>, ManifestError> {
    let Some(schema) = definition.get("output").filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    validate_tool_output(schema)?;
    Ok(Some(schema.clone()))
}

pub(crate) fn validate_authorization(scheme: &str, has_oauth: bool) -> Result<(), ManifestError> {
    match scheme {
        "Bearer" => Ok(()),
        "Bot" | "Basic" => (!has_oauth)
            .then_some(())
            .ok_or(ManifestError::InvalidAuthorization),
        other => {
            if has_oauth {
                return Err(ManifestError::InvalidAuthorization);
            }
            if let Some(header_name) = other.strip_prefix("header:") {
                is_safe_auth_header(header_name)
                    .then_some(())
                    .ok_or(ManifestError::InvalidAuthorization)
            } else if let Some(param) = other.strip_prefix("query:") {
                is_valid_query_param(param)
                    .then_some(())
                    .ok_or(ManifestError::InvalidAuthorization)
            } else if let Some(prefix) = other.strip_prefix("path:") {
                crate::runner::valid_path_prefix(prefix)
                    .then_some(())
                    .ok_or(ManifestError::InvalidAuthorization)
            } else {
                Err(ManifestError::InvalidAuthorization)
            }
        }
    }
}

pub(crate) fn validate_account_fields(
    fields: &BTreeMap<String, AccountField>,
) -> Result<(), ManifestError> {
    if fields.is_empty() || fields.len() > MAX_ACCOUNT_FIELDS {
        return Err(ManifestError::InvalidAccountField);
    }
    for (name, field) in fields {
        if !is_valid_field_name(name) {
            return Err(ManifestError::InvalidAccountField);
        }
        if field
            .title
            .as_deref()
            .is_some_and(|text| !valid_display_text(text, 96))
            || field
                .description
                .as_deref()
                .is_some_and(|text| !valid_display_text(text, 256))
            || field
                .placeholder
                .as_deref()
                .is_some_and(|text| !valid_display_text(text, 128))
        {
            return Err(ManifestError::InvalidAccountField);
        }
    }
    Ok(())
}

fn validate_template_fields(template: &str) -> Result<Vec<&str>, ManifestError> {
    if template.is_empty()
        || template.len() > 256
        || template.bytes().any(|byte| byte.is_ascii_control())
    {
        return Err(ManifestError::InvalidPlacement);
    }
    let mut fields = Vec::new();
    let mut rest = template;
    while let Some(open) = rest.find("{{") {
        if rest[..open].contains("}}") {
            return Err(ManifestError::InvalidPlacement);
        }
        let after_open = &rest[open + 2..];
        let Some(close) = after_open.find("}}") else {
            return Err(ManifestError::InvalidPlacement);
        };
        let field_name = &after_open[..close];
        if !is_valid_field_name(field_name) {
            return Err(ManifestError::InvalidPlacement);
        }
        fields.push(field_name);
        rest = &after_open[close + 2..];
    }
    if rest.contains("}}") || fields.is_empty() {
        return Err(ManifestError::InvalidPlacement);
    }
    Ok(fields)
}

pub(crate) fn validate_placement(
    placement: &AuthPlacement,
    fields: Option<&BTreeMap<String, AccountField>>,
    has_oauth: bool,
) -> Result<(), ManifestError> {
    if has_oauth {
        return Err(ManifestError::InvalidPlacement);
    }
    let check_field = |name: &str| -> Result<(), ManifestError> {
        if !is_valid_field_name(name) {
            return Err(ManifestError::InvalidPlacement);
        }
        if let Some(declared) = fields
            && !declared.contains_key(name)
        {
            return Err(ManifestError::InvalidPlacement);
        }
        Ok(())
    };
    match placement {
        AuthPlacement::Bearer { field } | AuthPlacement::Bot { field } => check_field(field),
        AuthPlacement::Basic {
            username_field,
            password_field,
        } => {
            if username_field == password_field {
                return Err(ManifestError::InvalidPlacement);
            }
            check_field(username_field)?;
            check_field(password_field)
        }
        AuthPlacement::Header { name, template } => {
            if !is_safe_auth_header(name) {
                return Err(ManifestError::InvalidPlacement);
            }
            for field in validate_template_fields(template)? {
                check_field(field)?;
            }
            Ok(())
        }
        AuthPlacement::Query { name, field } => {
            if !is_valid_query_param(name) {
                return Err(ManifestError::InvalidPlacement);
            }
            check_field(field)
        }
        AuthPlacement::Path { prefix, field } => {
            if !crate::runner::valid_path_prefix(prefix) {
                return Err(ManifestError::InvalidPlacement);
            }
            check_field(field)
        }
    }
}

fn contains_script_tag(markdown: &str) -> bool {
    let lower = markdown.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b != b'<' {
            continue;
        }
        let mut cursor = idx + 1;
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if cursor < bytes.len() && bytes[cursor] == b'/' {
            cursor += 1;
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
        }
        if lower[cursor..].starts_with("script") {
            let after = cursor + "script".len();
            if after == bytes.len() || !bytes[after].is_ascii_alphanumeric() && bytes[after] != b'-'
            {
                return true;
            }
        }
    }
    false
}

pub(crate) fn validate_guide(guide: &str) -> Result<(), ManifestError> {
    if guide.trim().is_empty() || guide.len() > MAX_GUIDE_BYTES {
        return Err(ManifestError::InvalidGuide);
    }
    if guide
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(ManifestError::InvalidGuide);
    }
    if contains_script_tag(guide) {
        return Err(ManifestError::InvalidGuide);
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn parse_account_slot_metadata(
    slot: &Value,
) -> Result<AccountSlotMetadata, ManifestError> {
    let obj = slot.as_object().ok_or(ManifestError::InvalidManifest)?;
    let has_oauth = obj.get("oauth").is_some_and(|value| !value.is_null());

    let authorization = match obj.get("authorization") {
        None | Some(Value::Null) => None,
        Some(Value::String(scheme)) => {
            validate_authorization(scheme, has_oauth)?;
            Some(scheme.clone())
        }
        Some(_) => return Err(ManifestError::InvalidAuthorization),
    };

    let fields = match obj.get("fields") {
        None | Some(Value::Null) => None,
        Some(raw) => {
            let parsed: BTreeMap<String, AccountField> = serde_json::from_value(raw.clone())
                .map_err(|_| ManifestError::InvalidAccountField)?;
            validate_account_fields(&parsed)?;
            Some(parsed)
        }
    };

    let placement = match obj.get("placement") {
        None | Some(Value::Null) => None,
        Some(raw) => {
            let parsed: AuthPlacement =
                serde_json::from_value(raw.clone()).map_err(|_| ManifestError::InvalidPlacement)?;
            validate_placement(&parsed, fields.as_ref(), has_oauth)?;
            Some(parsed)
        }
    };

    if authorization.is_some() && placement.is_some() {
        return Err(ManifestError::ConflictingAuthPlacement);
    }

    let guide = match obj.get("guide") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => {
            validate_guide(text)?;
            Some(text.clone())
        }
        Some(_) => return Err(ManifestError::InvalidGuide),
    };

    Ok(AccountSlotMetadata {
        authorization,
        fields,
        placement,
        guide,
        has_oauth,
    })
}

#[cfg(test)]
pub(crate) fn validate_manifest_extensions(manifest: &Value) -> Result<(), ManifestError> {
    if let Some(tool_list) = manifest.get("tools") {
        let items = tool_list.as_array().ok_or(ManifestError::InvalidManifest)?;
        for entry in items {
            let _ = parse_tool_output(entry)?;
        }
    }
    if let Some(account_map) = manifest.get("accounts") {
        let entries = account_map
            .as_object()
            .ok_or(ManifestError::InvalidManifest)?;
        for slot in entries.values() {
            let _ = parse_account_slot_metadata(slot)?;
        }
    }
    Ok(())
}

pub(crate) struct Tool<'a> {
    pub(crate) name: &'a str,
    pub(crate) definition: &'a Value,
}

impl<'a> Tool<'a> {
    pub(crate) fn read_only(&self) -> bool {
        self.definition["readOnly"].as_bool() == Some(true)
    }

    #[cfg(test)]
    pub(crate) fn output_schema(&self) -> Option<&'a Value> {
        self.definition
            .get("output")
            .filter(|value| value.is_object())
    }
}

pub(crate) fn tools(manifest: &Value) -> impl Iterator<Item = Tool<'_>> {
    manifest["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|definition| {
            Some(Tool {
                name: definition["name"].as_str()?,
                definition,
            })
        })
}

pub(crate) fn tool<'a>(manifest: &'a Value, name: &str) -> Option<Tool<'a>> {
    tools(manifest).find(|tool| tool.name == name)
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Debug)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Connection {
    NoAccount,
    MayUse,
    Shared,
    Connected,
    Choose,
    Unavailable,
    Connect,
    Reconnect,
}

#[derive(Default, Serialize)]
pub(crate) struct Connections {
    total: usize,
    linked: usize,
    reconnect: usize,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    optional: bool,
    #[serde(skip)]
    pub(crate) bot: Vec<BotPermission>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) tools: BTreeMap<String, Connection>,
    #[serde(skip)]
    pub(crate) replacements: Vec<String>,
}

#[derive(Serialize)]
pub(crate) struct BotPermission {
    name: String,
    #[serde(flatten)]
    linked: Option<LinkedBot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    identity: Option<String>,
    reconnect: bool,
}

pub(crate) enum ConnectionView {
    Member,
    Summary { editable: bool },
    Detail { editable: bool },
}

#[derive(Deserialize)]
pub(crate) struct Requirements {
    accounts: BTreeMap<String, AccountSlot>,
    tools: Vec<ToolDefinition>,
}

pub(super) fn personal_slot<'a>(
    accounts: &'a BTreeMap<String, AccountSlot>,
    tool: &ToolDefinition,
) -> Option<Slot<'a>> {
    let mut slots = accounts
        .iter()
        .filter(|(name, _)| tool.permits_account(name))
        .map(|(name, declaration)| Slot::for_account(name, declaration))
        .filter(|slot| slot.scope == SlotScope::Personal && !slot.many);
    let slot = slots.next()?;
    slots.next().is_none().then_some(slot)
}

impl Requirements {
    pub(crate) fn personal_slot(&self, name: &str) -> Option<Slot<'_>> {
        personal_slot(&self.accounts, self.tools.iter().find(|t| t.name == name)?)
    }

    pub(crate) fn account_free_reads(&self) -> Vec<&str> {
        self.tools
            .iter()
            .filter(|t| t.read_only && !self.accounts.keys().any(|key| t.permits_account(key)))
            .map(|t| t.name.as_str())
            .collect()
    }

    pub(crate) fn permitted_accounts(&self, name: &str) -> impl Iterator<Item = &str> {
        let tool = self.tools.iter().find(|t| t.name == name);
        self.accounts
            .keys()
            .filter_map(move |slot| tool?.permits_account(slot).then_some(slot.as_str()))
    }

    pub(crate) fn preview(&self, name: &str) -> Connection {
        self.tools
            .iter()
            .find(|t| t.name == name)
            .map_or(Connection::MayUse, |t| {
                self.state(t, |_| Connection::Connect)
            })
    }

    fn state(&self, tool: &ToolDefinition, status: impl Fn(&str) -> Connection) -> Connection {
        let mut allowed = self
            .accounts
            .keys()
            .filter(|name| tool.permits_account(name));
        let Some(first) = allowed.next() else {
            return Connection::NoAccount;
        };
        if tool.network.is_none() {
            return Connection::MayUse;
        }
        let state = status(first);
        if allowed.all(|name| status(name) == state) {
            state
        } else {
            Connection::MayUse
        }
    }

    pub(crate) fn resolve(
        &self,
        accounts: &Accounts,
        caller: Caller<'_>,
        app: &str,
        version: &str,
        view: ConnectionView,
    ) -> Result<Connections, AccountError> {
        use Connection::*;
        let actor = match caller {
            Caller::User(user) => user,
            Caller::Agent(agent) => agent.principal(),
            Caller::Background | Caller::Selected(..) => return Err(AccountError::Forbidden),
        };
        let editable = match view {
            ConnectionView::Member => false,
            ConnectionView::Summary { editable } | ConnectionView::Detail { editable } => editable,
        };
        let mut result = Connections {
            optional: editable
                && matches!(caller, Caller::User(_))
                && AccountSlot::bot_group(&self.accounts),
            ..Default::default()
        };
        let mut states = BTreeMap::new();
        let show_bot = matches!(view, ConnectionView::Detail { .. }) && result.optional;
        for (name, declaration) in &self.accounts {
            let slot = Slot::for_account(name, declaration);
            if slot.scope == SlotScope::App && !editable {
                states.insert(name.as_str(), Shared);
                continue;
            }
            result.total += 1;
            let mut linked = None;
            let mut identity = None;
            let ids = if show_bot {
                linked = accounts.linked_bot(app, actor, &slot)?;
                linked.iter().map(|link| link.account.id.clone()).collect()
            } else {
                match accounts.linked_account_ids(app, caller, &slot) {
                    Err(AccountError::OutsideConnection) => Vec::new(),
                    other => other?,
                }
            };
            let state = if ids.is_empty() {
                if matches!(caller, Caller::Agent(_)) {
                    Unavailable
                } else {
                    if !slot.many && accounts.link_occupied(app, actor, &slot)? {
                        result.replacements.push(name.clone());
                    }
                    Connect
                }
            } else {
                result.linked += 1;
                let mut rejected = 0;
                if declaration.health {
                    for id in &ids {
                        let check = HealthCheck {
                            app,
                            actor,
                            version,
                            account: id,
                            slot: Slot::for_account(name, declaration),
                        };
                        match accounts.account_health(&check) {
                            Ok(Some(health))
                                if show_bot && health.state == HealthState::Healthy =>
                            {
                                identity = health.display_name;
                            }
                            Ok(Some(health))
                                if matches!(
                                    health.state,
                                    HealthState::Rejected | HealthState::MissingPermissions
                                ) =>
                            {
                                rejected += 1
                            }
                            Ok(_) | Err(AccountError::Forbidden) => {}
                            Err(err) => return Err(err),
                        }
                    }
                }
                result.reconnect += usize::from(rejected > 0);
                if rejected == ids.len() {
                    Reconnect
                } else if ids.len() > 1 {
                    Choose
                } else {
                    Connected
                }
            };
            if show_bot {
                result.bot.push(BotPermission {
                    name: name.clone(),
                    linked,
                    identity,
                    reconnect: state == Reconnect,
                });
            }
            states.insert(name.as_str(), state);
        }
        result.bot.sort_by_key(|item| {
            let slot = &self.accounts[&item.name];
            let writes = slot
                .allowed_requests
                .iter()
                .any(|rule| rule.require_approval);
            (writes, item.name.clone())
        });
        for tool in &self.tools {
            let state = self.state(tool, |name| states[name]);
            result.tools.insert(tool.name.clone(), state);
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn validates_tool_output_schema_object_and_size_bound() {
        let valid = json!({
            "type": "object",
            "properties": {
                "id": { "type": "string" },
                "count": { "type": "integer", "minimum": 0 }
            },
            "required": ["id"],
            "additionalProperties": false
        });
        assert!(validate_tool_output(&valid).is_ok());

        let tool_def = json!({ "name": "lookup", "input": true, "output": valid });
        assert_eq!(parse_tool_output(&tool_def).unwrap(), Some(valid.clone()));
        assert_eq!(
            tool(&json!({ "tools": [tool_def] }), "lookup")
                .unwrap()
                .output_schema(),
            Some(&valid)
        );

        // Boolean / non-object output schema is rejected
        assert_eq!(
            validate_tool_output(&json!(true)),
            Err(ManifestError::InvalidToolOutput)
        );
        // Invalid JSON Schema keyword value is rejected
        assert_eq!(
            validate_tool_output(&json!({ "type": 42 })),
            Err(ManifestError::InvalidToolOutput)
        );
        // Oversized output schema (> 64 KiB) is rejected
        let huge = json!({
            "type": "object",
            "description": "a".repeat(MAX_OUTPUT_SCHEMA_BYTES + 16)
        });
        assert_eq!(
            validate_tool_output(&huge),
            Err(ManifestError::InvalidToolOutput)
        );
    }

    #[test]
    fn validates_extended_authorization_schemes_and_rejects_unsafe_headers() {
        for valid in [
            "Bearer",
            "Bot",
            "Basic",
            "header:X-API-Key",
            "header:Authorization",
            "query:api_key",
            "path:bot",
        ] {
            assert!(
                validate_authorization(valid, false).is_ok(),
                "expected {valid} to be valid"
            );
        }
        // Only Bearer is valid alongside OAuth
        assert!(validate_authorization("Bearer", true).is_ok());
        for disallowed_with_oauth in ["Bot", "Basic", "header:X-API-Key", "query:key", "path:bot"] {
            assert_eq!(
                validate_authorization(disallowed_with_oauth, true),
                Err(ManifestError::InvalidAuthorization)
            );
        }
        for invalid in [
            "Token",
            "header:Host",
            "header:Content-Length",
            "header:Transfer-Encoding",
            "header:X-Forwarded-For",
            "header:",
            "query:bad name",
            "query:",
            "path:bad/prefix",
            "path:",
        ] {
            assert_eq!(
                validate_authorization(invalid, false),
                Err(ManifestError::InvalidAuthorization),
                "expected {invalid} to fail"
            );
        }
    }

    #[test]
    fn validates_multi_field_accounts_placement_and_guides() {
        let manifest = json!({
            "accounts": {
                "jira": {
                    "scope": "personal",
                    "origin": "https://acme.atlassian.net",
                    "fields": {
                        "email": {
                            "title": "Atlassian email",
                            "secret": false,
                            "required": true,
                            "placeholder": "ada@acme.com"
                        },
                        "token": {
                            "title": "API token",
                            "description": "Generate at id.atlassian.com",
                            "secret": true,
                            "required": true
                        }
                    },
                    "placement": {
                        "kind": "basic",
                        "usernameField": "email",
                        "passwordField": "token"
                    },
                    "guide": "## Setup\n\n1. Create a token at [Atlassian](https://id.atlassian.com).\n2. Paste your email and token."
                },
                "custom_header": {
                    "scope": "app",
                    "origin": "https://api.example.com",
                    "fields": {
                        "key_id": { "secret": false },
                        "secret": { "secret": true }
                    },
                    "placement": {
                        "kind": "header",
                        "name": "X-Auth-Signature",
                        "template": "Key {{key_id}}:{{secret}}"
                    }
                }
            },
            "tools": [
                {
                    "name": "get_issue",
                    "input": { "type": "object" },
                    "output": {
                        "type": "object",
                        "properties": { "key": { "type": "string" } },
                        "required": ["key"]
                    }
                }
            ]
        });
        validate_manifest_extensions(&manifest).unwrap();

        let jira = parse_account_slot_metadata(&manifest["accounts"]["jira"]).unwrap();
        assert!(!jira.fields.as_ref().unwrap()["email"].secret);
        assert!(jira.fields.as_ref().unwrap()["token"].secret);
        assert_eq!(
            jira.placement,
            Some(AuthPlacement::Basic {
                username_field: "email".into(),
                password_field: "token".into(),
            })
        );
    }

    #[test]
    fn rejects_invalid_guides_and_mismatched_placements() {
        for bad_guide in [
            "",
            "   \n\t ",
            &"a".repeat(MAX_GUIDE_BYTES + 1),
            "hello\x00world",
            "hello\x07bell",
            "Use <script>alert(1)</script>",
            "Use <SCRIPT src='x'>",
            "Use < script >alert(1)</ script >",
        ] {
            assert_eq!(
                validate_guide(bad_guide),
                Err(ManifestError::InvalidGuide),
                "expected guide to fail"
            );
        }
        assert!(
            validate_guide("Valid markdown with `code` and <kbd>Cmd</kbd> and <scripting-note>")
                .is_ok()
        );

        // Placement referencing undeclared field fails
        let mismatched = json!({
            "fields": { "email": { "secret": false } },
            "placement": { "kind": "basic", "usernameField": "email", "passwordField": "missing" }
        });
        assert_eq!(
            parse_account_slot_metadata(&mismatched),
            Err(ManifestError::InvalidPlacement)
        );

        // Specifying both authorization and placement fails
        let conflicting = json!({
            "authorization": "Bearer",
            "placement": { "kind": "bearer", "field": "token" }
        });
        assert_eq!(
            parse_account_slot_metadata(&conflicting),
            Err(ManifestError::ConflictingAuthPlacement)
        );

        // Header placement targeting unsafe header fails
        let unsafe_header = json!({
            "fields": { "token": { "secret": true } },
            "placement": { "kind": "header", "name": "Host", "template": "{{token}}" }
        });
        assert_eq!(
            parse_account_slot_metadata(&unsafe_header),
            Err(ManifestError::InvalidPlacement)
        );
    }
}
