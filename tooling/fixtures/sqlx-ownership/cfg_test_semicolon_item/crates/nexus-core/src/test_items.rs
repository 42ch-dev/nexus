#[cfg(test)]
use sqlx::query_scalar;

#[cfg(test)] use sqlx::query as q;

#[cfg(test)]
struct Unit;

#[cfg(test)]
trait TestTrait;

pub fn prod() -> &'static str {
    "SELECT 1"
}
