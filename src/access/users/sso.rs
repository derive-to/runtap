use rusqlite::{OptionalExtension, params};

use crate::access::sso::CompanyIdentity;

use super::{
    Result, Session, User, UserError, UserRole, Users, checked_label, insert_user, issue_session,
    user_active,
};

impl Users {
    pub(in crate::access) fn sign_in_company(
        &self,
        identity: CompanyIdentity,
        now: i64,
    ) -> Result<Session> {
        self.write(|tx| {
            let existing: Option<String> = tx
                .query_row(
                    "SELECT user FROM hosted_oidc_identities WHERE issuer=?1 AND subject=?2",
                    params![identity.issuer, identity.subject],
                    |row| row.get(0),
                )
                .optional()?;
            let user = match existing {
                Some(id) if user_active(tx, &id)? => tx.query_row(
                    "SELECT id,label,operator,administrator FROM hosted_active_users WHERE id=?1",
                    [id],
                    User::from_row,
                )?,
                Some(_) => return Err(UserError::Denied),
                None => {
                    let label = checked_label(&identity.email).map_err(|_| UserError::Denied)?;
                    let id = insert_user(tx, label, false)?;
                    tx.execute(
                        "INSERT INTO hosted_oidc_identities(issuer,subject,user) VALUES (?1,?2,?3)",
                        params![identity.issuer, identity.subject, id],
                    )?;
                    User {
                        id,
                        label: label.to_owned(),
                        role: UserRole::Member,
                    }
                }
            };
            issue_session(tx, user, now, "Company SSO")
        })
    }
}
