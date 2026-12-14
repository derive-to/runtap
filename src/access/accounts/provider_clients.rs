use std::collections::HashMap;

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::access::{
    provider_oauth::server::{Server, normalize_scopes},
    users::admin_role,
};

use super::{
    AccountError, Accounts, Principal, Result, Sealed, allowed, random_secret,
    require_current_browser_session, required,
};

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS provider_oauth_clients (
        id TEXT PRIMARY KEY NOT NULL,
        owner TEXT NOT NULL,
        label TEXT NOT NULL,
        issuer TEXT NOT NULL,
        authorize TEXT NOT NULL,
        token TEXT NOT NULL,
        client_id TEXT NOT NULL,
        auth_method TEXT NOT NULL CHECK(auth_method IN ('none','client_secret_basic','client_secret_post')),
        nonce BLOB,
        ciphertext BLOB,
        automatic INTEGER NOT NULL CHECK(automatic IN (0,1)),
        revision INTEGER NOT NULL,
        CHECK ((nonce IS NULL) = (ciphertext IS NULL)),
        CHECK ((nonce IS NULL) = (auth_method = 'none')),
        UNIQUE (owner,issuer,authorize,token,client_id)
    ) STRICT, WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS provider_oauth_client_access (
        id INTEGER PRIMARY KEY,
        client TEXT NOT NULL REFERENCES provider_oauth_clients(id) ON DELETE CASCADE,
        resource TEXT NOT NULL,
        profile_origin TEXT,
        scopes TEXT NOT NULL,
        audience TEXT NOT NULL CHECK(audience IN ('private','groups','everyone'))
    ) STRICT;
    CREATE INDEX IF NOT EXISTS provider_access_by_client ON provider_oauth_client_access(client);
    CREATE TABLE IF NOT EXISTS provider_oauth_client_groups (
        access INTEGER NOT NULL REFERENCES provider_oauth_client_access(id) ON DELETE CASCADE,
        group_id TEXT NOT NULL REFERENCES access_groups(id) ON DELETE CASCADE,
        PRIMARY KEY(access,group_id)
    ) STRICT, WITHOUT ROWID;
";

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::access) enum Audience {
    #[default]
    Private,
    Groups {
        groups: Vec<String>,
    },
    Everyone,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::access) enum Authentication {
    #[default]
    None,
    ClientSecretBasic,
    ClientSecretPost,
}

impl Authentication {
    fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ClientSecretBasic => "client_secret_basic",
            Self::ClientSecretPost => "client_secret_post",
        }
    }

    fn from_db(value: &str) -> rusqlite::Result<Self> {
        match value {
            "none" => Ok(Self::None),
            "client_secret_basic" => Ok(Self::ClientSecretBasic),
            "client_secret_post" => Ok(Self::ClientSecretPost),
            _ => Err(rusqlite::Error::InvalidQuery),
        }
    }

    pub(in crate::access) fn validate(self, secret: Option<&str>) -> Result<()> {
        let valid = secret.is_none_or(|value| {
            !value.is_empty() && value.len() <= 8192 && !value.chars().any(char::is_control)
        });
        if valid && matches!(self, Self::None) == secret.is_none() {
            Ok(())
        } else {
            Err(AccountError::Invalid)
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::access) struct ClientAccess {
    pub(in crate::access) resource: String,
    pub(in crate::access) profile_origin: Option<String>,
    #[serde(default)]
    pub(in crate::access) scopes: Vec<String>,
    #[serde(default)]
    pub(in crate::access) audience: Audience,
}

impl ClientAccess {
    fn permits(&self, request: &Self) -> bool {
        self.resource == request.resource && self.permits_scopes(request)
    }

    fn permits_scopes(&self, request: &Self) -> bool {
        request.profile_origin.as_ref().is_none_or(|profile| {
            profile == &self.resource || self.profile_origin == request.profile_origin
        }) && request.scopes.is_empty() == self.scopes.is_empty()
            && request
                .scopes
                .iter()
                .all(|scope| self.scopes.binary_search(scope).is_ok())
    }
}

#[derive(Serialize)]
pub(in crate::access) struct ClientSummary {
    pub(in crate::access) id: String,
    pub(in crate::access) label: String,
    #[serde(flatten)]
    pub(in crate::access) server: Server,
    pub(in crate::access) client_id: String,
    pub(in crate::access) authentication: Authentication,
    pub(in crate::access) access: Vec<ClientAccess>,
    pub(in crate::access) revision: i64,
    pub(in crate::access) can_manage: bool,
    pub(in crate::access) automatic: bool,
}

impl ClientSummary {
    pub(in crate::access) fn other_audience(&self, request: &ClientAccess) -> Option<&'static str> {
        if !self.can_manage {
            return None;
        }
        let profile = request
            .profile_origin
            .as_ref()
            .filter(|origin| *origin != &request.resource);
        let mut exact = false;
        let mut other = None;
        for entry in &self.access {
            if !exact && entry.scopes == request.scopes && entry.profile_origin.as_ref() == profile
            {
                exact = true;
                continue;
            }
            match entry.audience {
                Audience::Everyone => return Some("everyone"),
                Audience::Groups { .. } => other = Some("groups"),
                Audience::Private => {}
            }
        }
        other
    }
}

