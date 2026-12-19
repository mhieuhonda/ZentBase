//! Các mẫu Askama dùng cho trang phía server và helper render dùng chung.

// G12: filter dịch `|tr` cho mọi template — Askama resolve custom filter
// qua đường dẫn `filters`; alias module i18n cho khớp (xem src/i18n.rs).
use crate::i18n as filters;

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

/// Trang so sánh cho người mới (G12) — công khai, không cần đăng nhập.
#[derive(Template)]
#[template(path = "compare.html")]
pub struct CompareTemplate;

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
    /// G8: token API của người dùng (đã ẩn, chỉ còn tiền tố).
    pub tokens: Vec<TokenView>,
    /// Token vừa tạo, hiển thị đúng một lần (rỗng trong mọi render khác).
    pub new_token: String,
    /// Mã kết quả thành công (flash qua query string), ví dụ password_changed.
    pub ok: String,
    /// Mã lỗi của form đổi mật khẩu (wrong_current / weak / mismatch / limited).
    pub err: String,
}

/// Một API token trong trang tài khoản.
pub struct TokenView {
    pub id: String,
    pub name: String,
    pub prefix: String,
    /// "đọc" hoặc "đọc + ghi".
    pub scope_label: String,
    pub created: String,
    pub last_used: String,
    pub expires: String,
    /// Token sắp hết hạn trong vòng 7 ngày.
    pub expiring: bool,
}

/// Trang webhook cá nhân (G8).
#[derive(Template)]
#[template(path = "webhooks.html")]
pub struct WebhooksTemplate {
    pub user: UserView,
    pub hooks: Vec<WebhookView>,
    pub error: String,
}

/// Một webhook trong trang quản lý.
pub struct WebhookView {
    pub id: String,
    pub name: String,
    pub url: String,
    pub events: Vec<String>,
    /// Bảng lọc (rỗng = mọi bảng).
    pub table_id: String,
    pub is_active: bool,
    /// Ghi chú thời điểm bị tắt tạm, rỗng nếu đang chạy.
    pub disabled_note: String,
}

// ---------- G18 — chia sẻ liên máy chủ ----------

/// Trang quản trị federation (G18).
#[derive(Template)]
#[template(path = "federation.html")]
pub struct FederationTemplate {
    pub user: UserView,
    pub peers: Vec<FedPeerView>,
    pub outbound: Vec<FedShareView>,
    pub inbound: Vec<FedInboundView>,
    pub tables: Vec<(String, String)>,
    pub files: Vec<(String, String)>,
    pub error: String,
}

/// Một máy chủ đã khai báo (peer) trong whitelist.
pub struct FedPeerView {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub version: String,
    /// 12 ký tự đầu khoá công khai đã ghim — để đối chiếu bằng mắt.
    pub key: String,
    pub status: String,
}

/// Một share phát sinh (bảng / tệp cho một peer).
pub struct FedShareView {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub peer: String,
    pub status: String,
    /// Mã mời dựng lại từ dữ liệu hiện tại (deterministic).
    pub invite: String,
}

/// Một share đã nhận (mirror chỉ đọc).
pub struct FedInboundView {
    pub id: String,
    pub origin: String,
    pub name: String,
    pub kind: String,
    pub status: String,
    pub last_sync: String,
    pub mirror_link: String,
}

/// Trang mời federation công khai (/fed/invite/<code>).
#[derive(Template)]
#[template(path = "fed_invite.html")]
pub struct FedInviteTemplate {
    pub valid: bool,
    pub origin_name: String,
    pub kind: String,
    pub name: String,
    pub expires: String,
    pub code: String,
}

// ---------- G17 — tự động hoá & phê duyệt ----------

/// Trang rule tự động hoá (G17).
#[derive(Template)]
#[template(path = "automation.html")]
pub struct AutomationTemplate {
    pub user: UserView,
    pub rules: Vec<RuleView>,
    pub runs: Vec<RuleRunView>,
    pub form: RuleFormView,
    pub error: String,
}

/// Một rule trong danh sách.
pub struct RuleView {
    pub id: String,
    pub name: String,
    pub event_label: String,
    /// "một bảng" / "toàn hệ thống".
    pub scope: String,
    /// Tóm tắt điều kiện lọc dạng người đọc được.
    pub conditions: Vec<String>,
    pub action_labels: Vec<String>,
    pub is_active: bool,
    /// Ghi chú thời điểm bị tắt tạm, rỗng nếu đang chạy.
    pub disabled_note: String,
    pub run_count: i64,
    pub consecutive_failures: i32,
    pub last_run: String,
}

/// Một dòng nhật ký lần chạy rule.
pub struct RuleRunView {
    pub rule_name: String,
    pub event_label: String,
    /// done / skipped / dead / pending.
    pub status: String,
    /// Lý do bỏ qua hoặc lỗi cuối (rỗng nếu xong).
    pub detail: String,
    pub depth: i32,
    pub attempts: i32,
    pub created: String,
}

