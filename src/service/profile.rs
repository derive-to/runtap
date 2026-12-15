use std::{
    env,
    fs::{self, DirBuilder, File, OpenOptions, TryLockError},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use super::{Connection, Error, Result};

const PROFILE_FORMAT: &str = "runtap/8\n";
const INITIALIZING: &str = "initializing\n";
const STORES: [&str; 5] = [
    "host.sqlite",
    "apps",
    "activity.sqlite",
    "jobs.sqlite",
    "events.sqlite",
];
const INVALID_PROFILE: &str = "Unknown or incomplete profile format. Use the matching Runtap release or restore a complete backup. To start fresh, choose a new profile.";

#[derive(Clone)]
pub struct Profile(PathBuf);

impl Profile {
    pub fn open(path: Option<PathBuf>) -> Result<Self> {
        let path = profile_path(path)?;
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&path)?;
        Self::private(path)
    }

    pub fn open_existing(path: Option<PathBuf>) -> Result<Self> {
        Self::private(profile_path(path)?)
    }

    fn private(path: PathBuf) -> Result<Self> {
        let path = path.canonicalize()?;
        let mode = path.metadata()?.permissions().mode();
        if mode & 0o077 != 0 {
            return Err(format!("Profile must be private (mode 0700): {}", path.display()).into());
        }
        Ok(Self(path))
    }

    pub fn dir(&self) -> &Path {
        &self.0
    }

    pub fn name(&self) -> String {
        self.dir().file_name().map_or_else(
            || "Local profile".to_owned(),
            |name| name.to_string_lossy().into_owned(),
        )
    }

    fn lock_file(&self, name: &str) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(self.dir().join(name))
    }

    pub fn lifecycle_lock(&self) -> io::Result<File> {
        let file = File::open(self.dir())?;
        file.lock()?;
        Ok(file)
    }

    pub(crate) fn claim(&self) -> io::Result<Option<File>> {
        let file = self.lock_file("service.lock")?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(err)) => Err(err),
        }
    }

    pub(super) fn local_port(&self) -> Result<Option<u16>> {
        match fs::read_to_string(self.dir().join("port")) {
            Ok(value) => Ok(Some(value.parse()?)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) fn vault_key(&self, initialized: bool) -> Result<PathBuf> {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or("Set HOME to an absolute path or provide RUNTAP_VAULT_KEY_FILE.")?;
        let root = home.join(".runtap-keys");
        match fs::read_to_string(self.dir().join("vault-id")) {
            Ok(id) => {
                if id.len() != 32 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
                    return Err("Invalid vault ID. Restore the original profile.".into());
                }
                let keys = Self::open_existing(Some(root))
                    .map_err(|_| "Restore the private ~/.runtap-keys directory with mode 0700.")?;
                return Ok(keys.dir().join(id));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        if initialized {
            return Err(
                "Restore the profile's vault-id or set RUNTAP_VAULT_KEY_FILE to the original key."
                    .into(),
            );
        }
        let keys = Self::open(Some(root))?;
        let mut random = zeroize::Zeroizing::new([0u8; 48]);
        getrandom::fill(&mut *random).map_err(|_| "Could not generate the local account key")?;
        let id = hex::encode(&random[..16]);
        let key = zeroize::Zeroizing::new(hex::encode(&random[16..]));
        let path = keys.dir().join(&id);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        file.write_all(key.as_bytes())?;
        file.sync_all()?;
        File::open(keys.dir())?.sync_all()?;
        self.write_durable("vault-id", id.as_bytes())?;
        Ok(path)
    }

    pub(crate) fn read_mode(&self) -> Result<Option<(String, bool)>> {
        let marker = self.dir().join("instance-mode");
        let mut stores = STORES.into_iter().chain(["vault-id", "embedded.sqlite"]);
        if !marker.try_exists()?
            && stores.all(|name| matches!(self.dir().join(name).try_exists(), Ok(false)))
        {
            return Ok(None);
        }
        let bytes = fs::read(&marker).map_err(|_| INVALID_PROFILE)?;
        let value = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|value| value.strip_prefix(PROFILE_FORMAT))
            .ok_or(INVALID_PROFILE)?;
        let pending = value.strip_prefix(INITIALIZING);
        let mode = pending.unwrap_or(value);
        if mode != "local" && super::hosted_authority(mode).is_err() {
            return Err(INVALID_PROFILE.into());
        }
        let mut required = pending.is_none();
        for name in STORES.into_iter().rev() {
            let metadata = self.dir().join(name).symlink_metadata();
            match metadata {
                Err(error) if !required && error.kind() == io::ErrorKind::NotFound => continue,
                Ok(info) if name == "apps" && info.is_dir() => {}
                Ok(info)
                    if name != "apps"
                        && info.is_file()
                        && (pending.is_some() || info.len() > 0) => {}
                _ => return Err(INVALID_PROFILE.into()),
            }
            required = true;
        }
        Ok(Some((mode.to_owned(), pending.is_none())))
    }

    pub fn local_restore_hold(&self) -> Result<bool> {
        match self.dir().join("restore-hold").symlink_metadata() {
            Ok(meta) if meta.is_file() && meta.len() == 0 => Ok(true),
            Ok(_) => Err("Invalid restore marker. Check the profile before resuming.".into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    pub fn set_local_restore_hold(&self, hold: bool) -> Result<()> {
        let _lease = self
            .claim()?
            .ok_or("Stop this profile before reviewing a restore.")?;
        self.check_local_restore()?;
        let held = self.local_restore_hold()?;
        if hold {
            self.write_durable("restore-hold", b"")?;
        } else {
            if !held {
                return Err("No restored work is on hold.".into());
            }
            fs::remove_file(self.dir().join("restore-hold"))?;
            File::open(self.dir())?.sync_all()?;
        }
        Ok(())
    }

    fn check_local_restore(&self) -> Result<()> {
        if !self.inspect(None, true)? {
            return Err("Restore a complete local profile before reviewing its work.".into());
        }
        Ok(())
    }

    pub fn check_mode(&self, origin: Option<&str>) -> Result<bool> {
        self.inspect(origin, false)
    }

    pub fn check_deployment(&self, origin: &str, retry_install: bool) -> Result<()> {
        super::hosted_authority(origin)?;
        if !self.inspect(Some(origin), true)? && !retry_install {
            return Err("No initialized Runtap profile. Check the data directory or restore a complete backup.".into());
        }
        Ok(())
    }

    fn inspect(&self, origin: Option<&str>, require_complete: bool) -> Result<bool> {
        let Some((recorded, ready)) = self.read_mode()? else {
            return Ok(false);
        };
        if recorded != origin.unwrap_or("local") {
            return Err("This profile belongs to a different instance mode or HTTPS origin".into());
        }
        if ready {
            self.check_contents(origin.is_none(), require_complete)?;
        }
        Ok(ready)
    }

    fn inspection(&self) -> Result<Inspection> {
        let lifecycle = self.lifecycle_lock()?;
        let lease = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.dir().join("service.lock"))?;
        let offline = match lease.try_lock_shared() {
            Ok(()) => Some(lease),
            Err(TryLockError::WouldBlock) => None,
            Err(TryLockError::Error(err)) => return Err(err.into()),
        };
        Ok(Inspection::Probe {
            _lifecycle: lifecycle,
            offline,
        })
    }

    fn read_database(path: &Path) -> Result<rusqlite::Connection> {
        use rusqlite::{Connection, OpenFlags};
        Ok(Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?)
    }

    fn check_contents(&self, local: bool, require_complete: bool) -> Result<()> {
        let inspection = if !require_complete {
            None
        } else if local {
            Some(Inspection::Exclusive)
        } else {
            Some(self.inspection()?)
        };
        let host = self.dir().join("host.sqlite");
        let db = match &inspection {
            Some(view) => view.read(&host)?,
            None => Self::read_database(&host)?,
        };
        let key = super::configured_key(local.then_some(self), true)?;
        let sealed =
            crate::access::VaultKey::verify(&db, key.as_ref()).map_err(super::vault_error)?;
        if local && !sealed {
            return Err(INVALID_PROFILE.into());
        }
        if let Some(view) = &inspection {
            check_store(
                &db,
                &[
                    ("hosted_users", "id,operator,revoked_at"),
                    ("instance_identity", "id,name,icon,icon_version"),
                    ("group_members", "group_id,subject"),
                    ("apps", "app,owner"),
                    ("remote_connectors", "app,url"),
                    (
                        "provider_accounts",
                        "id,owner,provider,label,nonce,ciphertext",
                    ),
                    ("native_oauth_accounts", "account"),
                    (
                        "provider_oauth_grants",
                        "account,provider,resources,nonce,ciphertext",
                    ),
                    (
                        "account_links",
                        "app,slot,subject,account,oauth_grant,oauth_origin",
                    ),
                    ("agent_grants", "id,subject,expires_at"),
                    ("oauth_clients", "id,owner,registration"),
                    ("oauth_registrations", "id,name,redirects,pending_at"),
                    ("oauth_grant_sessions", "grant_id,client_id,refresh_hash"),
                ],
            )?;
            db.prepare("SELECT app,subject,editor,group_id,source FROM app_permissions")?;
            db.prepare("SELECT subject,expires_at FROM eligible_invites")?;
            db.prepare(
                "SELECT id,label,operator,administrator,active,revoked FROM member_directory",
            )?;
            crate::access::Accounts::check_provider_registry(&db)?;
            let jobs = view.jobs(self)?;
            check_store(
                &jobs,
                &[
                    ("scheduled_jobs", "id,generation"),
                    ("recurring_schedules", "id,app_id,version,next_due"),
                    ("authored_workflow_runs", "job,scope,dispatch"),
                    ("authored_workflow_checkpoints", "job,ordinal,receipt"),
                ],
            )?;
            check_store(
                &view.read(&self.dir().join("activity.sqlite"))?,
                &[
                    (
                        "tool_runs",
                        "id,app,tool,source,started_at,duration_ms,outcome",
                    ),
                    ("run_traces", "run,caller,detail"),
                ],
            )?;
            check_store(
                &view.read(&self.dir().join("events.sqlite"))?,
                &[
                    ("event_subscriptions", "id,grant_id,next_attempt"),
                    ("event_subscription_cursors", "subscription,app,position"),
                ],
            )?;
        }
        self.check_apps(&db, inspection.as_ref())
    }

    pub fn check_app_stores(&self) -> Result<()> {
        let view = self.inspection()?;
        let db = view.read(&self.dir().join("host.sqlite"))?;
        self.check_apps(&db, Some(&view))
    }

    fn check_apps(&self, db: &rusqlite::Connection, inspection: Option<&Inspection>) -> Result<()> {
        let apps = self.dir().join("apps");
        let ids = db
            .prepare("SELECT app FROM apps WHERE app NOT IN (SELECT app FROM remote_connectors)")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for id in ids {
            if !crate::apps::valid_app_id(&id) {
                return Err(INVALID_PROFILE.into());
            }
            let file = apps.join(format!("{id}.sqlite3"));
            let check = || -> Result<()> {
                if !file.symlink_metadata().is_ok_and(|info| info.is_file()) {
                    return Err(
                        "An installed app database is missing. Restore a complete profile backup."
                            .into(),
                    );
                }
                if let Some(view) = inspection {
                    let db = view.read(&file).map_err(|error| {
                        format!("Cannot read the app database for {id}: {error}")
                    })?;
                    let pending = crate::apps::verify_store(&db, &id).map_err(|_| {
                        format!("The app database for {id} is incomplete. Restore a complete profile backup.")
                    })?;
                    if let Some(old) = pending {
                        let jobs = view.jobs(self)?;
                        crate::jobs::JobStore::check_page_schedules(&jobs, &id, &old)?;
                    }
                }
                Ok(())
            };
            if let Err(error) = check()
                && db
                    .prepare("SELECT 1 FROM apps WHERE app=?1")?
                    .exists([&id])?
            {
                return Err(error);
            }
        }
        Ok(())
    }

    pub(super) fn bind_mode(&self, origin: Option<&str>) -> Result<Option<String>> {
        if origin.is_none() && self.local_restore_hold()? {
            self.check_local_restore()?;
            return Ok(None);
        }
        if self.check_mode(origin)? {
            return Ok(None);
        }
        let mode = origin.unwrap_or("local");
        self.write_durable(
            "instance-mode",
            format!("{PROFILE_FORMAT}{INITIALIZING}{mode}").as_bytes(),
        )?;
        Ok(Some(format!("{PROFILE_FORMAT}{mode}")))
    }

    pub(crate) fn write_durable(&self, name: &str, data: &[u8]) -> io::Result<()> {
        let stage = self.dir().join(format!(".{name}.tmp"));
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&stage)?;
        file.write_all(data)?;
        file.sync_all()?;
        fs::rename(stage, self.dir().join(name))?;
        File::open(self.dir())?.sync_all()
    }

    pub fn write_cli_credentials(&self, data: &[u8]) -> io::Result<()> {
        self.write_durable("cli-credentials.json", data)
    }

    pub fn credential_lock(&self) -> io::Result<File> {
        let file = self.lock_file("cli-credentials.lock")?;
        file.lock()?;
        Ok(file)
    }

    pub fn hosted_origin(&self) -> Result<String> {
        let origin = self
            .read_mode()?
            .filter(|(mode, ready)| *ready && mode.starts_with("https://"))
            .map(|(mode, _)| mode)
            .ok_or("Start the self-hosted service before issuing an operator invitation")?;
        if env::var_os("RUNTAP_VAULT_KEY_FILE").is_none() && self.is_active()? {
            let db = Self::read_database(&self.dir().join("host.sqlite"))?;
            crate::access::VaultKey::configured(&db).map_err(super::vault_error)?;
            self.check_apps(&db, None)?;
        } else {
            self.check_contents(false, false)?;
        }
        Ok(origin)
    }

    pub fn is_active(&self) -> io::Result<bool> {
        match self.lock_file("service.lock")?.try_lock_shared() {
            Ok(()) => Ok(false),
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(err)) => Err(err),
        }
    }

    pub(crate) fn clear_registration(&self) -> io::Result<()> {
        match fs::remove_file(self.dir().join("service.json")) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    pub fn connection(&self) -> Result<Option<Connection>> {
        if !self.is_active()? {
            return Ok(None);
        }
        match fs::read(self.dir().join("service.json")) {
            Ok(data) => serde_json::from_slice::<Connection>(&data)
                .map(|connection| Some(connection.in_profile(self)))
                .map_err(Error::from),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    pub(crate) fn publish(&self, connection: &Connection) -> Result<Registration> {
        let stage = self.dir().join(".service.json.tmp");
        let target = self.dir().join("service.json");
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&stage)?;
        file.write_all(&serde_json::to_vec(connection)?)?;
        fs::rename(stage, &target)?;
        Ok(Registration(target))
    }
}

enum Inspection {
    Exclusive,
    Probe {
        _lifecycle: File,
        offline: Option<File>,
    },
}

impl Inspection {
    fn jobs(&self, profile: &Profile) -> Result<rusqlite::Connection> {
        let db = self.read(&profile.dir().join("jobs.sqlite"))?;
        crate::jobs::JobStore::check_queue(&db)?;
        Ok(db)
    }

    fn read(&self, path: &Path) -> Result<rusqlite::Connection> {
        use rusqlite::{Connection, ErrorCode, OpenFlags};
        let mut uri = url::Url::from_file_path(path).map_err(|_| INVALID_PROFILE)?;
        let wal = sidecar(path, "-wal");
        let mut delays = [1, 2, 4].into_iter();
        loop {
            let cold = !wal.try_exists()?;
            if cold
                && (matches!(self, Self::Probe { offline: None, .. })
                    || sidecar(path, "-journal").try_exists()?)
            {
                return Err(
                    "Cannot inspect the SQLite store safely. Stop the service and check again."
                        .into(),
                );
            }
            uri.set_query(Some(if cold {
                "immutable=1"
            } else {
                "readonly_shm=1"
            }));
            let db = Connection::open_with_flags(
                uri.as_str(),
                OpenFlags::SQLITE_OPEN_READ_ONLY
                    | OpenFlags::SQLITE_OPEN_URI
                    | OpenFlags::SQLITE_OPEN_NOFOLLOW,
            )?;
            db.pragma_update(None, "trusted_schema", false)?;
            let Err(error) = db.pragma_query_value(None, "schema_version", |_| Ok(())) else {
                return Ok(db);
            };
            let code = error.sqlite_error_code();
            if matches!(code, Some(ErrorCode::CannotOpen | ErrorCode::ReadOnly))
                && let Some(delay) = delays.next()
            {
                drop(db);
                std::thread::sleep(std::time::Duration::from_millis(delay));
            } else {
                return Err(error.into());
            }
        }
    }
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    name.into()
}

fn check_store(db: &rusqlite::Connection, tables: &[(&str, &str)]) -> Result<()> {
    for &(table, columns) in tables {
        if !db.table_exists(None, table)? {
            return Err(INVALID_PROFILE.into());
        }
        db.prepare(&format!("SELECT {columns} FROM {table} LIMIT 1"))?
            .exists([])?;
    }
    Ok(())
}

fn profile_path(path: Option<PathBuf>) -> Result<PathBuf> {
    path.or_else(|| env::var_os("RUNTAP_PROFILE").map(PathBuf::from))
        .or_else(|| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|home| home.is_absolute())
                .map(|home| home.join(".runtap"))
        })
        .ok_or_else(|| "Pass --profile or set RUNTAP_PROFILE".into())
}

pub(crate) struct Registration(PathBuf);

impl Drop for Registration {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
