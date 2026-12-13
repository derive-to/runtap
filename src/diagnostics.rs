use std::{
    fs,
    os::unix::fs::MetadataExt,
    time::{Duration, Instant},
};

use rusqlite::{Connection, OpenFlags, limits::Limit};
use serde::Serialize;

use crate::{
    activity::{
        operator::{RESULT_LIMIT, Search, instance_trace, search_instance, valid_run_reference},
        retained,
    },
    service::{Error, Profile, Result},
};

const QUERY_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_ROW_BYTES: i32 = 256 * 1024;

pub struct Diagnostics(Connection);

impl Diagnostics {
    pub fn open(profile: &Profile) -> Result<Self> {
        let directory = profile.dir().metadata()?;
        let owner = unsafe { libc::geteuid() };
        if !directory.is_dir() || directory.uid() != owner {
            return Err("Diagnostics requires a profile owned by the current OS user.".into());
        }
        profile.open_storage()?;
        let path = profile.dir().join("activity.sqlite");
        if crate::storage::for_path(&path).is_none() {
            let store = fs::symlink_metadata(&path).map_err(|error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    "No Activity store. Start Runtap once with this profile.".into()
                } else {
                    Box::<dyn std::error::Error + Send + Sync>::from(error)
                }
            })?;
            if !store.is_file() || store.uid() != owner {
                return Err(
                    "The Activity store must be a regular file owned by the profile user.".into(),
                );
            }
        }
        let db = crate::storage::open(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(activity_error)?;
        db.busy_timeout(QUERY_TIMEOUT).map_err(activity_error)?;
        db.pragma_update(None, "trusted_schema", false)
            .map_err(activity_error)?;
        db.set_limit(Limit::SQLITE_LIMIT_LENGTH, MAX_ROW_BYTES)
            .map_err(activity_error)?;
        Ok(Self(db))
    }

    pub fn health(&mut self) -> Result<impl Serialize> {
        self.read(|db| search_instance(db, None, Search::default(), 1))?;
        Ok(serde_json::json!({ "status": "ok" }))
    }

    pub fn traces(
        &mut self,
        app: Option<String>,
        reference: Option<String>,
        hours: u16,
        limit: u32,
    ) -> Result<impl Serialize> {
        let search = Search::for_profile(app, reference, hours);
        if !search.valid() || !(1..=RESULT_LIMIT).contains(&limit) {
            return Err(
                "Use a valid app ID or trace reference, 1 to 168 hours, and a limit of 1 to 100 traces.".into(),
            );
        }
        self.read(|db| search_instance(db, None, search, limit))
    }

    pub fn trace(&mut self, reference: &str) -> Result<impl Serialize> {
        if !valid_run_reference(reference) {
            return Err("Use the full 64-character run reference from Activity.".into());
        }
        self.read(|db| instance_trace(db, reference, None))?
            .ok_or_else(|| "Trace not found.".into())
    }

    pub fn requests(
        &mut self,
        reference: Option<String>,
        hours: u16,
        limit: u32,
    ) -> Result<impl Serialize> {
        self.retained(retained::Signal::Requests, reference, hours, limit)
    }

    pub fn logs(
        &mut self,
        reference: Option<String>,
        hours: u16,
        limit: u32,
    ) -> Result<impl Serialize> {
        self.retained(retained::Signal::Logs, reference, hours, limit)
    }

    fn retained(
        &mut self,
        signal: retained::Signal,
        reference: Option<String>,
        hours: u16,
        limit: u32,
    ) -> Result<retained::Report> {
        let filters = retained::Search::new(reference, hours, limit);
        if !filters.valid() {
            return Err(
                "Use an exact 32-character trace ID, a range of 1 to 168 hours, and a limit of 1 to 100."
                    .into(),
            );
        }
        self.read(|db| retained::query(db, signal, filters))
    }

    fn read<T>(&mut self, query: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T> {
        let deadline = Instant::now() + QUERY_TIMEOUT;
        self.0
            .progress_handler(1000, Some(move || Instant::now() >= deadline))
            .map_err(activity_error)?;
        let result = query(&self.0);
        self.0
            .progress_handler(0, None::<fn() -> bool>)
            .map_err(activity_error)?;
        result.map_err(activity_error)
    }
}

fn activity_error(error: rusqlite::Error) -> Error {
    match error.sqlite_error() {
        Some(error) => format!(
            "Could not read the Activity store (SQLite {}).",
            error.extended_code
        )
        .into(),
        None => "Could not read the Activity store.".into(),
    }
}