/// Trạng thái biểu mẫu tạo rule (để vẽ lại nguyên trạng qua hx-get).
pub struct RuleFormView {
    pub name: String,
    pub event: String,
    pub table_id: String,
    pub record_event: bool,
    /// Chỉ render khi sự kiện gắn bảng (đã chọn bảng hợp lệ).
    pub cond_rows: Vec<RuleCondRowView>,
    pub action_rows: Vec<RuleActionRowView>,
    /// Toàn bộ bảng hệ thống — cho bước chọn và hành động tạo bản ghi.
    pub tables: Vec<(String, String)>,
}

/// Một hàng điều kiện lọc của form rule.
pub struct RuleCondRowView {
    pub field_options: Vec<(String, String, bool)>,
    pub ops: Vec<(String, String, bool)>,
    pub input_kind: String,
    pub options: Vec<(String, bool)>,
    pub user_options: Vec<(String, String, bool)>,
    pub value: String,
    pub value_is_user: bool,
    pub needs_value: bool,
}

/// Một hàng hành động của form rule (Alpine đổi hiển thị theo loại).
pub struct RuleActionRowView {
    /// notify / email / webhook / update_field / create_record.
    pub kind: String,
    /// (id, tên, đang chọn) cho người nhận thông báo.
    pub users: Vec<(String, String, bool)>,
    pub message: String,
    pub to: String,
    pub subject: String,
    pub url: String,
    pub field_options: Vec<(String, String, bool)>,
    pub value: String,
    pub table_options: Vec<(String, String, bool)>,
    /// JSON dữ liệu bản ghi đích (textarea).
    pub record_data: String,
}

/// Trang phê duyệt — "việc chờ tôi" (G17).
#[derive(Template)]
#[template(path = "approvals.html")]
pub struct ApprovalsTemplate {
    pub user: UserView,
    pub pending: Vec<ApprovalItemView>,
    pub mine: Vec<ApprovalItemView>,
    pub can_manage: bool,
    pub policies: Vec<PolicyView>,
    pub users: Vec<(String, String)>,
    pub tables: Vec<(String, String)>,
    pub devices: Vec<(String, String)>,
    pub error: String,
    pub ok: String,
}

/// Một yêu cầu phê duyệt hiển thị trên trang.
pub struct ApprovalItemView {
    pub id: String,
    pub kind_label: String,
    pub summary: String,
    /// Tên người yêu cầu.
    pub requester: String,
    /// Người đang giữ lượt duyệt.
    pub assigned_name: String,
    /// Chưa chuyển / đã chuyển cho người dự phòng.
    pub transferred: bool,
    pub status: String,
    pub note: String,
    pub expires: String,
    pub created: String,
    /// Link xem chi tiết đối tượng (bảng / chat) khi có.
    pub link: String,
    pub decided_by: String,
    pub error: String,
}

/// Một chính sách phê duyệt (dùng cho form cấu hình quản trị).
pub struct PolicyView {
    /// records.bulk_trash / structure.change / device.revoke.
    pub kind: String,
    pub kind_label: String,
    pub is_enabled: bool,
    pub threshold: i32,
    pub approver_id: String,
    pub delegate_id: String,
    pub away_until: String,
    pub ttl_hours: i32,
    pub configured: bool,
}

/// Trang import của một bảng (G8).
#[derive(Template)]
#[template(path = "import_page.html")]
pub struct ImportPageTemplate {
    pub user: UserView,
    pub table_id: String,
    pub table_name: String,
    pub base_id: String,
    pub jobs: Vec<ImportJobView>,
}

/// Một job import trong danh sách.
pub struct ImportJobView {
    pub id: String,
    pub kind: String,
    /// pending / running / done / failed.
    pub status: String,
    pub total: i32,
    pub ok: i32,
    pub error_count: i32,
    pub created: String,
    /// Còn đang chạy → trạng thái tự cập nhật qua HTMX.
    pub running: bool,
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
    /// Bí mật CSRF của phiên (rỗng khi chưa đăng nhập) — form chấp nhận dùng.
    pub csrf: String,
    pub invite_email: String,
    /// Key của vai — tên hiển thị dịch qua |rolename (G12).
    pub role_key: String,
    pub logged_in: bool,
    /// Đã đăng nhập nhưng email không khớp email được mời → không hiện nút chấp nhận.
    pub email_mismatch: bool,
    pub error: String,
    pub username: String,
}

#[derive(Template)]
#[template(path = "invite_invalid.html")]
pub struct InviteInvalidTemplate;

// ---------- G19 — hệ plugin ----------

/// Trang quản trị plugin (G19): trạng thái hai tầng + nhật ký chạy.
#[derive(Template)]
#[template(path = "plugins.html")]
pub struct PluginsTemplate {
    pub user: UserView,
    /// Plugin giao diện đã được khai báo qua ZB_UI_* hay chưa.
    pub ui_custom: bool,
    pub plugins: Vec<PluginView>,
    pub runs: Vec<PluginRunsView>,
    pub error: String,
    pub ok: String,
}

/// Một plugin backend trên trang quản trị.
pub struct PluginView {
    pub name: String,
    pub command: String,
    pub interval_secs: i32,
    pub timeout_secs: i32,
    /// "chỉ đọc" / "đọc + ghi".
    pub scope_label: String,
    /// Token có phạm vi ghi không (bản gốc của scope_label).
    pub write: bool,
    pub is_active: bool,
    /// Tài khoản API riêng của plugin.
    pub account: String,
    /// Quyền đã cấp cho vai plugin:<tên>.
    pub permissions: Vec<String>,
    /// Toàn bộ permission key — render các ô tích.
    pub all_permissions: Vec<&'static str>,
    pub last_status: String,
    pub last_exit: String,
    pub last_run: String,
}

