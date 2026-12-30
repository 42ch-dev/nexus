use sqlx as s;
use sqlx::SqlitePool;

pub async fn load(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    s::query("SELECT 1").execute(pool).await?;
    Ok(())
}

pub async fn count(pool: &SqlitePool) -> Result<i64, sqlx::Error> {
    s::query_scalar!("SELECT COUNT(*) FROM works")
        .fetch_one(pool)
        .await
}
