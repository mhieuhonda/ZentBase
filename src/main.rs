//! ZentBase — nền tảng tự host hợp nhất quản lý tệp và dữ liệu có cấu trúc.

mod activity;
mod api;
mod api_apps;
mod api_chat;
mod api_e2ee;
mod api_files;
mod api_tokens;
mod approvals;
mod apps;
mod auth;
mod authz;
mod automation;
mod brand;
mod cache;
mod chat;
mod comments;
mod compute;
mod config;
mod crdt;
mod csrf;
mod dash_worker;
mod dashboards;
mod dashboards_export;
mod data;
mod e2ee;
mod error;
mod export;
mod federation;
mod fields;
mod files;
mod i18n;
mod imports;
mod markdown;
mod metrics;
mod notify;
mod openapi;
mod plugins;
mod ratelimit;
mod realtime;
mod records_extra;
mod routes;
mod search;
mod security;
mod state;
mod templates;
mod views;
mod web_apps;
mod web_chat;
mod web_dashboards;
mod web_data;
mod web_docs;
mod web_e2ee;
mod web_files;
mod web_search;
mod web_views;
mod webhooks;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use anyhow::Context;

use crate::state::AppState;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Nạp biến môi trường từ .env nếu có (không bắt buộc khi chạy trong container).
    dotenvy::dotenv().ok();

    let log_json = std::env::var("ZB_LOG_FORMAT")
        .map(|v| v.eq_ignore_ascii_case("json"))
        .unwrap_or(false);
    let builder = tracing_subscriber::fmt().with_env_filter(
        tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
            tracing_subscriber::EnvFilter::new("zentbase=info,tower_http=info")
        }),
    );
    // G11: log có cấu trúc — JSON khi ZB_LOG_FORMAT=json (đặt sẵn trong compose).
    if log_json {
        builder.json().init();
    } else {
        builder.init();
    }
    metrics::STARTED_AT.get_or_init(Instant::now);

    let config = config::Config::from_env()?;
    // Chỉ đọc X-Forwarded-For từ reverse proxy nằm trong danh sách này.
    authz::set_trusted_proxies(&config.trusted_proxies).map_err(anyhow::Error::msg)?;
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
    let file_store = files::FileStore::from_config(&config).map_err(|e| anyhow::anyhow!(e))?;
    let state = AppState {
        pool,
        config: Arc::new(config),
        rate_limiter: Arc::new(ratelimit::RateLimiter::default()),
        files: Arc::new(file_store),
        hub: Arc::new(realtime::Hub::default()),
        meta: Arc::new(cache::MetaCache::default()),
        docs: Arc::new(web_docs::DocCache::new()),
    };
    /// V2-22: chạy một worker loop dưới giám sát — panic trong vòng làm cả
    /// future unwind, bị catch_unwind bắt; loop được spawn lại sau 30 giây.
    /// Trước đây 11 loop spawn-detached: một panic tắt hẳn chức năng (import
    /// kẹt `running`, webhook ngừng giao...) mà healthcheck không thấy vì
    /// process vẫn sống.
    macro_rules! supervise {
        ($name:literal, $state:expr, $loop:path) => {{
            let st = $state.clone();
            tokio::spawn(async move {
                loop {
                    let st2 = st.clone();
                    use futures_util::FutureExt;
                    let fut = $loop(st2);
                    let r = std::panic::AssertUnwindSafe(fut).catch_unwind().await;
                    if r.is_err() {
                        tracing::error!(worker = $name, "worker panic — chạy lại sau 30 giây");
                        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                        continue;
                    }
                    break;
                }
            });
        }};
    }

    // Worker nền: dọn phiên upload treo mỗi giờ.
    {
        let pool = state.pool.clone();
        let store = state.files.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
                if let Err(e) = files::sweep_stale_uploads(&store, &pool, 24).await {
                    tracing::warn!(%e, "dọn phiên upload treo lỗi");
                }
            }
        });
    }
    // G7: vòng quét hub realtime — gỡ kết nối chết, giữ presence đúng.
    tokio::spawn(realtime::sweep_loop(state.hub.clone()));
    // G8: worker giao webhook (HMAC + retry theo lịch) và worker import.
    supervise!("webhook", state, webhooks::delivery_loop);
    supervise!("import", state, imports::import_loop);
    // G9: worker quét ảnh mới cho Photos — 30 giây một vòng, đủ cho tiêu chí "trong một phút".
    supervise!("photo_scan", state, web_apps::photo_scan_loop);
    // G16: worker tổng hợp tính sẵn cho bảng lớn + gửi báo cáo định kỳ.
    supervise!("dash_aggregate", state, dash_worker::aggregate_loop);
    supervise!("dash_report", state, dash_worker::report_loop);
    // G17: worker chạy rule tự động hoá + worker xử lý phê duyệt hết hạn.
    supervise!("automation", state, automation::automation_loop);
    supervise!("approval_expiry", state, approvals::expiry_loop);
    // G18: worker đồng bộ federation — kéo delta bản ghi, lan thu hồi trong ~1 phút.
    supervise!("federation_sync", state, federation::sync_loop);
    // G19: nhãn hiệu cho filter template của plugin giao diện — trước khi
    // router nhận request đầu tiên.
    brand::init(&state.config.ui);
    // G19: dựng tài khoản + token cho từng plugin backend khai báo, tắt hàng
    // không còn trong cấu hình, dọn lần chạy đứt giữa chừng. Lỗi khai báo
    // (tên trùng người thật, tệp cấu hình hỏng) phải chặn khởi động.
    plugins::provision(&state)
        .await
        .context("provision plugin backend thất bại")?;
    // G19: worker chạy plugin theo chu kỳ — chậm hay treo cũng chỉ việc của worker.
    tokio::spawn(plugins::plugin_loop(state.clone()));
    // G11: dọn bảng hash rate limit mỗi 10 phút — khoá IP / phiên cũ không ở lại.
    {
        let limiter = state.rate_limiter.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(600)).await;
                limiter.prune(std::time::Duration::from_secs(300));
            }
        });
    }
    let app = routes::router(state);
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .with_context(|| format!("không bind được {addr}"))?;
    tracing::info!(%addr, "ZentBase đã sẵn sàng");
    // V2-50: graceful shutdown — SIGTERM/SIGINT ngừng nhận request rồi đợi
    // tối đa 30 giây cho các vòng worker (import đang dở, sync federation)
    // hạ cánh, thay vì cắt giữa mỗi insert_record commit riêng (nửa dữ liệu
    // + sai đếm ok_rows).
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;
    Ok(())
}

/// Chờ SIGTERM / SIGINT (V2-50) — container/systemd gửi SIGTERM khi dừng.
#[cfg(unix)]
async fn shutdown_signal() {
    use tokio::signal::unix::{signal, SignalKind};
    let mut term = match signal(SignalKind::terminate()) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(%e, "không lắng nghe SIGTERM được");
            return;
        }
    };
    let mut int = signal(SignalKind::interrupt()).unwrap_or_else(|_| unreachable!());
    tokio::select! {
        _ = term.recv() => tracing::info!("nhận SIGTERM — dừng graceful"),
        _ = int.recv() => tracing::info!("nhận SIGINT — dừng graceful"),
    }
}

#[cfg(not(unix))]
async fn shutdown_signal() {
    match tokio::signal::ctrl_c().await {
        Ok(()) => tracing::info!("nhận Ctrl+C — dừng graceful"),
        Err(e) => tracing::warn!(%e, "không lắng nghe Ctrl+C được"),
    }
}
