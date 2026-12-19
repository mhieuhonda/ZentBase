//! Tầng kiểm tra quyền tập trung (G2): mọi handler khai báo quyền cần thiết qua
//! extractor `Access<P>`; quy tắc phân vai và thông báo bị chặn cũng nằm duy nhất ở đây.
//! Không handler nào tự viết logic quyền rời rạc.

use std::collections::HashSet;
use std::marker::PhantomData;
use std::net::{IpAddr, SocketAddr};
use std::sync::OnceLock;

use axum::extract::ConnectInfo;
use axum::extract::FromRequestParts;
use axum::http::header::HeaderMap;
use axum::http::request::Parts;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::{self, SessionUserRow};
use crate::state::AppState;
use crate::templates::{ForbiddenTemplate, HtmlTemplate};

// ---------- permission keys ----------

// Từ vựng permission key dùng chung toàn hệ thống: một số key sẽ được handler của
// G3–G5 sử dụng khi có tài nguyên tương ứng; giữ tại đây để mọi key có một nguồn định nghĩa.
#[allow(dead_code)]
pub const MEMBER_MANAGE: &str = "member.manage";
#[allow(dead_code)]
pub const MEMBER_INVITE: &str = "member.invite";
#[allow(dead_code)]
pub const AUDIT_READ: &str = "audit.read";
#[allow(dead_code)]
pub const BASE_CREATE: &str = "base.create";
#[allow(dead_code)]
pub const BASE_ADMIN: &str = "base.admin";
#[allow(dead_code)]
pub const RECORD_EDIT: &str = "record.edit";
#[allow(dead_code)]
pub const FILE_UPLOAD: &str = "file.upload";
#[allow(dead_code)]
pub const FILE_MANAGE: &str = "file.manage";
#[allow(dead_code)]
pub const SHARE_CREATE: &str = "share.create";
#[allow(dead_code)]
pub const APP_USE: &str = "app.use";
#[allow(dead_code)]
pub const PLUGIN_MANAGE: &str = "plugin.manage";

/// Toàn bộ permission key của hệ thống — dùng để kiểm tra chéo trong unit test.
#[allow(dead_code)]
pub const ALL_PERMISSIONS: &[&str] = &[
    MEMBER_MANAGE,
    MEMBER_INVITE,
    AUDIT_READ,
    BASE_CREATE,
    BASE_ADMIN,
    RECORD_EDIT,
    FILE_UPLOAD,
    FILE_MANAGE,
    SHARE_CREATE,
    APP_USE,
    PLUGIN_MANAGE,
];

#[allow(dead_code)]
pub const ROLE_OWNER: &str = "owner";
#[allow(dead_code)]
pub const ROLE_ADMIN: &str = "admin";
#[allow(dead_code)]
pub const ROLE_MEMBER: &str = "member";
#[allow(dead_code)]
pub const ROLE_VIEWER: &str = "viewer";

/// Các vai hệ thống hợp lệ (dùng khi xác nhận vai mới từ form mời / đổi vai).
#[allow(dead_code)]
pub const SYSTEM_ROLES: &[&str] = &[ROLE_OWNER, ROLE_ADMIN, ROLE_MEMBER, ROLE_VIEWER];

// ---------- extractor ----------

/// Người dùng đã đăng nhập kèm bộ quyền toàn cục; chưa đăng nhập sẽ bị chuyển sang trang đăng nhập.
pub struct CurrentUser {
    pub user: SessionUserRow,
    pub perms: HashSet<String>,
    /// IP của client (có tính X-Forwarded-For từ proxy đáng tin) — handler
    /// dùng để ghi audit thay vì tự đọc header.
    pub ip: Option<String>,
}

impl CurrentUser {
    /// Người dùng có quyền `key` ở mức toàn cục?
    pub fn can(&self, key: &str) -> bool {
        self.perms.contains(key)
    }
}

