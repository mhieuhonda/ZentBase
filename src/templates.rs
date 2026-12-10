//! Các mẫu Askama dùng cho trang phía server và helper render dùng chung.

use askama::Template;
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};

/// Bọc mọi template thành response HTML; lỗi render được ghi log, không lộ ra client.
pub struct HtmlTemplate<T: Template>(pub T);

impl<T: Template> IntoResponse for HtmlTemplate<T> {
    fn into_response(self) -> Response {
        match self.0.render() {
            Ok(body) => Html(body).into_response(),
            Err(err) => {
                tracing::error!(?err, "lỗi render template");
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        }
    }
}

#[derive(Template)]
#[template(path = "login.html")]
pub struct LoginTemplate {
    /// Google OAuth sẽ sẵn sàng ở giai đoạn G1.
    pub google_ready: bool,
}

#[derive(Template)]
#[template(path = "auth_pending.html")]
pub struct AuthPendingTemplate;

#[derive(Template)]
#[template(path = "not_found.html")]
pub struct NotFoundTemplate;
