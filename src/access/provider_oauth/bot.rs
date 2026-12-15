use std::collections::{BTreeMap, BTreeSet};

use crate::runner::{AccountScope, AccountSlot, FetchOptions, ToolDefinition};

use super::{ResolvedAccount, server::TokenType};

const MAX_BOT_GROUP_SLOTS: usize = 16;

impl AccountSlot {
    pub(crate) fn bot_group(slots: &BTreeMap<String, Self>) -> bool {
        let mut group = slots.values();
        let Some(first) = group.next() else {
            return false;
        };
        (2..=MAX_BOT_GROUP_SLOTS).contains(&slots.len())
            && group.all(|slot| first.shares_bot(slot))
            && slots
                .values()
                .map(Self::provider)
                .collect::<BTreeSet<_>>()
                .len()
                == slots.len()
    }

    pub(crate) fn shares_bot(&self, other: &Self) -> bool {
        let family = |slot: &Self| {
            if !slot.shared_bot() {
                return None;
            }
            slot.oauth.as_ref()?.family(&slot.origin).ok()
        };
        self.provider() != other.provider()
            && family(self).is_some_and(|key| family(other).as_ref() == Some(&key))
    }

    pub(crate) fn shared_bot(&self) -> bool {
        if self.scope != AccountScope::App || self.many || self.allowed_requests.is_empty() {
            return false;
        }
        let Some(oauth) = self.oauth.as_ref() else {
            return false;
        };
        oauth.grant.is_code()
            && matches!(oauth.token_type, TokenType::Bot)
            && oauth.token_identity_field.is_some()
            && !oauth.scopes.is_empty()
            && oauth.optional_scopes.is_empty()
            && oauth.allowed_origins.is_empty()
    }
}

fn path_matches(pattern: &str, actual: &str) -> bool {
    if !pattern.contains('*') {
        return pattern == actual;
    }
    let mut pat_segs = pattern.split('/');
    let mut act_segs = actual.split('/');
    loop {
        match (pat_segs.next(), act_segs.next()) {
            (None, None) => return true,
            (Some("*"), Some(seg)) => {
                if seg.is_empty() || seg == "." || seg == ".." || seg.contains(['?', '#']) {
                    return false;
                }
            }
            (Some(p), Some(a)) if p == a => {}
            _ => return false,
        }
    }
}

impl ResolvedAccount {
    pub(crate) fn allows_health_check(
        &self,
        slot: &AccountSlot,
        url: &str,
        init: &FetchOptions,
    ) -> bool {
        if !self.combined {
            return true;
        }
        let Some(health_path) = slot.health_path.as_deref() else {
            return false;
        };
        if init.method.as_deref().unwrap_or("GET") != "GET" {
            return false;
        }
        url.strip_prefix(slot.origin.as_str())
            .is_some_and(|rest| rest == health_path)
    }