pub(in crate::access) struct ClientRecord {
    pub(in crate::access) summary: ClientSummary,
    pub(in crate::access) secret: Option<Zeroizing<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::access) struct CreateClient {
    pub(in crate::access) label: String,
    pub(in crate::access) client_id: String,
    pub(in crate::access) client_secret: Option<String>,
    #[serde(default)]
    pub(in crate::access) authentication: Authentication,
    pub(in crate::access) access: Vec<ClientAccess>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::access) struct EditClient {
    label: Option<String>,
    client_id: Option<String>,
    client_secret: Option<String>,
    authentication: Option<Authentication>,
    pub(in crate::access) access: Option<Vec<ClientAccess>>,
    revision: i64,
}

const CLIENTS: &str = "SELECT c.id,c.label,c.issuer,c.authorize,c.token,c.client_id,c.auth_method,c.revision,c.owner,c.automatic,
                CASE WHEN ?2 IS NOT NULL THEN c.nonce END, CASE WHEN ?2 IS NOT NULL THEN c.ciphertext END,
                a.resource,a.profile_origin,a.scopes,a.audience,
                (SELECT json_group_array(group_id ORDER BY group_id) FROM provider_oauth_client_groups
                 WHERE access=a.id AND c.owner=?1)
         FROM provider_oauth_clients c JOIN provider_oauth_client_access a ON c.id=a.client
         WHERE (?2 IS NULL OR c.id=?2)
           AND (?3 IS NULL OR (c.issuer=?3 AND c.authorize=?4 AND c.token=?5))
           AND (?6 IS NULL OR (c.owner=?6 AND c.id IN (
             SELECT p.client FROM provider_oauth_client_access p
             JOIN provider_oauth_client_groups g ON g.access=p.id WHERE g.group_id=?7
           )))
           AND (c.owner=?1 OR a.audience='everyone' OR EXISTS (
             SELECT 1 FROM provider_oauth_client_groups g JOIN group_members m USING(group_id)
             WHERE g.access=a.id AND m.subject=?1 AND g.group_id IS NOT ?7
           ))
         ORDER BY c.label,c.id,a.id";

impl Accounts {
    pub(crate) fn check_provider_registry(db: &Connection) -> rusqlite::Result<()> {
        db.prepare(CLIENTS)?;
        Ok(())
    }

    pub(in crate::access) fn provider_clients(
        &self,
        actor: &Principal,
        target: Option<(&Server, &ClientAccess)>,
    ) -> Result<Vec<ClientSummary>> {
        let db = self.db()?;
        let tx = db.unchecked_transaction()?;
        require_current_browser_session(&tx, actor)?;
        let clients = read_clients(
            &tx,
            actor.subject(),
            ClientSelection::Available(target.map(|(server, _)| server)),
        )?;
        Ok(clients
            .into_iter()
            .map(|row| row.summary)
            .filter_map(|mut summary| {
                if let Some((_, request)) = target {
                    summary.access.retain(|entry| entry.permits(request));
                }
                (!summary.access.is_empty()).then_some(summary)
            })
            .take(256)
            .collect())
    }

