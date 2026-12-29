use sqlx::SqlitePool;

pub async fn production_query(pool: &SqlitePool) {
    sqlx::query("SELECT 1").execute(pool).await.unwrap();
}
