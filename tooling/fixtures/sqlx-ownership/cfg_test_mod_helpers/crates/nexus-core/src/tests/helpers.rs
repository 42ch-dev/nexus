mod nested;

use sqlx::SqlitePool;

pub async fn query_in_helper(pool: &SqlitePool) {
    sqlx::query("SELECT 1").execute(pool).await.unwrap();
}
