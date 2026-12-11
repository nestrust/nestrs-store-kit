use crate::StoreSchemaError;

#[derive(Clone, Copy, Debug)]
pub struct StoreMigration {
    pub version: i32,
    pub name: &'static str,
    /// Returns trusted statements. PostgreSQL gets a quoted schema, MySQL an
    /// already validated table prefix without backticks.
    pub up: fn(&str) -> Vec<String>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MigrationSqlOptions {
    pub from: i32,
    pub to: Option<i32>,
    pub statement_breakpoints: bool,
}

pub(crate) fn validate_migrations(migrations: &[StoreMigration]) -> Result<(), StoreSchemaError> {
    if migrations.iter().zip(1..).any(|(migration, version)| {
        migration.version != version
            || migration.name.trim().is_empty()
            || migration.name.contains('\0')
    }) {
        return Err(StoreSchemaError::InvalidMigrations);
    }
    Ok(())
}

pub fn valid_identifier(name: &str, max: usize) -> bool {
    !name.is_empty()
        && name.len() <= max
        && name.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_lowercase() || byte == b'_' || (index > 0 && byte.is_ascii_digit())
        })
}

pub fn quote_postgres_schema(name: &str) -> Result<String, StoreSchemaError> {
    if !valid_identifier(name, 63) || name.starts_with("pg_") || name == "information_schema" {
        return Err(StoreSchemaError::InvalidSchema(name.into()));
    }
    Ok(format!("\"{name}\""))
}

pub fn mysql_table(prefix: &str, suffix: &str) -> Result<String, StoreSchemaError> {
    if !valid_identifier(prefix, 48) || !valid_identifier(suffix, 15) {
        return Err(StoreSchemaError::InvalidSchema(format!(
            "{prefix}_{suffix}"
        )));
    }
    Ok(format!("`{prefix}_{suffix}`"))
}

pub(crate) fn migration_range(
    latest: i32,
    options: MigrationSqlOptions,
) -> Result<std::ops::Range<usize>, StoreSchemaError> {
    let to = options.to.unwrap_or(latest);
    if options.from < 0 || to < options.from || to > latest {
        return Err(StoreSchemaError::InvalidRange {
            from: options.from,
            to,
            latest,
        });
    }
    Ok(options.from as usize..to as usize)
}

pub(crate) fn migration_script(
    header: &str,
    statements: Vec<String>,
    options: MigrationSqlOptions,
) -> String {
    let separator = if options.statement_breakpoints {
        "\n--> statement-breakpoint\n"
    } else {
        "\n\n"
    };
    let statements = statements
        .into_iter()
        .map(|sql| format!("{};", sql.trim_end().trim_end_matches(';')))
        .collect::<Vec<_>>()
        .join(separator);
    format!("{header}\n\n{statements}\n")
}