impl PluginView {
    /// Plugin đang giữ permission key này không — render ô tích.
    pub fn has_perm(&self, key: &str) -> bool {
        self.permissions.iter().any(|p| p == key)
    }
}

/// Một dòng nhật ký chạy plugin.
pub struct PluginRunsView {
    pub name: String,
    pub status: String,
    pub exit_code: String,
    pub started: String,
    /// Thời lượng chạy (ms).
    pub dur_ms: String,
}

#[derive(Template)]
#[template(path = "forbidden.html")]
pub struct ForbiddenTemplate;

/// Thông tin người dùng hiển thị trên shell.
pub struct UserView {
    pub username: String,
    pub email: String,
    pub display_name: String,
    /// Tên vai theo VI (legacy G12 — template hiển thị qua |rolename từ role_key).
    #[allow(dead_code)]
    pub role_name: String,
    /// Key của vai hiện tại (owner / admin / member / viewer) — dùng cho logic template.
    pub role_key: String,
    pub can_manage_members: bool,
    pub can_read_audit: bool,
    /// Bí mật CSRF của phiên (G11) — mọi biểu mẫu mang qua csrf_field.html.
    pub csrf: String,
    /// Ngôn ngữ giao diện đang chọn (G12): "vi" / "en".
    pub locale: String,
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
    /// Legacy VI (G12) — template hiển thị qua |rolename từ role_key.
    #[allow(dead_code)]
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
#[derive(Clone)]
pub struct UserOption {
    pub id: String,
    pub username: String,
}

/// Một dòng trong danh sách phiên đăng nhập của tài khoản.
pub struct SessionView {
    pub current: bool,
    pub ip: String,
    pub agent: String,
    /// Tên thiết bị thân thiện (G11): "Chrome · Windows"…
    pub device: String,
    /// Hoạt động cuối (G11) — hết hạn không hoạt động dựa trên mốc này.
    pub last_seen: String,
    pub created: String,
    pub expires: String,
    /// Id phiên để dựng nút thu hồi từng thiết bị (G11).
    pub sid: String,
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

// ---------- G4: dạng xem dữ liệu ----------

/// Trang view chính: tabs, thanh công cụ và phần thân theo từng kiểu view.
#[derive(Template)]
#[template(path = "view_page.html")]
pub struct ViewPageTemplate {
    pub user: UserView,
    pub v: ViewCtx,
}

/// Trang chia sẻ chỉ đọc (public, không cần đăng nhập).
#[derive(Template)]
#[template(path = "public_share.html")]
pub struct SharePageTemplate {
    pub v: ViewCtx,
}

pub struct ViewTab {
    pub id: String,
    pub name: String,
    pub type_label: String,
    pub active: bool,
}

/// Ngữ cảnh dùng chung của một trang view — app và trang chia sẻ cùng dùng.
#[allow(dead_code)]
pub struct ViewCtx {
    pub table_id: String,
    /// Bí mật CSRF của phiên render (rỗng khi render công khai) — G11.
    pub csrf: String,
    pub table_name: String,
    pub base_id: String,
    pub base_name: String,
    pub views: Vec<ViewTab>,
    pub view_id: String,
    pub view_name: String,
    pub view_type: String,
    pub view_type_label: String,
    pub is_locked: bool,
    pub shared: bool,
    pub can_edit: bool,
    pub can_admin: bool,
    pub can_share: bool,
    pub read_only: bool,
    pub record_count: i64,
    pub trashed_count: i64,
    pub trashed: bool,
    /// G7: view có nhóm dòng theo trường — realtime tải lại cả view thay vì
    /// đổi từng dòng (dòng đổi nhóm phải sắp lại vị trí).
    pub grouped: bool,
    pub filter_summary: Vec<String>,
    /// Link chia sẻ hiển thị đúng một lần sau khi bật.
    pub share_link: Option<String>,
    pub grid_frag: GridFrag,
    pub kanban: KanbanCtx,
    pub gallery: GalleryCtx,
    pub calendar: CalendarCtx,
    pub form: FormCtx,
    pub error: String,
    pub ok: String,
}

/// Một cột hiển thị của grid (đã áp cột ẩn + độ rộng của người dùng).
#[derive(Clone)]
pub struct GridCol {
    pub key: String,
    pub name: String,
    /// Độ rộng cột (px); 0 = tự động.
    pub width: i64,
}

/// Ngữ cảnh grid dùng chung cho trang đầy đủ và fragment "tải thêm".
#[derive(Clone)]
pub struct GridFrag {
    pub g: GridCtx,
    pub view_id: String,
    /// Bí mật CSRF của phiên render (rỗng khi render công khai) — G11.
    pub csrf: String,
    /// True khi render từ /rows: kèm nút tải thêm dạng hx-swap-oob.
    pub load_more: bool,
    pub can_edit: bool,
    pub trashed: bool,
    /// True khi render công khai qua link chia sẻ.
    pub read_only: bool,
}

#[derive(Clone)]
pub struct GridCtx {
    pub fields: Vec<GridCol>,
    pub rows: Vec<GridRowCtx>,
    /// compact / normal / tall.
    pub row_height: String,
    /// (cursor JSON đã mã hoá URL, id dòng cuối).
    pub next_cursor: Option<(String, String)>,
    /// V2-65: nhãn nhóm của dòng cuối — nút "Tải thêm" nối &gh=… để trang
    /// sau không lặp group header giữa chừng nhóm.
    pub last_group: Option<String>,
    /// Số cột để colspan của header nhóm phủ kín bảng.
    pub col_span: usize,
}

#[derive(Clone)]
pub struct GridRowCtx {
    pub id: String,
    /// Header nhóm hiện trước dòng này khi giá trị nhóm đổi.
    pub group_header: Option<String>,
    pub cells: Vec<CellCtx>,
}

#[derive(Clone)]
pub struct CellCtx {
    pub key: String,
    pub text: Option<String>,
    pub editable: bool,
}

/// Bọc cho fragment grid: grid_rows.html dùng đường dẫn v.grid_frag.* để
/// vừa include được từ view_page.html vừa render độc lập.
pub struct GridRowsView {
    pub grid_frag: GridFrag,
}

/// Fragment các dòng grid cho "tải thêm".
#[derive(Template)]
#[template(path = "grid_rows.html")]
pub struct GridRowsTemplate {
    pub v: GridRowsView,
}

/// Nút "tải thêm": href dự phòng khi JS tắt, hx-get khi có HTMX.
#[derive(Template)]
#[template(path = "load_more.html")]
pub struct LoadMoreTemplate {
    pub f: GridFrag,
    /// Kèm hx-swap-oob khi trả về từ /rows.
    pub oob: bool,
}

/// Một ô hiển thị — trả về sau khi lưu ô hoặc huỷ sửa.
#[derive(Template)]
#[template(path = "cell_display.html")]
pub struct CellDisplayTemplate {
    pub view_id: String,
    pub record_id: String,
    pub field_key: String,
    pub text: Option<String>,
    pub editable: bool,
}

/// Form sửa một ô ngay trong lưới (HTMX).
#[derive(Template)]
#[template(path = "cell_edit.html")]
pub struct CellEditTemplate {
    pub view_id: String,
    pub csrf: String,
    pub record_id: String,
    pub error: String,
    pub f: PanelField,
}

pub struct PanelField {
    pub key: String,
    pub name: String,
    pub input_kind: &'static str,
    /// Giá trị hiện tại dạng chuỗi (RFC 3339 với ngày giờ).
    pub value: String,
    /// Giờ UTC theo dạng YYYY-MM-DDTHH:MM[:SS] cho input datetime-local —
    /// form không có JS hiểu đầu vào là giờ UTC.
    pub value_local: String,
    /// Chuỗi giờ gốc (RFC 3339) để JS đổi sang giờ máy người dùng; rỗng nếu
    /// trường chưa có giá trị.
    pub value_utc: String,
    /// Giờ có giây lẻ: input datetime-local cần `step="1"` mới hợp lệ.
    pub has_seconds: bool,
    /// (lựa chọn, đang được chọn) của trường select.
    pub options: Vec<(String, bool)>,
    /// (id, tên, đang được chọn) người dùng cho trường user.
    pub user_options: Vec<(String, String, bool)>,
    /// G6: các tệp đang gắn (chips hiện tại, kèm liên kết preview).
    pub attachments: Vec<AttachmentChip>,
    /// G6: (id, nhãn "tên · dung lượng", đang chọn) tệp trong kho của người
    /// dùng để gắn vào bản ghi mà không cần upload lại.
    pub file_options: Vec<(String, String, bool)>,
    pub required: bool,
    pub hint: String,
}

/// Một tệp đang gắn vào trường attachment.
pub struct AttachmentChip {
    pub id: String,
    pub name: String,
    pub size: String,
    /// image / pdf / text / other — quyết định icon.
    pub kind: &'static str,
    pub is_trashed: bool,
}

pub struct PanelCtx {
    pub view_id: String,
    /// Bí mật CSRF của phiên render — G11.
    pub csrf: String,
    pub title: String,
    pub fields: Vec<PanelField>,
    /// URL POST của form (tạo mới hoặc lưu sửa).
    pub action_url: String,
    pub error: String,
    pub ok: String,
    pub ok_message: String,
    pub is_new: bool,
    pub can_edit: bool,
    pub close_url: String,
    /// G7: modified_at lúc panel mở — server so với hiện tại để cảnh báo
    /// bản ghi đã bị người khác sửa từ lúc đó.
    pub modified_at: String,
    /// Đang ở trạng thái xung đột: hiển thị thêm nút "Ghi đè" (last-write-wins).
    pub can_force: bool,
    /// G6: bình luận và dòng thời gian của bản ghi (rỗng với panel tạo mới).
    pub table_id: String,
    pub record_id: String,
    pub comments: Vec<CommentView>,
    pub comment_unread: i64,
    pub timeline: Vec<ActivityView>,
}

/// Một bình luận trên bản ghi hoặc tệp.
pub struct CommentView {
    pub id: String,
    pub author: String,
    pub time: String,
    pub body: String,
    /// Tác giả hoặc admin mới thấy nút xoá.
    pub can_delete: bool,
}

/// Một dòng trong dòng thời gian hoạt động.
pub struct ActivityView {
    pub actor: String,
    pub label: String,
    /// Tóm tắt chi tiết ("Tên trường: cũ → mới", tên tệp…).
    pub summary: String,
    pub time: String,
}

/// Panel chi tiết bản ghi — fragment cho HTMX.
#[derive(Template)]
#[template(path = "record_panel.html")]
pub struct PanelTemplate {
    pub p: PanelCtx,
}

/// Trang đầy đủ chứa panel (không JS vẫn dùng được).
#[derive(Template)]
#[template(path = "panel_page.html")]
pub struct PanelPageTemplate {
    pub user: UserView,
    pub p: PanelCtx,
}

pub struct KanbanCtx {
    pub columns: Vec<KanbanColCtx>,
    pub needs_config: bool,
    /// V2-31: board cắt theo limit — hiển thị cảnh báo khi còn bản ghi chưa nạp.
    pub truncated: bool,
    pub shown: i64,
    pub total: i64,
}

pub struct KanbanColCtx {
    pub label: String,
    /// Giá trị trường nhóm của cột; None = nhóm "(Trống)".
    pub value: Option<String>,
    pub count: i64,
    pub cards: Vec<KanbanCardCtx>,
}

pub struct KanbanCardCtx {
    pub record_id: String,
    pub label: String,
    pub subtitle: String,
    /// (giá trị, nhãn, đang chọn) để chuyển nhóm của thẻ.
    pub move_options: Vec<(String, String, bool)>,
}

pub struct GalleryCtx {
    pub has_card: bool,
    pub cards: Vec<GalleryCardCtx>,
}

pub struct GalleryCardCtx {
    pub record_id: String,
    pub label: String,
    /// G6: tệp của trường attachment — ảnh hiện thumbnail, còn lại chip tên.
    pub files: Vec<GalleryFileCtx>,
}

pub struct GalleryFileCtx {
    pub id: String,
    pub name: String,
    pub is_image: bool,
    pub is_trashed: bool,
}

pub struct CalendarCtx {
    pub month_label: String,
    pub prev_month: String,
    pub next_month: String,
    pub weeks: Vec<Vec<DayCtx>>,
    pub undated: Vec<CalEventCtx>,
    pub needs_config: bool,
}

pub struct DayCtx {
    pub day: String,
    pub is_today: bool,
    pub in_month: bool,
    pub events: Vec<CalEventCtx>,
}

pub struct CalEventCtx {
    pub record_id: String,
    pub label: String,
}

pub struct FormCtx {
    pub title: String,
    pub description: String,
    pub fields: Vec<PanelField>,
    pub latest: Vec<(String, String)>,
    pub has_fields: bool,
}

/// Trình chỉnh cấu hình view (lọc / sắp xếp / nhóm) — trang đầy đủ, không cần JS.
#[derive(Template)]
#[template(path = "view_config.html")]
pub struct ViewConfigTemplate {
    pub user: UserView,
    pub view_id: String,
    pub view_name: String,
    pub view_type: String,
    pub view_type_label: String,
    pub table_name: String,
    pub is_locked: bool,
    pub can_edit: bool,
    pub error: String,
    pub filter_rows: Vec<FilterRow>,
    pub sort_rows: Vec<SortRow>,
    /// (key, nhãn, đang chọn).
    pub group_options: Vec<(String, String, bool)>,
    pub card_options: Vec<(String, String, bool)>,
    pub date_options: Vec<(String, String, bool)>,
    pub form_fields: Vec<FormPick>,
    pub form_title: String,
    pub form_description: String,
    pub form_public: bool,
}

pub struct FilterRow {
    pub value: String,
    /// (key, nhãn, đang chọn) trường hợp lệ để lọc.
    pub field_options: Vec<(String, String, bool)>,
    /// (key, nhãn, đang chọn) toán tử hợp lệ cho kiểu trường đang chọn.
    pub ops: Vec<(String, String, bool)>,
    pub input_kind: &'static str,
    /// (lựa chọn, đang được chọn) cho trường select / multi.
    pub options: Vec<(String, bool)>,
    /// (id, tên, đang chọn) cho trường user.
    pub user_options: Vec<(String, String, bool)>,
    pub value_is_user: bool,
    pub needs_value: bool,
}

pub struct SortRow {
    /// (key, nhãn, đang chọn) trường có thể sắp xếp.
    pub field_options: Vec<(String, String, bool)>,
    pub dir: String,
}

pub struct FormPick {
    pub key: String,
    pub name: String,
    pub checked: bool,
}

/// Trình chọn hiển thị (cột ẩn / độ rộng / chiều cao hàng) — theo người dùng.
#[derive(Template)]
#[template(path = "view_display.html")]
pub struct ViewDisplayTemplate {
    pub user: UserView,
    pub view_id: String,
    pub view_name: String,
    pub fields: Vec<DisplayField>,
    pub row_height: String,
}

pub struct DisplayField {
    pub key: String,
    pub name: String,
    pub hidden: bool,
    pub width: String,
}

/// Biểu mẫu công khai (form view chia sẻ qua link).
#[derive(Template)]
#[template(path = "form_public.html")]
pub struct PublicFormTemplate {
    pub token: String,
    pub title: String,
    pub description: String,
    pub table_name: String,
    pub fields: Vec<PanelField>,
    pub error: String,
    /// Thời điểm render (epoch giây) — dùng làm bẫy thời gian chống spam.
    pub t0: String,
}

#[derive(Template)]
#[template(path = "form_public_done.html")]
pub struct PublicFormDoneTemplate {
    pub title: String,
}

#[derive(Template)]
#[template(path = "form_public_error.html")]
pub struct PublicFormErrorTemplate {
    pub message: String,
    /// Token chia sẻ của biểu mẫu gây lỗi — link quay lại thay javascript:.
    pub token: String,
}

// ---------- G5: kho tệp ----------

/// Trang kho tệp: cây thư mục, upload, tìm kiếm, thùng rác.
#[derive(Template)]
#[template(path = "files_page.html")]
pub struct FilesPageTemplate {
    pub user: UserView,
    /// browse / search / trash.
    pub mode: String,
    /// id thư mục đang mở (rỗng = kho gốc).
    pub folder: String,
    pub breadcrumbs: Vec<BreadCrumb>,
    pub folders: Vec<FolderItem>,
    pub files: Vec<FileItem>,
    /// (id, "Cha / Con") các thư mục sống — cho ô chọn di chuyển.
    pub folder_options: Vec<(String, String)>,
    pub usage: String,
    pub quota: String,
    pub can_upload: bool,
    pub error: String,
    pub ok: String,
    /// Số tệp vừa tải lên (khi `ok` = "uploaded").
    pub count: usize,
    pub query: String,
    /// Link chia sẻ vừa tạo, hiện đúng một lần.
    pub share_link: Option<String>,
}

pub struct BreadCrumb {
    pub id: String,
    pub name: String,
}

pub struct FolderItem {
    pub id: String,
    pub name: String,
    pub updated: String,
}

pub struct FileItem {
    pub id: String,
    pub name: String,
    pub size: String,
    /// image / pdf / text / other — quyết định icon và cách preview.
    pub kind: &'static str,
    pub updated: String,
    pub is_trashed: bool,
}

/// Trang chi tiết tệp: preview, phiên bản, danh sách link chia sẻ.
#[derive(Template)]
#[template(path = "file_preview.html")]
pub struct FilePreviewTemplate {
    pub user: UserView,
    pub id: String,
    pub name: String,
    pub size: String,
    pub kind: &'static str,
    pub content_type: String,
    pub checksum: String,
    pub updated: String,
    pub is_trashed: bool,
    pub text_content: Option<String>,
    pub versions: Vec<VersionItem>,
    pub shares: Vec<ShareItem>,
    pub can_upload: bool,
    pub can_share: bool,
    pub error: String,
    pub share_link: Option<String>,
    pub folder_options: Vec<(String, String)>,
    pub folder: String,
    /// G6: bình luận và dòng thời gian của tệp.
    pub comments: Vec<CommentView>,
    pub comment_unread: i64,
    pub timeline: Vec<ActivityView>,
    /// G15: bản Markdown đã render — rỗng khi tệp không phải .md hoặc E2EE.
    pub md_html: String,
    /// G15: mở được bằng trình soạn thảo cộng tác.
    pub is_doc: bool,
    pub e2ee: bool,
}

pub struct VersionItem {
    pub version: i32,
    pub size: String,
    pub updated: String,
    pub is_current: bool,
}

pub struct ShareItem {
    pub id: String,
    pub name: String,
    pub expires: String,
    pub has_password: bool,
    pub download_only: bool,
}

/// Trang thông báo mention (G6): danh sách + đánh dấu đã đọc.
#[derive(Template)]
#[template(path = "notifications.html")]
pub struct NotificationsTemplate {
    pub user: UserView,
    pub items: Vec<NotificationItem>,
    pub unread: i64,
}

pub struct NotificationItem {
    pub body: String,
    pub link: String,
    pub time: String,
    pub is_new: bool,
}

/// Chuông thông báo trên shell — nạp bằng HTMX để không phải query đếm
/// trên mỗi trang render; tắt JS vẫn còn link "Thông báo" dùng được.
#[derive(Template)]
#[template(path = "notification_badge.html")]
pub struct NotificationBadgeTemplate {
    pub unread: i64,
}

/// Trang thông báo đơn giản (thao tác lỗi nhưng vẫn giữ phong cách app).
#[derive(Template)]
#[template(path = "message_page.html")]
pub struct MessagePageTemplate {
    pub user: UserView,
    pub title: String,
    pub message: String,
    pub back_url: String,
}

// ---------- G15: soạn thảo Markdown cộng tác ----------

/// Trang soạn thảo hai ô: ô gõ trái (CRDT), ô xem Markdown phải.
#[derive(Template)]
#[template(path = "edit_doc.html")]
pub struct EditDocTemplate {
    pub user: UserView,
    pub id: String,
    pub name: String,
    pub e2ee: bool,
    pub space_id: String,
    pub can_edit: bool,
    pub too_large: bool,
    pub is_trashed: bool,
    pub updated: String,
    pub version: i32,
    /// Nội dung ban đầu — chỉ tệp thường (tệp E2EE client tự giải mã).
    pub initial: String,
    /// Bản xem Markdown ban đầu (render server, tắt JS vẫn đọc được).
    pub md_html: String,
    pub err: String,
}

/// Trang chia sẻ công khai /f/{token}: nội dung hoặc cổng mật khẩu.
#[derive(Template)]
#[template(path = "share_public.html")]
pub struct SharePublicTemplate {
    pub token: String,
    /// content / password.
    pub mode: String,
    pub error: String,
    pub v: SharePublicCtx,
}

#[allow(dead_code)]
pub struct SharePublicCtx {
    pub title: String,
    pub name: String,
    pub size: String,
    pub kind: &'static str,
    pub text_content: Option<String>,
    pub download_url: String,
    pub is_file: bool,
    pub breadcrumbs: Vec<BreadCrumb>,
    pub folders: Vec<FolderItem>,
    pub files: Vec<FileItem>,
    pub expires: String,
    pub download_only: bool,
    pub has_password: bool,
}

// ---------- G9: Notes, Calendar, Photos ----------

/// Trang ghi chú: danh sách, tìm kiếm, tag, thùng rác, link chia sẻ mới tạo.
#[derive(Template)]
#[template(path = "notes_page.html")]
pub struct NotesPageTemplate {
    pub user: UserView,
    pub notes: Vec<NoteView>,
    pub trashed: Vec<NoteView>,
    pub query: String,
    pub tag: String,
    pub error: String,
    pub ok: String,
    pub share_link: Option<String>,
}

pub struct NoteView {
    pub id: String,
    pub title: String,
    /// Nội dung markdown đầy đủ — nạp lại vào form sửa.
    pub body: String,
    pub snippet: String,
    pub tags: Vec<String>,
    pub pinned: bool,
    pub updated: String,
}

/// Trang công khai /n/{token}: ghi chú đã render markdown, chỉ đọc.
#[derive(Template)]
#[template(path = "note_public.html")]
pub struct NoteSharePublicTemplate {
    pub title: String,
    /// HTML đã render an toàn từ render_markdown — dùng |safe trong template.
    pub rendered: String,
    pub tags: Vec<String>,
    pub updated: String,
}

/// Trang lịch: lưới 6 tuần + form tạo sự kiện + import / export iCal.
#[derive(Template)]
#[template(path = "calendar_page.html")]
pub struct CalendarPageTemplate {
    pub user: UserView,
    pub year: i32,
    pub month_name: &'static str,
    /// 6 hàng × 7 ô; mỗi hàng là một tuần của lưới.
    pub weeks: Vec<Vec<CalDayView>>,
    pub prev: String,
    pub next: String,
    pub this_month: String,
    pub error: String,
    pub ok: String,
}

/// Một ô ngày của lưới lịch.
pub struct CalDayView {
    pub day: u32,
    pub in_month: bool,
    pub is_today: bool,
    pub events: Vec<CalEventView>,
}

/// Sự kiện hiển thị trong ô ngày.
pub struct CalEventView {
    pub title: String,
    /// "09:00–09:30" hoặc "cả ngày".
    pub time: String,
    pub location: String,
}

/// Trang công khai /e/{token}: sự kiện cho khách mời (chỉ đọc).
#[derive(Template)]
#[template(path = "event_public.html")]
pub struct EventSharePublicTemplate {
    pub title: String,
    pub body: String,
    pub location: String,
    pub when: String,
    pub rrule_label: &'static str,
}

/// Trang Photos: thư viện "Tất cả ảnh" + album + chia sẻ.
#[derive(Template)]
#[template(path = "photos_page.html")]
pub struct PhotosPageTemplate {
    pub user: UserView,
    pub photos: Vec<PhotoItem>,
    pub albums: Vec<AlbumView>,
    /// V2-58: album đang ở thùng rác, hiển thị kèm nút khôi phục.
    pub trashed_albums: Vec<AlbumView>,
    pub error: String,
    pub ok: String,
    pub share_link: Option<String>,
    /// V2-64: link "xem thêm ảnh" — rỗng khi đã hết.
    pub more_url: String,
}

pub struct PhotoItem {
    pub id: String,
    pub name: String,
}

pub struct AlbumView {
    pub id: String,
    pub name: String,
    pub count: i64,
    pub updated: String,
}

/// Trang chi tiết album: ảnh trong album + ảnh còn lại của thư viện để gom vào.
#[derive(Template)]
#[template(path = "album_detail.html")]
pub struct AlbumDetailTemplate {
    pub user: UserView,
    pub id: String,
    pub name: String,
    pub photos: Vec<PhotoItem>,
    pub candidates: Vec<PhotoItem>,
}

/// Trang công khai /a/{token}: album ảnh chỉ đọc.
#[derive(Template)]
#[template(path = "album_public.html")]
pub struct AlbumPublicTemplate {
    pub name: String,
    /// Token của link chia sẻ: đường dẫn ảnh công khai cần nó ngay trên URL.
    pub token: String,
    pub photos: Vec<PhotoItem>,
}

/// G10 — trang tìm kiếm toàn cục: kết quả gom theo bốn loại tài nguyên.
#[derive(Template)]
#[template(path = "search_page.html")]
pub struct SearchPageTemplate {
    pub user: UserView,
    /// Từ khoá đã tra (đã trim); rỗng khi mới mở trang.
    pub query: String,
    pub total: usize,
    pub bases: Vec<crate::search::SearchHit>,
    pub tables: Vec<crate::search::SearchHit>,
    pub records: Vec<crate::search::SearchHit>,
    pub files: Vec<crate::search::SearchHit>,
    pub notes: Vec<crate::search::SearchHit>,
    pub events: Vec<crate::search::SearchHit>,
}

// ---------- G13: trang quản lý khoá E2EE ----------

/// Một thiết bị đã đăng ký khoá trong trang quản lý khoá.
pub struct KeyDeviceView {
    pub id: String,
    pub label: String,
    pub fingerprint: String,
    pub verified: bool,
    pub revoked: bool,
    pub created: String,
}

#[derive(Template)]
#[template(path = "keys.html")]
pub struct KeysTemplate {
    pub user: UserView,
    pub enabled: bool,
    pub backup_acked: bool,
    pub devices: Vec<KeyDeviceView>,
    pub ok: String,
    pub err: String,
}

// ---------- G14: chat nội bộ ----------

/// Trang chat chưa mở phòng: sidebar phòng + điểm bắt đầu.
#[derive(Template)]
#[template(path = "chat_page.html")]
pub struct ChatPageTemplate {
    pub user: UserView,
    pub rooms: Vec<ChatRoomItem>,
    pub users: Vec<UserOption>,
    pub bases: Vec<BaseOption>,
    pub err: String,
}

/// Trang chat đang mở phòng: sidebar + nội dung phòng.
#[derive(Template)]
#[template(path = "chat_room.html")]
pub struct ChatRoomPageTemplate {
    pub user: UserView,
    pub rooms: Vec<ChatRoomItem>,
    pub users: Vec<UserOption>,
    pub bases: Vec<BaseOption>,
    pub room: ChatRoomView,
    pub err: String,
    pub ok: String,
}

/// Một base trong form tạo kênh chat.
pub struct BaseOption {
    pub id: String,
    pub name: String,
}

/// Một phòng trong sidebar.
pub struct ChatRoomItem {
    pub id: String,
    pub kind: String,
    pub display: String,
    pub e2ee: bool,
    pub unread: i64,
    pub preview: String,
    pub last_time: String,
    pub active: bool,
}

/// Nội dung phòng đang mở: tin nhắn, soạn tin, thành viên.
pub struct ChatRoomView {
    pub room_id: String,
    pub kind: String,
    pub title: String,
    pub e2ee: bool,
    /// id không gian khoá G13 (rỗng khi phòng không riêng tư).
    pub space_id: String,
    /// Kênh gắn base — link về trang base; rỗng với phòng còn lại.
    pub base_id: String,
    pub can_manage: bool,
    pub members: Vec<ChatMemberView>,
    pub msgs: Vec<ChatMessageView>,
    /// Con trỏ khối cũ hơn (created_at rfc3339, id) cho nút tải thêm.
    pub next: Option<(String, String)>,
    pub file_options: Vec<FileOption>,
    pub can_send: bool,
}

/// Một thành viên phòng với mốc đã xem.
pub struct ChatMemberView {
    pub user_id: String,
    pub username: String,
    pub display: String,
    pub role: String,
    pub read_label: String,
}

/// Một dòng tin nhắn. Phòng riêng tư: body là placeholder, ciphertext nằm
/// trong enc/iv để client giải mã.
pub struct ChatMessageView {
    pub id: String,
    pub author: String,
    pub author_display: String,
    pub mine: bool,
    pub time: String,
    pub body: String,
    pub enc: String,
    pub iv: String,
    pub files: Vec<FileAttachView>,
    pub edited: bool,
    pub deleted: bool,
    pub can_edit: bool,
    pub can_delete: bool,
    pub mentioned: bool,
}

/// Tệp đính kèm một tin nhắn.
pub struct FileAttachView {
    pub id: String,
    pub name: String,
}

/// Tệp kho để chọn đính kèm.
pub struct FileOption {
    pub id: String,
    pub name: String,
}

/// Một dòng tin nhắn — trả cho HTMX / SSE fetch.
#[derive(Template)]
#[template(path = "chat_message.html")]
pub struct ChatMessageTemplate {
    pub msg: ChatMessageView,
}

/// Khối tin nhắn cũ hơn (tải thêm) + nút tải tiếp qua hx-swap-oob.
#[derive(Template)]
#[template(path = "chat_messages.html")]
pub struct ChatMessagesTemplate {
    pub room_id: String,
    pub msgs: Vec<ChatMessageView>,
    pub next: Option<(String, String)>,
}

/// Kết quả tìm kiếm tin nhắn.
#[derive(Template)]
#[template(path = "chat_search.html")]
pub struct ChatSearchTemplate {
    pub user: UserView,
    pub query: String,
    pub hits: Vec<ChatHitView>,
}

pub struct ChatHitView {
    pub room_id: String,
    pub room: String,
    pub snippet: String,
    pub time: String,
}

/// Badge số tin chưa đọc cho thanh ứng dụng.
#[derive(Template)]
#[template(path = "chat_badge.html")]
pub struct ChatBadgeTemplate {
    pub unread: i64,
}
