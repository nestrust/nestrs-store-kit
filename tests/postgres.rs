use nest_store_kit::{PgExecutor, StoreMigration, StoreSchema, StoreSchemaError, sqlx};

#[tokio::test]
#[ignore = "requires ORDERS_STORE_KIT_TEST_URL pointing to an empty PostgreSQL test database"]
async fn migrations_are_atomic_and_concurrent_executors_share_the_ledger() {
    let url = std::env::var("ORDERS_STORE_KIT_TEST_URL").unwrap();
    let db = PgExecutor::connect(&url, 4).await.unwrap();
    let first = StoreMigration {
        version: 1,
        name: "records",
        up: |schema| {
            vec![format!(
                "CREATE TABLE {schema}.records (id integer PRIMARY KEY)"
            )]
        },
    };
    let schema = StoreSchema::new("store_kit_contract", vec![first]).unwrap();
    assert!(matches!(
        schema.ready(&db, false).await,
        Err(StoreSchemaError::SchemaBehind {
            actual: 0,
            expected: 1,
            ..
        })
    ));
    let (left, right) = tokio::join!(schema.migrate(&db), schema.migrate(&db));
    let mut applied = left.unwrap();
    applied.extend(right.unwrap());
    assert_eq!(applied, [1]);
    schema.ready(&db, false).await.unwrap();

    let second = StoreMigration {
        version: 2,
        name: "failed_migration",
        up: |schema| {
            vec![
                format!("INSERT INTO {schema}.records VALUES (1)"),
                format!("INSERT INTO {schema}.records VALUES (1)"),
            ]
        },
    };
    let failed = StoreSchema::new("store_kit_contract", vec![first, second]).unwrap();
    assert!(failed.migrate(&db).await.is_err());
    assert!(matches!(
        failed.ready(&db, false).await,
        Err(StoreSchemaError::SchemaBehind {
            actual: 1,
            expected: 2,
            ..
        })
    ));
    let records: i64 = sqlx::query_scalar("SELECT count(*) FROM store_kit_contract.records")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(records, 0);

    let mismatch = StoreSchema::new(
        "store_kit_contract",
        vec![StoreMigration {
            name: "different_history",
            ..first
        }],
    )
    .unwrap();
    assert!(matches!(
        mismatch.migrate(&db).await,
        Err(StoreSchemaError::MigrationMismatch { version: 1, .. })
    ));

    let aborted = db
        .transaction(
            |tx| {
                Box::pin(async move {
                    let _ = sqlx::query("SELECT 1 / 0").execute(&mut **tx).await;
                    Ok::<_, sqlx::Error>(())
                })
            },
            Default::default(),
        )
        .await;
    assert!(
        aborted.is_err(),
        "an aborted transaction cannot report a commit"
    );
}
