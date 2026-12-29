mod helpers;

use sqlx::SqlitePool;

#[tokio::test]
async fn query_in_submodule_test_file(pool: &SqlitePool) {
    sqlx::query("SELECT 1").execute(pool).await.unwrap();
}
