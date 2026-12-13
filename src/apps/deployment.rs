use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    access::{Accounts, Principal},
    jobs::{DeploymentImpact, DeploymentKind, JobStore},
};

use super::{
    AppStore, Build, Editor, MigrationPlan, Result, SourceFile, StoreError, Version, manifest,
    migration_progress, publish, require_active, sql, stage_activation,
};

#[derive(Serialize, Deserialize)]
pub(crate) struct DeploymentBase {
    pub source: Option<String>,
    pub staged: bool,
    pub active: Option<String>,
}

pub(super) fn set_source(tx: &Connection, revision: &str) -> Result<()> {
    tx.execute(
        "UPDATE __runtap_app SET source_revision=?1 WHERE id=1",
        [revision],
    )?;
    tx.execute(
        "DELETE FROM __runtap_sources WHERE digest IN (SELECT s.digest FROM __runtap_sources AS s
       WHERE NOT EXISTS (SELECT 1 FROM __runtap_app WHERE source_revision=s.digest)
         AND NOT EXISTS (SELECT 1 FROM __runtap_builds WHERE revision=s.digest)
         AND NOT EXISTS (SELECT 1 FROM __runtap_copy_origin WHERE revision=s.digest)
         ORDER BY s.rowid DESC LIMIT -1 OFFSET 2)",
        [],
    )?;
    Ok(())
}

impl DeploymentBase {
    pub(super) fn read(db: &Connection) -> Result<Self> {
        Ok(db.query_row(
            "SELECT source_revision,active_digest FROM __runtap_app WHERE id=1",
            [],
            |row| {
                Ok(Self {
                    source: row.get(0)?,
                    staged: false,
                    active: row.get(1)?,
                })
            },
        )?)
    }

    fn verify(&self, tx: &Connection) -> Result<()> {
        let current = Self::read(tx)?;
        if self.source != current.source {
            return Err(StoreError::StaleSource);
        }
        if self.active != current.active {
            return Err(StoreError::StaleVersion);
        }
        Ok(())
    }
}

#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum Activation {
    Active(Version),
    Unchanged(Version),
    Review { review: Box<ActivationReview> },
}

#[derive(Serialize)]
pub(crate) struct ActivationReview {
    #[serde(skip_serializing_if = "Option::is_none")]
    token: Option<String>,
    version: Version,
    changes: Vec<CapabilityChange>,
    affected: DeploymentImpact,
    resumes: DeploymentImpact,
    migrations: Vec<String>,
    continues_schedules: bool,
}

#[derive(Serialize)]
struct CapabilityChange {
    kind: &'static str,
    name: String,
    action: &'static str,
    before: Option<String>,
    after: Option<String>,
    previous: Option<Value>,
    proposed: Option<Value>,
}

#[derive(Serialize, Deserialize)]
struct StoredReview {
    base: DeploymentBase,
    digest: String,
    affected: String,
    resumes: String,
    kind: DeploymentKind,
}

fn pending_migrations(db: &Connection, manifest: &Value) -> Result<Vec<String>> {
    let mut plan = MigrationPlan::deserialize(manifest)?;
    let (applied, _) = migration_progress(db, &plan.migrations)?;
    Ok(plan.migrations.split_off(applied))
}

impl AppStore {
    pub fn activate_initial(&self, id: &str, digest: &str) -> Result<Version> {
        self.activate_new(id, digest, self.deployment_base(id)?, None)
    }

    pub(super) fn activate_new(
        &self,
        id: &str,
        digest: &str,
        base: DeploymentBase,
        editor: Option<Editor>,
    ) -> Result<Version> {
        if base.active.is_some() {
            return Err(StoreError::AlreadyExists);
        }
        match self.review_activation(id, digest, base, "", None, editor)? {
            Activation::Active(version) | Activation::Unchanged(version) => Ok(version),
            Activation::Review { .. } => Err(StoreError::StaleVersion),
        }
    }

    pub(crate) fn deployment_base(&self, id: &str) -> Result<DeploymentBase> {
        DeploymentBase::read(&self.app(id)?)
    }

    pub(crate) fn pin_versions<T>(
        &self,
        targets: impl IntoIterator<Item = (String, String)>,
        enqueue: impl FnOnce() -> T,
    ) -> Result<T> {
        self.with_version_locks(targets, require_active, enqueue)
    }

    pub(crate) fn pin_recurring_versions<T>(
        &self,
        targets: impl IntoIterator<Item = (String, String)>,
        enqueue: impl FnOnce() -> T,
    ) -> Result<T> {
        self.with_version_locks(targets, Self::require_active_manifest, enqueue)
    }

