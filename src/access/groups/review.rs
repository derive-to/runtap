use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::collections::BTreeMap;

use super::{
    AccountError, Accounts, AppRole, Principal, Result, require_admin, require_group,
    require_group_manager, role,
};
use crate::access::{
    accounts::provider_clients::{GroupIntegration, group_integrations},
    digest,
};

#[derive(Serialize)]
pub(super) struct GroupAccess {
    apps: Vec<GroupApp>,
    integrations: Vec<GroupIntegration>,
    #[serde(skip_serializing_if = "Option::is_none")]
    member: Option<ReviewedMember>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) included: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) revision: Option<String>,
}

impl GroupAccess {
    fn registrations(&self) -> Vec<&(String, i64)> {
        self.integrations
            .iter()
            .map(|setup| &setup.registration)
            .collect()
    }
}

#[derive(Serialize)]
struct GroupApp {
    app: String,
    name: String,
    role: AppRole,
    #[serde(skip_serializing_if = "Option::is_none")]
    remaining: Option<Option<Remaining>>,
}

#[derive(Serialize)]
struct Remaining {
    role: AppRole,
    via: Vec<String>,
}

#[derive(Serialize)]
pub(super) struct GroupRemoval {
    name: String,
    access: GroupAccess,
    members: BTreeMap<String, GroupAccess>,
    pub(super) revision: String,
}

#[derive(Serialize)]
pub(super) struct RoleReview {
    name: String,
    role: AppRole,
    members: BTreeMap<String, RoleImpact>,
    pub(super) revision: String,
}

#[derive(Serialize)]
struct ReviewedMember {
    label: String,
    active: bool,
}

impl ReviewedMember {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            label: row.get(1)?,
            active: row.get(2)?,
        })
    }
}

#[derive(Serialize)]
struct RoleImpact {
    #[serde(flatten)]
    member: ReviewedMember,
    remaining: Option<Remaining>,
}

impl Accounts {
    pub(super) fn group_role_review(
        &self,
        actor: &Principal,
        app: &str,
        group: &str,
    ) -> Result<RoleReview> {
        let db = self.db()?;
        let tx = db.unchecked_transaction()?;
        role_review(&tx, actor, app, group)
    }

    pub(super) fn group_removal(&self, actor: &Principal, group: &str) -> Result<GroupRemoval> {
        let db = self.db()?;
        let tx = db.unchecked_transaction()?;
        require_group_manager(&tx, actor, group)?;
        removal(&tx, actor, group)
    }

    pub(super) fn group_access(
        &self,
        actor: &Principal,
        group: &str,
        member: Option<&str>,
    ) -> Result<GroupAccess> {
        let db = self.db()?;
        let tx = db.unchecked_transaction()?;
        if member.is_some() {
            require_group_manager(&tx, actor, group)?;
        } else {
            require_admin(&tx, actor)?;
        }
        let name = require_group(&tx, group)?;
        snapshot(&tx, actor, group, &name, member)
    }
}

fn fingerprint(value: impl Serialize) -> Result<String> {
    let bytes = serde_json::to_vec(&value).map_err(|_| AccountError::Store)?;
    Ok(hex::encode(digest(&bytes)))
}

fn member_impacts<T>(
    db: &Connection,
    group: &str,
    assess: impl Fn(&str, ReviewedMember) -> Result<T>,
) -> Result<BTreeMap<String, T>> {
    let mut members = BTreeMap::new();
    let mut query = db.prepare(
        "SELECT u.id,u.label,u.active FROM group_members m
         JOIN member_directory u ON u.id=m.subject
         WHERE group_id=?1",
    )?;
    let mut roster = query.query([group])?;
    while let Some(row) = roster.next()? {
        let subject: String = row.get(0)?;
        let impact = assess(&subject, ReviewedMember::read(row)?)?;
        members.insert(subject, impact);
    }
    Ok(members)
}

