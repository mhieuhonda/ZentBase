//! ZentBase — nền tảng tự host hợp nhất quản lý tệp và dữ liệu có cấu trúc.

mod config;
mod error;
mod routes;
mod state;
mod templates;

use std::sync::Arc;

use anyhow::Context;

use crate::state::AppState;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Nạp biến môi trường từ .env nếu có (không bắt buộc khi chạy trong container).
    dotenvy::dotenv().ok();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                tracing_subscriber::EnvFilter::new("zentbase=info,tower_http=info")
            }),
        )
        .init();

    let config = config::Config::from_env()?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(config.db_max_connections)
        .connect(&config.database_url)
        .await
        .context("không kết nối được PostgreSQL")?;

    // Migration chạy tự động khi khởi động; schema chỉ đổi qua migration.
    sqlx::migrate!()
        .run(&pool)
        .await
        .context("migration thất bại")?;

    let addr = config.listen_addr.clone();
    let state = AppState {
        pool,
        config: Arc::new(config),
    };
    let app = routes::router(state);
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .with_context(|| format!("không bind được {addr}"))?;
    tracing::info!(%addr, "ZentBase đã sẵn sàng");
    axum::serve(listener, app).await?;
    Ok(())
}