    pub(in crate::access) fn register_provider_client(
        &self,
        actor: &Principal,
        server: Server,
        input: CreateClient,
        automatic: bool,
    ) -> Result<ClientSummary> {
        let CreateClient {
            label,
            client_id,
            client_secret,
            authentication,
            access,
        } = input;
        let secret = client_secret.map(Zeroizing::new);
        required(&label)?;
        validate_client_id(&client_id)?;
        authentication.validate(secret.as_deref().map(String::as_str))?;
        let id = random_secret().map_err(|_| AccountError::Store)?;
        self.write(|tx| {
            require_current_browser_session(tx, actor)?;
            let sealed = seal_secret(self, &id, actor.subject(), &server, secret.as_ref())?;
            let inserted = tx.execute(
                "INSERT INTO provider_oauth_clients VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,1)
                 ON CONFLICT DO NOTHING",
                params![
                    id,
                    actor.subject(),
                    label,
                    server.issuer,
                    server.authorization_endpoint,
                    server.token_endpoint,
                    client_id,
                    authentication.name(),
                    sealed.as_ref().map(|value| &value.nonce),
                    sealed.as_ref().map(|value| &value.ciphertext),
                    automatic,
                ],
            )?;
            if inserted != 1 {
                return Err(AccountError::Invalid);
            }
            write_access(tx, actor, &id, access)?;
            let summary = read_client(tx, actor, &id)?.summary;
            Ok(summary)
        })
    }

    pub(in crate::access) fn edit_provider_client(
        &self,
        actor: &Principal,
        id: &str,
        input: EditClient,
    ) -> Result<ClientSummary> {
        let secret = input.client_secret.map(Zeroizing::new);
        self.write(|tx| {
            require_current_browser_session(tx, actor)?;
            let current = read_client(tx, actor, id)?;
            allowed(current.summary.can_manage)?;
            if current.summary.automatic {
                return Err(AccountError::Invalid);
            }
            if input.revision != current.summary.revision {
                return Err(AccountError::PolicyChanged);
            }
            let label = input.label.unwrap_or(current.summary.label);
            let client_id = input.client_id.unwrap_or(current.summary.client_id);
            let authentication = input
                .authentication
                .unwrap_or(current.summary.authentication);
            required(&label)?;
            validate_client_id(&client_id)?;
            let sealed = match secret.as_ref() {
                Some(secret) if secret.is_empty() => None,
                Some(secret) => {
                    authentication.validate(Some(secret))?;
                    seal_secret(
                        self,
                        id,
                        actor.subject(),
                        &current.summary.server,
                        Some(secret),
                    )?
                }
                None => current.sealed,
            };
            if matches!(authentication, Authentication::None) != sealed.is_none() {
                return Err(AccountError::Invalid);
            }
            let changed = tx.execute(
                "UPDATE OR IGNORE provider_oauth_clients
             SET label=?2,client_id=?3,auth_method=?4,nonce=?5,ciphertext=?6,revision=revision+1
             WHERE id=?1 AND owner=?7 AND revision < 9223372036854775807",
                params![
                    id,
                    label,
                    client_id,
                    authentication.name(),
                    sealed.as_ref().map(|value| &value.nonce),
                    sealed.as_ref().map(|value| &value.ciphertext),
                    actor.subject(),
                ],
            )?;
            if changed != 1 {
                return Err(AccountError::Invalid);
            }
            if let Some(access) = input.access {
                write_access(tx, actor, id, access)?;
            }
            let summary = read_client(tx, actor, id)?.summary;
            Ok(summary)
        })
    }

    pub(in crate::access) fn remove_provider_client(
        &self,
        actor: &Principal,
        id: &str,
    ) -> Result<()> {
        self.write(|tx| {
            require_current_browser_session(tx, actor)?;
            allowed(read_client(tx, actor, id)?.summary.can_manage)?;
            allowed(
                tx.execute(
                    "DELETE FROM provider_oauth_clients WHERE id=?1 AND owner=?2",
                    params![id, actor.subject()],
                )? == 1,
            )?;
            Ok(())
        })
    }

