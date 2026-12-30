use sqlx::query_as as q;
use sqlx::SqlitePool;

pub async fn rows(pool: &SqlitePool) -> Result<Vec<(String,)>, sqlx::Error> {
    q::<_, (String,)>("SELECT work_id FROM works")
        .fetch_all(pool)
        .await
}
