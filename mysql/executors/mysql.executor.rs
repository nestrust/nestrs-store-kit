use crate::{SqlTransactionOptions, TransactionFuture};
use sqlx::mysql::{MySqlPool, MySqlPoolOptions};
use sqlx::{Error, MySql};

pub type MySqlTransaction<'connection> = sqlx::Transaction<'connection, MySql>;

#[derive(Clone, Debug)]
pub struct MySqlExecutor {
    pool: MySqlPool,
}

pub fn from_mysql(pool: MySqlPool) -> MySqlExecutor {
    MySqlExecutor { pool }
}

impl MySqlExecutor {
    pub async fn connect(url: &str, max_connections: u32) -> Result<Self, Error> {
        Ok(from_mysql(
            MySqlPoolOptions::new()
                .max_connections(max_connections)
                .after_connect(|conn, _| {
                    Box::pin(async move {
                        sqlx::query("SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED")
                            .execute(conn)
                            .await?;
                        Ok(())
                    })
                })
                .connect(url)
                .await?,
        ))
    }

    pub fn pool(&self) -> &MySqlPool {
        &self.pool
    }

    pub async fn begin(
        &self,
        options: SqlTransactionOptions,
    ) -> Result<MySqlTransaction<'static>, Error> {
        let begin = if options.read_only {
            "START TRANSACTION READ ONLY"
        } else {
            "START TRANSACTION"
        };
        match options.isolation_level {
            None => self.pool.begin_with(begin).await,
            Some(level) => {
                // Keep SET and START on one checkout even if the caller cancels.
                // A returned but abandoned transaction is rolled back by SQLx.
                let pool = self.pool.clone();
                let sql = format!("SET TRANSACTION ISOLATION LEVEL {}; {begin}", level.sql());
                tokio::spawn(async move { pool.begin_with(sql).await })
                    .await
                    .map_err(|error| Error::Io(std::io::Error::other(error)))?
            }
        }
    }

    pub async fn transaction<T, E>(
        &self,
        work: impl for<'tx> FnOnce(&'tx mut MySqlTransaction<'static>) -> TransactionFuture<'tx, T, E>
        + Send,
        options: SqlTransactionOptions,
    ) -> Result<T, E>
    where
        E: From<Error>,
    {
        let mut tx = self.begin(options).await?;
        match work(&mut tx).await {
            Ok(result) => {
                tx.commit().await?;
                Ok(result)
            }
            Err(error) => {
                let _ = tx.rollback().await;
                Err(error)
            }
        }
    }
}
