//! The same matched workloads every other stack serves.

use std::sync::LazyLock;

use laravel::db::{self, FromRow};
use laravel::http::{IntoResponse, Json, StatusCode};
use laravel::view::{View, data, view};
use serde::Serialize;

use crate::models::{Post, Wpost};

/// One row of the read workloads, `{id, title, views}` in that key order.
#[derive(Serialize, FromRow)]
pub struct Row {
    id: i64,
    title: String,
    views: i64,
}

/// `WPOOL` (default 800,000) is the size of the write table, read once at boot.
static WPOOL: LazyLock<i64> = LazyLock::new(|| {
    std::env::var("WPOOL")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(800_000)
});

/// 50 in-memory rows, identical to the other stacks.
fn rows() -> Vec<Row> {
    (1..=50)
        .map(|i| Row {
            id: i,
            title: format!("Post title {i}"),
            views: i * 7,
        })
        .collect()
}

/// Projection without hydrating models: the query builder on the model's
/// table, the analogue of Eloquent's `toBase()->select(...)`, Rails' and Soli's
/// `pluck`, Sequelize's `raw: true` and Django's `.values()`. Laravel Rust's
/// model query has no `select` ("a model needs every column"), so the
/// projection is `db::table` + a `FromRow` struct. `/db-hydrated` is the model
/// form, measured as a reference.
async fn db_rows() -> laravel::Result<Vec<Row>> {
    db::table("posts").select(["id", "title", "views"]).get().await
}

// GET /json
pub async fn json_only() -> Json<Vec<Row>> {
    Json(rows())
}

// GET /template
pub async fn template_only() -> View {
    let items = rows();
    view("posts.list", data! { title => "Posts", items })
}

// GET /db
pub async fn db_json() -> laravel::Result<Json<Vec<Row>>> {
    Ok(Json(db_rows().await?))
}

// GET /db-template
pub async fn db_template() -> laravel::Result<View> {
    let items = db_rows().await?;
    Ok(view("posts.list", data! { title => "Posts", items }))
}

// GET /db-hydrated — reference: the model query, 50 `Post` models.
pub async fn db_hydrated() -> laravel::Result<Json<Vec<Post>>> {
    Ok(Json(Post::query().get().await?))
}

// ---- Writes: one operation per request against `wposts` ----
// Keys are drawn from 1..=WPOOL like every other stack.

fn wkey() -> i64 {
    fastrand::i64(1..=*WPOOL)
}

// POST /w
pub async fn w_create() -> laravel::Result<impl IntoResponse> {
    Wpost::create().title("Post title 0").views(7).await?;
    Ok((StatusCode::CREATED, ""))
}

// PATCH /w
pub async fn w_update() -> laravel::Result<impl IntoResponse> {
    Wpost::query()
        .filter(Wpost::id.eq(wkey()))
        .update()
        .views(42)
        .await?;
    Ok((StatusCode::OK, ""))
}

// DELETE /w
pub async fn w_delete() -> laravel::Result<impl IntoResponse> {
    Wpost::query().filter(Wpost::id.eq(wkey())).delete().await?;
    Ok((StatusCode::OK, ""))
}
