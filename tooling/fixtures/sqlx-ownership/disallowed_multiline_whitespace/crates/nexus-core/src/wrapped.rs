use sqlx::SqlitePool;

pub async fn wrapped(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx
        :: query
        ("SELECT 1")
        .execute(pool)
        .await?;
    sqlx :: query_scalar :: <
        _,
        Option<i64>
    > ("SELECT COUNT(*) FROM works")
        .fetch_one(pool)
        .await?;
    sqlx::query ! ("SELECT 1")
        .execute(pool)
        .await?;
    Ok(())
}