impl FromRequestParts<AppState> for CurrentUser {
    type Rejection = Redirect;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let ip = client_ip(parts);
        // G8: API token đã được middleware của /api/v1 xác thực sẵn — dùng lại
        // kết quả đó; token vẫn đi qua cùng tầng phân quyền phía dưới.
        if let Some(resolved) = parts.extensions.get::<auth::ResolvedAuth>() {
            return match state.meta.permissions(&state.pool, resolved.user.id).await {
                Ok(perms) => Ok(CurrentUser {
                    user: resolved.user.clone(),
                    perms,
                    ip,
                }),
                Err(err) => {
                    tracing::error!(?err, "lỗi nạp quyền người dùng");
                    Err(Redirect::to("/login"))
                }
            };
        }
        match auth::session_user(&state.pool, &parts.headers, &state.config).await {
            Ok(Some(user)) => match state.meta.permissions(&state.pool, user.id).await {
                Ok(perms) => Ok(CurrentUser { user, perms, ip }),
                Err(err) => {
                    tracing::error!(?err, "lỗi nạp quyền người dùng");
                    Err(Redirect::to("/login"))
                }
            },
            Ok(None) => Err(Redirect::to("/login")),
            Err(err) => {
                tracing::error!(?err, "lỗi tra cứu phiên");
                Err(Redirect::to("/login"))
            }
        }
    }
}

/// Người dùng có quyền đọc dữ liệu của base này không?
/// Scoping cấp base của RBAC: chủ base, admin hệ thống (base.admin), hoặc
/// người được gắn vai ở đúng base đó (user_roles.base_id = base).
/// Đây là mức kiểm duy nhất nhất quán với model hiện có — viewer của base
/// được thấy mọi bảng / view trong base, đúng ngữ cảnh "kênh như base".
pub async fn can_access_base(
    pool: &PgPool,
    current: &CurrentUser,
    base_id: Uuid,
) -> Result<bool, sqlx::Error> {
    if current.can(BASE_ADMIN) {
        return Ok(true);
    }
    let granted: Option<Uuid> = sqlx::query_scalar(
        "select b.id from bases b
         where b.id = $1 and (
             b.owner_id = $2
             or exists (
                 select 1 from user_roles ur
                 where ur.user_id = $2 and ur.base_id = b.id
             )
         )",
    )
    .bind(base_id)
    .bind(current.user.id)
    .fetch_optional(pool)
    .await?;
    Ok(granted.is_some())
}

/// Tra base của một bảng dữ liệu; None = bảng không tồn tại.
pub async fn base_of_table(pool: &PgPool, table_id: Uuid) -> Result<Option<Uuid>, sqlx::Error> {
    let base: Option<Uuid> = sqlx::query_scalar("select base_id from db_tables where id = $1")
        .bind(table_id)
        .fetch_optional(pool)
        .await?;
    Ok(base)
}

/// Người dùng được đọc/ghi dữ liệu của bảng này không? (chủ base, admin
/// hệ thống, hoặc được gắn vai ở base của bảng). Dùng chung cho mọi
/// handler nhận `table_id` trực tiếp từ URL.
pub async fn can_access_table(
    pool: &PgPool,
    current: &CurrentUser,
    table_id: Uuid,
) -> Result<bool, sqlx::Error> {
    match base_of_table(pool, table_id).await? {
        Some(base) => can_access_base(pool, current, base).await,
        None => Ok(false),
    }
}

