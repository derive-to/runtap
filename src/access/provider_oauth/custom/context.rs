use super::super::{
    Error, Result, Target, digest,
    server::{Discovery, OAuthAccount, reject_host_origin},
};
use crate::{
    access::{
        AccountError, Caller, Principal, accounts::require_current_browser_session, web::slot_for,
    },
    runner::{AccountScope, AccountSlot},
    service::HostState,
};
use url::Url;

pub(super) struct AppAccount {
    linked: Vec<String>,
    pub(super) app: String,
    pub(super) name: String,
    pub(super) version: String,
    pub(super) slot: AccountSlot,
}

impl AppAccount {
    pub(super) fn load(
        state: &HostState,
        actor: &Principal,
        app: &str,
        slot_name: &str,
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
        let slot: AccountSlot = serde_json::from_value(
            manifest
                .get("accounts")
                .and_then(|accounts| accounts.get(slot_name))
                .cloned()
                .ok_or(AccountError::Forbidden)?,
        )
        .map_err(|_| Error::Unconfigured)?;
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
        let linked = state.accounts.linked_account_ids(
            app,
            Caller::User(actor),
            &slot_for(slot_name, &slot),
        )?;
        Ok(Self {
            linked,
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
        self.linked.first().map(String::as_str)
    }

    pub(super) fn check_expected(&self, expected: Option<&str>) -> Result<()> {
        if expected.is_some_and(|id| self.slot.many || self.single_link().unwrap_or_default() != id)
        {
            return Err(Error::ConfigurationChanged);
        }
        Ok(())
    }

    pub(super) fn reviewed_link(&self, target: &Target) -> Option<&str> {
        match target {
            Target::Existing(id) if self.slot.many => self
                .linked
                .iter()
                .find(|linked| *linked == id)
                .map(String::as_str),
            _ => self.single_link(),
        }
    }

    pub(super) fn review_key(&self, discovery: &Discovery) -> String {
        let binding = serde_json::to_vec(&(
            &self.app,
            &self.name,
            &self.version,
            self.single_link(),
            &discovery.server,
            discovery.registration_endpoint.as_ref().map(Url::as_str),
            discovery.response_issuer,
        ))
        .expect("OAuth review fields serialize");
        hex::encode(digest(&binding))
    }

    pub(super) fn declaration(&self) -> Result<&OAuthAccount> {
        self.slot.oauth.as_ref().ok_or(Error::Unconfigured)
    }
}
