use sqlx::SqlitePool;

/* outer /* inner */ " */
pub async fn load(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT 1").execute(pool).await?;
    Ok(())
}
