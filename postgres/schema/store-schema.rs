pub use crate::migration_versions::StoreMigration;
use crate::migration_versions::{migration_range, migration_script, validate_migrations};
use crate::postgres::{
    advisory_lock::advisory_lock, read_committed::assert_read_committed_default,
};
use crate::{
    MigrationSqlOptions, PgExecutor, SqlIsolationLevel, SqlTransaction, SqlTransactionOptions,
    quote_postgres_schema,
};

#[derive(Debug, thiserror::Error)]
pub enum StoreSchemaError {
    #[error("invalid store schema or table prefix: {0}")]
    InvalidSchema(String),
    #[error("store migrations need consecutive versions from 1 and nonblank names without NUL")]
    InvalidMigrations,
    #[error("MySQL migration {0} has a name longer than 255 characters")]
    MySqlMigrationName(i32),
    #[error("migration range {from}..{to} is outside 0..{latest} or requests a downgrade")]
    InvalidRange { from: i32, to: i32, latest: i32 },
    #[error("MySQL 8.0.19 or newer is required, server returned {0}")]
    UnsupportedMySql(String),
    #[error("the MySQL connection must select a database")]
    MySqlDatabaseRequired,
    #[error("the MySQL connection must use strict SQL mode")]
    MySqlStrictModeRequired,
    #[error("timed out acquiring MySQL migration lock for {0}")]
    MySqlMigrationLock(String),
    #[error("MySQL migration {0} must consist of individual DDL statements")]
    MySqlMigrationRequiresDdl(i32),
    #[error("invalid stored statement progress for MySQL migration {0}")]
    InvalidMigrationProgress(i32),
    #[error("MySQL migration {version} stopped at statement {statement}: {source}")]
    MySqlMigrationFailed {
        version: i32,
        statement: i32,
        source: sqlx::Error,
    },
    #[error("expected PostgreSQL default transaction isolation read committed, got {0}")]
    UnexpectedIsolation(String),
    #[error("migration {version} was recorded as {actual:?}, expected {expected:?}")]
    MigrationMismatch {
        version: i32,
        actual: String,
        expected: &'static str,
    },
    #[error("store schema {schema} is at version {actual}, version {expected} is required")]
    SchemaBehind {
        schema: String,
        actual: i32,
        expected: i32,
    },
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

#[derive(Clone)]
pub struct StoreSchema {
    schema: String,
    quoted: String,
    migrations: Vec<StoreMigration>,
}

impl StoreSchema {
    pub fn new(
        schema: impl Into<String>,
        migrations: impl Into<Vec<StoreMigration>>,
    ) -> Result<Self, StoreSchemaError> {
        let schema = schema.into();
        let quoted = quote_postgres_schema(&schema)?;
        let migrations = migrations.into();
        validate_migrations(&migrations)?;
        Ok(Self {
            quoted,
            schema,
            migrations,
        })
    }

    pub fn latest(&self) -> i32 {
        self.migrations
            .last()
            .map_or(0, |migration| migration.version)
    }

    pub fn statements(
        &self,
        options: MigrationSqlOptions,
    ) -> Result<Vec<String>, StoreSchemaError> {
        let range = migration_range(self.latest(), options)?;
        let mut statements = Vec::new();
        if range.start == 0 && !range.is_empty() {
            statements.push(format!("CREATE SCHEMA IF NOT EXISTS {}", self.quoted));
            statements.push(self.ledger_ddl());
        }
        for migration in &self.migrations[range] {
            statements.extend((migration.up)(&self.quoted));
            let name = migration.name.replace('\\', "\\\\").replace('\'', "''");
            statements.push(format!(
                "INSERT INTO {}.migrations (version, name) VALUES ({}, E'{name}')",
                self.quoted, migration.version
            ));
        }
        Ok(statements)
    }

    pub fn sql(&self, options: MigrationSqlOptions) -> Result<String, StoreSchemaError> {
        Ok(migration_script(
            "-- PostgreSQL migrations. Apply the statements in one transaction.",
            self.statements(options)?,
            options,
        ))
    }

