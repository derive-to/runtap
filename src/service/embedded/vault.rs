use std::fs;

use axum::http::StatusCode;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::json;
use zeroize::Zeroizing;

use super::Result;
use crate::access::VaultKey;

const PREFIX: &str = "rtv1:";

/// Stateless AEAD envelope sealer for embedded Runtap.
///
/// External provider credentials are encrypted with `vault.key` (which never leaves Runtap)
/// and authenticated with AAD binding `(owner, app, slot, generation)`. The host control plane
/// stores the resulting opaque `rtv1:...` ciphertext in its own database (Postgres or PGlite)
/// and supplies it back on `/mcp` requests — zero databases or persistent volumes in Runtap.
pub(super) struct Vault {
    key: VaultKey,
}

impl Vault {
    pub fn open_from_env() -> Result<Self> {
        let raw = if let Ok(inline) = std::env::var("RUNTAP_VAULT_KEY") {
            Zeroizing::new(inline)
        } else {
            let path = std::env::var_os("RUNTAP_VAULT_KEY_FILE")
                .ok_or("Set RUNTAP_VAULT_KEY or RUNTAP_VAULT_KEY_FILE for embedded mode.")?;
            Zeroizing::new(fs::read_to_string(path)?)
        };
        let bytes = Zeroizing::new(hex::decode(raw.trim()).map_err(|_| "Invalid vault key hex.")?);
        let arr: [u8; 32] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| "Vault key must be 32 bytes (64 hex characters).")?;
        Ok(Self {
            key: VaultKey::new(Zeroizing::new(arr)),
        })
    }

    #[cfg(test)]
    pub fn from_key(key: VaultKey) -> Self {
        Self { key }
    }

    pub fn seal(
        &self,
        owner: &str,
        app: &str,
        slot: &str,
        generation: u32,
        plaintext: &[u8],
    ) -> std::result::Result<String, StatusCode> {
        let aad = aad_bytes(owner, app, slot, generation)?;
        let ciphertext = self
            .key
            .seal_blob(&aad, plaintext)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        Ok(format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(ciphertext)))
    }

    pub fn open(
        &self,
        blob: &str,
        owner: &str,
        app: &str,
        slot: &str,
        generation: u32,
    ) -> std::result::Result<Zeroizing<Vec<u8>>, StatusCode> {
        let encoded = blob.strip_prefix(PREFIX).ok_or(StatusCode::UNAUTHORIZED)?;
        let ciphertext = URL_SAFE_NO_PAD
            .decode(encoded.as_bytes())
            .map_err(|_| StatusCode::UNAUTHORIZED)?;
        let aad = aad_bytes(owner, app, slot, generation)?;
        self.key
            .open_blob(&aad, &ciphertext)
            .map_err(|_| StatusCode::UNAUTHORIZED)
    }
}

fn aad_bytes(
    owner: &str,
    app: &str,
    slot: &str,
    generation: u32,
) -> std::result::Result<Vec<u8>, StatusCode> {
    serde_json::to_vec(&json!(["runtap-embedded-v1", owner, app, slot, generation]))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seals_and_opens_with_strict_aad_binding() {
        let vault = Vault::from_key(VaultKey::new(Zeroizing::new([0x42; 32])));
        let blob = vault
            .seal("owner-a", "slack", "slack", 1, b"xoxb-secret-token")
            .unwrap();
        assert!(blob.starts_with("rtv1:"));
        assert!(!blob.contains("xoxb-secret-token"));

        let opened = vault.open(&blob, "owner-a", "slack", "slack", 1).unwrap();
        assert_eq!(opened.as_slice(), b"xoxb-secret-token");

        // Any change in owner, app, slot, or generation must fail authentication.
        assert_eq!(
            vault
                .open(&blob, "owner-b", "slack", "slack", 1)
                .unwrap_err(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            vault
                .open(&blob, "owner-a", "linear", "slack", 1)
                .unwrap_err(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            vault
                .open(&blob, "owner-a", "slack", "admin", 1)
                .unwrap_err(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            vault
                .open(&blob, "owner-a", "slack", "slack", 2)
                .unwrap_err(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            vault
                .open("rtv1:tampered", "owner-a", "slack", "slack", 1)
                .unwrap_err(),
            StatusCode::UNAUTHORIZED
        );
    }
}
