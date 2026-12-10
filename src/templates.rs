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

// ---------- trang công khai ----------

#[derive(Template)]
#[template(path = "login.html")]
pub struct LoginTemplate {
    pub error: String,
}

#[derive(Template)]
#[template(path = "register.html")]
pub struct RegisterTemplate {
    pub error: String,
    pub username: String,
    pub email: String,
}

// ---------- trang trong ứng dụng (kế thừa shell.html) ----------

#[derive(Template)]
#[template(path = "dashboard.html")]
pub struct DashboardTemplate {
    pub user: UserView,
}

#[derive(Template)]
#[template(path = "account.html")]
pub struct AccountTemplate {
    pub user: UserView,
    pub sessions: Vec<SessionView>,
}

/// Thông tin người dùng hiển thị trên shell.
pub struct UserView {
    pub username: String,
    pub email: String,
    pub display_name: String,
    pub is_admin: bool,
}

impl UserView {
    /// Tên hiển thị ưu tiên; về username nếu chưa đặt.
    pub fn name(&self) -> &str {
        if self.display_name.trim().is_empty() {
            &self.username
        } else {
            &self.display_name
        }
    }

    /// Chữ cái đại diện cho hình đại diện.
    pub fn initial(&self) -> char {
        self.name().chars().next().unwrap_or('?')
    }
}

/// Một dòng trong danh sách phiên đăng nhập của tài khoản.
pub struct SessionView {
    pub current: bool,
    pub ip: String,
    pub agent: String,
    pub created: String,
    pub expires: String,
}

#[derive(Template)]
#[template(path = "not_found.html")]
pub struct NotFoundTemplate;