/// Bộ quyền toàn cục của một người dùng (hợp của mọi vai gắn ở mức hệ thống).
pub async fn load_permissions(pool: &PgPool, user_id: Uuid) -> anyhow::Result<HashSet<String>> {
    let rows: Vec<String> = sqlx::query_scalar(
        "select distinct p.key
         from user_roles ur
         join role_permissions rp on rp.role_id = ur.role_id
         join permissions p on p.id = rp.permission_id
         where ur.user_id = $1 and ur.base_id is null",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().collect())
}

/// Khai báo quyền cần thiết ngay ở chữ ký handler; thiếu quyền → 403 + ghi audit.
pub struct Access<P: PermKey> {
    pub current: CurrentUser,
    _marker: PhantomData<P>,
}

/// Trait gắn một permission key với kiểu marker dùng ở extractor.
pub trait PermKey {
    const KEY: &'static str;
}

pub struct ManageMembers;
impl PermKey for ManageMembers {
    const KEY: &'static str = MEMBER_MANAGE;
}

pub struct ReadAudit;
impl PermKey for ReadAudit {
    const KEY: &'static str = AUDIT_READ;
}

pub struct BaseCreate;
impl PermKey for BaseCreate {
    const KEY: &'static str = BASE_CREATE;
}

pub struct RecordEdit;
impl PermKey for RecordEdit {
    const KEY: &'static str = RECORD_EDIT;
}

pub struct FileUpload;
impl PermKey for FileUpload {
    const KEY: &'static str = FILE_UPLOAD;
}

pub struct ShareCreate;
impl PermKey for ShareCreate {
    const KEY: &'static str = SHARE_CREATE;
}

pub struct BaseAdmin;
impl PermKey for BaseAdmin {
    const KEY: &'static str = BASE_ADMIN;
}

pub struct AppUse;
impl PermKey for AppUse {
    const KEY: &'static str = APP_USE;
}

pub struct PluginManage;
impl PermKey for PluginManage {
    const KEY: &'static str = PLUGIN_MANAGE;
}

impl<P: PermKey> FromRequestParts<AppState> for Access<P> {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let current = match CurrentUser::from_request_parts(parts, state).await {
            Ok(current) => current,
            Err(redirect) => return Err(redirect.into_response()),
        };
        if !current.can(P::KEY) {
            let ip = client_ip(parts);
            // Nguyên tắc 9: mọi lỗi phân quyền đều ghi audit log, kể cả khi bị từ chối.
            let _ = auth::audit(
                &state.pool,
                Some(current.user.id),
                "access.denied",
                parts.uri.path(),
                json!({ "required": P::KEY, "reason": "missing_permission" }),
                ip.as_deref(),
            )
            .await;
            return Err(forbidden_page());
        }
        Ok(Access {
            current,
            _marker: PhantomData,
        })
    }
}

// ---------- quy tắc phân vai (thuần logic, dễ kiểm thử) ----------

/// Lý do một thao tác phân quyền bị chặn; ánh xạ tới chi tiết audit log.
#[derive(Debug, PartialEq, Eq)]
pub enum DenyReason {
    /// Tài khoản owner không thể bị người khác (kể cả owner khác) đổi vai hoặc vô hiệu hoá.
    OwnerImmutable,
    /// Chỉ owner mới được trao vai owner cho người khác.
    OwnerGrantRequired,
    /// Không ai — kể cả chính admin — tự đổi vai của chính mình.
    SelfRoleChange,
    /// Dạng xem bị khóa cấu hình: chỉ admin (base.admin) được sửa.
    ViewLocked,
}

impl DenyReason {
    pub fn detail(&self) -> &'static str {
        match self {
            DenyReason::OwnerImmutable => "owner_immutable",
            DenyReason::OwnerGrantRequired => "owner_grant_required",
            DenyReason::SelfRoleChange => "self_role_change",
            DenyReason::ViewLocked => "view_locked",
        }
    }
}

/// Cho phép đổi vai của `target` thành `new_role` không, xét theo vai của người thực hiện.
/// Vai owner là "bất biến": không ai đổi vai hay giật quyền chủ sở hữu được.
/// Người thực hiện cũng không được tự đổi vai của chính mình (kể cả admin
/// đưa mình lên owner) — mọi thay đổi vai phải qua một người khác duyệt.
pub fn can_set_role(
    actor_role: &str,
    target_role: &str,
    new_role: &str,
    same_user: bool,
) -> Result<(), DenyReason> {
    if same_user {
        return Err(DenyReason::SelfRoleChange);
    }
    if target_role == ROLE_OWNER {
        return Err(DenyReason::OwnerImmutable);
    }
    if new_role == ROLE_OWNER && actor_role != ROLE_OWNER {
        return Err(DenyReason::OwnerGrantRequired);
    }
    Ok(())
}

