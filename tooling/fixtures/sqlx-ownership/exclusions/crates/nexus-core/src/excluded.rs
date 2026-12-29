use sqlx::SqlitePool;

// sqlx::query("comment")
/* sqlx::query("block comment") */
pub const NOTE: &str = "sqlx::query(\"string\")";
pub const RAW: &str = r#"sqlx::query("raw")"#;

pub async fn prod(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let _ = pool;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn query_in_test_module() {
        sqlx::query("SELECT 1").execute(pool).await.unwrap();
    }
}
