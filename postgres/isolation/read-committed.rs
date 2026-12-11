use crate::{SqlTransaction, StoreSchemaError};

pub async fn assert_read_committed_default(
    tx: &mut SqlTransaction<'_>,
) -> Result<(), StoreSchemaError> {
    let isolation: String = sqlx::query_scalar("SHOW default_transaction_isolation")
        .fetch_one(&mut **tx)
        .await?;
    if isolation == "read committed" {
        Ok(())
    } else {
        Err(StoreSchemaError::UnexpectedIsolation(isolation))
    }
}
