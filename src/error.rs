//! Tầng lỗi thống nhất: lỗi nội bộ được ghi log đầy đủ nhưng chỉ trả về thông điệp chung,
//! không lộ chi tiết hệ thống ra phía client.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

#[derive(Debug)]
pub struct AppError(pub anyhow::Error);

impl std::fmt::Display for AppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        tracing::error!(error = ?self.0, "lỗi không xử lý được");
        (StatusCode::INTERNAL_SERVER_ERROR, "Lỗi máy chủ nội bộ").into_response()
    }
}

impl<E> From<E> for AppError
where
    E: Into<anyhow::Error>,
{
    fn from(err: E) -> Self {
        Self(err.into())
    }
}
