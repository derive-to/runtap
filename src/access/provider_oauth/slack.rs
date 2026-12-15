use crate::runner::{AccountScope, AccountSlot, FetchOptions, ToolDefinition};

use super::{ResolvedAccount, server::TokenType};

const READ: &[&str] = &[
    "channels:history",
    "channels:read",
    "groups:history",
    "groups:read",
    "im:history",
    "im:read",
    "users:read",
];

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum SlackPermission {
    Read,
    Post,
    React,
}

impl AccountSlot {
    pub(crate) fn bot_group(slots: &std::collections::BTreeMap<String, Self>) -> bool {
        let mut group = slots.values();
        let Some(first) = group.next() else {
            return false;
        };
        (2..=3).contains(&slots.len())
            && group.all(|slot| first.shares_bot(slot))
            && slots
                .values()
                .map(Self::slack_permission)
                .collect::<std::collections::BTreeSet<_>>()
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
        self.scope == AccountScope::App && !self.many && self.slack_permission().is_some()
    }

    pub(crate) fn slack_permission(&self) -> Option<SlackPermission> {
        let oauth = self.oauth.as_ref()?;
        if self.origin != "https://slack.com"
            || !oauth.grant.is_code()
            || oauth.authorization_endpoint.as_deref()
                != Some("https://slack.com/oauth/v2/authorize")
            || oauth.token_endpoint.as_deref() != Some("https://slack.com/api/oauth.v2.access")
            || !matches!(oauth.token_type, TokenType::Bot)
            || oauth.token_identity_field.as_deref() != Some("/team/id")
            || oauth.scope_separator.as_str() != ","
            || !oauth.optional_scopes.is_empty()
            || !oauth.allowed_origins.is_empty()
            || !oauth.authorization_parameters.is_empty()
            || !oauth.token_headers.is_empty()
        {
            return None;
        }
        match oauth.scopes.as_slice() {
            [scope] if scope == "chat:write" => Some(SlackPermission::Post),
            [scope] if scope == "reactions:write" => Some(SlackPermission::React),
            scopes if scopes == READ => Some(SlackPermission::Read),
            _ => None,
        }
    }
}

impl ResolvedAccount {
    pub(crate) fn allows_health_check(&self, url: &str, init: &FetchOptions) -> bool {
        !self.combined
            || (url == "https://slack.com/api/auth.test"
                && init.method.as_deref().unwrap_or("GET") == "GET")
    }

    pub(crate) fn allows_request<'a>(
        &self,
        slot: &AccountSlot,
        tool: impl FnOnce() -> Option<&'a ToolDefinition>,
        url: &str,
        init: &FetchOptions,
    ) -> bool {
        if self.allows_health_check(url, init) {
            return true;
        }
        let Some(permission) = slot.slack_permission() else {
            return false;
        };
        let Some(api) = url.strip_prefix("https://slack.com/api/") else {
            return false;
        };
        let method = init.method.as_deref().unwrap_or("GET");
        if method == "GET" {
            let path = api.split('?').next().unwrap_or_default();
            return permission == SlackPermission::Read
                && matches!(
                    path,
                    "conversations.list"
                        | "conversations.info"
                        | "conversations.history"
                        | "conversations.replies"
                        | "users.info"
                        | "chat.getPermalink"
                );
        }
        let Some(tool) = tool() else { return false };
        method == "POST"
            && !tool.read_only
            && tool.static_approval()
            && matches!(
                (permission, api),
                (SlackPermission::Post, "chat.postMessage" | "chat.update")
                    | (SlackPermission::React, "reactions.add")
            )
            && init.headers.as_ref().is_some_and(|headers| {
                headers.len() == 1
                    && headers.iter().any(|(name, value)| {
                        name.eq_ignore_ascii_case("content-type") && value == "application/json"
                    })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn slot(scopes: &[&str]) -> AccountSlot {
        serde_json::from_value(json!({
            "origin":"https://slack.com","scope":"app",
            "oauth":{
                "authorizationEndpoint":"https://slack.com/oauth/v2/authorize",
                "tokenEndpoint":"https://slack.com/api/oauth.v2.access",
                "scopeSeparator":",","tokenType":"bot","tokenIdentityField":"/team/id",
                "scopes":scopes
            }
        }))
        .unwrap()
    }

    #[test]
    fn slack_permissions_limit_what_each_tool_can_do_with_the_bot() {
        let account = ResolvedAccount {
            id: "team".into(),
            oauth: true,
            combined: true,
            secret: Default::default(),
        };
        let tool = |approval: bool| -> ToolDefinition {
            serde_json::from_value(json!({
                "name":"action","input":true,"approval":approval,"readOnly":!approval
            }))
            .unwrap()
        };
        let get: FetchOptions = serde_json::from_value(json!({})).unwrap();
        let mut post = FetchOptions {
            method: Some("POST".into()),
            body: Some("{}".into()),
            headers: Some([("content-type".into(), "application/json".into())].into()),
        };
        let read = slot(READ);
        let publish = slot(&["chat:write"]);
        let react = slot(&["reactions:write"]);
        let approved = tool(true);
        let read_only = tool(false);
        let allows =
            |slot: &AccountSlot, tool: Option<&ToolDefinition>, api: &str, init: &FetchOptions| {
                account.allows_request(slot, || tool, &format!("https://slack.com/api/{api}"), init)
            };
        assert!(allows(
            &read,
            Some(&read_only),
            "conversations.list?limit=10",
            &get
        ));
        assert!(!allows(&read, Some(&approved), "chat.postMessage", &post));
        assert!(!allows(&read, Some(&read_only), "auth.revoke", &get));
        assert!(allows(&publish, Some(&approved), "chat.postMessage", &post));
        assert!(!allows(
            &publish,
            Some(&read_only),
            "chat.postMessage",
            &post
        ));
        assert!(!allows(
            &publish,
            Some(&approved),
            "conversations.history",
            &get
        ));
        assert!(!allows(&publish, Some(&approved), "reactions.add", &post));
        assert!(allows(&react, Some(&approved), "reactions.add", &post));
        assert!(!allows(&react, Some(&approved), "chat.update", &post));
        assert!(allows(&publish, None, "auth.test", &get));
        assert!(account.allows_health_check("https://slack.com/api/auth.test", &get));
        assert!(!account.allows_health_check("https://slack.com/api/users.info", &get));
        assert!(allows(&read, None, "conversations.list", &get));
        assert!(!allows(&publish, None, "chat.postMessage", &post));
        post.headers
            .as_mut()
            .unwrap()
            .insert("accept".into(), "application/json".into());
        assert!(!allows(
            &publish,
            Some(&approved),
            "chat.postMessage",
            &post
        ));
        let standalone = ResolvedAccount {
            combined: false,
            ..account
        };
        assert!(standalone.allows_request(
            &publish,
            || Some(&approved),
            "https://slack.com/api/chat.postMessage",
            &post
        ));
    }
}
