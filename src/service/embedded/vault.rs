use std::{collections::HashMap, fs};

use axum::http::StatusCode;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::json;
use zeroize::Zeroizing;

use super::Result;
use crate::access::VaultKey;

const PREFIX: &str = "rtv1:";

/// Stateless AEAD keyring sealer for embedded Runtap.
///
/// Accepts either a single 64-hex key (`<64hex>`) or a comma-separated rotation ring
/// (`k2:<64hex>,k1:<64hex>`, newest primary key first).
///
/// Format: `rtv1:<kid>:<base64url(ciphertext)>`.
/// AAD binds `(owner, app, slot, generation)` so blobs cannot be replayed across users, apps,
/// slots, or rotated generations.
pub(super) struct Vault {
    primary_id: String,
    keys: HashMap<String, VaultKey>,
}

fn valid_kid(id: &str) -> bool {
    (1..=24).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn parse_hex_key(raw: &str) -> Result<VaultKey> {
    let bytes = Zeroizing::new(hex::decode(raw.trim()).map_err(|_| "Invalid vault key hex.")?);
    let arr: [u8; 32] = bytes
        .as_slice()
        .try_into()
        .map_err(|_| "Vault key must be 32 bytes (64 hex characters).")?;
    Ok(VaultKey::new(Zeroizing::new(arr)))
}

impl Vault {
    pub fn open_from_env() -> Result<Self> {
        let env_inline = std::env::var("RUNTAP_VAULT_KEY")
            .ok()
            .map(Zeroizing::new)
            .filter(|v| !v.trim().is_empty());
        let raw = if let Some(inline) = env_inline {
            inline
        } else {
            let path = std::env::var_os("RUNTAP_VAULT_KEY_FILE")
                .ok_or("Set RUNTAP_VAULT_KEY or RUNTAP_VAULT_KEY_FILE for embedded mode.")?;
            Zeroizing::new(fs::read_to_string(path)?)
        };
        Self::parse_keyring(&raw)
    }

    pub fn parse_keyring(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("Vault key is empty.".into());
        }
        let mut primary_id: Option<String> = None;
        let mut keys = HashMap::new();
        for part in trimmed.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let (kid, hex_str) = match part.split_once(':') {
                Some((id, hex_val)) => {
                    if !valid_kid(id) {
                        return Err(
                            "Invalid vault key ID (use 1-24 alphanumeric/hyphen/underscore chars)."
                                .into(),
                        );
                    }
                    (id.to_owned(), hex_val)
                }
                None => ("v1".to_owned(), part),
            };
            let key = parse_hex_key(hex_str)?;
            if primary_id.is_none() {
                primary_id = Some(kid.clone());
            }
            if keys.insert(kid, key).is_some() {
                return Err("Duplicate vault key ID in keyring.".into());
            }
        }
        let primary_id = primary_id.ok_or("Vault key is empty.")?;
        Ok(Self { primary_id, keys })
    }

    pub fn seal(
        &self,
        owner: &str,
        app: &str,
        slot: &str,
        generation: u32,
        plaintext: &[u8],
    ) -> std::result::Result<String, StatusCode> {
        let key = self
            .keys
            .get(&self.primary_id)
            .ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
        let aad = aad_bytes(owner, app, slot, generation)?;
        let ciphertext = key
            .seal_blob(&aad, plaintext)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        Ok(format!(
            "{PREFIX}{}:{}",
            self.primary_id,
            URL_SAFE_NO_PAD.encode(ciphertext)
        ))
    }

    pub fn open(
        &self,
        blob: &str,
        owner: &str,
        app: &str,
        slot: &str,
        generation: u32,
    ) -> std::result::Result<Zeroizing<Vec<u8>>, StatusCode> {
        let (kid, encoded) = parse_blob(blob)?;
        let key = self.keys.get(kid).ok_or(StatusCode::UNAUTHORIZED)?;
        let ciphertext = URL_SAFE_NO_PAD
            .decode(encoded.as_bytes())
            .map_err(|_| StatusCode::UNAUTHORIZED)?;
        let aad = aad_bytes(owner, app, slot, generation)?;
        key.open_blob(&aad, &ciphertext)
            .map_err(|_| StatusCode::UNAUTHORIZED)
    }

    pub fn rewrap(
        &self,
        blob: &str,
        owner: &str,
        app: &str,
        slot: &str,
        generation: u32,
    ) -> std::result::Result<(String, bool), StatusCode> {
        let (kid, _) = parse_blob(blob)?;
        let plaintext = self.open(blob, owner, app, slot, generation)?;
        if kid == self.primary_id {
            return Ok((blob.to_owned(), false));
        }
        let resealed = self.seal(owner, app, slot, generation, plaintext.as_slice())?;
        Ok((resealed, true))
    }
}

fn parse_blob(blob: &str) -> std::result::Result<(&str, &str), StatusCode> {
    let rest = blob.strip_prefix(PREFIX).ok_or(StatusCode::UNAUTHORIZED)?;
    let (kid, encoded) = rest.split_once(':').ok_or(StatusCode::UNAUTHORIZED)?;
    if !valid_kid(kid) || encoded.is_empty() {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok((kid, encoded))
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
    fn seals_opens_and_rotates_keyring_with_strict_aad() {
        let k1 = hex::encode([0x11; 32]);
        let k2 = hex::encode([0x22; 32]);

        let v1 = Vault::parse_keyring(&format!("k1:{k1}")).unwrap();
        let old_blob = v1
            .seal("owner-a", "slack", "slack", 1, b"xoxb-secret-token")
            .unwrap();
        assert!(old_blob.starts_with("rtv1:k1:"));
        assert!(!old_blob.contains("xoxb-secret-token"));

        // Rotate: k2 is primary, k1 remains in ring to decrypt existing blobs.
        let v2 = Vault::parse_keyring(&format!("k2:{k2},k1:{k1}")).unwrap();
        let opened = v2.open(&old_blob, "owner-a", "slack", "slack", 1).unwrap();
        assert_eq!(opened.as_slice(), b"xoxb-secret-token");

        // Rewrap upgrades k1 blob to k2 cleanly.
        let (new_blob, rotated) = v2
            .rewrap(&old_blob, "owner-a", "slack", "slack", 1)
            .unwrap();
        assert!(rotated);
        assert!(new_blob.starts_with("rtv1:k2:"));
        let (_, rotated_again) = v2
            .rewrap(&new_blob, "owner-a", "slack", "slack", 1)
            .unwrap();
        assert!(!rotated_again);

        // Once k1 is dropped, k2 blob still works while k1 blob is rejected.
        let v2_only = Vault::parse_keyring(&format!("k2:{k2}")).unwrap();
        assert_eq!(
            v2_only
                .open(&new_blob, "owner-a", "slack", "slack", 1)
                .unwrap()
                .as_slice(),
            b"xoxb-secret-token"
        );
        assert_eq!(
            v2_only
                .open(&old_blob, "owner-a", "slack", "slack", 1)
                .unwrap_err(),
            StatusCode::UNAUTHORIZED
        );

        // AAD still rejects wrong owner, app, slot, or generation.
        assert_eq!(
            v2_only
                .open(&new_blob, "owner-b", "slack", "slack", 1)
                .unwrap_err(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            v2_only
                .open(&new_blob, "owner-a", "linear", "slack", 1)
                .unwrap_err(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            v2_only
                .open(&new_blob, "owner-a", "slack", "slack", 2)
                .unwrap_err(),
            StatusCode::UNAUTHORIZED
        );
    }
}
