use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};

use super::{Result, StoreError};
use crate::jobs::now_millis;

pub const MAX_ENTRY_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_APP_CACHE_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_APP_CACHE_ENTRIES: usize = 50_000;
pub const MAX_KEY_LEN: usize = 512;
pub const MAX_TTL_MS: u64 = 30 * 24 * 60 * 60 * 1000;

pub(super) const SCHEMA_SQL: &str = "
    CREATE TABLE IF NOT EXISTS __runtap_cache (
        namespace TEXT NOT NULL,
        key TEXT NOT NULL,
        value_json TEXT NOT NULL CHECK(json_valid(value_json)),
        fresh_until INTEGER NOT NULL,
        stale_until INTEGER NOT NULL,
        size INTEGER NOT NULL,
        PRIMARY KEY (namespace, key)
    ) STRICT;
    CREATE INDEX IF NOT EXISTS __runtap_cache_expiry
        ON __runtap_cache(stale_until, fresh_until);
";

#[derive(Clone, Copy, Debug)]
pub struct CacheLimits {
    pub max_entry_bytes: usize,
    pub max_app_bytes: u64,
    pub max_app_entries: usize,
}

impl Default for CacheLimits {
    fn default() -> Self {
        Self {
            max_entry_bytes: MAX_ENTRY_BYTES,
            max_app_bytes: MAX_APP_CACHE_BYTES,
            max_app_entries: MAX_APP_CACHE_ENTRIES,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CacheStatus {
    Fresh,
    Stale,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CacheEntry {
    pub value: Value,
    pub status: CacheStatus,
    pub fresh_until: i64,
    pub stale_until: i64,
}

impl CacheEntry {
    pub fn to_json(&self) -> Value {
        let fresh = self.status == CacheStatus::Fresh;
        json!({
            "value": self.value,
            "status": if fresh { "fresh" } else { "stale" },
            "fresh": fresh,
            "stale": !fresh,
            "freshUntil": self.fresh_until,
            "staleUntil": self.stale_until,
        })
    }
}

pub fn valid_namespace(namespace: &str) -> bool {
    namespace == "app"
        || namespace.strip_prefix("account:").is_some_and(|id| {
            !id.is_empty()
                && id.len() <= 128
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
}

pub fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= MAX_KEY_LEN && !key.contains('\0')
}

pub fn get(db: &Connection, namespace: &str, key: &str) -> Result<Option<CacheEntry>> {
    get_at(db, namespace, key, now_millis())
}

pub fn get_at(
    db: &Connection,
    namespace: &str,
    key: &str,
    now_ms: i64,
) -> Result<Option<CacheEntry>> {
    if !valid_namespace(namespace) {
        return Err(StoreError::Invalid("cache scope"));
    }
    if !valid_key(key) {
        return Err(StoreError::Invalid("cache key"));
    }
    if !db.table_exists(None, "__runtap_cache")? {
        return Ok(None);
    }
    let row: Option<(String, i64, i64)> = db
        .query_row(
            "SELECT value_json, fresh_until, stale_until
             FROM __runtap_cache WHERE namespace=?1 AND key=?2",
            params![namespace, key],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((value_json, fresh_until, stale_until)) = row else {
        return Ok(None);
    };
    if now_ms >= stale_until {
        return Ok(None);
    }
    let value: Value = serde_json::from_str(&value_json)?;
    let status = if now_ms < fresh_until {
        CacheStatus::Fresh
    } else {
        CacheStatus::Stale
    };
    Ok(Some(CacheEntry {
        value,
        status,
        fresh_until,
        stale_until,
    }))
}

pub fn set(
    db: &mut Connection,
    namespace: &str,
    key: &str,
    value: &Value,
    fresh_ms: u64,
    stale_ms: u64,
) -> Result<()> {
    set_at_with_limits(
        db,
        namespace,
        key,
        value,
        fresh_ms,
        stale_ms,
        now_millis(),
        CacheLimits::default(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn set_in_tx(
    tx: &Connection,
    namespace: &str,
    key: &str,
    value: &Value,
    fresh_ms: u64,
    stale_ms: u64,
    now_ms: i64,
    limits: CacheLimits,
) -> Result<()> {
    if !valid_namespace(namespace) {
        return Err(StoreError::Invalid("cache scope"));
    }
    if !valid_key(key) {
        return Err(StoreError::Invalid("cache key"));
    }
    let value_json = serde_json::to_string(value)?;
    let size = value_json.len();
    if size > limits.max_entry_bytes
        || size as u64 > limits.max_app_bytes
        || limits.max_app_entries == 0
    {
        return Err(StoreError::Invalid("cache entry size"));
    }
    let fresh_ms = fresh_ms.min(MAX_TTL_MS);
    let effective_stale_ms = stale_ms.max(fresh_ms).min(MAX_TTL_MS);

    tx.execute_batch(SCHEMA_SQL)?;

    if effective_stale_ms == 0 {
        tx.execute(
            "DELETE FROM __runtap_cache WHERE namespace=?1 AND key=?2",
            params![namespace, key],
        )?;
        return Ok(());
    }

    let fresh_until = now_ms.saturating_add(fresh_ms as i64);
    let stale_until = now_ms.saturating_add(effective_stale_ms as i64);

    tx.execute(
        "DELETE FROM __runtap_cache WHERE stale_until <= ?1",
        [now_ms],
    )?;
    tx.execute(
        "DELETE FROM __runtap_cache WHERE namespace=?1 AND key=?2",
        params![namespace, key],
    )?;

    let (mut count, mut total_bytes): (i64, i64) = tx.query_row(
        "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM __runtap_cache",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;

    while (count.max(0) as usize) + 1 > limits.max_app_entries
        || (total_bytes.max(0) as u64).saturating_add(size as u64) > limits.max_app_bytes
    {
        let victims: Vec<(i64, i64)> = {
            let mut stmt = tx.prepare(
                "SELECT rowid, size FROM __runtap_cache
                 ORDER BY stale_until ASC, fresh_until ASC, rowid ASC LIMIT 64",
            )?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        if victims.is_empty() {
            break;
        }
        let mut delete_stmt = tx.prepare("DELETE FROM __runtap_cache WHERE rowid=?1")?;
        for (rowid, victim_size) in victims {
            delete_stmt.execute([rowid])?;
            count = count.saturating_sub(1);
            total_bytes = total_bytes.saturating_sub(victim_size);
            if (count.max(0) as usize) < limits.max_app_entries
                && (total_bytes.max(0) as u64).saturating_add(size as u64) <= limits.max_app_bytes
            {
                break;
            }
        }
    }

    tx.execute(
        "INSERT INTO __runtap_cache(namespace, key, value_json, fresh_until, stale_until, size)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            namespace,
            key,
            value_json,
            fresh_until,
            stale_until,
            size as i64
        ],
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn set_at_with_limits(
    db: &mut Connection,
    namespace: &str,
    key: &str,
    value: &Value,
    fresh_ms: u64,
    stale_ms: u64,
    now_ms: i64,
    limits: CacheLimits,
) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    set_in_tx(
        &tx, namespace, key, value, fresh_ms, stale_ms, now_ms, limits,
    )?;
    tx.commit()?;
    Ok(())
}

pub(super) fn delete_in_tx(tx: &Connection, namespace: &str, key: &str) -> Result<bool> {
    if !valid_namespace(namespace) {
        return Err(StoreError::Invalid("cache scope"));
    }
    if !valid_key(key) {
        return Err(StoreError::Invalid("cache key"));
    }
    if !tx.table_exists(None, "__runtap_cache")? {
        return Ok(false);
    }
    let deleted = tx.execute(
        "DELETE FROM __runtap_cache WHERE namespace=?1 AND key=?2",
        params![namespace, key],
    )?;
    Ok(deleted > 0)
}

pub fn delete(db: &mut Connection, namespace: &str, key: &str) -> Result<bool> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let deleted = delete_in_tx(&tx, namespace, key)?;
    tx.commit()?;
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA_SQL).unwrap();
        conn
    }

    #[test]
    fn ttl_freshness_staleness_and_expiration_transitions() {
        let mut conn = db();
        let limits = CacheLimits::default();
        let t0 = 1_000_000i64;
        set_at_with_limits(
            &mut conn,
            "app",
            "profile",
            &json!({"name": "Ada"}),
            5_000,
            15_000,
            t0,
            limits,
        )
        .unwrap();

        // Fresh at t0 and t0 + 4999
        let hit = get_at(&conn, "app", "profile", t0 + 4_999)
            .unwrap()
            .unwrap();
        assert_eq!(hit.status, CacheStatus::Fresh);
        assert_eq!(hit.value, json!({"name": "Ada"}));
        assert_eq!(hit.to_json()["fresh"], true);
        assert_eq!(hit.to_json()["stale"], false);

        // Stale at t0 + 5000 .. t0 + 14999
        let stale = get_at(&conn, "app", "profile", t0 + 5_000)
            .unwrap()
            .unwrap();
        assert_eq!(stale.status, CacheStatus::Stale);
        assert_eq!(stale.to_json()["status"], "stale");
        assert_eq!(stale.to_json()["fresh"], false);
        assert_eq!(stale.to_json()["stale"], true);

        // Expired at t0 + 15000
        assert!(
            get_at(&conn, "app", "profile", t0 + 15_000)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn account_namespaces_are_isolated_and_validated() {
        let mut conn = db();
        let limits = CacheLimits::default();
        let t0 = 10_000i64;

        set_at_with_limits(
            &mut conn,
            "app",
            "shared",
            &json!("global"),
            5_000,
            5_000,
            t0,
            limits,
        )
        .unwrap();
        set_at_with_limits(
            &mut conn,
            "account:acct_a",
            "shared",
            &json!("secret-a"),
            5_000,
            5_000,
            t0,
            limits,
        )
        .unwrap();
        set_at_with_limits(
            &mut conn,
            "account:acct_b",
            "shared",
            &json!("secret-b"),
            5_000,
            5_000,
            t0,
            limits,
        )
        .unwrap();

        assert_eq!(
            get_at(&conn, "app", "shared", t0).unwrap().unwrap().value,
            json!("global")
        );
        assert_eq!(
            get_at(&conn, "account:acct_a", "shared", t0)
                .unwrap()
                .unwrap()
                .value,
            json!("secret-a")
        );
        assert_eq!(
            get_at(&conn, "account:acct_b", "shared", t0)
                .unwrap()
                .unwrap()
                .value,
            json!("secret-b")
        );

        assert!(delete(&mut conn, "account:acct_a", "shared").unwrap());
        assert!(
            get_at(&conn, "account:acct_a", "shared", t0)
                .unwrap()
                .is_none()
        );
        assert!(
            get_at(&conn, "account:acct_b", "shared", t0)
                .unwrap()
                .is_some()
        );

        for bad_scope in ["", "global", "account:", "account:../x", "user:123"] {
            assert!(
                matches!(
                    get_at(&conn, bad_scope, "k", t0),
                    Err(StoreError::Invalid("cache scope"))
                ),
                "expected invalid scope for {bad_scope:?}"
            );
        }
    }

    #[test]
    fn evicts_expired_then_oldest_entries_on_capacity_pressure() {
        let mut conn = db();
        let limits = CacheLimits {
            max_entry_bytes: 100,
            max_app_bytes: 60,
            max_app_entries: 3,
        };
        let t0 = 1_000i64;

        // Entry oversized -> rejected
        assert!(matches!(
            set_at_with_limits(
                &mut conn,
                "app",
                "huge",
                &json!("x".repeat(120)),
                10_000,
                10_000,
                t0,
                limits
            ),
            Err(StoreError::Invalid("cache entry size"))
        ));

        // Insert 3 entries with increasing stale_until
        set_at_with_limits(
            &mut conn,
            "app",
            "k1",
            &json!("1111111111"),
            1_000,
            2_000,
            t0,
            limits,
        )
        .unwrap();
        set_at_with_limits(
            &mut conn,
            "app",
            "k2",
            &json!("2222222222"),
            1_000,
            4_000,
            t0,
            limits,
        )
        .unwrap();
        set_at_with_limits(
            &mut conn,
            "app",
            "k3",
            &json!("3333333333"),
            1_000,
            6_000,
            t0,
            limits,
        )
        .unwrap();

        // Inserting k4 exceeds max_app_entries (3) -> oldest (k1) evicted
        set_at_with_limits(
            &mut conn,
            "app",
            "k4",
            &json!("4444444444"),
            1_000,
            8_000,
            t0,
            limits,
        )
        .unwrap();
        assert!(get_at(&conn, "app", "k1", t0).unwrap().is_none());
        assert!(get_at(&conn, "app", "k2", t0).unwrap().is_some());
        assert!(get_at(&conn, "app", "k3", t0).unwrap().is_some());
        assert!(get_at(&conn, "app", "k4", t0).unwrap().is_some());

        // Inserting a 45-byte entry exceeds max_app_bytes (60) -> evicts k2 & k3, keeps k4 & k5
        set_at_with_limits(
            &mut conn,
            "app",
            "k5",
            &json!("5".repeat(43)),
            1_000,
            9_000,
            t0,
            limits,
        )
        .unwrap();
        assert!(get_at(&conn, "app", "k2", t0).unwrap().is_none());
        assert!(get_at(&conn, "app", "k3", t0).unwrap().is_none());
        assert!(get_at(&conn, "app", "k4", t0).unwrap().is_some());
        assert!(get_at(&conn, "app", "k5", t0).unwrap().is_some());
    }
}
