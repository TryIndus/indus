// Required integration test: missing Docker/database configuration is a failure.
use indus_market_data::persistence::PostgresStore;
use mdload::{Generator, Ledger, Plan, normalized, save};
#[path = "../src/measure.rs"]
#[allow(dead_code)]
mod measure;

#[tokio::test]
async fn reconciles_real_durable_rows_and_detects_corruption() {
    let admin_url=std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL must point at the disposable load-test PostgreSQL; integration tests never skip");
    let admin = sqlx::PgPool::connect(&admin_url)
        .await
        .expect("disposable PostgreSQL must be available");
    let suffix = mdload::now_ns();
    let name = format!("mdload_test_{suffix}");
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await
        .unwrap();
    let (prefix, _) = admin_url.rsplit_once('/').unwrap();
    let url = format!("{prefix}/{name}");
    let out = std::env::temp_dir().join(&name);
    std::fs::create_dir(&out).unwrap();
    let plan = Plan {
        rate: 50,
        seconds: 2,
        ..Plan::default()
    };
    save(&out.join("plan.json"), &plan).unwrap();
    let store = PostgresStore::connect(&url).await.unwrap();
    let mut generator = Generator::new(plan);
    let mut ledger = Ledger::create(&out.join("send-times.bin"), 100).unwrap();
    for seq in 1..=100 {
        let event = normalized(&generator.event(seq)).unwrap();
        ledger.sent(seq, mdload::now_ns()).unwrap();
        store.persist_direct(&event).await.unwrap();
        assert_eq!(
            store.persist_direct(&event).await.unwrap(),
            indus_market_data::persistence::PersistOutcome::Duplicate
        );
    }
    let result = measure::reconcile(&out, &url).await.unwrap();
    assert_eq!(result["matched"], 100);
    assert_eq!(result["missing"], 0);
    assert_eq!(result["unexpected"], 0);
    assert_eq!(result["field_mismatches"], 0);
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::query(
        "UPDATE market_data.quotes SET bid_price=0, ask_price=0 WHERE provider_sequence=100",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE market_data.bars SET close_price=0 WHERE provider_sequence=100")
        .execute(&pool)
        .await
        .unwrap();
    let result = measure::reconcile(&out, &url).await.unwrap();
    assert_eq!(result["field_mismatches"], 1);
    let extra = normalized(&generator.event(101)).unwrap();
    store.persist_direct(&extra).await.unwrap();
    let result = measure::reconcile(&out, &url).await.unwrap();
    assert_eq!(result["unexpected"], 1);
    sqlx::query("DELETE FROM market_data.consumed_events WHERE event_id IN (SELECT event_id FROM market_data.quotes WHERE provider_sequence=1 UNION ALL SELECT event_id FROM market_data.bars WHERE provider_sequence=1)").execute(&pool).await.unwrap();
    let result = measure::reconcile(&out, &url).await.unwrap();
    assert_eq!(result["missing"], 1);
    pool.close().await;
    drop(store);
    sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .execute(&admin)
        .await
        .unwrap();
    std::fs::remove_dir_all(out).unwrap();
}
