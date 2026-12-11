pub use crate::TransactionFuture;
use crate::{SqlTransaction, SqlTransactionOptions};
use sqlx::Error;
use sqlx::postgres::{PgPool, PgPoolOptions};

#[derive(Clone, Debug)]
pub struct PgExecutor {
    pool: PgPool,
}

pub fn from_pg(pool: PgPool) -> PgExecutor {
    PgExecutor { pool }
}

impl PgExecutor {
    pub async fn connect(url: &str, max_connections: u32) -> Result<Self, Error> {
        Ok(from_pg(
            PgPoolOptions::new()
                .max_connections(max_connections)
                .connect(url)
                .await?,
        ))
    }

    /// SQLx's typed query and execute APIs use this pool directly.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    pub async fn begin(
        &self,
        options: SqlTransactionOptions,
    ) -> Result<SqlTransaction<'static>, Error> {
        let mut sql = String::from("BEGIN");
        if let Some(level) = options.isolation_level {
            sql.push_str(" ISOLATION LEVEL ");
            sql.push_str(level.sql());
        }
        if options.read_only {
            sql.push_str(" READ ONLY");
        }
        self.pool.begin_with(sql).await
    }

    pub async fn transaction<T, E>(
        &self,
        work: impl for<'tx> FnOnce(&'tx mut SqlTransaction<'static>) -> TransactionFuture<'tx, T, E>
        + Send,
        options: SqlTransactionOptions,
    ) -> Result<T, E>
    where
        E: From<Error>,
    {
        let mut tx = self.begin(options).await?;
        let result = match work(&mut tx).await {
            Ok(result) => result,
            Err(error) => {
                let _ = tx.rollback().await;
                return Err(error);
            }
        };
        // A PostgreSQL COMMIT on an aborted transaction reports a rollback as
        // a successful command. Check that work left the transaction usable.
        sqlx::query("SELECT 1").execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(result)
    }
}
