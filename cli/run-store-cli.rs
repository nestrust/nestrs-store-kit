use crate::{
    MigrationSqlOptions, MySqlExecutor, MySqlStoreSchema, PgExecutor, StoreMigration, StoreSchema,
    StoreSchemaError,
};
use std::str::FromStr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SqlDialect {
    Postgres,
    MySql,
}

impl SqlDialect {
    pub fn from_url(url: &str) -> Result<Self, CliError> {
        let scheme = url.split_once("://").map_or("", |(scheme, _)| scheme);
        scheme.parse()
    }
}

impl FromStr for SqlDialect {
    type Err = CliError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "postgres" | "postgresql" => Ok(Self::Postgres),
            "mysql" => Ok(Self::MySql),
            _ => Err(CliError::Usage("expected dialect postgres or mysql".into())),
        }
    }
}

#[derive(Clone, Copy)]
pub struct CliStoreSchema {
    pub dialect: SqlDialect,
    pub default_schema: &'static str,
    pub migrations: &'static [StoreMigration],
}

#[derive(Debug, PartialEq, Eq)]
pub struct CliOutput {
    pub text: String,
    pub code: u8,
}

#[derive(Debug, thiserror::Error)]
pub enum CliError {
    #[error("{0}")]
    Usage(String),
    #[error("could not connect to {0:?} with the supplied database URL")]
    Connect(SqlDialect),
    #[error(transparent)]
    Schema(#[from] StoreSchemaError),
}

#[derive(Default)]
struct Args {
    command: Option<String>,
    url: Option<String>,
    schema: Option<String>,
    dialect: Option<SqlDialect>,
    from: Option<i32>,
    to: Option<i32>,
    statement_breakpoints: bool,
    help: bool,
}

impl Args {
    fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, CliError> {
        let mut parsed = Self::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let (flag, inline) = arg
                .split_once('=')
                .map_or((arg.as_str(), None), |(name, value)| (name, Some(value)));
            let mut value = || {
                inline
                    .map(str::to_owned)
                    .or_else(|| args.next())
                    .filter(|value| !value.is_empty() && !value.starts_with("--"))
                    .ok_or_else(|| CliError::Usage(format!("{flag} requires a value")))
            };
            match flag {
                "--help" | "-h" if inline.is_none() => parsed.help = true,
                "--url" if parsed.url.is_none() => parsed.url = Some(value()?),
                "--schema" if parsed.schema.is_none() => parsed.schema = Some(value()?),
                "--dialect" if parsed.dialect.is_none() => parsed.dialect = Some(value()?.parse()?),
                "--from" if parsed.from.is_none() => parsed.from = Some(version(&value()?, flag)?),
                "--to" if parsed.to.is_none() => parsed.to = Some(version(&value()?, flag)?),
                "--statement-breakpoints" if inline.is_none() && !parsed.statement_breakpoints => {
                    parsed.statement_breakpoints = true;
                }
                "help" | "sql" | "status" | "migrate"
                    if inline.is_none() && parsed.command.is_none() =>
                {
                    parsed.command = Some(arg);
                }
                _ if arg.starts_with('-') => {
                    return Err(CliError::Usage(format!(
                        "unknown or repeated option {flag}"
                    )));
                }
                _ => {
                    return Err(CliError::Usage(
                        "expected a single command: sql, status, migrate or help".into(),
                    ));
                }
            }
        }
        Ok(parsed)
    }
}

fn version(value: &str, option: &str) -> Result<i32, CliError> {
    value
        .parse()
        .ok()
        .filter(|version| *version >= 0)
        .ok_or_else(|| CliError::Usage(format!("{option} must be a nonnegative version")))
}

