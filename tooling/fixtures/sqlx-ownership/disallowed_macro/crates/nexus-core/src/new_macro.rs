use sqlx::SqlitePool;

pub async fn insert(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::query!("INSERT INTO works (work_id) VALUES (?)", "wrk_1")
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn count(pool: &SqlitePool) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar!("SELECT COUNT(*) FROM works")
        .fetch_one(pool)
        .await
}