    pub(in crate::access) fn provider_client(
        &self,
        actor: &Principal,
        id: &str,
        server: &Server,
        request: &ClientAccess,
    ) -> Result<ClientRecord> {
        let db = self.db()?;
        let tx = db.unchecked_transaction()?;
        require_current_browser_session(&tx, actor)?;
        let row = read_client(&tx, actor, id)?;
        allowed(
            &row.summary.server == server
                && row
                    .summary
                    .access
                    .iter()
                    .any(|entry| entry.permits(request)),
        )?;
        let secret = match row.sealed {
            Some(sealed) => {
                let plaintext = self
                    .vault
                    .open(&client_aad(id, &row.owner, server), &sealed)?;
                Some(Zeroizing::new(
                    std::str::from_utf8(&plaintext)
                        .map_err(|_| AccountError::Cipher)?
                        .to_owned(),
                ))
            }
            None => None,
        };
        Ok(ClientRecord {
            summary: row.summary,
            secret,
        })
    }
}

#[derive(Serialize)]
pub(in crate::access) struct GroupIntegration {
    #[serde(skip)]
    pub(in crate::access) registration: (String, i64),
    label: String,
    resource: String,
    scopes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile_origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retained: Option<bool>,
}

pub(in crate::access) fn group_integrations(
    db: &Connection,
    actor: &Principal,
    group: &str,
    member: Option<&str>,
) -> Result<Vec<GroupIntegration>> {
    let clients = |subject| {
        read_clients(
            db,
            subject,
            ClientSelection::Group {
                owner: actor.subject(),
                group,
            },
        )
    };
    let mut remaining = HashMap::new();
    if let Some(subject) = member {
        for row in clients(subject)? {
            remaining.insert(row.summary.id, row.summary.access);
        }
    }
    let mut integrations = Vec::new();
    for row in clients(actor.subject())? {
        let client = row.summary;
        if !client.can_manage {
            continue;
        }
        for policy in client.access {
            let Audience::Groups { groups } = &policy.audience else {
                continue;
            };
            if !groups.iter().any(|id| id == group) {
                continue;
            }
            let retained = member.map(|_| {
                remaining
                    .get(&client.id)
                    .is_some_and(|access| access.iter().any(|other| other.permits(&policy)))
            });
            integrations.push(GroupIntegration {
                registration: (client.id.clone(), client.revision),
                label: client.label.clone(),
                resource: policy.resource,
                scopes: policy.scopes,
                profile_origin: policy.profile_origin,
                retained,
            });
        }
    }
    Ok(integrations)
}

pub(super) fn approved_resources<'a>(
    db: &Connection,
    actor: &Principal,
    id: &str,
    revision: i64,
    request: &'a ClientAccess,
    allowed_origins: &'a [String],
) -> Result<Vec<&'a str>> {
    let row = read_client(db, actor, id)?;
    allowed(
        row.summary
            .access
            .iter()
            .any(|entry| entry.permits(request)),
    )?;
    if row.summary.revision != revision {
        return Err(AccountError::PolicyChanged);
    }
    let mut resources = vec![request.resource.as_str()];
    for origin in allowed_origins {
        if origin != &request.resource
            && row
                .summary
                .access
                .iter()
                .any(|entry| &entry.resource == origin && entry.permits_scopes(request))
        {
            resources.push(origin);
        }
    }
    Ok(resources)
}

struct Row {
    summary: ClientSummary,
    owner: String,
    sealed: Option<Sealed>,
}

fn read_client(db: &Connection, actor: &Principal, id: &str) -> Result<Row> {
    read_clients(db, actor.subject(), ClientSelection::ById(id))?
        .pop()
        .ok_or(AccountError::Forbidden)
}