pub(super) fn role_review(
    db: &Connection,
    actor: &Principal,
    app: &str,
    group: &str,
) -> Result<RoleReview> {
    require_admin(db, actor)?;
    super::require_owner(db, app, actor.subject())?;
    let (name, role): (String, AppRole) = db
        .query_row(
            "SELECT g.name,a.editor FROM app_group_access a JOIN access_groups g ON g.id=a.group_id
             WHERE a.app=?1 AND g.id=?2",
            params![app, group],
            |row| Ok((row.get(0)?, role(row.get(1)?))),
        )
        .optional()?
        .ok_or(AccountError::Forbidden)?;
    let members = member_impacts(db, group, |subject, member| {
        Ok(RoleImpact {
            member,
            remaining: remaining(db, app, subject, group)?,
        })
    })?;
    let revision = fingerprint((actor.subject(), app, group, &name, role, &members))?;
    Ok(RoleReview {
        name,
        role,
        members,
        revision,
    })
}

pub(super) fn removal(db: &Connection, actor: &Principal, group: &str) -> Result<GroupRemoval> {
    let name = require_group(db, group)?;
    let access = grants(db, actor, group, None)?;
    let members = member_impacts(db, group, |subject, member| {
        let mut access = grants(db, actor, group, Some(subject))?;
        access.member = Some(member);
        Ok(access)
    })?;
    let revision = fingerprint((
        actor.subject(),
        group,
        &name,
        &access,
        access.registrations(),
        &members,
    ))?;
    Ok(GroupRemoval {
        name,
        access,
        members,
        revision,
    })
}

pub(super) fn snapshot(
    db: &Connection,
    actor: &Principal,
    group: &str,
    name: &str,
    member: Option<&str>,
) -> Result<GroupAccess> {
    let Some(subject) = member else {
        return grants(db, actor, group, None);
    };
    let (included, person) = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM group_members WHERE group_id=?1 AND subject=?2),label,active
         FROM member_directory WHERE id=?2 AND NOT revoked",
        params![group, subject],
        |row| Ok((row.get::<_, bool>(0)?, ReviewedMember::read(row)?)),
    ).optional()?.ok_or(AccountError::Forbidden)?;
    if !included && !person.active {
        return Err(AccountError::Forbidden);
    }
    let mut access = grants(db, actor, group, member)?;
    access.member = Some(person);
    access.included = Some(included);
    access.revision = Some(fingerprint((
        actor.subject(),
        group,
        name,
        subject,
        &access,
        access.registrations(),
    ))?);
    Ok(access)
}

fn grants(
    db: &Connection,
    actor: &Principal,
    group: &str,
    member: Option<&str>,
) -> Result<GroupAccess> {
    let mut apps = db.prepare_cached(
        "SELECT a.app,coalesce(a.name,a.app),g.editor
         FROM app_group_access g JOIN apps a USING(app)
         WHERE g.group_id=?1 AND a.owner=?2 ORDER BY 2 COLLATE NOCASE,a.app",
    )?;
    let rows = apps.query_map(params![group, actor.subject()], |row| {
        let app: String = row.get(0)?;
        let remaining = member
            .map(|subject| remaining(db, &app, subject, group))
            .transpose()?;
        Ok(GroupApp {
            app,
            name: row.get(1)?,
            role: role(row.get(2)?),
            remaining,
        })
    })?;
    Ok(GroupAccess {
        apps: rows.collect::<rusqlite::Result<_>>()?,
        integrations: group_integrations(db, actor, group, member)?,
        member: None,
        included: None,
        revision: None,
    })
}

fn remaining(
    db: &Connection,
    app: &str,
    subject: &str,
    group: &str,
) -> rusqlite::Result<Option<Remaining>> {
    db.prepare_cached(
        "SELECT p.editor,json_group_array(
            CASE WHEN g.name IN ('Everyone','direct access','ownership') THEN 'the ‘'||g.name||'’ group'
                 ELSE coalesce(p.source,g.name) END
            ORDER BY p.group_id IS NOT NULL,p.source,g.name)
         FROM app_permissions p LEFT JOIN access_groups g ON g.id=p.group_id
         WHERE p.app=?1 AND p.subject=?2 AND p.group_id IS NOT ?3
         GROUP BY p.editor ORDER BY p.editor DESC LIMIT 1",
    )?
        .query_row(params![app, subject, group], |row| {
            Ok(Remaining { role: role(row.get(0)?), via: crate::sqlite::json(row, 1)? })
        })
        .optional()
}
