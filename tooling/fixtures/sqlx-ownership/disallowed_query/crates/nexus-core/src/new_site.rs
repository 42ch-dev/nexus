use sqlx::SqlitePool;

pub async fn load(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT 1").execute(pool).await?;
    Ok(())
}

pub async fn rows(pool: &SqlitePool) -> Result<Vec<(String,)>, sqlx::Error> {
    sqlx::query_as::<_, (String,)>("SELECT work_id FROM works")
        .fetch_all(pool)
        .await
}