enum ClientSelection<'a> {
    ById(&'a str),
    Available(Option<&'a Server>),
    Group { owner: &'a str, group: &'a str },
}

fn read_clients(
    db: &Connection,
    subject: &str,
    selection: ClientSelection<'_>,
) -> Result<Vec<Row>> {
    let (id, server, owner, group) = match selection {
        ClientSelection::ById(id) => (Some(id), None, None, None),
        ClientSelection::Available(server) => (None, server, None, None),
        ClientSelection::Group { owner, group } => (None, None, Some(owner), Some(group)),
    };
    let mut statement = db.prepare_cached(CLIENTS)?;
    let admin = admin_role(db, subject)?.is_some();
    let mut rows = statement.query(params![
        subject,
        id,
        server.map(|s| &s.issuer),
        server.map(|s| &s.authorization_endpoint),
        server.map(|s| &s.token_endpoint),
        owner,
        group
    ])?;
    let mut clients: Vec<Row> = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        if clients.last().is_none_or(|last| last.summary.id != id) {
            let owner: String = row.get(8)?;
            let sealed = match row.get(10)? {
                Some(nonce) => Some(Sealed {
                    nonce,
                    ciphertext: row.get(11)?,
                }),
                None => None,
            };
            clients.push(Row {
                summary: ClientSummary {
                    id,
                    label: row.get(1)?,
                    server: Server {
                        issuer: row.get(2)?,
                        authorization_endpoint: row.get(3)?,
                        token_endpoint: row.get(4)?,
                    },
                    client_id: row.get(5)?,
                    authentication: Authentication::from_db(&row.get::<_, String>(6)?)?,
                    revision: row.get(7)?,
                    automatic: row.get(9)?,
                    access: Vec::new(),
                    can_manage: owner == subject,
                },
                owner,
                sealed,
            });
        }
        let audience = match row.get::<_, String>(15)?.as_str() {
            "private" => Audience::Private,
            "everyone" => Audience::Everyone,
            "groups" => Audience::Groups {
                groups: crate::sqlite::json(row, 16)?,
            },
            _ => return Err(AccountError::Cipher),
        };
        let client = &mut clients.last_mut().expect("current registration").summary;
        client.can_manage &= admin || matches!(audience, Audience::Private);
        client.access.push(ClientAccess {
            resource: row.get(12)?,
            profile_origin: row.get(13)?,
            scopes: crate::sqlite::json(row, 14)?,
            audience,
        });
    }
    Ok(clients)
}

fn write_access(
    db: &Connection,
    actor: &Principal,
    client: &str,
    access: Vec<ClientAccess>,
) -> Result<()> {
    if access.is_empty() || access.len() > 16 {
        return Err(AccountError::Invalid);
    }
    let admin = admin_role(db, actor.subject())?.is_some();
    db.execute(
        "DELETE FROM provider_oauth_client_access WHERE client=?1",
        [client],
    )?;
    for mut item in access {
        normalize_scopes(&mut item.scopes)?;
        if item.profile_origin.as_ref() == Some(&item.resource) {
            item.profile_origin = None;
        }
        let audience = match item.audience {
            Audience::Private => "private",
            Audience::Everyone => "everyone",
            Audience::Groups { .. } => "groups",
        };
        allowed(admin || matches!(item.audience, Audience::Private))?;
        let index=db.query_row(
            "INSERT INTO provider_oauth_client_access(client,resource,profile_origin,scopes,audience)
                VALUES(?1,?2,?3,?4,?5) RETURNING id",
            params![client,item.resource,item.profile_origin,serde_json::to_string(&item.scopes).map_err(|_|AccountError::Invalid)?,audience],
            |r|r.get::<_,i64>(0),
        )?;
        if let Audience::Groups { groups } = item.audience {
            if groups.is_empty() || groups.len() > 32 {
                return Err(AccountError::Invalid);
            }
            for group in groups {
                if db.execute("INSERT INTO provider_oauth_client_groups SELECT ?1,id FROM access_groups WHERE id=?2", params![index,group])? != 1 {
                    return Err(AccountError::Invalid);
                }
            }
        }
    }
    Ok(())
}

pub(in crate::access) fn validate_client_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 4096 || id.chars().any(char::is_whitespace) {
        return Err(AccountError::Invalid);
    }
    Ok(())
}

fn seal_secret(
    accounts: &Accounts,
    id: &str,
    owner: &str,
    server: &Server,
    secret: Option<&Zeroizing<String>>,
) -> Result<Option<Sealed>> {
    secret
        .map(|secret| {
            accounts
                .vault
                .seal(&client_aad(id, owner, server), secret.as_bytes())
        })
        .transpose()
}

fn client_aad(id: &str, owner: &str, server: &Server) -> Vec<u8> {
    serde_json::to_vec(&("provider-oauth-client", id, owner, server))
        .expect("client fields serialize")
}