    fn ledger_ddl(&self) -> String {
        format!(
            "CREATE TABLE IF NOT EXISTS {}.migrations (version integer PRIMARY KEY, name text NOT NULL, applied_at timestamptz NOT NULL DEFAULT now())",
            self.quoted
        )
    }

    async fn has_ledger(&self, tx: &mut SqlTransaction<'_>) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
            .bind(format!("{}.migrations", self.quoted))
            .fetch_one(&mut **tx)
            .await
    }

    pub async fn version(&self, tx: &mut SqlTransaction<'_>) -> Result<i32, StoreSchemaError> {
        if !self.has_ledger(tx).await? {
            return Ok(0);
        }
        let sql = format!(
            "SELECT coalesce(max(version), 0) FROM {}.migrations",
            self.quoted
        );
        Ok(sqlx::query_scalar(&sql).fetch_one(&mut **tx).await?)
    }

    pub async fn assert_migrated(
        &self,
        tx: &mut SqlTransaction<'_>,
    ) -> Result<(), StoreSchemaError> {
        let actual = self.version(tx).await?;
        let expected = self.latest();
        if actual < expected {
            return Err(StoreSchemaError::SchemaBehind {
                schema: self.schema.clone(),
                actual,
                expected,
            });
        }
        Ok(())
    }

    pub async fn ready(&self, db: &PgExecutor, migrate: bool) -> Result<(), StoreSchemaError> {
        let mut tx = db
            .begin(SqlTransactionOptions {
                read_only: true,
                ..Default::default()
            })
            .await?;
        assert_read_committed_default(&mut tx).await?;
        if !migrate {
            self.assert_migrated(&mut tx).await?;
        }
        tx.commit().await?;
        if migrate {
            self.migrate(db).await?;
        }
        Ok(())
    }

    pub async fn migrate(&self, db: &PgExecutor) -> Result<Vec<i32>, StoreSchemaError> {
        let schema = self.clone();
        db.transaction(
            move |tx| {
                Box::pin(async move {
                    advisory_lock(tx, &format!("nest-store-kit:migrate:{}", schema.schema)).await?;
                    let mut applied = Vec::new();
                    if schema.migrations.is_empty() {
                        return Ok(applied);
                    }
                    if !schema.has_ledger(tx).await? {
                        let schema_exists: bool = sqlx::query_scalar(
                        "SELECT EXISTS (SELECT FROM pg_catalog.pg_namespace WHERE nspname = $1)",
                    )
                    .bind(&schema.schema)
                    .fetch_one(&mut **tx)
                    .await?;
                        if !schema_exists {
                            sqlx::query(&format!("CREATE SCHEMA {}", schema.quoted))
                                .execute(&mut **tx)
                                .await?;
                        }
                        sqlx::query(&schema.ledger_ddl()).execute(&mut **tx).await?;
                    }
                    let read = format!(
                        "SELECT name FROM {}.migrations WHERE version = $1",
                        schema.quoted
                    );
                    let insert = format!(
                        "INSERT INTO {}.migrations (version, name) VALUES ($1, $2)",
                        schema.quoted
                    );
                    for migration in &schema.migrations {
                        let recorded: Option<String> = sqlx::query_scalar(&read)
                            .bind(migration.version)
                            .fetch_optional(&mut **tx)
                            .await?;
                        if let Some(actual) = recorded {
                            if actual != migration.name {
                                return Err(StoreSchemaError::MigrationMismatch {
                                    version: migration.version,
                                    actual,
                                    expected: migration.name,
                                });
                            }
                            continue;
                        }
                        for statement in (migration.up)(&schema.quoted) {
                            sqlx::query(&statement).execute(&mut **tx).await?;
                        }
                        sqlx::query(&insert)
                            .bind(migration.version)
                            .bind(migration.name)
                            .execute(&mut **tx)
                            .await?;
                        applied.push(migration.version);
                    }
                    Ok(applied)
                })
            },
            SqlTransactionOptions {
                isolation_level: Some(SqlIsolationLevel::ReadCommitted),
                read_only: false,
            },
        )
        .await
    }
}
