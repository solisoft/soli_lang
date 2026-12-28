use askama::Template;

use axum::{Json, Router, extract::State, http::StatusCode, response::Html, routing::{get, post}};

use rand::RngExt;

use sea_orm::{ActiveValue::Set, ConnectOptions, Database, DatabaseConnection, DbErr, FromQueryResult, QuerySelect, entity::prelude::*, sea_query::Expr};

use serde::Serialize;

use tokio::net::TcpListener;

pub mod posts {
    #[allow(unused_imports)] use super::*;
    #[derive(Clone, Debug, DeriveEntityModel)]
    #[sea_orm(table_name = "posts")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub title: String,
        pub views: i32,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
    }

    impl ActiveModelBehavior for ActiveModel {
    }
}

pub mod wposts {
    #[allow(unused_imports)] use super::*;
    #[derive(Clone, Debug, DeriveEntityModel)]
    #[sea_orm(table_name = "wposts")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub title: String,
        pub views: i32,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
    }

    impl ActiveModelBehavior for ActiveModel {
    }
}

#[derive(Serialize, FromQueryResult)]
pub struct Row {
    id: i32,
    title: String,
    views: i32,
}

#[derive(Template)]
#[template(path = "list.html")]
pub struct Page {
    title: &'static str,
    items: Vec<Row>,
}

#[derive(Clone)]
pub struct App {
    db: DatabaseConnection,
    pool: i32,
}

impl App {
    pub fn key(&self) -> i32 {
        rand::rng().random_range(1..=self.pool)
    }
}

pub fn failure<E: std::fmt::Display>(error: E) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
}

pub type Answer<T> = Result<T, (StatusCode, String)>;

pub fn env(name: &str, fallback: &str) -> String {
    std::env::var(name).unwrap_or(fallback.to_string())
}

pub fn rows() -> Vec<Row> {
    (1..=50).map(|i| {
        Row { id: i, title: format!("Post title {i}"), views: i * 7 }
    }).collect()
}

pub async fn db_rows(db: &DatabaseConnection) -> Result<Vec<Row>, DbErr> {
    posts::Entity::find().select_only().columns([posts::Column::Id, posts::Column::Title, posts::Column::Views]).into_model::<Row>().all(db).await
}

pub fn page(items: Vec<Row>) -> Answer<Html<String>> {
    let view = Page { title: "Posts", items: items };
    let html = view.render().map_err(failure)?;
    Ok(Html(html))
}

pub async fn json() -> Json<Vec<Row>> {
    Json(rows())
}

pub async fn template() -> Answer<Html<String>> {
    page(rows())
}

pub async fn db_json(State(app): State<App>) -> Answer<Json<Vec<Row>>> {
    let found = db_rows(&app.db).await.map_err(failure)?;
    Ok(Json(found))
}

pub async fn db_template(State(app): State<App>) -> Answer<Html<String>> {
    let found = db_rows(&app.db).await.map_err(failure)?;
    page(found)
}

pub async fn create(State(app): State<App>) -> Answer<StatusCode> {
    let mut row: wposts::ActiveModel = Default::default();
    row.title = Set("Post title 0".to_string());
    row.views = Set(7);
    wposts::Entity::insert(row).exec(&app.db).await.map_err(failure)?;
    Ok(StatusCode::CREATED)
}

pub async fn update(State(app): State<App>) -> Answer<StatusCode> {
    wposts::Entity::update_many().col_expr(wposts::Column::Views, Expr::value(42)).filter(wposts::Column::Id.eq(app.key())).exec(&app.db).await.map_err(failure)?;
    Ok(StatusCode::OK)
}

pub async fn delete(State(app): State<App>) -> Answer<StatusCode> {
    wposts::Entity::delete_many().filter(wposts::Column::Id.eq(app.key())).exec(&app.db).await.map_err(failure)?;
    Ok(StatusCode::OK)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut options = ConnectOptions::new(env("PGURL", "postgres://bench:bench@127.0.0.1:5433/bench"));
    options.max_connections(80).sqlx_logging(false);
    let db = Database::connect(options).await?;
    let pool: i32 = env("WPOOL", "800000").parse()?;
    let app = App { db, pool };
    let routes = Router::new().route("/json", get(json)).route("/template", get(template)).route("/db", get(db_json)).route("/db-template", get(db_template)).route("/w", post(create).patch(update).delete(delete)).with_state(app);
    let address = format!("127.0.0.1:{}", env("PORT", "5111"));
    let listener = TcpListener::bind(address).await?;
    axum::serve(listener, routes).await?;
    Ok(())
}