/// Vai hệ thống hợp lệ khi mời / đổi vai: chỉ 4 vai trong `SYSTEM_ROLES`,
/// không tính các vai nội bộ như `plugin:*` (G19) — gán trực tiếp vai
/// plugin cho người dùng qua invite / đổi vai là đường leo thang quyền.
pub fn is_system_role(key: &str) -> bool {
    SYSTEM_ROLES.contains(&key)
}

/// Cho phép vô hiệu hoá tài khoản `target` không? Vai của người thực hiện không
/// thay đổi quy tắc (quyền vào đường đã được chặn bởi permission key `member.manage`).
pub fn can_deactivate(_actor_role: &str, target_role: &str) -> Result<(), DenyReason> {
    if target_role == ROLE_OWNER {
        return Err(DenyReason::OwnerImmutable);
    }
    Ok(())
}

// ---------- trợ giúp ----------

/// Trả về trang 403 chuẩn; đã ghi audit trước đó ở nơi phát hiện lỗi.
pub fn forbidden_page() -> Response {
    (StatusCode::FORBIDDEN, HtmlTemplate(ForbiddenTemplate)).into_response()
}

/// Ghi audit `access.denied` rồi trả về trang 403 — dùng cho các quy tắc nghiệp vụ
/// bị chặn ở handler (khác với thiếu permission key ở extractor).
pub async fn deny(
    pool: &PgPool,
    actor: Option<Uuid>,
    required: &str,
    path: &str,
    reason: &DenyReason,
    ip: Option<&str>,
) -> Response {
    let _ = auth::audit(
        pool,
        actor,
        "access.denied",
        path,
        json!({ "required": required, "reason": reason.detail() }),
        ip,
    )
    .await;
    forbidden_page()
}

/// IP của client dùng cho audit và rate limit (đọc địa chỉ kết nối từ extension
/// của request).
pub fn client_ip(parts: &Parts) -> Option<String> {
    let peer = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0.ip());
    client_ip_of(&parts.headers, peer)
}

// ---------- proxy đáng tin ----------

/// Một dải địa chỉ (CIDR) của reverse proxy được tin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Net {
    addr: IpAddr,
    prefix: u8,
}

impl Net {
    fn parse(raw: &str) -> Option<Net> {
        let raw = raw.trim();
        if raw.is_empty() {
            return None;
        }
        let (addr, prefix) = match raw.split_once('/') {
            Some((a, p)) => (a.trim(), p.trim().parse::<u8>().ok()?),
            None => (raw, 255),
        };
        let addr: IpAddr = addr.parse().ok()?;
        let max = match addr {
            IpAddr::V4(_) => 32,
            IpAddr::V6(_) => 128,
        };
        let prefix = if prefix == 255 { max } else { prefix };
        if prefix > max {
            return None;
        }
        Some(Net { addr, prefix })
    }

    fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                let mask = if self.prefix == 0 {
                    0
                } else {
                    u32::MAX << (32 - self.prefix)
                };
                u32::from(net) & mask == u32::from(ip) & mask
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                let a = net.octets();
                let b = ip.octets();
                let full = (self.prefix / 8) as usize;
                if a[..full] != b[..full] {
                    return false;
                }
                let rest = self.prefix % 8;
                if rest == 0 {
                    return true;
                }
                let mask = u8::MAX << (8 - rest);
                a[full] & mask == b[full] & mask
            }
            _ => false,
        }
    }
}

static TRUSTED_PROXIES: OnceLock<Vec<Net>> = OnceLock::new();

/// Mặc định: loopback + mạng riêng (RFC 1918, fc00::/7) — reverse proxy
/// thường nằm cùng máy hoặc cùng mạng nội bộ với ZentBase. Proxy đứng trên
/// địa chỉ công cộng (CDN, Cloudflare…) phải khai báo thêm qua `ZB_TRUSTED_PROXIES`.
fn default_trusted_proxies() -> Vec<Net> {
    [
        "127.0.0.0/8",
        "::1/128",
        "10.0.0.0/8",
        "172.16.0.0/12",
        "192.168.0.0/16",
        "fc00::/7",
    ]
    .iter()
    .filter_map(|s| Net::parse(s))
    .collect()
}

