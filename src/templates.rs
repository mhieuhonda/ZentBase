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
    /// Mã kết quả thành công (flash qua query string), ví dụ password_changed.
    pub ok: String,
    /// Mã lỗi của form đổi mật khẩu (wrong_current / weak / mismatch / limited).
    pub err: String,
}

#[derive(Template)]
#[template(path = "members.html")]
pub struct MembersTemplate {
    pub user: UserView,
    pub members: Vec<MemberView>,
    /// Link mời vừa tạo, hiển thị đúng một lần ngay sau khi tạo.
    pub invite_link: Option<String>,
    /// Email của lời mời vừa tạo, để người quản trị đối chiếu trước khi gửi.
    pub invite_email: String,
    /// Tuổi thọ link mời (giờ) lấy từ cấu hình, chỉ để hiển thị.
    pub invite_ttl_hours: i64,
    pub error: String,
    /// Mã thông báo kết quả cho các thao tác đổi vai / vô hiệu hoá (flash qua query string).
    pub ok: String,
}

#[derive(Template)]
#[template(path = "audit.html")]
pub struct AuditTemplate {
    pub user: UserView,
    pub entries: Vec<AuditView>,
    pub users: Vec<UserOption>,
    pub actions: &'static [(&'static str, &'static str)],
    pub filter_user: String,
    pub filter_action: String,
    /// id của dòng cuối trang hiện tại, dùng làm con trỏ "trang sau".
    pub next_cursor: Option<i64>,
}

#[derive(Template)]
#[template(path = "invite_accept.html")]
pub struct InviteAcceptTemplate {
    pub token: String,
    pub invite_email: String,
    pub role_name: String,
    pub logged_in: bool,
    /// Đã đăng nhập nhưng email không khớp email được mời → không hiện nút chấp nhận.
    pub email_mismatch: bool,
    pub error: String,
    pub username: String,
}

#[derive(Template)]
#[template(path = "invite_invalid.html")]
pub struct InviteInvalidTemplate;

#[derive(Template)]
#[template(path = "forbidden.html")]
pub struct ForbiddenTemplate;

/// Thông tin người dùng hiển thị trên shell.
pub struct UserView {
    pub username: String,
    pub email: String,
    pub display_name: String,
    /// Tên vai toàn cục (Chủ sở hữu / Quản trị viên / Thành viên / Người xem).
    pub role_name: String,
    /// Key của vai hiện tại (owner / admin / member / viewer) — dùng cho logic template.
    pub role_key: String,
    pub can_manage_members: bool,
    pub can_read_audit: bool,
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

/// Một dòng trong danh sách thành viên của trang quản trị.
pub struct MemberView {
    pub id: String,
    pub username: String,
    pub display_name: String,
    pub email: String,
    pub role_key: String,
    pub role_name: String,
    pub is_owner: bool,
    pub is_active: bool,
    pub last_login: String,
}

/// Một dòng nhật ký kiểm tra trên trang xem audit log.
pub struct AuditView {
    pub time: String,
    pub actor: String,
    pub label: String,
    pub target: String,
    pub ip: String,
    pub detail: String,
}

/// Một lựa chọn người dùng trong bộ lọc audit log.
pub struct UserOption {
    pub id: String,
    pub username: String,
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

// ---------- G3: trang dữ liệu ----------

#[derive(Template)]
#[template(path = "bases.html")]
pub struct BaseListTemplate {
    pub user: UserView,
    pub bases: Vec<BaseTableCount>,
    pub error: String,
    pub ok: String,
    pub created_name: String,
}

#[derive(Template)]
#[template(path = "base_detail.html")]
pub struct BaseDetailView {
    pub user: UserView,
    pub base_id: String,
    pub base_name: String,
    pub base_description: String,
    pub tables: Vec<BaseTableCount>,
    pub error: String,
}

#[derive(Template)]
#[template(path = "table_view.html")]
pub struct TableViewTemplate {
    pub user: UserView,
    pub table_id: String,
    pub table_name: String,
    pub base_id: String,
    pub base_name: String,
    pub field_count: usize,
    pub record_count: i64,
    pub trashed_count: i64,
    pub trashed: bool,
    pub fields: Vec<crate::web_data::GridField>,
    pub headers: Vec<String>,
    pub records: Vec<GridRow>,
    /// Giá trị cursor của dòng cuối trang (chuỗi) + id dòng.
    pub next_cursor: Option<(String, String)>,
    pub error: String,
    pub ok: String,
    pub ok_message: String,
}

/// Một dòng của grid bản ghi.
pub struct GridRow {
    pub id: String,
    pub cells: Vec<Option<String>>,
}

/// Một base kèm số bảng (trang danh sách) hoặc một bảng kèm số bản ghi.
pub struct BaseTableCount {
    pub id: String,
    pub name: String,
    pub description: String,
    pub table_count: i64,
}