    pub(crate) fn allows_request<'a>(
        &self,
        slot: &AccountSlot,
        tool: impl FnOnce() -> Option<&'a ToolDefinition>,
        url: &str,
        init: &FetchOptions,
    ) -> bool {
        if self.allows_health_check(slot, url, init) {
            return true;
        }
        if !slot.shared_bot() {
            return false;
        }
        let Some(rest) = url.strip_prefix(slot.origin.as_str()) else {
            return false;
        };
        let method = init.method.as_deref().unwrap_or("GET");
        let path = if method == "GET" {
            rest.split('?').next().unwrap_or_default()
        } else {
            rest
        };
        let Some(rule) = slot
            .allowed_requests
            .iter()
            .find(|rule| rule.method == method && path_matches(&rule.path, path))
        else {
            return false;
        };
        if rule.require_approval {
            let Some(tool) = tool() else { return false };
            if tool.read_only || !tool.static_approval() {
                return false;
            }
        }
        if let Some(expected_ct) = rule.content_type.as_deref() {
            let matches_header = init.headers.as_ref().is_some_and(|headers| {
                headers.len() == 1
                    && headers.iter().any(|(name, value)| {
                        name.eq_ignore_ascii_case("content-type") && value == expected_ct
                    })
            });
            if !matches_header {
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn bot_slot(
        origin: &str,
        scopes: &[&str],
        allowed_requests: serde_json::Value,
        health_path: Option<&str>,
    ) -> AccountSlot {
        let mut value = json!({
            "origin": origin,
            "scope": "app",
            "allowedRequests": allowed_requests,
            "oauth": {
                "authorizationEndpoint": format!("{origin}/oauth/authorize"),
                "tokenEndpoint": format!("{origin}/oauth/token"),
                "scopeSeparator": ",",
                "tokenType": "bot",
                "tokenIdentityField": "/team/id",
                "tokenWorkspaceField": "/team/name",
                "requireHttpsCallback": true,
                "scopes": scopes
            }
        });
        if let Some(path) = health_path {
            value["healthPath"] = json!(path);
        }
        let mut slot: AccountSlot = serde_json::from_value(value).unwrap();
        let provider = slot.oauth.as_mut().unwrap().prepare(&slot.origin).unwrap();
        slot.set_provider_for_test(provider);
        slot
    }

    #[test]
    fn bot_permissions_limit_what_each_tool_can_do_with_a_combined_token() {
        let origin = "https://chat.example.test";
        let account = ResolvedAccount {
            id: "team".into(),
            oauth: true,
            combined: true,
            secret: Default::default(),
        };
        let tool = |approval: bool| -> ToolDefinition {
            serde_json::from_value(json!({
                "name": "action",
                "input": true,
                "approval": approval,
                "readOnly": !approval
            }))
            .unwrap()
        };
        let get: FetchOptions = serde_json::from_value(json!({})).unwrap();
        let mut post = FetchOptions {
            method: Some("POST".into()),
            body: Some("{}".into()),
            headers: Some([("content-type".into(), "application/json".into())].into()),
        };

        let read = bot_slot(
            origin,
            &["channels:read", "messages:read"],
            json!([
                { "method": "GET", "path": "/api/channels" },
                { "method": "GET", "path": "/api/channels/*/messages" }
            ]),
            Some("/api/auth.test"),
        );
        let publish = bot_slot(
            origin,
            &["messages:write"],
            json!([
                {
                    "method": "POST",
                    "path": "/api/channels/*/messages",
                    "requireApproval": true,
                    "contentType": "application/json"
                }
            ]),
            Some("/api/auth.test"),
        );
        let react = bot_slot(
            origin,
            &["reactions:write"],
            json!([
                {
                    "method": "POST",
                    "path": "/api/reactions.add",
                    "requireApproval": true,
                    "contentType": "application/json"
                }
            ]),
            Some("/api/auth.test"),
        );

        let group: BTreeMap<String, AccountSlot> = [
            ("read".into(), read.clone()),
            ("publish".into(), publish.clone()),
            ("react".into(), react.clone()),
        ]
        .into();
        assert!(AccountSlot::bot_group(&group));

        let approved = tool(true);
        let read_only = tool(false);
        let allows =
            |slot: &AccountSlot, tool: Option<&ToolDefinition>, path: &str, init: &FetchOptions| {
                account.allows_request(slot, || tool, &format!("{origin}{path}"), init)
            };

        assert!(allows(
            &read,
            Some(&read_only),
            "/api/channels?limit=10",
            &get
        ));
        assert!(allows(
            &read,
            Some(&read_only),
            "/api/channels/C123/messages?limit=5",
            &get
        ));
        assert!(!allows(
            &read,
            Some(&read_only),
            "/api/channels/../secret/messages",
            &get
        ));
        assert!(!allows(
            &read,
            Some(&approved),
            "/api/channels/C123/messages",
            &post
        ));
        assert!(!allows(&read, Some(&read_only), "/api/auth.revoke", &get));

        assert!(allows(
            &publish,
            Some(&approved),
            "/api/channels/C123/messages",
            &post
        ));
        assert!(!allows(
            &publish,
            Some(&read_only),
            "/api/channels/C123/messages",
            &post
        ));
        assert!(!allows(&publish, Some(&approved), "/api/channels", &get));
        assert!(!allows(
            &publish,
            Some(&approved),
            "/api/reactions.add",
            &post
        ));

        assert!(allows(&react, Some(&approved), "/api/reactions.add", &post));
        assert!(!allows(
            &react,
            Some(&approved),
            "/api/channels/C123/messages",
            &post
        ));

        assert!(allows(&publish, None, "/api/auth.test", &get));
        assert!(account.allows_health_check(&publish, &format!("{origin}/api/auth.test"), &get));
        assert!(!account.allows_health_check(&publish, &format!("{origin}/api/channels"), &get));

        assert!(allows(&read, None, "/api/channels", &get));
        assert!(!allows(
            &publish,
            None,
            "/api/channels/C123/messages",
            &post
        ));

        // Extra header rejected when contentType is constrained.
        post.headers
            .as_mut()
            .unwrap()
            .insert("accept".into(), "application/json".into());
        assert!(!allows(
            &publish,
            Some(&approved),
            "/api/channels/C123/messages",
            &post
        ));

        // Standalone (non-combined) token bypasses combined-bot restrictions.
        let standalone = ResolvedAccount {
            combined: false,
            ..account
        };
        assert!(standalone.allows_request(
            &publish,
            || Some(&approved),
            &format!("{origin}/api/channels/C123/messages"),
            &post
        ));
    }

    #[test]
    fn slot_without_allowed_requests_cannot_join_bot_group() {
        let origin = "https://chat.example.test";
        let read = bot_slot(
            origin,
            &["channels:read"],
            json!([{ "method": "GET", "path": "/api/channels" }]),
            Some("/api/auth.test"),
        );
        let unguarded = bot_slot(origin, &["files:write"], json!([]), Some("/api/auth.test"));
        assert!(read.shared_bot());
        assert!(!unguarded.shared_bot());
        assert!(!read.shares_bot(&unguarded));
    }
}