/// Khai báo dải proxy đáng tin từ cấu hình (thay hoàn toàn danh sách mặc định
/// khi danh sách không rỗng). Giá trị sai định dạng → Err kèm tên giá trị.
pub fn set_trusted_proxies(list: &[String]) -> Result<(), String> {
    let nets: Vec<Net> = if list.is_empty() {
        default_trusted_proxies()
    } else {
        list.iter()
            .map(|s| Net::parse(s).ok_or_else(|| format!("địa chỉ proxy sai: {s}")))
            .collect::<Result<_, _>>()?
    };
    let _ = TRUSTED_PROXIES.set(nets);
    Ok(())
}

fn is_trusted_proxy(ip: IpAddr) -> bool {
    TRUSTED_PROXIES
        .get_or_init(default_trusted_proxies)
        .iter()
        .any(|net| net.contains(ip))
}

/// IP của client, có tính X-Forwarded-For. Header này chỉ được đọc khi kết
/// nối đến từ một proxy đáng tin — nếu không, client tự viết header để giả
/// IP, né rate limit và làm bẩn nhật ký. Khi proxy nối nhiều tầng, lấy từ
/// phải sang (các proxy gần server nối vào cuối) và bỏ qua các hop đáng tin.
pub fn client_ip_of(headers: &HeaderMap, peer: Option<IpAddr>) -> Option<String> {
    let peer = peer?;
    if !is_trusted_proxy(peer) {
        return Some(peer.to_string());
    }
    let xff = headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())?;
    let mut last_valid: Option<IpAddr> = None;
    for part in xff.split(',').rev() {
        if let Ok(ip) = part.trim().parse::<IpAddr>() {
            last_valid = Some(ip);
            if !is_trusted_proxy(ip) {
                return Some(ip.to_string());
            }
        }
    }
    Some(last_valid.unwrap_or(peer).to_string())
}

/// Nhãn tiếng Việt cho từng loại hành động trong audit log; hành động lạ giữ nguyên key.
pub fn action_label(action: &str) -> &str {
    AUDIT_ACTIONS
        .iter()
        .find(|(key, _)| *key == action)
        .map(|(_, label)| *label)
        .unwrap_or(action)
}

