//! Định tuyến HTTP của ứng dụng.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json};
use axum::routing::get;
use axum::Router;
use serde_json::json;
use tower_http::services::ServeDir;
use tower_http::trace::TraceLayer;

use crate::error::AppError;
use crate::state::AppState;
use crate::templates::{AuthPendingTemplate, HtmlTemplate, LoginTemplate, NotFoundTemplate};

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/", get(login_page))
        .route("/login", get(login_page))
        .route("/auth/google", get(auth_google))
        .nest_service("/static", ServeDir::new("static"))
        .fallback(not_found)
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// Healthcheck: phản ánh đúng trạng thái kết nối PostgreSQL.
async fn health(State(state): State<AppState>) -> impl IntoResponse {
    let db_ok = sqlx::query("SELECT 1").execute(&state.pool).await.is_ok();
    let status = if db_ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        Json(json!({ "status": if db_ok { "ok" } else { "degraded" }, "database": db_ok })),
    )
}

/// Trang đăng nhập — cổng duy nhất vào hệ thống (Google, giai đoạn G1).
async fn login_page(State(state): State<AppState>) -> Result<impl IntoResponse, AppError> {
    // Nút Google chỉ "sẵn sàng" khi đã cấu hình OAuth; hiện mới là placeholder.
    let google_ready = state.config.google_client_id.is_some();
    Ok(HtmlTemplate(LoginTemplate { google_ready }))
}

/// Điểm neo cho OAuth Google; hiện mới chỉ có trang thông báo.
async fn auth_google() -> Result<impl IntoResponse, AppError> {
    Ok(HtmlTemplate(AuthPendingTemplate))
}

async fn not_found() -> impl IntoResponse {
    (StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate))
}
