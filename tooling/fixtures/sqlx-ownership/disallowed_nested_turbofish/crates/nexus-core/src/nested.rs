use sqlx::SqlitePool;

pub async fn scalar(pool: &SqlitePool) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar::<_, Option<i64>>("SELECT COUNT(*) FROM works")
        .fetch_one(pool)
        .await
}
