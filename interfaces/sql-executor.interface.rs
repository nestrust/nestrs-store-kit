use std::{future::Future, pin::Pin};

pub type SqlTransaction<'connection> = sqlx::Transaction<'connection, sqlx::Postgres>;
pub type TransactionFuture<'tx, T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'tx>>;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SqlTransactionOptions {
    pub isolation_level: Option<SqlIsolationLevel>,
    pub read_only: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SqlIsolationLevel {
    ReadUncommitted,
    ReadCommitted,
    RepeatableRead,
    Serializable,
}

impl SqlIsolationLevel {
    pub(crate) fn sql(self) -> &'static str {
        match self {
            Self::ReadUncommitted => "READ UNCOMMITTED",
            Self::ReadCommitted => "READ COMMITTED",
            Self::RepeatableRead => "REPEATABLE READ",
            Self::Serializable => "SERIALIZABLE",
        }
    }
}
