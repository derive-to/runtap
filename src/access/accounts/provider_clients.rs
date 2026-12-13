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
        resource TEXT NOT NULL,
        scopes TEXT NOT NULL,
        nonce BLOB,
        ciphertext BLOB,
        audience TEXT NOT NULL CHECK(audience IN ('private','groups','everyone')),
        revision INTEGER NOT NULL,
        CHECK ((nonce IS NULL) = (ciphertext IS NULL)),
        CHECK ((nonce IS NULL) = (auth_method = 'none')),
        UNIQUE (owner,issuer,authorize,token,resource,client_id)
    ) STRICT, WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS provider_oauth_client_origins (
        client TEXT NOT NULL REFERENCES provider_oauth_clients(id) ON DELETE CASCADE,
        origin TEXT NOT NULL,
        PRIMARY KEY(client,origin)
    ) STRICT, WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS provider_oauth_client_groups (
        client TEXT NOT NULL REFERENCES provider_oauth_clients(id) ON DELETE CASCADE,
        group_id TEXT NOT NULL REFERENCES access_groups(id) ON DELETE CASCADE,
        PRIMARY KEY(client,group_id)
    ) STRICT, WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS provider_oauth_automatic_clients (
        client TEXT PRIMARY KEY NOT NULL REFERENCES provider_oauth_clients(id) ON DELETE CASCADE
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

#[derive(Serialize)]
pub(in crate::access) struct ClientSummary {
    pub(in crate::access) id: String,
    pub(in crate::access) label: String,
    #[serde(flatten)]
    pub(in crate::access) server: Server,
    pub(in crate::access) client_id: String,
    pub(in crate::access) authentication: Authentication,
    pub(in crate::access) resource: String,
    pub(in crate::access) additional_origins: Vec<String>,
    pub(in crate::access) scopes: Vec<String>,
    pub(in crate::access) audience: Audience,
    pub(in crate::access) revision: i64,
    pub(in crate::access) can_manage: bool,
    pub(in crate::access) automatic: bool,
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
    pub(in crate::access) resource: String,
    #[serde(default)]
    pub(in crate::access) additional_origins: Vec<String>,
    #[serde(default)]
    pub(in crate::access) scopes: Vec<String>,
    #[serde(default)]
    pub(in crate::access) audience: Audience,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::access) struct EditClient {
    label: Option<String>,
    client_id: Option<String>,
    client_secret: Option<String>,
    authentication: Option<Authentication>,
    audience: Option<Audience>,
    pub(in crate::access) additional_origins: Option<Vec<String>>,
    scopes: Option<Vec<String>>,
    revision: i64,
}

impl Accounts {
    pub(in crate::access) fn provider_clients(
        &self,
        actor: &Principal,
        target: Option<(&Server, &str, &[String])>,
    ) -> Result<Vec<ClientSummary>> {
        let db = self.db()?;
        let tx = db.unchecked_transaction()?;
        require_current_browser_session(&tx, actor)?;
        let clients = read_clients(
            &tx,
            actor,
            Selection::List(target.map(|(server, resource, _)| (server, resource))),
        )?;
        Ok(clients
            .into_iter()
            .map(|client| client.summary)
            .filter(|client| target.is_none_or(|(_, _, scopes)| permits_scopes(client, scopes)))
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
            audience,
            resource,
            additional_origins,
            mut scopes,
        } = input;
        let secret = client_secret.map(Zeroizing::new);
        required(&label)?;
        validate_client_id(&client_id)?;
        authentication.validate(secret.as_deref().map(String::as_str))?;
        normalize_scopes(&mut scopes)?;
        if additional_origins.len() > 16 || (automatic && !additional_origins.is_empty()) {
            return Err(AccountError::Invalid);
        }
        let id = random_secret().map_err(|_| AccountError::Store)?;
        self.write(|tx| {
            validate_audience(tx, actor, &audience)?;
            let sealed = seal_secret(
                self,
                &id,
                actor.subject(),
                &server,
                &resource,
                secret.as_ref(),
            )?;
            let inserted = tx.execute(
                "INSERT INTO provider_oauth_clients VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,1)
             ON CONFLICT(owner,issuer,authorize,token,resource,client_id) DO NOTHING",
                params![
                    id, actor.subject(), label, server.issuer, server.authorization_endpoint,
                    server.token_endpoint, client_id, authentication.name(),
                    resource, serde_json::to_string(&scopes).map_err(|_| AccountError::Invalid)?,
                    sealed.as_ref().map(|value| &value.nonce),
                    sealed.as_ref().map(|value| &value.ciphertext),
                    audience_name(&audience),
                ],
            )?;
            if inserted != 1 {
                return Err(AccountError::Invalid);
            }
            write_origins(tx, &id, &additional_origins)?;
            write_groups(tx, &id, &audience)?;
            if automatic {
                tx.execute(
                    "INSERT INTO provider_oauth_automatic_clients VALUES (?1)",
                    [&id],
                )?;
            }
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
            let mut scopes = input.scopes.unwrap_or(current.summary.scopes);
            normalize_scopes(&mut scopes)?;
            let label = input.label.unwrap_or(current.summary.label);
            let client_id = input.client_id.unwrap_or(current.summary.client_id);
            let authentication = input
                .authentication
                .unwrap_or(current.summary.authentication);
            let audience = input.audience.unwrap_or(current.summary.audience);
            required(&label)?;
            validate_client_id(&client_id)?;
            validate_audience(tx, actor, &audience)?;
            let sealed = match secret.as_ref() {
                Some(secret) if secret.is_empty() => None,
                Some(secret) => {
                    authentication.validate(Some(secret))?;
                    seal_secret(
                        self,
                        id,
                        actor.subject(),
                        &current.summary.server,
                        &current.summary.resource,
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
             SET label=?2,client_id=?3,auth_method=?4,nonce=?5,ciphertext=?6,audience=?7,scopes=?9,revision=revision+1
             WHERE id=?1 AND owner=?8 AND revision < 9223372036854775807",
                params![
                    id, label, client_id, authentication.name(),
                    sealed.as_ref().map(|value| &value.nonce),
                    sealed.as_ref().map(|value| &value.ciphertext),
                    audience_name(&audience), actor.subject(),
                    serde_json::to_string(&scopes).map_err(|_| AccountError::Invalid)?,
                ],
            )?;
            if changed != 1 {
                return Err(AccountError::Invalid);
            }
            if let Some(mut origins) = input.additional_origins {
                origins.retain(|origin| *origin != current.summary.resource);
                write_origins(tx, id, &origins)?;
            }
            write_groups(tx, id, &audience)?;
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
        resource: &str,
        scopes: &[String],
    ) -> Result<ClientRecord> {
        let db = self.db()?;
        let tx = db.unchecked_transaction()?;
        require_current_browser_session(&tx, actor)?;
        let row = read_client(&tx, actor, id)?;
        allowed(
            &row.summary.server == server
                && (row.summary.resource == resource
                    || row
                        .summary
                        .additional_origins
                        .iter()
                        .any(|origin| origin == resource))
                && permits_scopes(&row.summary, scopes),
        )?;
        let secret = match row.sealed {
            Some(sealed) => {
                let plaintext = self.vault.open(
                    &client_aad(id, &row.owner, server, &row.summary.resource),
                    &sealed,
                )?;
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

pub(super) fn check_client_use(
    db: &Connection,
    actor: &Principal,
    id: &str,
    revision: i64,
) -> Result<()> {
    let row = read_client(db, actor, id)?;
    if row.summary.revision != revision {
        return Err(AccountError::PolicyChanged);
    }
    Ok(())
}

struct Row {
    summary: ClientSummary,
    owner: String,
    sealed: Option<Sealed>,
}

enum Selection<'a> {
    One(&'a str),
    List(Option<(&'a Server, &'a str)>),
}

fn read_client(db: &Connection, actor: &Principal, id: &str) -> Result<Row> {
    read_clients(db, actor, Selection::One(id))?
        .pop()
        .ok_or(AccountError::Forbidden)
}

fn read_clients(db: &Connection, actor: &Principal, selection: Selection<'_>) -> Result<Vec<Row>> {
    const VISIBLE: &str = "SELECT c.id,c.label,c.issuer,c.authorize,c.token,c.client_id,
        c.auth_method,c.resource,c.scopes,c.revision,c.owner,c.audience,
        EXISTS(SELECT 1 FROM provider_oauth_automatic_clients a WHERE a.client=c.id),
        (SELECT json_group_array(origin ORDER BY origin) FROM provider_oauth_client_origins o WHERE o.client=c.id),
        (SELECT json_group_array(group_id ORDER BY group_id) FROM provider_oauth_client_groups g
         WHERE g.client=c.id AND c.owner=?1 AND ?2),
        CASE WHEN ?3 THEN c.nonce END, CASE WHEN ?3 THEN c.ciphertext END
        FROM provider_oauth_clients c
        WHERE (c.owner=?1 OR c.audience='everyone' OR EXISTS (
            SELECT 1 FROM provider_oauth_client_groups a
            JOIN group_members g USING(group_id) WHERE a.client=c.id AND g.subject=?1
        ))";
    let subject = actor.subject();
    let admin = admin_role(db, subject)?.is_some();
    let mut statement;
    let mut rows = match selection {
        Selection::One(id) => {
            statement = db.prepare_cached(&format!("{VISIBLE} AND c.id=?4"))?;
            statement.query(params![subject, admin, true, id])?
        }
        Selection::List(target) => {
            statement = db.prepare_cached(&format!("{VISIBLE}
                AND (?4 IS NULL OR (c.issuer=?4 AND c.authorize=?5 AND c.token=?6
                    AND (c.resource=?7 OR EXISTS (
                        SELECT 1 FROM provider_oauth_client_origins o WHERE o.client=c.id AND o.origin=?7
                    ))))
                ORDER BY c.label,c.id LIMIT 256"))?;
            statement.query(params![
                subject,
                admin,
                false,
                target.map(|(server, _)| &server.issuer),
                target.map(|(server, _)| &server.authorization_endpoint),
                target.map(|(server, _)| &server.token_endpoint),
                target.map(|(_, resource)| resource)
            ])?
        }
    };
    let mut clients = Vec::new();
    while let Some(row) = rows.next()? {
        let owner: String = row.get(10)?;
        let audience = match row.get::<_, String>(11)?.as_str() {
            "private" => Audience::Private,
            "everyone" => Audience::Everyone,
            "groups" => Audience::Groups {
                groups: crate::sqlite::json(row, 14)?,
            },
            _ => return Err(AccountError::Cipher),
        };
        let sealed = match row.get(15)? {
            Some(nonce) => Some(Sealed {
                nonce,
                ciphertext: row.get(16)?,
            }),
            None => None,
        };
        clients.push(Row {
            summary: ClientSummary {
                id: row.get(0)?,
                label: row.get(1)?,
                server: Server {
                    issuer: row.get(2)?,
                    authorization_endpoint: row.get(3)?,
                    token_endpoint: row.get(4)?,
                },
                client_id: row.get(5)?,
                authentication: Authentication::from_db(&row.get::<_, String>(6)?)?,
                resource: row.get(7)?,
                scopes: serde_json::from_str(&row.get::<_, String>(8)?)
                    .map_err(|_| rusqlite::Error::InvalidQuery)?,
                revision: row.get(9)?,
                can_manage: owner == subject && (admin || matches!(audience, Audience::Private)),
                audience,
                automatic: row.get(12)?,
                additional_origins: crate::sqlite::json(row, 13)?,
            },
            owner,
            sealed,
        });
    }
    Ok(clients)
}

fn validate_audience(db: &Connection, actor: &Principal, audience: &Audience) -> Result<()> {
    require_current_browser_session(db, actor)?;
    if matches!(audience, Audience::Private) {
        return Ok(());
    }
    allowed(admin_role(db, actor.subject())?.is_some())?;
    if let Audience::Groups { groups } = audience
        && (groups.is_empty() || groups.len() > 32)
    {
        return Err(AccountError::Invalid);
    }
    Ok(())
}

fn write_origins(db: &Connection, id: &str, origins: &[String]) -> Result<()> {
    db.execute(
        "DELETE FROM provider_oauth_client_origins WHERE client=?1",
        [id],
    )?;
    for origin in origins {
        db.execute(
            "INSERT INTO provider_oauth_client_origins VALUES (?1,?2) ON CONFLICT DO NOTHING",
            params![id, origin],
        )?;
    }
    Ok(())
}

fn write_groups(db: &Connection, id: &str, audience: &Audience) -> Result<()> {
    db.execute(
        "DELETE FROM provider_oauth_client_groups WHERE client=?1",
        [id],
    )?;
    if let Audience::Groups { groups } = audience {
        for group in groups {
            let valid = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM access_groups WHERE id=?1)",
                [group],
                |row| row.get::<_, bool>(0),
            )?;
            if !valid {
                return Err(AccountError::Invalid);
            }
            db.execute(
                "INSERT INTO provider_oauth_client_groups VALUES (?1,?2) ON CONFLICT DO NOTHING",
                params![id, group],
            )?;
        }
    }
    Ok(())
}

fn audience_name(audience: &Audience) -> &'static str {
    match audience {
        Audience::Private => "private",
        Audience::Groups { .. } => "groups",
        Audience::Everyone => "everyone",
    }
}

fn permits_scopes(client: &ClientSummary, requested: &[String]) -> bool {
    requested.is_empty() == client.scopes.is_empty()
        && requested
            .iter()
            .all(|scope| client.scopes.binary_search(scope).is_ok())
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
    resource: &str,
    secret: Option<&Zeroizing<String>>,
) -> Result<Option<Sealed>> {
    secret
        .map(|secret| {
            accounts
                .vault
                .seal(&client_aad(id, owner, server, resource), secret.as_bytes())
        })
        .transpose()
}

fn client_aad(id: &str, owner: &str, server: &Server, resource: &str) -> Vec<u8> {
    serde_json::to_vec(&("provider-oauth-client", id, owner, server, resource))
        .expect("client fields serialize")
}