pub async fn run_store_cli(
    command: &str,
    schemas: &[CliStoreSchema],
    args: impl IntoIterator<Item = String>,
    default_url: Option<&str>,
) -> Result<CliOutput, CliError> {
    let Some(first) = schemas.first() else {
        return Err(CliError::Usage(
            "at least one migration schema is required".into(),
        ));
    };
    if schemas.iter().enumerate().any(|(index, schema)| {
        schemas[..index]
            .iter()
            .any(|other| other.dialect == schema.dialect)
    }) {
        return Err(CliError::Usage(
            "provide one migration schema per dialect".into(),
        ));
    }

    let args = Args::parse(args)?;
    let usage = || {
        format!(
            "Usage: {command} <migrate|status|sql> [options]\n\n\
         migrate   Apply pending migrations\n\
         status    Print the applied and required versions\n\
         sql       Print migration SQL without connecting to the database\n\n\
         --url <url>                  Database URL, defaults to DATABASE_URL\n\
         --schema <name>              PostgreSQL schema or MySQL table prefix\n\
         --dialect <postgres|mysql>   SQL output dialect\n\
         --from <n> --to <n>          SQL version range, defaults to zero through latest\n\
         --statement-breakpoints     Add Drizzle separators to SQL output\n"
        )
    };
    if args.help || args.command.as_deref() == Some("help") {
        return Ok(CliOutput {
            text: usage(),
            code: 0,
        });
    }
    let Some(action) = args.command.as_deref() else {
        return Err(CliError::Usage(usage()));
    };
    let sql = action == "sql";
    if !sql
        && (args.dialect.is_some()
            || args.from.is_some()
            || args.to.is_some()
            || args.statement_breakpoints)
    {
        return Err(CliError::Usage(
            "--dialect, --from, --to and --statement-breakpoints apply to sql".into(),
        ));
    }
    let url = args.url.as_deref().or(default_url);
    let dialect = if sql {
        args.dialect.unwrap_or_else(|| {
            schemas
                .iter()
                .find(|schema| schema.dialect == SqlDialect::Postgres)
                .map_or(first.dialect, |schema| schema.dialect)
        })
    } else {
        SqlDialect::from_url(
            url.ok_or_else(|| CliError::Usage("pass --url or set DATABASE_URL".into()))?,
        )?
    };
    let descriptor = schemas
        .iter()
        .find(|schema| schema.dialect == dialect)
        .ok_or_else(|| CliError::Usage(format!("no migration schema for {dialect:?}")))?;
    let name = args.schema.as_deref().unwrap_or(descriptor.default_schema);
    let options = MigrationSqlOptions {
        from: args.from.unwrap_or(0),
        to: args.to,
        statement_breakpoints: args.statement_breakpoints,
    };

    match dialect {
        SqlDialect::Postgres => {
            let schema = StoreSchema::new(name, descriptor.migrations.to_vec())?;
            if sql {
                return Ok(CliOutput {
                    text: schema.sql(options)?,
                    code: 0,
                });
            }
            let db = PgExecutor::connect(url.expect("online CLI needs URL"), 1)
                .await
                .map_err(|_| CliError::Connect(dialect))?;
            let result = async {
                let applied = if action == "migrate" {
                    schema.migrate(&db).await?
                } else {
                    Vec::new()
                };
                let mut tx = db.begin(Default::default()).await?;
                let current = schema.version(&mut tx).await?;
                tx.commit().await?;
                Ok(outcome(action, name, current, schema.latest(), applied))
            }
            .await;
            db.pool().close().await;
            result.map_err(CliError::Schema)
        }
        SqlDialect::MySql => {
            let schema = MySqlStoreSchema::new(name, descriptor.migrations.to_vec())?;
            if sql {
                return Ok(CliOutput {
                    text: schema.sql(options)?,
                    code: 0,
                });
            }
            let db = MySqlExecutor::connect(url.expect("online CLI needs URL"), 1)
                .await
                .map_err(|_| CliError::Connect(dialect))?;
            let result = async {
                let applied = if action == "migrate" {
                    schema.migrate(&db).await?
                } else {
                    Vec::new()
                };
                let current = schema.version(&db).await?;
                Ok(outcome(action, name, current, schema.latest(), applied))
            }
            .await;
            db.pool().close().await;
            result.map_err(CliError::Schema)
        }
    }
}

fn outcome(action: &str, name: &str, current: i32, latest: i32, applied: Vec<i32>) -> CliOutput {
    let text = match action {
        "migrate" if applied.is_empty() => {
            format!("Schema \"{name}\" is up to date (version {current}).\n")
        }
        "migrate" => {
            let applied = applied
                .iter()
                .map(i32::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            format!("Migrated schema \"{name}\" to version {current} (applied {applied}).\n")
        }
        _ => format!("Schema \"{name}\" is at version {current}; required version {latest}.\n"),
    };
    CliOutput {
        text,
        code: u8::from(current < latest),
    }
}
