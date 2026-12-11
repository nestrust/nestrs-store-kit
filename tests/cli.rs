use nest_store_kit::{
    StoreMigration,
    cli::{CliStoreSchema, SqlDialect, run_store_cli},
};

const PG: &[StoreMigration] = &[StoreMigration {
    version: 1,
    name: "customer's record",
    up: |schema| {
        vec![format!(
            "CREATE TABLE {schema}.records (id integer PRIMARY KEY)"
        )]
    },
}];

const MYSQL: &[StoreMigration] = &[StoreMigration {
    version: 1,
    name: "customer's record",
    up: |prefix| {
        vec![format!(
            "CREATE TABLE `{prefix}_records` (id int PRIMARY KEY)"
        )]
    },
}];

const SCHEMAS: &[CliStoreSchema] = &[
    CliStoreSchema {
        dialect: SqlDialect::Postgres,
        default_schema: "records",
        migrations: PG,
    },
    CliStoreSchema {
        dialect: SqlDialect::MySql,
        default_schema: "records",
        migrations: MYSQL,
    },
];

async fn cli(
    args: &[&str],
) -> Result<nest_store_kit::cli::CliOutput, nest_store_kit::cli::CliError> {
    run_store_cli(
        "test-store",
        SCHEMAS,
        args.iter().map(|arg| (*arg).into()),
        None,
    )
    .await
}

#[tokio::test]
async fn sql_exports_each_dialect_offline_and_quotes_migration_names() {
    let postgres = cli(&["sql", "--schema", "ledger", "--statement-breakpoints"])
        .await
        .unwrap();
    assert_eq!(postgres.code, 0);
    assert!(postgres.text.contains("CREATE TABLE \"ledger\".records"));
    assert!(postgres.text.contains("E'customer''s record'"));
    assert!(postgres.text.contains("--> statement-breakpoint"));
    let mysql = cli(&["sql", "--dialect=mysql", "--schema=ledger"])
        .await
        .unwrap();
    assert!(mysql.text.contains("CREATE TABLE `ledger_records`"));
    assert!(
        mysql
            .text
            .contains("CONVERT(X'637573746f6d65722773207265636f7264' USING utf8mb4)")
    );
}

#[tokio::test]
async fn validates_schema_range_and_online_cli_arguments() {
    let sql = cli(&["sql", "--from", "1", "--to", "1"]).await.unwrap();
    assert!(!sql.text.contains("CREATE TABLE"));
    for args in [
        &["sql", "--from", "1", "--to", "0"][..],
        &["sql", "--schema", "invalid-schema"][..],
        &["status", "--dialect", "mysql"][..],
        &["migrate"][..],
        &["sql", "--schema"][..],
    ] {
        assert!(cli(args).await.is_err(), "{args:?}");
    }
}
