use sqlx::SqlitePool;

pub async fn query_under_not_test(pool: &SqlitePool) {
    sqlx::query("SELECT 1").execute(pool).await.unwrap();
}