/// Danh sách hành động cho bộ lọc trang audit (theo thứ tự nhóm xác thực → thành viên → truy cập → dữ liệu).
pub const AUDIT_ACTIONS: &[(&str, &str)] = &[
    ("auth.login", "Đăng nhập"),
    ("auth.login_failed", "Đăng nhập thất bại"),
    ("auth.login_limited", "Đăng nhập bị chặn tạm thời"),
    ("auth.logout", "Đăng xuất"),
    ("auth.logout_all", "Đăng xuất mọi thiết bị"),
    ("auth.register", "Đăng ký tài khoản"),
    ("auth.register_limited", "Đăng ký bị chặn tạm thời"),
    ("auth.password_changed", "Đổi mật khẩu"),
    ("auth.password_change_failed", "Đổi mật khẩu thất bại"),
    ("member.invite", "Mời thành viên"),
    ("member.invite_accepted", "Chấp nhận lời mời"),
    ("member.role_changed", "Đổi vai"),
    ("member.deactivated", "Vô hiệu hoá thành viên"),
    ("member.activated", "Kích hoạt lại thành viên"),
    ("access.denied", "Bị từ chối quyền"),
    ("base.created", "Tạo base"),
    ("table.created", "Tạo bảng"),
    ("table.renamed", "Đổi tên bảng"),
    ("table.dropped", "Xoá bảng"),
    ("table.recomputed", "Tính lại bảng"),
    ("field.added", "Thêm trường"),
    ("field.removed", "Xoá trường"),
    ("record.created", "Tạo bản ghi"),
    ("record.batch_created", "Tạo bản ghi hàng loạt"),
    ("record.updated", "Sửa bản ghi"),
    ("record.trashed", "Bỏ bản ghi vào thùng rác"),
    ("record.restored", "Khôi phục bản ghi"),
    ("record.purged", "Xoá vĩnh viễn bản ghi"),
    ("comment.created", "Gửi bình luận"),
    ("view.created", "Tạo dạng xem"),
    ("view.updated", "Sửa cấu hình dạng xem"),
    ("view.renamed", "Đổi tên dạng xem"),
    ("view.deleted", "Xoá dạng xem"),
    ("view.shared", "Bật chia sẻ dạng xem"),
    ("view.unshared", "Tắt chia sẻ dạng xem"),
    ("view.locked", "Khóa dạng xem"),
    ("view.unlocked", "Mở khóa dạng xem"),
    ("share.submitted", "Ghi qua biểu mẫu công khai"),
    ("file.uploaded", "Tải tệp lên"),
    ("file.version_added", "Thêm phiên bản tệp"),
    ("file.version_restored", "Khôi phục phiên bản tệp"),
    ("file.renamed", "Đổi tên tệp"),
    ("file.moved", "Di chuyển tệp"),
    ("file.copied", "Sao chép tệp"),
    ("file.trashed", "Bỏ tệp vào thùng rác"),
    ("file.restored", "Khôi phục tệp"),
    ("file.purged", "Xoá vĩnh viễn tệp"),
    ("folder.created", "Tạo thư mục"),
    ("folder.renamed", "Đổi tên thư mục"),
    ("folder.moved", "Di chuyển thư mục"),
    ("folder.copied", "Sao chép thư mục"),
    ("folder.trashed", "Bỏ thư mục vào thùng rác"),
    ("folder.restored", "Khôi phục thư mục"),
    ("folder.purged", "Xoá vĩnh viễn thư mục"),
    ("file.shared", "Tạo link chia sẻ tệp"),
    ("file.unshared", "Thu hồi link chia sẻ"),
    ("member.quota_set", "Đặt quota người dùng"),
    ("note.created", "Tạo ghi chú"),
    ("note.updated", "Sửa ghi chú"),
    ("note.trashed", "Bỏ ghi chú vào thùng rác"),
    ("note.restored", "Khôi phục ghi chú"),
    ("note.pinned", "Ghim ghi chú"),
    ("note.unpinned", "Bỏ ghim ghi chú"),
    ("note.shared", "Tạo link chia sẻ ghi chú"),
    ("note.unshared", "Thu hồi link chia sẻ ghi chú"),
    ("event.created", "Tạo sự kiện"),
    ("event.updated", "Sửa sự kiện"),
    ("event.trashed", "Bỏ sự kiện vào thùng rác"),
    ("event.shared", "Tạo link mời sự kiện"),
    ("event.unshared", "Thu hồi link mời sự kiện"),
    ("calendar.imported", "Nhập iCal"),
    ("album.created", "Tạo album"),
    ("album.renamed", "Đổi tên album"),
    ("album.trashed", "Bỏ album vào thùng rác"),
    ("album.photo_added", "Thêm ảnh vào album"),
    ("album.photo_removed", "Bỏ ảnh khỏi album"),
    ("album.shared", "Chia sẻ album"),
    ("album.unshared", "Thu hồi link chia sẻ album"),
    ("chat.room_created", "Tạo phòng chat"),
    ("chat.room_deleted", "Xoá phòng chat"),
    ("chat.private_enabled", "Bật riêng tư cho phòng chat"),
    ("e2ee.space_enabled", "Bật E2EE cho không gian"),
    ("dashboard.created", "Tạo dashboard"),
    ("dashboard.deleted", "Xoá dashboard"),
    ("dashboard.widget_added", "Thêm widget dashboard"),
    ("dashboard.widget_saved", "Sửa widget dashboard"),
    ("dashboard.widget_removed", "Xoá widget dashboard"),
    ("dashboard.exported", "Xuất dashboard"),
    ("dashboard.report_created", "Tạo báo cáo định kỳ"),
    ("dashboard.report_removed", "Xoá báo cáo định kỳ"),
    ("rule.created", "Tạo rule tự động hoá"),
    ("rule.deleted", "Xoá rule tự động hoá"),
    ("rule.auto_disabled", "Tự tắt rule lỗi liên tiếp"),
    ("record.bulk_trashed", "Xoá nhiều bản ghi"),
    ("approval.requested", "Gửi yêu cầu phê duyệt"),
    ("approval.approved", "Duyệt yêu cầu"),
    ("approval.rejected", "Từ chối yêu cầu"),
    ("approval.executed", "Thực thi sau phê duyệt"),
    ("approval.failed", "Thực thi sau duyệt thất bại"),
    ("approval.delegated", "Chuyển người duyệt dự phòng"),
    ("approval.expired", "Hết hạn phê duyệt"),
    ("approval.policy_saved", "Lưu chính sách phê duyệt"),
    ("fed.peer_added", "Khai báo máy chủ federation"),
    ("fed.peer_removed", "Xoá máy chủ federation"),
    ("fed.share_created", "Tạo chia sẻ liên máy chủ"),
    ("fed.share_revoked", "Thu hồi chia sẻ liên máy chủ"),
    ("fed.share_accepted", "Chấp nhận chia sẻ liên máy chủ"),
    ("fed.share_closed", "Đóng chia sẻ liên máy chủ"),
    ("fed.inbound_removed", "Gỡ chia sẻ đã nhận"),
    ("fed.inbound_revoked", "Chia sẻ nhận bị thu hồi"),
    ("fed.sync_suspended", "Tạm ngừng đồng bộ liên máy chủ"),
    ("plugin.provision", "Dựng tài khoản plugin"),
    ("plugin.run", "Plugin chạy"),
    ("plugin.run_now", "Hẹn plugin chạy ngay"),
    ("plugin.toggle", "Bật / tắt plugin"),
    ("plugin.permissions", "Đổi quyền plugin"),
    ("e2ee.token_denied", "Token bị chặn khỏi nội dung E2EE"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_permission_keys_are_unique_and_documented() {
        let mut seen = HashSet::new();
        for key in ALL_PERMISSIONS {
            assert!(!key.is_empty(), "permission key không được rỗng");
            assert!(seen.insert(*key), "permission key trùng nhau: {key}");
        }
        assert_eq!(ALL_PERMISSIONS.len(), 11);
    }

    #[test]
    fn permkey_markers_map_to_their_keys() {
        assert_eq!(<ManageMembers as PermKey>::KEY, MEMBER_MANAGE);
        assert_eq!(<ReadAudit as PermKey>::KEY, AUDIT_READ);
        assert_eq!(<PluginManage as PermKey>::KEY, PLUGIN_MANAGE);
    }

    #[test]
    fn owner_role_is_immutable_for_everyone() {
        // Không ai — kể cả owner — được đổi vai hoặc vô hiệu hoá owner.
        for actor in [ROLE_OWNER, ROLE_ADMIN, ROLE_MEMBER, ROLE_VIEWER] {
            assert_eq!(
                can_set_role(actor, ROLE_OWNER, ROLE_ADMIN, false),
                Err(DenyReason::OwnerImmutable)
            );
            assert_eq!(
                can_deactivate(actor, ROLE_OWNER),
                Err(DenyReason::OwnerImmutable)
            );
        }
    }

    #[test]
    fn nobody_can_change_their_own_role() {
        // Admin tự nâng mình lên owner phải bị chặn — chỉ được đổi vai
        // người khác, và owner chỉ trao được bởi một owner khác.
        for actor in [ROLE_OWNER, ROLE_ADMIN, ROLE_MEMBER, ROLE_VIEWER] {
            assert_eq!(
                can_set_role(actor, actor, ROLE_OWNER, true),
                Err(DenyReason::SelfRoleChange)
            );
            assert_eq!(
                can_set_role(actor, actor, ROLE_VIEWER, true),
                Err(DenyReason::SelfRoleChange)
            );
        }
    }

    #[test]
    fn only_owner_grants_owner_role() {
        assert!(can_set_role(ROLE_OWNER, ROLE_MEMBER, ROLE_OWNER, false).is_ok());
        assert_eq!(
            can_set_role(ROLE_ADMIN, ROLE_MEMBER, ROLE_OWNER, false),
            Err(DenyReason::OwnerGrantRequired)
        );
        assert_eq!(
            can_set_role(ROLE_MEMBER, ROLE_MEMBER, ROLE_OWNER, false),
            Err(DenyReason::OwnerGrantRequired)
        );
    }

    #[test]
    fn admin_manages_everything_below_owner() {
        // Quản trị viên đổi vai / vô hiệu hoá member và viewer thoải mái.
        assert!(can_set_role(ROLE_ADMIN, ROLE_MEMBER, ROLE_VIEWER, false).is_ok());
        assert!(can_set_role(ROLE_ADMIN, ROLE_VIEWER, ROLE_ADMIN, false).is_ok());
        assert!(can_deactivate(ROLE_ADMIN, ROLE_MEMBER).is_ok());
        // Member thường không có member.manage nhưng nếu lỡ có key này
        // thì vẫn không được phép đụng vào tầng owner.
        assert!(can_deactivate(ROLE_MEMBER, ROLE_MEMBER).is_ok());
    }

    #[test]
    fn deny_reasons_have_audit_details() {
        for reason in [
            DenyReason::OwnerImmutable,
            DenyReason::OwnerGrantRequired,
            DenyReason::SelfRoleChange,
        ] {
            assert!(!reason.detail().is_empty());
        }
    }

    #[test]
    fn only_system_roles_are_assignable() {
        // Vai plugin:* không thể gán qua invite / đổi vai người dùng.
        assert!(is_system_role("owner"));
        assert!(is_system_role("admin"));
        assert!(is_system_role("member"));
        assert!(is_system_role("viewer"));
        assert!(!is_system_role("plugin:do-vs"));
        assert!(!is_system_role(""));
    }

    #[test]
    fn action_labels_cover_every_logged_action() {
        for (key, label) in AUDIT_ACTIONS {
            assert!(!label.is_empty(), "hành động {key} chưa có nhãn tiếng Việt");
            assert_eq!(action_label(key), *label);
        }
        assert_eq!(action_label("khong-biet"), "khong-biet");
    }

    #[test]
    fn net_parses_cidr_and_single_addresses() {
        let v4 = Net::parse("10.0.0.0/8").expect("cidr v4");
        assert!(v4.contains("10.255.1.2".parse().unwrap()));
        assert!(!v4.contains("11.0.0.1".parse().unwrap()));
        assert!(!v4.contains("::1".parse().unwrap()), "và v6 khác họ");
        let v6 = Net::parse("fc00::/7").expect("cidr v6");
        assert!(v6.contains("fd12::5".parse().unwrap()));
        assert!(!v6.contains("fe00::5".parse().unwrap()));
        let single = Net::parse("203.0.113.10").expect("địa chỉ đơn");
        assert!(single.contains("203.0.113.10".parse().unwrap()));
        assert!(!single.contains("203.0.113.11".parse().unwrap()));
        assert!(Net::parse("").is_none());
        assert!(Net::parse("10.0.0.0/33").is_none(), "prefix vượt 32");
        assert!(Net::parse("khong-phai-ip").is_none());
    }

    #[test]
    fn xff_only_read_from_trusted_proxy() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "198.51.100.7, 10.0.0.1".parse().unwrap());
        // Kết nối từ proxy nội bộ: lấy từ phải sang, bỏ qua hop proxy nội bộ.
        let proxy: IpAddr = "127.0.0.1".parse().unwrap();
        assert_eq!(
            client_ip_of(&headers, Some(proxy)).as_deref(),
            Some("198.51.100.7")
        );
        // Kết nối thẳng từ máy công cộng: header tự viết bị bỏ qua.
        let direct: IpAddr = "203.0.113.5".parse().unwrap();
        assert_eq!(
            client_ip_of(&headers, Some(direct)).as_deref(),
            Some("203.0.113.5")
        );
        // Không có header: dùng địa chỉ kết nối.
        assert_eq!(
            client_ip_of(&HeaderMap::new(), Some(direct)).as_deref(),
            Some("203.0.113.5")
        );
        assert_eq!(client_ip_of(&headers, None), None);
    }
}
