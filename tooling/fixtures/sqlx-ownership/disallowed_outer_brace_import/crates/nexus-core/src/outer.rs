use {sqlx::{query, SqlitePool}};

pub async fn load(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    query("SELECT 1").execute(pool).await?;
    query("SELECT 2").execute(pool).await?;
    Ok(())
}
