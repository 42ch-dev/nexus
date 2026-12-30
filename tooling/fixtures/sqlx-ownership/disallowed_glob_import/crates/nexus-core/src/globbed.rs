use sqlx::*;

pub async fn rows(pool: &sqlx::SqlitePool) -> Result<Vec<(String,)>, sqlx::Error> {
    query_as::<_, (String,)>("SELECT work_id FROM works")
        .fetch_all(pool)
        .await
}
