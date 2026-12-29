use sqlx::SqlitePool;

pub async fn run(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT 1").execute(pool).await?;
    let _count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM works")
        .fetch_one(pool)
        .await?;
    Ok(())
}
