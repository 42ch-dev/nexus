use sqlx::SqlitePool;
use sqlx::query as q;

pub async fn load(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    q("SELECT 1").execute(pool).await?;
    Ok(())
}
