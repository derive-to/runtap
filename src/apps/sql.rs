use rusqlite::{
    Connection, Params, Row, Statement,
    hooks::{AuthAction, AuthContext, Authorization},
    limits::Limit,
};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
pub struct AppData<'a> {
    conn: &'a Connection,
    gate: Option<&'a Gate>,
}

impl<'a> AppData<'a> {
    pub(super) fn new(conn: &'a Connection, gate: Option<&'a Gate>) -> Self {
        Self { conn, gate }
    }

    pub fn execute(&self, sql: &str, params: impl Params) -> rusqlite::Result<usize> {
        self.conn.execute(sql, params)
    }

    pub fn last_insert_rowid(&self) -> i64 {
        self.conn.last_insert_rowid()
    }

    pub fn query_row<T>(
        &self,
        sql: &str,
        params: impl Params,
        read: impl FnOnce(&Row<'_>) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        self.conn.query_row(sql, params, read)
    }

    pub fn prepare(&self, sql: &str) -> rusqlite::Result<Statement<'_>> {
        self.conn.prepare(sql)
    }

    fn exec_control(&self, sql: &str) -> rusqlite::Result<()> {
        match self.gate {
            Some(gate) => gate.unrestricted(|| self.conn.execute_batch(sql)),
            None => self.conn.execute_batch(sql),
        }
    }

