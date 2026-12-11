use super::server_check::check_server;
use crate::migration_versions::{migration_range, migration_script, validate_migrations};
use crate::{MigrationSqlOptions, MySqlExecutor, StoreMigration, StoreSchemaError, mysql_table};
use sqlx::{MySqlConnection, mysql::MySqlDatabaseError};

pub struct MySqlStoreSchema {
    prefix: String,
    ledger: String,
    locks: String,
    migrations: Vec<(StoreMigration, Vec<String>)>,
}

impl MySqlStoreSchema {
    pub fn new(
        prefix: impl Into<String>,
        migrations: impl Into<Vec<StoreMigration>>,
    ) -> Result<Self, StoreSchemaError> {
        let prefix = prefix.into();
        let ledger = mysql_table(&prefix, "migrations")?;
        let locks = mysql_table(&prefix, "locks")?;
        let migrations = migrations.into();
        validate_migrations(&migrations)?;
        let migrations = migrations
            .into_iter()
            .map(|migration| {
                if migration.name.chars().count() > 255 {
                    return Err(StoreSchemaError::MySqlMigrationName(migration.version));
                }
                let statements = (migration.up)(&prefix);
                if statements.iter().any(|statement| !is_ddl(statement)) {
                    return Err(StoreSchemaError::MySqlMigrationRequiresDdl(
                        migration.version,
                    ));
                }
                Ok((migration, statements))
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            prefix,
            ledger,
            locks,
            migrations,
        })
    }

    pub fn latest(&self) -> i32 {
        self.migrations
            .last()
            .map_or(0, |(migration, _)| migration.version)
    }

    pub fn statements(
        &self,
        options: MigrationSqlOptions,
    ) -> Result<Vec<String>, StoreSchemaError> {
        let range = migration_range(self.latest(), options)?;
        let mut statements = Vec::new();
        if range.start == 0 && !range.is_empty() {
            statements.extend(self.bookkeeping());
        }
        for (migration, ddl) in &self.migrations[range] {
            statements.extend(ddl.iter().cloned());
            let name = migration
                .name
                .as_bytes()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            statements.push(format!(
                "INSERT INTO {} (version, name, applied_at) VALUES ({}, CONVERT(X'{name}' USING utf8mb4), CURRENT_TIMESTAMP(3))",
                self.ledger, migration.version
            ));
        }
        Ok(statements)
    }

    pub fn sql(&self, options: MigrationSqlOptions) -> Result<String, StoreSchemaError> {
        Ok(migration_script(
            "-- MySQL migrations. Apply each DDL statement in order. DDL commits independently.",
            self.statements(options)?,
            options,
        ))
    }

