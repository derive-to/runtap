use std::sync::Mutex;

use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use rusqlite::{Connection, OptionalExtension, params};
use zeroize::Zeroizing;

use super::{AccountError, Result};

const KEY_CHECK: &[u8] = b"runtap vault key";
const NONCE_BYTES: usize = 24;

pub struct VaultKey(Zeroizing<[u8; 32]>);

impl VaultKey {
    pub fn new(bytes: Zeroizing<[u8; 32]>) -> Self {
        Self(bytes)
    }

    pub(crate) fn configured(db: &Connection) -> Result<bool> {
        Self::binding(db).map(|seal| seal.is_some())
    }

    fn binding(db: &Connection) -> Result<Option<Sealed>> {
        let sealed = db
            .query_row(
                "SELECT nonce,ciphertext FROM vault_check WHERE singleton=1 AND nonce IS NOT NULL",
                [],
                |row| {
                    Ok(Sealed {
                        nonce: row.get(0)?,
                        ciphertext: row.get(1)?,
                    })
                },
            )
            .optional()?;
        if let Some(sealed) = sealed {
            if sealed.nonce.len() != NONCE_BYTES || sealed.ciphertext.len() != KEY_CHECK.len() + 16
            {
                return Err(AccountError::Cipher);
            }
            return Ok(Some(sealed));
        }
        if db.query_row(
            "SELECT EXISTS(SELECT 1 FROM vault_check WHERE singleton=1 AND nonce IS NULL AND ciphertext IS NULL)
                AND NOT EXISTS(SELECT 1 FROM provider_accounts)
                AND NOT EXISTS(SELECT 1 FROM provider_oauth_clients WHERE ciphertext IS NOT NULL)",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            return Ok(None);
        }
        Err(AccountError::Cipher)
    }

    pub(crate) fn verify(db: &Connection, key: Option<&Self>) -> Result<bool> {
        let Some(sealed) = Self::binding(db)? else {
            return Ok(false);
        };
        let opened = Sealed::decrypt(
            key.ok_or(AccountError::Cipher)?,
            KEY_CHECK,
            &sealed.nonce,
            &sealed.ciphertext,
        )?;
        if opened.as_slice() != KEY_CHECK {
            return Err(AccountError::Cipher);
        }
        Ok(true)
    }

    fn cipher(&self) -> XChaCha20Poly1305 {
        XChaCha20Poly1305::new((&*self.0).into())
    }

    pub(crate) fn seal_blob(&self, aad: &[u8], data: &[u8]) -> Result<Vec<u8>> {
        let Sealed {
            mut nonce,
            ciphertext,
        } = Sealed::encrypt(self, aad, data)?;
        nonce.extend(ciphertext);
        Ok(nonce)
    }

    pub(crate) fn open_blob(&self, aad: &[u8], blob: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        let (nonce, ciphertext) = blob
            .split_at_checked(NONCE_BYTES)
            .ok_or(AccountError::Cipher)?;
        Sealed::decrypt(self, aad, nonce, ciphertext)
    }
}

pub(super) struct Sealed {
    pub(super) nonce: Vec<u8>,
    pub(super) ciphertext: Vec<u8>,
}

impl Sealed {
    fn encrypt(key: &VaultKey, aad: &[u8], secret: &[u8]) -> Result<Self> {
        if secret.is_empty() || secret.len() > 64 * 1024 {
            return Err(AccountError::Invalid);
        }
        let mut nonce = [0; NONCE_BYTES];
        getrandom::fill(&mut nonce).map_err(|_| AccountError::Store)?;
        let ciphertext = key
            .cipher()
            .encrypt(&XNonce::from(nonce), Payload { msg: secret, aad })
            .map_err(|_| AccountError::Cipher)?;
        Ok(Self {
            nonce: nonce.to_vec(),
            ciphertext,
        })
    }

    fn decrypt(
        key: &VaultKey,
        aad: &[u8],
        nonce: &[u8],
        ciphertext: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>> {
        let nonce: [u8; NONCE_BYTES] = nonce.try_into().map_err(|_| AccountError::Cipher)?;
        key.cipher()
            .decrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: ciphertext,
                    aad,
                },
            )
            .map(Zeroizing::new)
            .map_err(|_| AccountError::Cipher)
    }
}

#[derive(Default)]
pub(super) struct Vault(Mutex<Option<VaultKey>>);

impl Vault {
    pub(super) fn unlock(&self, db: &Connection, key: VaultKey) -> Result<()> {
        if !VaultKey::verify(db, Some(&key))? {
            let sealed = Sealed::encrypt(&key, KEY_CHECK, KEY_CHECK)?;
            if db.execute(
                "UPDATE vault_check SET nonce=?1,ciphertext=?2 WHERE singleton=1 AND nonce IS NULL",
                params![sealed.nonce, sealed.ciphertext],
            )? != 1
            {
                return Err(AccountError::Cipher);
            }
        }
        *self.0.lock().map_err(|_| AccountError::Store)? = Some(key);
        Ok(())
    }

    pub(super) fn lock(&self) -> Result<()> {
        *self.0.lock().map_err(|_| AccountError::Store)? = None;
        Ok(())
    }

    pub(super) fn seal(&self, aad: &[u8], secret: &[u8]) -> Result<Sealed> {
        self.with_key(|key| Sealed::encrypt(key, aad, secret))
    }

    pub(super) fn open(&self, aad: &[u8], sealed: &Sealed) -> Result<Zeroizing<Vec<u8>>> {
        self.with_key(|key| Sealed::decrypt(key, aad, &sealed.nonce, &sealed.ciphertext))
    }

    pub(super) fn seal_blob(&self, aad: &[u8], data: &[u8]) -> Result<Vec<u8>> {
        self.with_key(|key| key.seal_blob(aad, data))
    }

    pub(super) fn open_blob(&self, aad: &[u8], blob: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        self.with_key(|key| key.open_blob(aad, blob))
    }

    fn with_key<T>(&self, action: impl FnOnce(&VaultKey) -> Result<T>) -> Result<T> {
        let guard = self.0.lock().map_err(|_| AccountError::Store)?;
        action(guard.as_ref().ok_or(AccountError::Locked)?)
    }
}