    pub(super) fn atomic<T>(
        &self,
        action: impl FnOnce(AppData<'_>) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        let nested = !self.conn.is_autocommit();
        if nested {
            self.exec_control("SAVEPOINT __runtap_tx")?;
            let result = action(*self);
            if self.conn.is_autocommit() {
                return result.and(Err(rusqlite::Error::InvalidQuery));
            }
            match result {
                Ok(value) => {
                    self.exec_control("RELEASE SAVEPOINT __runtap_tx")?;
                    Ok(value)
                }
                Err(error) => {
                    let _ = self.exec_control(
                        "ROLLBACK TO SAVEPOINT __runtap_tx; RELEASE SAVEPOINT __runtap_tx",
                    );
                    Err(error)
                }
            }
        } else {
            self.exec_control("BEGIN IMMEDIATE")?;
            let result = action(*self);
            if self.conn.is_autocommit() {
                return result.and(Err(rusqlite::Error::InvalidQuery));
            }
            match result {
                Ok(value) => {
                    self.exec_control("COMMIT")?;
                    Ok(value)
                }
                Err(error) => {
                    let _ = self.exec_control("ROLLBACK");
                    Err(error)
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Access {
    Data,
    Migration,
}

#[derive(Clone, Copy)]
struct Scope {
    access: Access,
    deadline: Instant,
}

struct Builtins {
    functions: HashSet<String>,
    private_modules: HashSet<String>,
}

impl Builtins {
    fn read(db: &Connection) -> rusqlite::Result<Self> {
        let functions = db
            .prepare(
                "SELECT lower(name) FROM pragma_function_list GROUP BY lower(name)
             HAVING min(builtin)=1 AND min((flags & ?1) != 0)=1",
            )?
            .query_map([rusqlite::ffi::SQLITE_INNOCUOUS], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let private_modules = db
            .prepare(
                "SELECT lower(name) FROM pragma_module_list
             WHERE lower(name) NOT IN ('json_each','json_tree','jsonb_each','jsonb_tree')",
            )?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Self {
            functions,
            private_modules,
        })
    }

    fn app_object(&self, name: &str) -> bool {
        let name = name.to_ascii_lowercase();
        !name.starts_with("__runtap_")
            && !name.starts_with("sqlite_")
            && !self.private_modules.contains(&name)
    }
}

pub(super) struct Gate(Arc<Mutex<Option<Scope>>>);

impl Gate {
    pub fn install(db: &mut Connection) -> rusqlite::Result<Self> {
        db.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0)?;
        db.set_limit(Limit::SQLITE_LIMIT_SQL_LENGTH, 64 * 1024)?;
        let builtins = Builtins::read(db)?;
        let scope = Arc::new(Mutex::new(None::<Scope>));
        let auth = Arc::clone(&scope);
        db.authorizer(Some(move |context: AuthContext<'_>| match auth.lock() {
            Ok(scope) => match *scope {
                Some(scope) => authorize(context, scope.access, &builtins),
                None => Authorization::Allow,
            },
            Err(_) => Authorization::Deny,
        }))?;
        let progress = Arc::clone(&scope);
        db.progress_handler(
            1000,
            Some(move || match progress.lock() {
                Ok(scope) => scope.is_some_and(|scope| Instant::now() >= scope.deadline),
                Err(_) => true,
            }),
        )?;
        Ok(Self(scope))
    }

    pub fn restricted<T>(
        &self,
        db: &Connection,
        access: Access,
        action: impl FnOnce(&Connection) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        *self.0.lock().expect("SQLite scope lock") = Some(Scope {
            access,
            deadline: Instant::now() + Duration::from_secs(5),
        });
        let reset = RestoreScope(&self.0, None);
        let previous = db.set_limit(Limit::SQLITE_LIMIT_LENGTH, 16 * 1024 * 1024)?;
        let result = action(db);
        db.set_limit(Limit::SQLITE_LIMIT_LENGTH, previous)?;
        drop(reset);
        result
    }

    fn unrestricted<T>(&self, action: impl FnOnce() -> rusqlite::Result<T>) -> rusqlite::Result<T> {
        let saved = self.0.lock().expect("SQLite scope lock").take();
        let restore = RestoreScope(&self.0, saved);
        let result = action();
        drop(restore);
        result
    }
}

struct RestoreScope<'a>(&'a Mutex<Option<Scope>>, Option<Scope>);

impl Drop for RestoreScope<'_> {
    fn drop(&mut self) {
        *self.0.lock().expect("SQLite scope lock") = self.1;
    }
}

fn authorize(context: AuthContext<'_>, access: Access, builtins: &Builtins) -> Authorization {
    let migration = matches!(access, Access::Migration);
    if context.database_name.is_some_and(|db| db != "main") {
        return match context.action {
            AuthAction::Read { table_name, .. } | AuthAction::Update { table_name, .. }
                if migration
                    && context.database_name == Some("temp")
                    && matches!(table_name, "sqlite_temp_master" | "sqlite_temp_schema") =>
            {
                Authorization::Allow
            }
            _ => Authorization::Deny,
        };
    }
    let allowed = match context.action {
        AuthAction::Select | AuthAction::Recursive => true,
        AuthAction::Function { function_name } => {
            builtins
                .functions
                .contains(&function_name.to_ascii_lowercase())
                || (migration
                    && matches!(
                        function_name,
                        "sqlite_rename_column"
                            | "sqlite_rename_table"
                            | "sqlite_rename_test"
                            | "sqlite_rename_quotefix"
                            | "sqlite_drop_column"
                    ))
        }
        AuthAction::Read { table_name, .. } => {
            builtins.app_object(table_name)
                || (migration && (schema(table_name) || table_name == "sqlite_sequence"))
        }
        AuthAction::Insert { table_name }
        | AuthAction::Update { table_name, .. }
        | AuthAction::Delete { table_name } => {
            builtins.app_object(table_name)
                || (migration && schema(table_name))
                || (migration && table_name == "sqlite_sequence")
        }
        AuthAction::CreateTable { table_name } => {
            migration && (builtins.app_object(table_name) || table_name == "sqlite_sequence")
        }
        AuthAction::DropTable { table_name } => migration && builtins.app_object(table_name),
        AuthAction::AlterTable {
            database_name,
            table_name,
        } => migration && database_name == "main" && builtins.app_object(table_name),
        AuthAction::CreateIndex {
            index_name,
            table_name,
        }
        | AuthAction::DropIndex {
            index_name,
            table_name,
        } => {
            migration
                && builtins.app_object(table_name)
                && (builtins.app_object(index_name) || index_name.starts_with("sqlite_autoindex_"))
        }
        AuthAction::CreateView { view_name } | AuthAction::DropView { view_name } => {
            migration && builtins.app_object(view_name)
        }
        AuthAction::CreateTrigger {
            trigger_name,
            table_name,
        }
        | AuthAction::DropTrigger {
            trigger_name,
            table_name,
        } => migration && builtins.app_object(trigger_name) && builtins.app_object(table_name),
        AuthAction::Reindex { index_name } => migration && builtins.app_object(index_name),
        _ => false,
    };
    if allowed {
        Authorization::Allow
    } else {
        Authorization::Deny
    }
}

fn schema(name: &str) -> bool {
    name.eq_ignore_ascii_case("sqlite_master") || name.eq_ignore_ascii_case("sqlite_schema")
}
