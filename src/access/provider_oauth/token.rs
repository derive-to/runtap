use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use super::{AccountError, ResolvedAccount, custom::CustomGrant};

pub(super) enum Grant<'a> {
    Code {
        code: &'a str,
        verifier: &'a str,
        redirect: &'a str,
    },
    Refresh(&'a str),
    ClientCredentials,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Material {
    pub(super) access_token: String,
    pub(super) refresh_token: Option<String>,
}

impl Drop for Material {
    fn drop(&mut self) {
        self.access_token.zeroize();
        self.refresh_token.zeroize();
    }
}

#[derive(Deserialize, Serialize)]
pub(in crate::access) struct TokenBundle {
    pub(super) identity: String,
    pub(super) expires_at: Option<u64>,
    pub(super) material: Material,
    pub(super) grant: CustomGrant,
}

impl TokenBundle {
    pub(in crate::access) fn encode(
        &self,
    ) -> std::result::Result<Zeroizing<Vec<u8>>, AccountError> {
        serde_json::to_vec(self)
            .map(Zeroizing::new)
            .map_err(|_| AccountError::Cipher)
    }

    pub(in crate::access) fn decode(bytes: &[u8]) -> std::result::Result<Self, AccountError> {
        serde_json::from_slice::<Self>(bytes).map_err(|_| AccountError::Cipher)
    }

    pub(in crate::access) fn identity(&self) -> &str {
        &self.identity
    }

    pub(in crate::access) fn can_refresh(&self) -> bool {
        !self.grant.requires_refresh_token() || self.refresh_token().is_some()
    }

    pub(in crate::access) fn expires_without_refresh(&self) -> bool {
        self.expires_at.is_some() && !self.can_refresh()
    }

    pub(super) fn expires_soon(&self, when: u64) -> bool {
        let margin = if self.can_refresh() { 30 } else { 0 };
        self.expired(when.saturating_add(margin))
    }

    pub(super) fn expired(&self, when: u64) -> bool {
        self.expires_at.is_some_and(|expires| expires <= when)
    }

    pub(super) fn refresh_token(&self) -> Option<&str> {
        self.material.refresh_token.as_deref()
    }

    pub(super) fn for_broker(self, id: String) -> ResolvedAccount {
        ResolvedAccount {
            id,
            oauth: true,
            combined: self.grant.combined,
            secret: Zeroizing::new(self.material.access_token.as_bytes().to_vec()),
        }
    }
}

pub(super) fn valid_token(token: &str) -> bool {
    !token.is_empty() && token.len() <= 8192 && token.bytes().all(|byte| byte.is_ascii_graphic())
}
