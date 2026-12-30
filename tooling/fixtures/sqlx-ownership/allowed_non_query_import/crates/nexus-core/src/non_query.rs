use sqlx as db;
use sqlx::{Sqlite, SqlitePool};

pub async fn load(pool: &SqlitePool) -> Result<(), db::Error> {
    let _: Option<Sqlite> = None;
    let _ = pool;
    Ok(())
}
