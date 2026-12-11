use crate::StoreSchemaError;
use sqlx::MySqlConnection;

pub async fn check_server(conn: &mut MySqlConnection) -> Result<(), StoreSchemaError> {
    let (version, mode, database): (String, String, Option<String>) =
        sqlx::query_as("SELECT VERSION(), @@session.sql_mode, DATABASE()")
            .fetch_one(conn)
            .await?;
    let mut parts = version.split(['.', '-']).take(3);
    let parsed = (
        parts.next().and_then(|p| p.parse::<u32>().ok()),
        parts.next().and_then(|p| p.parse::<u32>().ok()),
        parts.next().and_then(|p| p.parse::<u32>().ok()),
    );
    if version.to_ascii_lowercase().contains("mariadb")
        || !matches!(parsed, (Some(major), Some(minor), Some(patch)) if (major, minor, patch) >= (8, 0, 19))
    {
        return Err(StoreSchemaError::UnsupportedMySql(version));
    }
    if database.is_none() {
        return Err(StoreSchemaError::MySqlDatabaseRequired);
    }
    if !mode
        .split(',')
        .any(|value| matches!(value, "STRICT_TRANS_TABLES" | "STRICT_ALL_TABLES"))
    {
        return Err(StoreSchemaError::MySqlStrictModeRequired);
    }
    Ok(())
}
