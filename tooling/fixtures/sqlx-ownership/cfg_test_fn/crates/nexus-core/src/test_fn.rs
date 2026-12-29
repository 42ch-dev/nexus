use sqlx::SqlitePool;

pub fn prod() -> &'static str {
    "SELECT 1"
}

#[cfg(test)]
fn test_helper(pool: &SqlitePool) {
    sqlx::query("SELECT 1").execute(pool).await.unwrap();
}

#[cfg(test)]
async fn test_helper_async(pool: &SqlitePool) {
    sqlx::query("SELECT 1").execute(pool).await.unwrap();
}
