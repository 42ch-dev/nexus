use sqlx::{query_as, query_scalar, SqlitePool};

pub async fn rows(pool: &SqlitePool) -> Result<Vec<(String,)>, sqlx::Error> {
    query_as::<_, (String,)>("SELECT work_id FROM works")
        .fetch_all(pool)
        .await
}

pub async fn count(pool: &SqlitePool) -> Result<i64, sqlx::Error> {
    query_scalar!("SELECT COUNT(*) FROM works")
        .fetch_one(pool)
        .await
}
