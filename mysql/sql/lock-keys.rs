use crate::{MySqlTransaction, StoreSchemaError, mysql_table};

/// Lock an application key for the lifetime of this transaction.
pub async fn lock_key(
    transaction: &mut MySqlTransaction<'_>,
    prefix: &str,
    key: &str,
) -> Result<(), StoreSchemaError> {
    let table = mysql_table(prefix, "locks")?;
    let sql =
        format!("INSERT INTO {table}(id) VALUES (SHA2(?, 256)) ON DUPLICATE KEY UPDATE id = id");
    sqlx::query(&sql)
        .bind(key)
        .execute(&mut **transaction)
        .await?;
    Ok(())
}
