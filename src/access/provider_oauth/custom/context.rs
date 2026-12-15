use super::super::{
    Error, Result, Target, digest,
    server::{Discovery, OAuthAccount, endpoint, reject_host_origin},
};
use crate::{
    access::{
        AccountError, Principal,
        accounts::{
            LinkedAccount, OAuthConsent,
            bot::{BotEdit, BotPlan},
            provider_clients::{Audience, ClientAccess},
            require_current_browser_session,
        },
        web::slot_for,
    },
    runner::{AccountScope, AccountSlot},
    service::HostState,
};
use url::Url;

pub(super) struct AppAccount {
    linked: Vec<LinkedAccount>,
    pub(super) included: Vec<Permission>,
    pub(super) edit: Option<BotPlan>,
    pub(super) additional: bool,
    pub(super) app: String,
    pub(super) name: String,
    pub(super) version: String,
    pub(super) slot: AccountSlot,
}

pub(super) struct Permission {
    pub(super) name: String,
    pub(super) slot: AccountSlot,
    pub(super) linked: Option<String>,
}

impl AppAccount {
    pub(super) fn load<'a>(
        state: &HostState,
        actor: &Principal,
        app: &str,
        slot_name: &str,
        additional: bool,
        include: impl Iterator<Item = &'a str>,
        edit: Option<BotEdit>,
    ) -> Result<Self> {
        {
            let db = state.accounts.db()?;
            require_current_browser_session(&db, actor)?;
        }
        if !state.accounts.can_use(app, actor)? {
            return Err(AccountError::Forbidden.into());
        }
        let runtime = state.runtime.as_ref().ok_or(Error::Unconfigured)?;
        let (version, manifest) = runtime
            .active_manifest(app)
            .map_err(|_| Error::Unconfigured)?;
        let definition = |name: &str| -> Result<AccountSlot> {
            serde_json::from_value(
                manifest
                    .get("accounts")
                    .and_then(|accounts| accounts.get(name))
                    .cloned()
                    .ok_or(AccountError::Forbidden)?,
            )
            .map_err(|_| Error::Unconfigured)
        };
        let slot = definition(slot_name)?;
        let oauth = slot.oauth.as_ref().ok_or(Error::Unconfigured)?;
        for destination in std::iter::once(&slot.origin)
            .chain(&oauth.allowed_origins)
            .chain(&oauth.profile_endpoint)
        {
            reject_host_origin(state.origin(), destination)?;
        }
        if slot.scope == AccountScope::App && !state.accounts.can_edit(app, actor)? {
            return Err(AccountError::Forbidden.into());
        }
        if additional && (slot.many || slot.scope != AccountScope::Personal) {
            return Err(AccountError::Invalid.into());
        }
        let linked = state
            .accounts
            .linked_accounts(app, actor, &slot_for(slot_name, &slot))?;
        let mut included = Vec::new();
        for name in include {
            let other = definition(name)?;
            if !slot.shares_bot(&other)
                || included
                    .iter()
                    .any(|p: &Permission| p.slot.provider() == other.provider())
            {
                return Err(AccountError::Invalid.into());
            }
            let current = state
                .accounts
                .linked_accounts(app, actor, &slot_for(name, &other))?;
            included.push(Permission {
                name: name.into(),
                slot: other,
                linked: current.into_iter().next().map(|account| account.id),
            });
        }
        let edit = edit.map(|input| input.prepare(&manifest)).transpose()?;
        if let Some(plan) = &edit {
            plan.check_links(&state.accounts, &*state.accounts.db()?, app, actor)?;
        }
        Ok(Self {
            linked,
            included,
            edit,
            additional,
            app: app.into(),
            name: slot_name.into(),
            version,
            slot,
        })
    }

    fn single_link(&self) -> Option<&str> {
        if self.slot.many {
            return None;
        }
        self.linked
            .iter()
            .find(|link| !link.alternative)
            .map(|link| link.id.as_str())
    }

    pub(super) fn check_expected(&self, target: &Target, expected: Option<&str>) -> Result<()> {
        if expected.is_some_and(|id| self.reviewed_link(target).unwrap_or_default() != id) {
            return Err(Error::ConfigurationChanged);
        }
        if self.slot.shared_bot() && self.edit.is_none() {
            let matches = |id: &str| matches!(target, Target::Existing(account) if account == id);
            if self.single_link().is_some_and(|id| {
                !matches(id) && (expected != Some(id) || !self.included.is_empty())
            }) || matches!(target, Target::New(_))
                && self.included.iter().any(|entry| entry.linked.is_some())
            {
                return Err(Error::ConfigurationChanged);
            }
        }
        Ok(())
    }

    pub(super) fn reviewed_link(&self, target: &Target) -> Option<&str> {
        match target {
            Target::Existing(id) if self.slot.many || self.additional => self
                .linked
                .iter()
                .find(|linked| linked.id == *id)
                .map(|link| link.id.as_str()),
            Target::New(_) if self.additional => None,
            _ => self.single_link(),
        }
    }

    pub(super) fn review_key(&self, discovery: &Discovery) -> String {
        let binding = serde_json::to_vec(&(
            &self.app,
            &self.name,
            &self.version,
            self.single_link(),
            self.reviewed_permissions(),
            &discovery.server,
            discovery.registration_endpoint.as_ref().map(Url::as_str),
            discovery.response_issuer,
        ))
        .expect("OAuth review fields serialize");
        hex::encode(digest(&binding))
    }

    pub(super) fn reviewed_permissions(&self) -> Vec<(String, Option<String>)> {
        self.included
            .iter()
            .map(|item| (item.name.clone(), item.linked.clone()))
            .collect()
    }

    pub(super) fn consent<'a>(
        &'a self,
        target: &'a Target,
        client_revision: Option<(&'a str, i64, &'a ClientAccess)>,
    ) -> Result<OAuthConsent<'a>> {
        let declaration = self.declaration()?;
        Ok(OAuthConsent {
            additional: self.additional,
            app: &self.app,
            linked: self.reviewed_link(target),
            slot: slot_for(&self.name, &self.slot),
            bot: self.slot.shared_bot(),
            edit: self.edit.as_ref(),
            included: self
                .included
                .iter()
                .map(|entry| (slot_for(&entry.name, &entry.slot), entry.linked.as_deref()))
                .collect(),
            target,
            client_revision,
            allowed_origins: &declaration.allowed_origins,
            family: declaration.family(&self.slot.origin)?,
        })
    }

    pub(super) fn requested_access(&self) -> Result<ClientAccess> {
        let declaration = self.declaration()?;
        let resource = &self.slot.origin;
        let profile_origin = declaration
            .profile_endpoint
            .as_deref()
            .map(endpoint)
            .transpose()?
            .map(|url| url.origin().ascii_serialization());
        let mut scopes = declaration.scopes.clone();
        for permission in &self.included {
            scopes.extend_from_slice(
                &permission
                    .slot
                    .oauth
                    .as_ref()
                    .ok_or(Error::Rejected)?
                    .scopes,
            );
        }
        scopes.sort_unstable();
        Ok(ClientAccess {
            resource: resource.clone(),
            profile_origin,
            scopes,
            audience: Audience::Private,
        })
    }

    pub(super) fn declaration(&self) -> Result<&OAuthAccount> {
        self.slot.oauth.as_ref().ok_or(Error::Unconfigured)
    }
}