    pub async fn version(&self, db: &MySqlExecutor) -> Result<i32, StoreSchemaError> {
        let mut conn = db.pool().acquire().await?;
        check_server(&mut conn).await?;
        let table = format!("{}_migrations", self.prefix);
        let exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = DATABASE() AND table_name = ?",
        ).bind(table).fetch_one(&mut *conn).await?;
        if exists == 0 {
            return Ok(0);
        }
        let sql = format!(
            "SELECT COALESCE(MAX(version), 0) FROM {} WHERE applied_at IS NOT NULL",
            self.ledger
        );
        Ok(sqlx::query_scalar(&sql).fetch_one(&mut *conn).await?)
    }

    pub async fn ready(&self, db: &MySqlExecutor, migrate: bool) -> Result<(), StoreSchemaError> {
        if migrate {
            self.migrate(db).await?;
        } else {
            let actual = self.version(db).await?;
            let expected = self.latest();
            if actual < expected {
                return Err(StoreSchemaError::SchemaBehind {
                    schema: self.prefix.clone(),
                    actual,
                    expected,
                });
            }
        }
        Ok(())
    }

    pub async fn migrate(&self, db: &MySqlExecutor) -> Result<Vec<i32>, StoreSchemaError> {
        let mut conn = db.pool().acquire().await?;
        // GET_LOCK belongs to the session. Cancellation closes this connection
        // and releases the lock before the server can reuse the session.
        conn.close_on_drop();
        check_server(&mut conn).await?;
        if self.migrations.is_empty() {
            return Ok(Vec::new());
        }
        let key: String = sqlx::query_scalar(
            "SELECT SHA2(CONCAT(DATABASE(), ':nest-store-kit:migrate:', ?), 256)",
        )
        .bind(&self.prefix)
        .fetch_one(&mut *conn)
        .await?;
        let locked: Option<i64> = sqlx::query_scalar("SELECT GET_LOCK(?, 30)")
            .bind(&key)
            .fetch_one(&mut *conn)
            .await?;
        if locked != Some(1) {
            return Err(StoreSchemaError::MySqlMigrationLock(self.prefix.clone()));
        }
        let result = self.apply_pending(&mut conn).await;
        let release = sqlx::query("DO RELEASE_LOCK(?)")
            .bind(&key)
            .execute(&mut *conn)
            .await;
        let applied = result?;
        release?;
        Ok(applied)
    }

    fn bookkeeping(&self) -> [String; 2] {
        [
            format!(
                "CREATE TABLE IF NOT EXISTS {} (
                    version int NOT NULL PRIMARY KEY,
                    name varchar(255) NOT NULL,
                    applied_at datetime(3),
                    started int NOT NULL DEFAULT 0,
                    applied int NOT NULL DEFAULT 0
                ) ENGINE=InnoDB DEFAULT CHARACTER SET utf8mb4",
                self.ledger
            ),
            format!(
                "CREATE TABLE IF NOT EXISTS {} (
                    id char(64) CHARACTER SET ascii COLLATE ascii_bin NOT NULL PRIMARY KEY
                ) ENGINE=InnoDB",
                self.locks
            ),
        ]
    }

    async fn apply_pending(
        &self,
        conn: &mut MySqlConnection,
    ) -> Result<Vec<i32>, StoreSchemaError> {
        sqlx::query("SET SESSION lock_wait_timeout = 10")
            .execute(&mut *conn)
            .await?;
        for sql in self.bookkeeping() {
            sqlx::query(&sql).execute(&mut *conn).await?;
        }

        let read = format!(
            "SELECT name, started, applied, applied_at IS NOT NULL FROM {} WHERE version = ?",
            self.ledger
        );
        let insert = format!("INSERT INTO {} (version, name) VALUES (?, ?)", self.ledger);
        let start = format!("UPDATE {} SET started = ? WHERE version = ?", self.ledger);
        let record = format!(
            "UPDATE {} SET started = ?, applied = ? WHERE version = ?",
            self.ledger
        );
        let done = format!(
            "UPDATE {} SET applied_at = CURRENT_TIMESTAMP(3) WHERE version = ?",
            self.ledger
        );

        let mut versions = Vec::new();
        for (migration, statements) in &self.migrations {
            let version = migration.version;
            let progress: Option<(String, i32, i32, bool)> = sqlx::query_as(&read)
                .bind(version)
                .fetch_optional(&mut *conn)
                .await?;
            let (started, applied) = if let Some((actual, started, applied, complete)) = progress {
                if actual != migration.name {
                    return Err(StoreSchemaError::MigrationMismatch {
                        version,
                        actual,
                        expected: migration.name,
                    });
                }
                if complete {
                    continue;
                }
                (started, applied)
            } else {
                sqlx::query(&insert)
                    .bind(version)
                    .bind(migration.name)
                    .execute(&mut *conn)
                    .await?;
                (0, 0)
            };
            if applied < 0
                || started < applied
                || started - applied > 1
                || started as usize > statements.len()
            {
                return Err(StoreSchemaError::InvalidMigrationProgress(version));
            }

            for (index, statement) in statements.iter().enumerate().skip(applied as usize) {
                let next = index as i32 + 1;
                let uncertain = next == started;
                if !uncertain {
                    sqlx::query(&start)
                        .bind(next)
                        .bind(version)
                        .execute(&mut *conn)
                        .await?;
                }
                if let Err(source) = sqlx::query(statement).execute(&mut *conn).await {
                    let code = source
                        .as_database_error()
                        .and_then(|err| err.try_downcast_ref::<MySqlDatabaseError>())
                        .map(MySqlDatabaseError::number);
                    if !uncertain || !code.is_some_and(already_applied) {
                        if code.is_some() && !uncertain {
                            let _ = sqlx::query(&start)
                                .bind(next - 1)
                                .bind(version)
                                .execute(&mut *conn)
                                .await;
                        }
                        return Err(StoreSchemaError::MySqlMigrationFailed {
                            version,
                            statement: next,
                            source,
                        });
                    }
                }
                sqlx::query(&record)
                    .bind(next)
                    .bind(next)
                    .bind(version)
                    .execute(&mut *conn)
                    .await?;
            }
            sqlx::query(&done).bind(version).execute(&mut *conn).await?;
            versions.push(version);
        }
        Ok(versions)
    }
}

fn is_ddl(statement: &str) -> bool {
    let mut words = statement.split_ascii_whitespace();
    let verb = words.next().unwrap_or_default().to_ascii_uppercase();
    let object = words.next().unwrap_or_default().to_ascii_uppercase();
    matches!(verb.as_str(), "CREATE" | "ALTER" | "DROP" | "RENAME")
        && matches!(object.as_str(), "TABLE" | "INDEX" | "UNIQUE")
}

fn already_applied(code: u16) -> bool {
    matches!(code, 1050 | 1051 | 1060 | 1061 | 1091 | 1826 | 3822 | 3940)
}