    fn with_version_locks<T>(
        &self,
        targets: impl IntoIterator<Item = (String, String)>,
        check: fn(&Connection, &str) -> Result<()>,
        enqueue: impl FnOnce() -> T,
    ) -> Result<T> {
        let mut ordered = BTreeMap::new();
        for (app, version) in targets {
            if ordered
                .insert(app, version.clone())
                .is_some_and(|earlier| earlier != version)
            {
                return Err(StoreError::StaleVersion);
            }
        }
        let mut connections = ordered
            .keys()
            .map(|app| self.app(app))
            .collect::<Result<Vec<_>>>()?;
        let _locks = connections
            .iter_mut()
            .zip(ordered.values())
            .map(|(db, version)| {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                check(&tx, version)?;
                Ok(tx)
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(enqueue())
    }

    pub(super) fn require_active_manifest(db: &Connection, version: &str) -> Result<()> {
        let current = Self::read_active_manifest::<crate::runner::Manifest>(db, None)?;
        if current.is_none_or(|(active, _, _)| active != version) {
            return Err(StoreError::StaleVersion);
        }
        Ok(())
    }

    pub(crate) fn with_active_version<T>(
        &self,
        id: &str,
        run: impl FnOnce(Option<&str>) -> T,
    ) -> Result<T> {
        let mut db = self.app(id)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let base = DeploymentBase::read(&tx)?;
        Ok(run(base.active.as_deref()))
    }

    pub(super) fn review_activation(
        &self,
        id: &str,
        digest: &str,
        base: DeploymentBase,
        actor: &str,
        jobs: Option<&JobStore>,
        editor: Option<Editor>,
    ) -> Result<Activation> {
        let mut db = self.app(id)?;
        let gate = sql::Gate::install(&mut db)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        base.verify(&tx)?;
        let (version, manifest) = candidate(&tx, digest)?;
        let Some(active) = base.active.clone() else {
            let version = activate(&tx, &gate, digest)?;
            publish(editor, id, || Ok(tx.commit()?))?;
            return Ok(Activation::Active(version));
        };
        if active == digest {
            if base.staged && base.source.as_ref() != Some(&version.source_revision) {
                set_source(&tx, &version.source_revision)?;
            }
            return publish(editor, id, || {
                tx.commit()?;
                Ok(Activation::Unchanged(version))
            });
        }
        let automated = editor.as_ref().is_some_and(|e| e.publication.is_some());
        let (_, before) = candidate(&tx, &active)?;
        let changes = capability_changes(&before, &manifest);
        let migrations = pending_migrations(&tx, &manifest)?;
        let kind = DeploymentKind::for_review(migrations.len(), false);
        publish(editor, id, || {
            with_impact(jobs, id, &active, digest, kind, |affected, resumes| {
                let outcome = if changes.is_empty()
                    && migrations.is_empty()
                    && !affected.has_work()
                    && !resumes.has_work()
                {
                    Activation::Active(activate(&tx, &gate, digest)?)
                } else {
                    let continues_schedules =
                        affected.schedules.count > 0 && stored_page_update(&tx, &active, digest)?;
                    let token = if automated {
                        None
                    } else {
                        let mut nonce = [0; 24];
                        getrandom::fill(&mut nonce).map_err(std::io::Error::other)?;
                        let token = hex::encode(nonce);
                        let record = StoredReview {
                            base,
                            digest: digest.to_owned(),
                            kind: DeploymentKind::for_review(migrations.len(), continues_schedules),
                            affected: affected.fingerprint.clone(),
                            resumes: resumes.fingerprint.clone(),
                        };
                        tx.execute(
                            "INSERT INTO __runtap_activation_review(id,token,actor,review)
                             VALUES (1,?1,?2,?3) ON CONFLICT(id) DO UPDATE SET
                             token=excluded.token,actor=excluded.actor,review=excluded.review",
                            params![token, actor, serde_json::to_string(&record)?],
                        )?;
                        Some(token)
                    };
                    Activation::Review {
                        review: Box::new(ActivationReview {
                            token,
                            version,
                            changes,
                            affected,
                            resumes,
                            migrations,
                            continues_schedules,
                        }),
                    }
                };
                tx.commit()?;
                Ok(outcome)
            })
        })
    }

    pub(super) fn approve_activation(
        &self,
        id: &str,
        token: &str,
        actor: &str,
        jobs: Option<&JobStore>,
        editor: Option<Editor>,
    ) -> Result<Version> {
        if token.len() != 48 {
            return Err(StoreError::StaleReview);
        }
        let mut db = self.app(id)?;
        let gate = sql::Gate::install(&mut db)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record: String = tx
            .query_row(
                "SELECT review FROM __runtap_activation_review WHERE id=1 AND token=?1 AND actor=?2",
                params![token, actor],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(StoreError::StaleReview)?;
        let review: StoredReview = serde_json::from_str(&record)?;
        if review.base.active.is_none() {
            return Err(StoreError::StaleReview);
        }
        let continuing = review.kind == DeploymentKind::PageUpdate;
        let version = review.commit(id, tx, &gate, jobs, editor)?;
        if continuing {
            clear_predecessor(&db, &version.digest);
        }
        Ok(version)
    }

    pub(crate) fn preview_update(
        &self,
        id: &str,
        revision: &str,
        build: &Build,
        files: &BTreeMap<String, String>,
        jobs: &JobStore,
    ) -> Result<ReviewedUpdate> {
        let version = build.authored_version()?;
        let mut db = self.app(id)?;
        let tx = db.transaction()?;
        let base = DeploymentBase::read(&tx)?;
        if base.source.as_deref() != Some(revision) {
            return Err(StoreError::StaleSource);
        }
        let active = base.active.as_deref().unwrap_or_default();
        let before = match &base.active {
            Some(active) => candidate(&tx, active)?.1,
            None => Value::Null,
        };
        let changes = capability_changes(&before, &build.manifest);
        let migrations = pending_migrations(&tx, &build.manifest)?;
        let mut removed = tx
            .prepare("SELECT DISTINCT path FROM __runtap_files WHERE revision=?1 OR revision=(SELECT revision FROM __runtap_builds WHERE digest=?2) ORDER BY path")?
            .query_map([revision,active], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        removed.retain(|path| !files.contains_key(path));
        let (affected, resumes) = if active == version.digest {
            Default::default()
        } else {
            with_impact(
                Some(jobs),
                id,
                active,
                &version.digest,
                DeploymentKind::for_review(migrations.len(), false),
                |a, b| Ok((a, b)),
            )?
        };
        let continues_schedules = affected.schedules.count > 0
            && page_update(
                &tx,
                active,
                build,
                files
                    .iter()
                    .map(|(path, text)| (path.as_str(), text.as_bytes())),
            )?;
        Ok(ReviewedUpdate {
            base,
            removed,
            activation: ActivationReview {
                token: None,
                version,
                changes,
                affected,
                resumes,
                migrations,
                continues_schedules,
            },
        })
    }
}

impl Build {
    fn authored_version(&self) -> Result<Version> {
        Ok(Version {
            digest: super::build_digest(
                &self.source_revision,
                &self.runtime,
                &self.artifact,
                &self.validated_manifest()?,
                None,
            ),
            source_revision: self.source_revision.clone(),
            runtime: self.runtime.clone(),
            git_commit: None,
        })
    }

    pub(crate) fn initial_review(&self) -> Result<ActivationReview> {
        Ok(ActivationReview {
            token: None,
            version: self.authored_version()?,
            changes: capability_changes(&Value::Null, &self.manifest),
            affected: DeploymentImpact::default(),
            resumes: DeploymentImpact::default(),
            continues_schedules: false,
            migrations: MigrationPlan::deserialize(&self.manifest)?.migrations,
        })
    }
}

#[derive(Serialize)]
pub(crate) struct ReviewedUpdate {
    #[serde(flatten)]
    base: DeploymentBase,
    activation: ActivationReview,
    removed: Vec<String>,
}

impl ReviewedUpdate {
    pub(crate) fn apply(
        self,
        apps: &AppStore,
        id: &str,
        build: Build,
        files: &[SourceFile],
        jobs: &JobStore,
        (accounts, actor): (&Accounts, &Principal),
    ) -> Result<(Version, bool)> {
        let mut db = apps.app(id)?;
        let gate = sql::Gate::install(&mut db)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if super::source_digest(files, None)? != build.source_revision {
            return Err(StoreError::StaleSource);
        }
        super::insert_source(&tx, &build.source_revision, files, None)?;
        let version = build.insert(&tx, &build.validated_manifest()?, None)?;
        if version != self.activation.version {
            return Err(StoreError::StaleVersion);
        }
        let changed = self.base.active.as_deref() != Some(&version.digest);
        let review = StoredReview {
            base: self.base,
            digest: version.digest,
            kind: DeploymentKind::for_review(
                self.activation.migrations.len(),
                self.activation.continues_schedules,
            ),
            affected: self.activation.affected.fingerprint,
            resumes: self.activation.resumes.fingerprint,
        };
        let continuing = review.kind == DeploymentKind::PageUpdate;
        let version = review.commit(
            id,
            tx,
            &gate,
            Some(jobs),
            Some(Editor {
                accounts,
                actor,
                publication: None,
            }),
        )?;
        if continuing {
            clear_predecessor(&db, &version.digest);
        }
        Ok((version, changed))
    }
}

fn clear_predecessor(db: &Connection, active: &str) {
    if let Err(error) = db.execute(
        "UPDATE __runtap_app SET schedule_predecessor=NULL WHERE active_digest=?1",
        [active],
    ) {
        eprintln!("Schedule update committed. Cleanup will retry on restart: {error}");
    }
}

impl AppStore {
    pub(crate) fn recover_page_updates(&self, jobs: &JobStore) -> Result<()> {
        for id in self.database_ids()? {
            if let Err(error) = self.recover_page_update(&id, jobs) {
                eprintln!("Cannot reconcile schedules for {id}: {error}");
            }
        }
        Ok(())
    }

    fn recover_page_update(&self, id: &str, jobs: &JobStore) -> Result<()> {
        let db = self.app(id)?;
        if let Some((old, active)) = pending_page_update(&db)? {
            jobs.recover_page_schedules(id, &old, &active)
                .map_err(|error| StoreError::Io(std::io::Error::other(error)))?;
            clear_predecessor(&db, &active);
        }
        Ok(())
    }
}

pub(crate) fn verify_store(db: &Connection, id: &str) -> Result<Option<String>> {
    let tx = db.unchecked_transaction()?;
    if !tx.table_exists(None, "__runtap_app")? {
        return Err(StoreError::NotFound("app"));
    }
    let summary = AppStore::read_summary(&tx, id)?;
    if let Some(revision) = summary.source_revision {
        super::require_source(&tx, &revision)?;
    }
    if let Some((old, _)) = pending_page_update(&tx)? {
        return Ok(Some(old));
    }
    if let Some(active) = DeploymentBase::read(&tx)?.active {
        super::read_verified_build(&tx, &active)?;
    }
    Ok(None)
}

fn pending_page_update(db: &Connection) -> Result<Option<(String, String)>> {
    let pending = db.query_row(
        "SELECT schedule_predecessor,active_digest FROM __runtap_app WHERE schedule_predecessor IS NOT NULL",
        [],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
    ).optional()?;
    if let Some((old, active)) = &pending
        && (old == active || !stored_page_update(db, old, active)?)
    {
        return Err(StoreError::StaleReview);
    }
    Ok(pending)
}

impl StoredReview {
    fn commit(
        self,
        id: &str,
        tx: rusqlite::Transaction<'_>,
        gate: &sql::Gate,
        jobs: Option<&JobStore>,
        editor: Option<Editor<'_>>,
    ) -> Result<Version> {
        self.base.verify(&tx)?;
        let active = self.base.active.as_deref().unwrap_or_default();
        if active == self.digest {
            let version = candidate(&tx, active)?.0;
            if self.base.source.as_deref() != Some(&version.source_revision) {
                set_source(&tx, &version.source_revision)?;
            }
            return publish(editor, id, || {
                tx.commit()?;
                Ok(version)
            });
        }
        if self.kind == DeploymentKind::PageUpdate
            && !stored_page_update(&tx, active, &self.digest)?
        {
            return Err(StoreError::StaleReview);
        }
        let version = activate(&tx, gate, &self.digest)?;
        if self.kind == DeploymentKind::PageUpdate {
            tx.execute(
                "UPDATE __runtap_app SET schedule_predecessor=?1 WHERE id=1",
                [active],
            )?;
        }
        publish(editor, id, || {
            with_impact(
                jobs,
                id,
                active,
                &self.digest,
                self.kind,
                |affected, resumes| {
                    if affected.fingerprint != self.affected || resumes.fingerprint != self.resumes
                    {
                        return Err(StoreError::StaleReview);
                    }
                    tx.commit()?;
                    Ok(version)
                },
            )
        })
    }
}

fn activate(tx: &Connection, gate: &sql::Gate, digest: &str) -> Result<Version> {
    let version = stage_activation(tx, gate, digest)?;
    tx.execute("DELETE FROM __runtap_activation_review WHERE id=1", [])?;
    Ok(version)
}

fn candidate(db: &Connection, digest: &str) -> Result<(Version, Value)> {
    let (version, manifest): (Version, String) = db
        .query_row(
            "SELECT b.digest,b.revision,b.runtime,g.commit_id,b.manifest FROM __runtap_builds b
             LEFT JOIN __runtap_sources g ON g.digest=b.revision WHERE b.digest=?1",
            [digest],
            |row| Ok((Version::read(row, 0)?, row.get(4)?)),
        )
        .optional()?
        .ok_or(StoreError::NotFound("build"))?;
    Ok((version, serde_json::from_str(&manifest)?))
}

fn stored_page_update(db: &Connection, active: &str, digest: &str) -> Result<bool> {
    let build = super::read_build(db, digest)?;
    if build.authored_version()?.digest != digest {
        return Ok(false);
    }
    let files = super::read_source(db, &build.source_revision)?;
    page_update(
        db,
        active,
        &build,
        files.iter().map(|f| (f.path.as_str(), f.bytes.as_slice())),
    )
}

fn page_update<'a>(
    db: &Connection,
    active: &str,
    build: &Build,
    files: impl Iterator<Item = (&'a str, &'a [u8])>,
) -> Result<bool> {
    let prior = super::read_verified_build(db, active)?;
    if prior.runtime != build.runtime
        || prior.artifact != build.artifact
        || prior.manifest != build.validated_manifest()?
        || super::build_digest(
            &prior.source_revision,
            &prior.runtime,
            &prior.artifact,
            &prior.manifest,
            None,
        ) != active
    {
        return Ok(false);
    }
    let mut next = files.filter(|(path, _)| !is_page(path));
    for file in super::read_source(db, &prior.source_revision)? {
        if !is_page(&file.path)
            && !next
                .next()
                .is_some_and(|(path, bytes)| path == file.path && bytes == file.bytes)
        {
            return Ok(false);
        }
    }
    Ok(next.next().is_none())
}

fn is_page(path: &str) -> bool {
    path == super::page::ENTRY_FILE || path.starts_with("page-assets/")
}

fn with_impact<T>(
    jobs: Option<&JobStore>,
    app: &str,
    active: &str,
    candidate: &str,
    kind: DeploymentKind,
    decide: impl FnOnce(DeploymentImpact, DeploymentImpact) -> Result<T>,
) -> Result<T> {
    if let Some(jobs) = jobs {
        return jobs
            .with_deployment_impact(app, active, candidate, kind, decide)
            .map_err(|e| match e {
                crate::jobs::JobError::ScheduleConflict(reason) => {
                    StoreError::ScheduleConflict(reason)
                }
                other => StoreError::Io(std::io::Error::other(other)),
            })?;
    }
    decide(DeploymentImpact::default(), DeploymentImpact::default())
}

fn capabilities(manifest: &Value) -> BTreeMap<(&'static str, &str), Cow<'_, Value>> {
    let mut capabilities = BTreeMap::new();
    for (field, kind) in [
        ("accounts", "Account slot"),
        ("skills", "Skill"),
        ("events", "App event"),
        ("webhooks", "Managed webhook"),
        ("schedules", "App schedule"),
        ("workflows", "Workflow"),
    ] {
        if let Some(entries) = manifest[field].as_object() {
            capabilities.extend(
                entries
                    .iter()
                    .map(|(name, spec)| ((kind, name.as_str()), Cow::Borrowed(spec))),
            );
        }
    }
    if let Some(origins) = manifest["publicOrigins"].as_array() {
        for origin in origins.iter().filter_map(Value::as_str) {
            capabilities.insert(("HTTPS origin", origin), Cow::Owned(Value::Bool(true)));
        }
    }
    for tool in manifest::tools(manifest) {
        let input = tool.definition;
        capabilities.insert(
            ("Tool", tool.name),
            Cow::Owned(json!({
                "input": input["input"],
                "approval": input["approval"].as_bool().unwrap_or(false),
                "approvalPolicy": input["approvalPolicy"],
                "readOnly": tool.read_only(),
                "network": input["network"],
                "workflowControl": !tool.read_only() && input["network"].is_null()
                    && manifest["workflows"].as_object().is_some_and(|w| !w.is_empty()),
            })),
        );
    }
    capabilities
}

fn capability_changes(before: &Value, after: &Value) -> Vec<CapabilityChange> {
    let old_manifest = before;
    let new_manifest = after;
    let before = capabilities(before);
    let after = capabilities(after);
    let keys: BTreeSet<_> = before.keys().chain(after.keys()).collect();
    keys.into_iter()
        .filter_map(|key @ (kind, name)| {
            let old = before.get(key);
            let new = after.get(key);
            if old == new {
                return None;
            }
            let action = match (old, new) {
                (None, _) => "added",
                (_, None) => "removed",
                _ => "changed",
            };
            let details = |value: &Value, manifest: &Value| match *kind {
                "Account slot" => {
                    let mut description = format!(
                        "{} access at {}",
                        value["scope"].as_str().unwrap_or_default(),
                        value["origin"].as_str().unwrap_or_default()
                    );
                    if let Some(scopes) = value["oauth"]["scopes"].as_array() {
                        let scopes = scopes.iter().filter_map(Value::as_str).collect::<Vec<_>>();
                        if scopes.is_empty() {
                            description.push_str(" with default OAuth access");
                        } else {
                            description.push_str(" with OAuth scopes ");
                            description.push_str(&scopes.join(", "));
                        }
                    }
                    if let Some(authorization) = value["authorization"].as_str() {
                        if let Some(prefix) = authorization.strip_prefix("path:") {
                            description
                                .push_str(&format!(" with a URL path token (prefix {prefix})"));
                        } else {
                            description.push_str(&format!(" with {authorization} authorization"));
                        }
                    }
                    Some(description)
                }
                "Tool" => {
                    let call = if value["approvalPolicy"] == "input" {
                        "input-based approval"
                    } else if value["approval"] == true {
                        "approval required"
                    } else {
                        "direct call"
                    };
                    let mut details = if value["readOnly"] == true {
                        format!("read-only, {call}")
                    } else {
                        call.to_owned()
                    };
                    if let Some(network) = value["network"].as_object() {
                        let access = ["accounts", "publicOrigins"]
                            .iter()
                            .filter_map(|field| network.get(*field)?.as_array())
                            .flatten()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>();
                        details.push_str(", ");
                        if access.is_empty() {
                            details.push_str("local only");
                        } else {
                            details.push_str(&format!("access to {}", access.join(", ")));
                        }
                    } else if old.is_some()
                        && new.is_some()
                        && old.map(|v| &v["network"]) != new.map(|v| &v["network"])
                    {
                        let accounts = manifest["accounts"]
                            .as_object()
                            .into_iter()
                            .flat_map(|accounts| accounts.keys().map(String::as_str));
                        let origins = manifest["publicOrigins"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str);
                        let all = accounts.chain(origins).collect::<Vec<_>>();
                        if !all.is_empty() {
                            details.push_str(&format!(", full app access to {}", all.join(", ")));
                        } else {
                            details.push_str(", no network access");
                        }
                    }
                    if value["workflowControl"] == true {
                        details.push_str(", can start or stop workflows");
                    }
                    Some(details)
                }
                "Managed webhook" => Some(format!(
                    "{} registration with account slot {}",
                    if value.get("setup").is_some() {
                        "manual"
                    } else {
                        "provider"
                    },
                    value["account"].as_str().unwrap_or_default()
                )),
                _ => None,
            };
            Some(CapabilityChange {
                kind,
                name: (*name).to_owned(),
                action,
                before: old.and_then(|value| details(value, old_manifest)),
                after: new.and_then(|value| details(value, new_manifest)),
                previous: old.map(|v| v.as_ref().clone()),
                proposed: new.map(|v| v.as_ref().clone()),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::{Build, SourceFile};

    #[test]
    fn review_exposes_wider_network_access_even_when_app_permissions_are_unchanged() {
        let before = json!({"tools":[{"name":"lookup","input":true,"network":{"accounts":[],"publicOrigins":[]}}]});
        let mut after = before.clone();
        after["tools"][0]["network"]["accounts"] = json!(["work"]);
        let changes = capability_changes(&before, &after);
        assert_eq!(changes.len(), 1);
        assert_eq!(
            changes[0].before.as_deref(),
            Some("direct call, local only")
        );
        assert_eq!(
            changes[0].after.as_deref(),
            Some("direct call, access to work")
        );
        let mut scoped = after.clone();
        scoped["accounts"] = json!({"work":{},"private":{}});
        scoped["publicOrigins"] = json!(["https://status.example"]);
        let mut inherited = scoped.clone();
        inherited["tools"][0]
            .as_object_mut()
            .unwrap()
            .remove("network");
        let delta = capability_changes(&scoped, &inherited);
        assert_eq!(delta.len(), 1);
        assert_eq!(
            delta[0].after.as_deref(),
            Some("direct call, full app access to private, work, https://status.example")
        );
    }

    fn stage(apps: &AppStore, input: Value) -> Version {
        let bytes = serde_json::to_vec(&input).unwrap();
        let revision = apps
            .save_source(
                "notes",
                &[SourceFile {
                    path: "app.ts".into(),
                    bytes: bytes.clone(),
                }],
            )
            .unwrap();
        apps.stage_build(
            "notes",
            &Build {
                source_revision: revision,
                runtime: "test".into(),
                artifact: bytes,
                manifest: input,
            },
        )
        .unwrap()
    }

    #[test]
    fn preflight_rejects_broken_builds_and_impossible_schedule_updates() {
        let dir = tempfile::tempdir().unwrap();
        let apps = AppStore::open(dir.path()).unwrap();
        apps.create("notes").unwrap();
        let first = stage(&apps, json!({"migrations":[]}));
        apps.activate_initial("notes", &first.digest).unwrap();
        let db = apps.app("notes").unwrap();
        verify_store(&db, "notes").unwrap();
        db.execute(
            "UPDATE __runtap_app SET schedule_predecessor=active_digest",
            [],
        )
        .unwrap();
        let invalid_transition = verify_store(&db, "notes");
        db.execute_batch(
            "UPDATE __runtap_app SET schedule_predecessor=NULL;
            UPDATE __runtap_builds SET artifact=x'ffff';",
        )
        .unwrap();
        let invalid_artifact = verify_store(&db, "notes");
        assert!(
            invalid_transition.is_err() && invalid_artifact.is_err(),
            "self predecessor {invalid_transition:?}, corrupt build {invalid_artifact:?}"
        );
    }

    #[test]
    fn reviewed_page_changes_continue_recurring_work_but_not_queued_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let apps = AppStore::open(dir.path()).unwrap();
        let jobs = JobStore::open(dir.path().join("jobs.sqlite")).unwrap();
        apps.create("notes").unwrap();
        let page = |html: &str, script: &str, manifest: Value| {
            let revision = apps
                .save_source(
                    "notes",
                    &[
                        SourceFile {
                            path: "app.ts".into(),
                            bytes: script.as_bytes().into(),
                        },
                        SourceFile {
                            path: "page.html".into(),
                            bytes: html.as_bytes().into(),
                        },
                    ],
                )
                .unwrap();
            apps.stage_build(
                "notes",
                &Build {
                    source_revision: revision,
                    runtime: "test".into(),
                    artifact: b"same bytecode".to_vec(),
                    manifest,
                },
            )
            .unwrap()
        };
        let manifest = json!({"migrations":[]});
        let first = page("v1", "one", manifest.clone());
        apps.activate_initial("notes", &first.digest).unwrap();
        let target = crate::jobs::Schedule {
            app_id: "notes".into(),
            version: first.digest.clone(),
            tool: "read".into(),
            input: json!({}),
            due_at: 600,
            effect: crate::jobs::Effect::Local,
        };
        let live = jobs.create_recurring(target.clone(), 60, true, 0).unwrap();
        let waiting = jobs.schedule_waiting(target.clone(), 0).unwrap();
        let review = |v: &Version| {
            let base = apps.deployment_base("notes").unwrap();
            let Activation::Review { review } = apps
                .review_activation("notes", &v.digest, base, "editor", Some(&jobs), None)
                .unwrap()
            else {
                panic!("expected schedule review")
            };
            review
        };
        let approve = |r: &ActivationReview| {
            apps.approve_activation(
                "notes",
                r.token.as_deref().unwrap(),
                "editor",
                Some(&jobs),
                None,
            )
        };
        for changed in [
            page("v2", "other", manifest.clone()),
            page(
                "v2",
                "one",
                json!({"migrations":[],"publicOrigins":["https://example.org"]}),
            ),
        ] {
            assert_eq!(
                serde_json::to_value(&*review(&changed)).unwrap()["continues_schedules"],
                false
            );
        }
        let next = page("v2", "one", manifest);
        let pending = review(&next);
        assert_eq!(
            serde_json::to_value(&*pending).unwrap()["continues_schedules"],
            true
        );
        jobs.create_recurring(target, 120, false, 0).unwrap();
        assert!(matches!(approve(&pending), Err(StoreError::StaleReview)));
        assert_eq!(
            jobs.deployment_impact("notes", &first.digest)
                .unwrap()
                .schedules
                .count,
            2
        );
        approve(&review(&next)).unwrap();
        assert_eq!(apps.active("notes").unwrap(), Some(next.clone()));
        let rules = jobs.list_recurring("notes", 10).unwrap();
        assert_eq!(rules.len(), 2);
        assert!(rules.iter().all(|rule| rule.version == next.digest));
        let continued = rules.iter().find(|r| r.id == live.id).unwrap();
        assert!(continued.approval_required);
        assert_eq!(continued.next_due, live.next_due);
        assert_eq!(
            jobs.deployment_impact("notes", &first.digest)
                .unwrap()
                .jobs
                .sample[0]
                .id,
            waiting.id
        );

        let broken = Connection::open(dir.path().join("jobs.sqlite")).unwrap();
        broken.execute_batch("
            CREATE TABLE reject_pin(id TEXT REFERENCES recurring_schedules(id) DEFERRABLE INITIALLY DEFERRED);
            CREATE TRIGGER reject_move AFTER UPDATE OF version ON recurring_schedules BEGIN
                INSERT INTO reject_pin VALUES ('missing');
            END;
        ").unwrap();
        let change = page("v3", "one", json!({"migrations":[]}));
        let error = approve(&review(&change)).unwrap_err();
        assert!(
            matches!(error, StoreError::ScheduleConflict(message) if message.contains("Restore"))
        );
        assert_eq!(apps.active("notes").unwrap(), Some(change.clone()));
        assert!(
            jobs.list_recurring("notes", 10)
                .unwrap()
                .iter()
                .all(|rule| rule.version == next.digest)
        );
        let db = apps.app("notes").unwrap();
        assert_eq!(
            verify_store(&db, "notes").unwrap(),
            Some(next.digest.clone())
        );
        assert_eq!(
            pending_page_update(&db).unwrap(),
            Some((next.digest.clone(), change.digest.clone()))
        );
        drop(db);
        let newer = page("v4", "one", json!({"migrations":[]}));
        let base = apps.deployment_base("notes").unwrap();
        assert!(matches!(
            apps.review_activation("notes", &newer.digest, base, "editor", Some(&jobs), None),
            Err(StoreError::ScheduleConflict(_))
        ));
        assert_eq!(apps.active("notes").unwrap(), Some(change.clone()));
        std::fs::write(dir.path().join("apps/broken.sqlite3"), b"invalid").unwrap();
        apps.recover_page_updates(&jobs).unwrap();
        broken.execute_batch("DROP TRIGGER reject_move").unwrap();
        let reopened = AppStore::open(dir.path()).unwrap();
        let recovered = JobStore::open(dir.path().join("jobs.sqlite")).unwrap();
        reopened.recover_page_updates(&recovered).unwrap();
        reopened.recover_page_updates(&recovered).unwrap();
        let repaired = recovered.list_recurring("notes", 10).unwrap();
        assert_eq!(repaired.len(), 2);
        assert!(repaired.iter().all(|rule| rule.version == change.digest));
        assert_eq!(
            repaired.iter().find(|r| r.id == live.id).unwrap().next_due,
            live.next_due
        );
        approve(&review(&next)).unwrap();
        assert_eq!(apps.active("notes").unwrap(), Some(next));
    }

    #[test]
    fn only_the_reviewing_editor_can_activate_after_reopening_the_profile() {
        let dir = tempfile::tempdir().unwrap();
        let apps = AppStore::open(dir.path()).unwrap();
        apps.create("notes").unwrap();
        let first = stage(&apps, json!({"migrations":[]}));
        apps.activate_initial("notes", &first.digest).unwrap();
        let next = stage(
            &apps,
            json!({
                "migrations":[], "publicOrigins":["https://api.example.invalid"]
            }),
        );
        let base = apps.deployment_base("notes").unwrap();
        let Activation::Review { review } = apps
            .review_activation("notes", &next.digest, base, "first-editor", None, None)
            .unwrap()
        else {
            panic!("expected permission review");
        };
        drop(apps);

        let apps = AppStore::open(dir.path()).unwrap();
        assert!(matches!(
            apps.approve_activation(
                "notes",
                review.token.as_deref().unwrap(),
                "different-editor",
                None,
                None
            ),
            Err(StoreError::StaleReview)
        ));
        assert_eq!(apps.active("notes").unwrap(), Some(first));
        assert_eq!(
            apps.approve_activation(
                "notes",
                review.token.as_deref().unwrap(),
                "first-editor",
                None,
                None
            )
            .unwrap(),
            next
        );
        assert!(matches!(
            apps.approve_activation(
                "notes",
                review.token.as_deref().unwrap(),
                "first-editor",
                None,
                None
            ),
            Err(StoreError::StaleReview)
        ));
    }

    #[test]
    fn rollback_previews_jobs_that_can_resume_and_rejects_stale_enqueues() {
        let dir = tempfile::tempdir().unwrap();
        let apps = AppStore::open(dir.path()).unwrap();
        let jobs = JobStore::open(dir.path().join("jobs.sqlite")).unwrap();
        apps.create("notes").unwrap();
        let first = stage(&apps, json!({"migrations":[]}));
        apps.activate_initial("notes", &first.digest).unwrap();
        let job = jobs
            .schedule(
                crate::jobs::Schedule {
                    app_id: "notes".into(),
                    version: first.digest.clone(),
                    tool: "write".into(),
                    input: json!({}),
                    due_at: 300,
                    effect: crate::jobs::Effect::Local,
                },
                0,
            )
            .unwrap();
        let next = stage(&apps, json!({"migrations":[], "name":"New app"}));
        let proposal = |version: &Version| {
            let base = apps.deployment_base("notes").unwrap();
            let Activation::Review { review } = apps
                .review_activation("notes", &version.digest, base, "editor", Some(&jobs), None)
                .unwrap()
            else {
                panic!("expected job review");
            };
            review
        };
        let update = proposal(&next);
        assert!(update.changes.is_empty());
        assert_eq!(update.affected.jobs.sample[0].id, job.id);
        apps.approve_activation(
            "notes",
            update.token.as_deref().unwrap(),
            "editor",
            Some(&jobs),
            None,
        )
        .unwrap();
        assert!(matches!(
            apps.pin_versions([("notes".into(), first.digest.clone())], || panic!(
                "stale enqueue"
            )),
            Err(StoreError::StaleVersion)
        ));
        let rollback = proposal(&first);
        assert!(rollback.changes.is_empty());
        assert_eq!(rollback.affected.jobs.count, 0);
        assert_eq!(rollback.resumes.jobs.sample[0].id, job.id);
        apps.approve_activation(
            "notes",
            rollback.token.as_deref().unwrap(),
            "editor",
            Some(&jobs),
            None,
        )
        .unwrap();
        assert_eq!(apps.active("notes").unwrap(), Some(first));
    }

    #[test]
    fn workflow_contract_changes_require_review_even_without_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let apps = AppStore::open(dir.path()).unwrap();
        apps.create("notes").unwrap();
        let first = stage(&apps, json!({"migrations":[]}));
        apps.activate_initial("notes", &first.digest).unwrap();
        for (spec, action) in [
            (json!({"sync":{"input":{"type":"number"}}}), "added"),
            (json!({"sync":{"input":{"type":"string"}}}), "changed"),
            (json!({}), "removed"),
        ] {
            let next = stage(&apps, json!({"migrations":[],"workflows":spec}));
            let base = apps.deployment_base("notes").unwrap();
            let Activation::Review { review } = apps
                .review_activation("notes", &next.digest, base, "editor", None, None)
                .unwrap()
            else {
                panic!("missing workflow review")
            };
            assert_eq!(review.changes.len(), 1);
            let change = &review.changes[0];
            assert_eq!(
                (change.kind, change.name.as_str(), change.action),
                ("Workflow", "sync", action)
            );
            apps.approve_activation(
                "notes",
                review.token.as_deref().unwrap(),
                "editor",
                None,
                None,
            )
            .unwrap();
        }
    }

    #[test]
    fn app_event_and_migration_changes_are_reviewed_before_activation() {
        let dir = tempfile::tempdir().unwrap();
        let apps = AppStore::open(dir.path()).unwrap();
        apps.create("notes").unwrap();
        let first = stage(
            &apps,
            json!({"migrations":[], "events":{"saved":{"type":"string"}}}),
        );
        apps.activate_initial("notes", &first.digest).unwrap();
        let next = stage(
            &apps,
            json!({
                "migrations":["CREATE TABLE notes (id INTEGER PRIMARY KEY)"],
                "events":{"saved":{"type":"number"}}
            }),
        );
        let base = apps.deployment_base("notes").unwrap();
        let Activation::Review { review } = apps
            .review_activation("notes", &next.digest, base, "editor", None, None)
            .unwrap()
        else {
            panic!("expected event and migration review");
        };
        assert_eq!(
            review.migrations,
            ["CREATE TABLE notes (id INTEGER PRIMARY KEY)"]
        );
        assert_eq!(review.changes[0].kind, "App event");
        assert_eq!(review.changes[0].name, "saved");
        assert_eq!(review.changes[0].action, "changed");
        apps.approve_activation(
            "notes",
            review.token.as_deref().unwrap(),
            "editor",
            None,
            None,
        )
        .unwrap();
        let base = apps.deployment_base("notes").unwrap();
        assert!(matches!(
            apps.review_activation("notes", &first.digest, base, "editor", None, None),
            Err(StoreError::IncompatibleMigrations)
        ));
    }
}
