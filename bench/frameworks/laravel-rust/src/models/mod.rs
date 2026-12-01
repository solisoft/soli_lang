//! The two tables the shared harness creates and seeds (`seed.sh`): nothing here
//! creates schema. Neither table has timestamps, so the models declare none.

use laravel::model::model;

/// The 50-row read dataset.
#[model(table = "posts")]
pub struct Post {
    pub id: i64,
    pub title: String,
    pub views: i64,
}

/// The write dataset (800,000 rows by default, `WPOOL`).
#[model(table = "wposts")]
pub struct Wpost {
    pub id: i64,
    pub title: String,
    pub views: i64,
}
