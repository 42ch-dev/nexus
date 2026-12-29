use sqlx::SqlitePool;

pub async fn twice(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT 1").execute(pool).await?; sqlx::query("SELECT 2").execute(pool).await?;
    Ok(())
}
