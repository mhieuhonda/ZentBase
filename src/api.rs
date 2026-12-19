//! API REST của G3: base / table / field / record.
//!
//! Nguyên tắc API-first (ROADMAP nguyên tắc 3): mọi tính năng làm API trước,
//! giao diện chỉ là một client gọi đúng API nội bộ này. Endpoint ghi đều đi
//! qua extractor quyền tập trung ở authz.rs.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::auth::audit;
use crate::authz::{Access, BaseCreate, CurrentUser};
use crate::comments;
use crate::compute;
use crate::data::{self, FieldDef, ListParams};
use crate::error::AppError;
use crate::files;
use crate::notify;
use crate::records_extra;
use crate::state::AppState;

// ---------- cấu trúc yêu cầu ----------

#[derive(Deserialize)]
pub struct CreateBaseBody {
    pub name: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Deserialize)]
pub struct CreateTableBody {
    pub name: String,
    #[serde(default)]
    pub fields: Vec<FieldDef>,
}

#[derive(Deserialize)]
pub struct RenameBody {
    pub name: String,
}

#[derive(Deserialize)]
pub struct RecordBody {
    pub data: serde_json::Value,
}

#[derive(Deserialize)]
pub struct BatchBody {
    pub records: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
pub struct PrefsBody {
    pub prefs: serde_json::Value,
}

#[derive(Deserialize)]
pub struct RecordQuery {
    /// Sắp xếp theo trường: created_at (mặc định) / modified_at / key trường.
    pub sort: Option<String>,
    /// Hướng sắp xếp: desc mặc định.
    pub order: Option<String>,
    pub limit: Option<i64>,
    /// Giá trị cursor của dòng cuối trang trước.
    pub cursor: Option<String>,
    /// Id của dòng cuối trang trước (khóa phụ của sắp xếp ổn định).
    pub cursor_id: Option<String>,
    /// Thùng rác thay vì bản ghi sống.
    pub trashed: Option<bool>,
    /// Tìm nhanh theo trường chính.
    pub q: Option<String>,
}

// ---------- trợ giúp ----------

/// Lỗi nghiệp vụ trả về 422 với thông báo tiếng Việt rõ ràng.
fn bad_request(msg: impl Into<String>) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({ "error": msg.into() })),
    )
        .into_response()
}

fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "error": "không tìm thấy" })),
    )
        .into_response()
}

fn ok_json(v: serde_json::Value) -> Response {
    Json(v).into_response()
}

/// 404 JSON "không tìm thấy" — thống nhất cho các endpoint bị chặn ở
/// cánh cửa base (không tiết lộ tài nguyên riêng tư tồn tại).
fn base_denied() -> Response {
    not_found()
}

/// Cánh cửa base cho API theo table_id: chỉ chủ base / admin / người được
/// gắn vai ở base mới đọc ghi được dữ liệu bảng (audit 1.1b).
async fn table_denied(
    state: &AppState,
    current: &CurrentUser,
    table_id: Uuid,
) -> Result<bool, AppError> {
    Ok(!crate::authz::can_access_table(&state.pool, current, table_id).await?)
}

/// Ghi audit kèm url bảng cho các thao tác dữ liệu.
async fn audit_data(
    state: &AppState,
    actor: Option<Uuid>,
    action: &str,
    target: &str,
    detail: serde_json::Value,
) -> Result<(), AppError> {
    audit(&state.pool, actor, action, target, detail, None).await
}

/// Thông điệp lỗi trả cho client: lỗi nghiệp vụ giữ nguyên câu; lỗi database /
/// sqlx thì thay bằng câu chung để không lộ chi tiết nội bộ (tên cột, ràng buộc).
fn user_msg(e: &AppError) -> String {
    let s = format!("{:#}", e.0);
    let lower = s.to_ascii_lowercase();
    if [
        "database",
        "sqlx",
        "db error",
        "constraint",
        "syntax error",
        "relation \"",
        "column \"",
    ]
    .iter()
    .any(|k| lower.contains(k))
    {
        "thao tác không thành công".to_owned()
    } else {
        s
    }
}

// ---------- base ----------

/// Allowlist host webhook từ `ZB_WEBHOOK_ALLOW_HOSTS` (comma-separated),
/// đọc một lần khi tiến trình khởi động. So sánh theo host đã lowercase;
/// mỗi mục khớp host chính xác hoặc host:port (để chặn dải hẹp hơn nếu cần).
fn allowed_webhook_host(host: &str) -> bool {
    use std::sync::OnceLock;
    static ALLOWED: OnceLock<Vec<String>> = OnceLock::new();
    let allowed = ALLOWED.get_or_init(|| {
        std::env::var("ZB_WEBHOOK_ALLOW_HOSTS")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
    });
    // Allowlist rỗng = KHÔNG có ngoại lệ nào được khai báo — guard áp đầy
    // đủ. (Cách cũ trả true khi rỗng: mọi URL, kể cả 127.0.0.1, lọt qua
    // nhánh này trước khi các kiểm tra nội bộ kịp chạy — SSRF bypass thật,
    // audit 1.2.)
    !allowed.is_empty()
        && (allowed
            .iter()
            .any(|a| a == host || a.split(':').next() == Some(host)))
}

/// Chặn URL đi ra trỏ vào mạng nội bộ của chính máy chủ (SSRF): IP riêng /
/// loopback / link-local, `localhost`, tên `.internal` / `.local`, hoặc tên
/// không có dấu chấm (`db`, `metadata`…). Dùng cho webhook và rule tự động.
///
/// Ngoại lệ có kiểm soát: admin khai báo `ZB_WEBHOOK_ALLOW_HOSTS` (phân tách
/// bằng phẩy, ví dụ `127.0.0.1,hook.lan.example`) để cho phép đúng những host
/// đó — dùng cho smoke test và cài đặt nội bộ có chủ đích. Mặc định rỗng:
/// chặn như cũ. Allowlist chỉ áp cho webhook/rule, không cho federation.
pub fn guard_outbound_url(url: &str) -> Result<(), String> {
    let bad = |why: &str| format!("URL không được trỏ vào mạng nội bộ ({why})");
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .ok_or_else(|| "URL cần bắt đầu bằng http:// hoặc https://".to_owned())?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = match host_port.strip_prefix('[') {
        Some(h) => h.split(']').next().unwrap_or(""),
        None => host_port.split(':').next().unwrap_or(""),
    }
    .to_ascii_lowercase();
    if host.is_empty() {
        return Err("URL thiếu tên máy".to_owned());
    }
    if allowed_webhook_host(&host) {
        return Ok(());
    }
    if host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".internal")
        || host.ends_with(".local")
    {
        return Err(bad("tên máy nội bộ"));
    }
    if let Some(normalized) = normalize_ipv4(&host) {
        // Dạng đầy đủ đã chuẩn hoá: xét dải nội bộ như cũ.
        let v4_bad = |v: &std::net::Ipv4Addr| {
            v.is_private()
                || v.is_loopback()
                || v.is_link_local()
                || v.is_multicast()
                || v.is_broadcast()
                || v.is_unspecified()
                || v.is_documentation()
                || v.octets()[0] == 0
        };
        if v4_bad(&normalized) {
            return Err(bad("dải địa chỉ nội bộ"));
        }
        return Ok(());
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        let v4_bad = |v: &std::net::Ipv4Addr| {
            v.is_private()
                || v.is_loopback()
                || v.is_link_local()
                || v.is_multicast()
                || v.is_broadcast()
                || v.is_unspecified()
                || v.is_documentation()
                || v.octets()[0] == 0
        };
        let blocked = match ip {
            std::net::IpAddr::V4(v) => v4_bad(&v),
            std::net::IpAddr::V6(v) => match v.to_ipv4_mapped() {
                Some(v4) => v4_bad(&v4),
                None => {
                    v.is_loopback() || v.is_unspecified() || v.is_multicast() || v.is_unique_local()
                }
            },
        };
        if blocked {
            return Err(bad("dải địa chỉ nội bộ"));
        }
        return Ok(());
    }
    // Tên miền phải có ít nhất một dấu chấm: chặn tên nội bộ ngắn của máy chủ.
    if !host.contains('.') {
        return Err(bad("tên máy không có đuôi tên miền"));
    }
    Ok(())
}

/// Chuẩn hoá IPv4 viết tắt theo WHATWG URL (đây là cách `url` crate — dùng
/// bởi reqwest — diễn dịch host): `127.1` → `127.0.0.1`, `0x7f.1` →
/// `127.0.0.1`, `10` → `0.0.0.10`, `10.1` → `10.0.0.1`. Trả None khi host
/// không phải IPv4 viết tắt. Không chuẩn hoá thì `127.1` lọt qua guard và
/// client vẫn đi vào loopback (bug SSRF audit 1.2).
fn normalize_ipv4(host: &str) -> Option<std::net::Ipv4Addr> {
    // Chỉ xét chuỗi toàn số / hex và dấu chấm — không dính tên miền thường.
    if !host
        .chars()
        .all(|c| c.is_ascii_hexdigit() || c == '.' || c == 'x' || c == 'X')
    {
        return None;
    }
    if !host.contains('.') && !host.contains("0x") && !host.contains("0X") {
        // Một số thập phân thuần (`3232235777`) cũng là IPv4 theo WHATWG.
        return match host.parse::<u32>() {
            Ok(n) => Some(std::net::Ipv4Addr::from(n)),
            Err(_) => None,
        };
    }
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() > 4 {
        return None;
    }
    // Phần cuối có thể mang nhiều thành phần (dạng 127.1 → [127, 1] nghĩa là
    // 127.0.0.1; 192.168.1 → 192.168.0.1).
    let parse_part = |p: &str| -> Option<u64> {
        if p.is_empty() {
            return None;
        }
        if let Some(hex) = p.strip_prefix("0x").or_else(|| p.strip_prefix("0X")) {
            u64::from_str_radix(hex, 16).ok()
        } else {
            p.parse::<u64>().ok()
        }
    };
    let last = parse_part(parts[parts.len() - 1])?;
    // Giá trị phần cuối phải vặn vừa phần còn lại của dải 32 bit.
    let (tail_parts, last_val) = match parts.len() {
        1 => (0, last),
        2 => (1, last),
        3 => (1, last),
        4 => (0, last),
        _ => return None,
    };
    let _ = tail_parts;
    let mut octets = [0u8; 4];
    for (i, p) in parts[..parts.len() - 1].iter().enumerate() {
        let v = parse_part(p)?;
        if v > 255 {
            return None;
        }
        octets[i] = v as u8;
    }
    // Nén giá trị cuối thành các octet còn thiếu (WHATWG: phần cuối được
    // chia theo số vị trí còn trống).
    let missing = 4 - (parts.len() - 1);
    if missing == 0 {
        if last_val > 255 {
            return None;
        }
        octets[3] = last_val as u8;
    } else {
        let limit = 1u64 << (8 * missing);
        if last_val >= limit {
            return None;
        }
        for i in 0..missing {
            let shift = 8 * (missing - 1 - i);
            octets[3 - missing + 1 + i] = ((last_val >> shift) & 0xff) as u8;
        }
    }
    Some(std::net::Ipv4Addr::new(
        octets[0], octets[1], octets[2], octets[3],
    ))
}

pub async fn create_base(
    State(state): State<AppState>,
    current: Access<BaseCreate>,
    Json(body): Json<CreateBaseBody>,
) -> Result<Response, AppError> {
    let name = body.name.trim();
    if name.is_empty() || name.chars().count() > 80 {
        return Ok(bad_request("tên base cần 1–80 ký tự"));
    }
    let id = data::create_base(
        &state.pool,
        current.current.user.id,
        name,
        &body.description,
    )
    .await?;
    audit_data(
        &state,
        Some(current.current.user.id),
        "base.created",
        name,
        json!({ "base_id": id }),
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "id": id, "name": name, "description": body.description })),
    )
        .into_response())
}

pub async fn list_bases(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Response, AppError> {
    // Chỉ liệt kê base người gọi có quyền (chủ / admin / được gắn vai) —
    // trước đây trả tên + mô tả mọi base của instance cho ai đăng nhập.
    let bases: Vec<data::BaseRow> = if current.can(crate::authz::BASE_ADMIN) {
        data::list_bases(&state.pool).await?
    } else {
        sqlx::query_as(
            "select b.id, b.name, b.description from bases b
             where b.owner_id = $1 or exists (
                 select 1 from user_roles ur
                 where ur.user_id = $1 and ur.base_id = b.id
             )
             order by b.created_at desc",
        )
        .bind(current.user.id)
        .fetch_all(&state.pool)
        .await?
    };
    let out: Vec<_> = bases
        .into_iter()
        .map(|b| json!({ "id": b.id, "name": b.name, "description": b.description }))
        .collect();
    Ok(ok_json(json!({ "bases": out })))
}

/// Base có ít nhất một bảng: trả kèm danh sách bảng để UI dùng chung.
pub async fn get_base(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(base_id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !crate::authz::can_access_base(&state.pool, &current, base_id).await? {
        return Ok(base_denied());
    }
    let Some(base) = data::list_bases(&state.pool)
        .await?
        .into_iter()
        .find(|b| b.id == base_id)
    else {
        return Ok(not_found());
    };
    let tables = data::list_tables(&state.pool, base_id).await?;
    let tables_json: Vec<_> = tables
        .into_iter()
        .map(|t| json!({ "id": t.id, "name": t.name }))
        .collect();
    Ok(ok_json(json!({
        "id": base.id,
        "name": base.name,
        "description": base.description,
        "tables": tables_json,
    })))
}

// ---------- table ----------

pub async fn create_table(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(base_id): Path<Uuid>,
    Json(body): Json<CreateTableBody>,
) -> Result<Response, AppError> {
    let name = body.name.trim();
    if name.is_empty() || name.chars().count() > 80 {
        return Ok(bad_request("tên bảng cần 1–80 ký tự"));
    }
    // Người tạo bảng cần quyền tạo base; G3 chưa tách quyền per-table.
    if !current.can(crate::authz::BASE_CREATE) {
        return Ok((
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "không có quyền tạo bảng" })),
        )
            .into_response());
    }
    // ... và phải thuộc base đó: tạo bảng vào base của người khác là ghi
    // cấu trúc vào tài nguyên private.
    if !crate::authz::can_access_base(&state.pool, &current, base_id).await? {
        return Ok(base_denied());
    }
    let id = match data::create_table(&state.pool, base_id, name, &body.fields).await {
        Ok(id) => id,
        Err(e) => return Ok(bad_request(user_msg(&e))),
    };
    audit_data(
        &state,
        Some(current.user.id),
        "table.created",
        name,
        json!({ "base_id": base_id, "table_id": id }),
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "id": id, "name": name, "fields": body.fields })),
    )
        .into_response())
}

pub async fn list_tables(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(base_id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !crate::authz::can_access_base(&state.pool, &current, base_id).await? {
        return Ok(base_denied());
    }
    let tables = data::list_tables(&state.pool, base_id).await?;
    let out: Vec<_> = tables
        .into_iter()
        .map(|t| json!({ "id": t.id, "name": t.name }))
        .collect();
    Ok(ok_json(json!({ "tables": out })))
}

pub async fn rename_table(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(table_id): Path<Uuid>,
    Json(body): Json<RenameBody>,
) -> Result<Response, AppError> {
    let name = body.name.trim();
    if name.is_empty() || name.chars().count() > 80 {
        return Ok(bad_request("tên bảng cần 1–80 ký tự"));
    }
    if !current.can(crate::authz::RECORD_EDIT) {
        return Ok((
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "không có quyền sửa bảng" })),
        )
            .into_response());
    }
    if table_denied(&state, &current, table_id).await? {
        return Ok(base_denied());
    }
    // G17 — cấu trúc bảng có thể phải chờ phê duyệt theo chính sách.
    if let Some(resp) = crate::approvals::guard_structure(
        &state,
        &current,
        "table.rename",
        table_id,
        json!({ "name": name }),
    )
    .await?
    {
        return Ok(resp);
    }
    if let Err(e) = data::rename_table(&state.pool, table_id, name).await {
        return Ok(bad_request(user_msg(&e)));
    }
    // Cấu trúc đã đổi: huỷ cache schema của bảng (G10).
    state.meta.invalidate_schema(table_id);
    audit_data(
        &state,
        Some(current.user.id),
        "table.renamed",
        name,
        json!({ "table_id": table_id }),
    )
    .await?;
    notify::structure_changed(
        &state,
        table_id,
        "table_renamed",
        current.user.id,
        &current.user.username,
    )
    .await;
    Ok(ok_json(json!({ "id": table_id, "name": name })))
}

pub async fn drop_table(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(table_id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !current.can(crate::authz::BASE_ADMIN) {
        return Ok((
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "không có quyền xoá bảng" })),
        )
            .into_response());
    }
    if table_denied(&state, &current, table_id).await? {
        return Ok(base_denied());
    }
    // G17 — cấu trúc bảng có thể phải chờ phê duyệt theo chính sách.
    if let Some(resp) =
        crate::approvals::guard_structure(&state, &current, "table.drop", table_id, json!({}))
            .await?
    {
        return Ok(resp);
    }
    // G18: lỗi nghiệp vụ (bảng mirror federation chỉ đọc, bảng không tồn
    // tại…) trả 422 kèm thông điệp, không phải lỗi máy chủ.
    if let Err(e) = data::drop_table(&state.pool, table_id).await {
        return Ok(bad_request(user_msg(&e)));
    }
    // Bảng đã xoá: cache schema nếu còn sẽ phục vụ dữ liệu cũ — huỷ ngay (G10).
    state.meta.invalidate_schema(table_id);
    audit_data(
        &state,
        Some(current.user.id),
        "table.dropped",
        "",
        json!({ "table_id": table_id }),
    )
    .await?;
    notify::structure_changed(
        &state,
        table_id,
        "table_dropped",
        current.user.id,
        &current.user.username,
    )
    .await;
    Ok(StatusCode::NO_CONTENT.into_response())
}

// ---------- field ----------

pub async fn list_fields(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(table_id): Path<Uuid>,
) -> Result<Response, AppError> {
    let Some(schema) = state.meta.schema(&state.pool, table_id).await? else {
        return Ok(not_found());
    };
    if table_denied(&state, &current, schema.table.id).await? {
        return Ok(base_denied());
    }
    let out: Vec<_> = schema
        .fields
        .iter()
        .map(|f| {
            json!({
                "id": f.id,
                "key": f.key,
                "name": f.name,
                "type": f.field_type,
                "config": f.config,
                "is_primary": f.is_primary,
                "required": f.required,
                "position": f.position,
            })
        })
        .collect();
    Ok(ok_json(json!({ "fields": out })))
}

pub async fn add_field(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(table_id): Path<Uuid>,
    Json(body): Json<FieldDef>,
) -> Result<Response, AppError> {
    if !current.can(crate::authz::RECORD_EDIT) {
        return Ok((
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "không có quyền thêm trường" })),
        )
            .into_response());
    }
    if table_denied(&state, &current, table_id).await? {
        return Ok(base_denied());
    }
    // G17 — cấu trúc bảng có thể phải chờ phê duyệt theo chính sách.
    if let Some(resp) = crate::approvals::guard_structure(
        &state,
        &current,
        "field.add",
        table_id,
        serde_json::to_value(&body).unwrap_or(json!({})),
    )
    .await?
    {
        return Ok(resp);
    }
    let id = match data::add_field(&state.pool, table_id, &body).await {
        Ok(id) => id,
        Err(e) => return Ok(bad_request(user_msg(&e))),
    };
    // Trường mới: cache schema của bảng đã cũ — huỷ để lần đọc sau nạp lại (G10).
    state.meta.invalidate_schema(table_id);
    audit_data(
        &state,
        Some(current.user.id),
        "field.added",
        &body.key,
        json!({ "table_id": table_id, "field_id": id, "type": body.field_type }),
    )
    .await?;
    // G7: cột mới đẩy ngay tới người đang mở bảng.
    notify::structure_changed(
        &state,
        table_id,
        "field_added",
        current.user.id,
        &current.user.username,
    )
    .await;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "id": id, "key": body.key, "type": body.field_type })),
    )
        .into_response())
}

pub async fn remove_field(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((table_id, field_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, AppError> {
    if !current.can(crate::authz::RECORD_EDIT) {
        return Ok((
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "không có quyền xoá trường" })),
        )
            .into_response());
    }
    if table_denied(&state, &current, table_id).await? {
        return Ok(base_denied());
    }
    // G17 — cấu trúc bảng có thể phải chờ phê duyệt theo chính sách.
    if let Some(resp) = crate::approvals::guard_structure(
        &state,
        &current,
        "field.remove",
        table_id,
        json!({ "field_id": field_id }),
    )
    .await?
    {
        return Ok(resp);
    }
    match data::remove_field(&state.pool, table_id, field_id).await {
        Ok(()) => {
            // Trường đã bỏ: cache schema cũ không còn đúng — huỷ ghi (G10).
            state.meta.invalidate_schema(table_id);
            audit_data(
                &state,
                Some(current.user.id),
                "field.removed",
                "",
                json!({ "table_id": table_id, "field_id": field_id }),
            )
            .await?;
            notify::structure_changed(
                &state,
                table_id,
                "field_removed",
                current.user.id,
                &current.user.username,
            )
            .await;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        Err(e) => Ok(bad_request(user_msg(&e))),
    }
}

// ---------- record ----------

fn parse_list_query(schema: &data::TableSchema, q: &RecordQuery) -> Result<ListParams, String> {
    let sort = q.sort.clone().unwrap_or_else(|| "created_at".into());
    // Trường sắp xếp phải tồn tại hoặc là cột hệ thống.
    match sort.as_str() {
        "created_at" | "modified_at" | "id" => {}
        other => {
            if schema.field(other).is_none() {
                return Err(format!("trường sắp xếp {other} không tồn tại"));
            }
        }
    }
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let cursor = match (&q.cursor, &q.cursor_id) {
        (Some(cv), Some(cid)) => {
            // Cursor nhận hai dạng: JSON (số, chuỗi JSON-encoded, mảng) hoặc chuỗi thô
            // (timestamp, text) — parse JSON trước, giữ nguyên nếu không phải JSON.
            let value =
                serde_json::from_str::<serde_json::Value>(cv).unwrap_or(Value::String(cv.clone()));
            let values = match value {
                Value::Array(arr) => arr,
                other => vec![other],
            };
            let id = Uuid::parse_str(cid).map_err(|_| format!("cursor_id không hợp lệ: {cid}"))?;
            Some((values, id))
        }
        (None, None) => None,
        _ => return Err("cursor và cursor_id phải đi cùng nhau".into()),
    };
    Ok(ListParams {
        sorts: vec![data::SortSpec {
            field: sort,
            dir: if q.order.as_deref() == Some("asc") {
                "asc".into()
            } else {
                "desc".into()
            },
        }],
        limit,
        cursor,
        trashed: q.trashed.unwrap_or(false),
        search: q.q.clone().filter(|s| !s.trim().is_empty()),
        filters: vec![],
    })
}

pub async fn list_records_api(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(table_id): Path<Uuid>,
    Query(q): Query<RecordQuery>,
) -> Result<Response, AppError> {
    let Some(schema) = state.meta.schema(&state.pool, table_id).await? else {
        return Ok(not_found());
    };
    // Đọc bản ghi theo id bảng bất kỳ: phải thuộc base của bảng (audit 1.1b).
    if table_denied(&state, &current, table_id).await? {
        return Ok(base_denied());
    }
    let params = match parse_list_query(&schema, &q) {
        Ok(p) => p,
        Err(e) => return Ok(bad_request(e)),
    };
    let (mut records, next) = match data::list_records(&state.pool, &schema, &params).await {
        Ok(r) => r,
        Err(e) => return Ok(bad_request(user_msg(&e))),
    };
    enrich_attachments(&state, &schema, &mut records).await?;
    let items: Vec<_> = records
        .iter()
        .map(|r| json!({ "id": r.id, "label": r.label, "data": r.data }))
        .collect();
    // Giữ dạng cũ của API bản ghi: một mức sắp xếp → cursor là một giá trị đơn.
    let next_json = next.map(|(values, id)| {
        let cursor = if values.len() == 1 {
            values.into_iter().next().unwrap_or(Value::Null)
        } else {
            Value::Array(values)
        };
        json!({ "cursor": cursor, "cursor_id": id })
    });
    Ok(ok_json(json!({ "records": items, "next": next_json })))
}

// ---------- liên kết dữ liệu ↔ tệp (G6) ----------

/// Đôn thông tin kho tệp (tên, dung lượng, loại, đang ở thùng rác) vào giá trị
/// attachment của bản ghi trước khi trả về — client không phải tra hai API.
async fn enrich_attachments(
    state: &AppState,
    schema: &data::TableSchema,
    records: &mut [data::RecordOut],
) -> Result<(), AppError> {
    let mut ids: Vec<Uuid> = vec![];
    for r in records.iter() {
        for f in &schema.fields {
            if f.field_type != "attachment" {
                continue;
            }
            if let Some(Value::Array(arr)) = r.data.get(&f.key) {
                for item in arr {
                    if let Some(id) = item.get("file_id").and_then(Value::as_str) {
                        if let Ok(id) = Uuid::parse_str(id) {
                            ids.push(id);
                        }
                    }
                }
            }
        }
    }
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return Ok(());
    }
    let found = files::files_by_ids(&state.pool, &ids).await?;
    let map: std::collections::HashMap<Uuid, &files::FileRow> =
        found.iter().map(|f| (f.id, f)).collect();
    for r in records.iter_mut() {
        for f in &schema.fields {
            if f.field_type != "attachment" {
                continue;
            }
            let Some(Value::Array(arr)) = r.data.get_mut(&f.key) else {
                continue;
            };
            for item in arr.iter_mut() {
                let Some(id) = item.get("file_id").and_then(Value::as_str) else {
                    continue;
                };
                let Ok(id) = Uuid::parse_str(id) else {
                    continue;
                };
                let Some(file) = map.get(&id) else { continue };
                if let Some(obj) = item.as_object_mut() {
                    obj.insert("name".into(), json!(file.name));
                    obj.insert("size".into(), json!(file.size));
                    obj.insert("content_type".into(), json!(file.content_type));
                    obj.insert("trashed".into(), json!(file.deleted_at.is_some()));
                }
            }
        }
    }
    Ok(())
}

pub async fn get_record_api(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((table_id, record_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, AppError> {
    let Some(schema) = state.meta.schema(&state.pool, table_id).await? else {
        return Ok(not_found());
    };
    if table_denied(&state, &current, table_id).await? {
        return Ok(base_denied());
    }
    match data::get_record(&state.pool, &schema, record_id).await? {
        Some(mut r) => {
            enrich_attachments(&state, &schema, std::slice::from_mut(&mut r)).await?;
            Ok(ok_json(json!({
                "id": r.id, "label": r.label, "data": r.data,
                "created_at": r.created_at, "modified_at": r.modified_at,
            })))
        }
        None => Ok(not_found()),
    }
}

pub async fn create_record(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(table_id): Path<Uuid>,
    Json(body): Json<RecordBody>,
) -> Result<Response, AppError> {
    if !current.can(crate::authz::RECORD_EDIT) {
        return Ok((
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "không có quyền tạo bản ghi" })),
        )
            .into_response());
    }
    let Some(schema) = state.meta.schema(&state.pool, table_id).await? else {
        return Ok(not_found());
    };
    if table_denied(&state, &current, table_id).await? {
        return Ok(base_denied());
    }
    match data::insert_record(&state.pool, &schema, current.user.id, &body.data).await {
        Ok(r) => {
            audit_data(
                &state,
                Some(current.user.id),
                "record.created",
                &r.label.to_string(),
                json!({ "table_id": table_id, "record_id": r.id }),
            )
            .await?;
            notify::record_changed(
                &state,
                table_id,
                "created",
                r.id,
                current.user.id,
                &current.user.username,
            )
            .await;
            Ok((
                StatusCode::CREATED,
                Json(json!({ "id": r.id, "label": r.label, "data": r.data })),
            )
                .into_response())
        }
        Err(e) => Ok(bad_request(user_msg(&e))),
    }
}

pub async fn create_records_batch(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(table_id): Path<Uuid>,
    Json(body): Json<BatchBody>,
) -> Result<Response, AppError> {
    if !current.can(crate::authz::RECORD_EDIT) {
        return Ok((
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "không có quyền tạo bản ghi" })),
        )
            .into_response());
    }
    let Some(schema) = state.meta.schema(&state.pool, table_id).await? else {
        return Ok(not_found());
    };
    if table_denied(&state, &current, table_id).await? {
        return Ok(base_denied());
    }
    if body.records.is_empty() || body.records.len() > 1000 {
        return Ok(bad_request("batch cần 1–1000 bản ghi"));
    }
    let mut created = vec![];
    let mut errors = vec![];
    for (i, rec) in body.records.iter().enumerate() {
        match data::insert_record(&state.pool, &schema, current.user.id, rec).await {
            Ok(r) => created.push(json!({ "id": r.id, "label": r.label })),
            Err(e) => errors.push(json!({ "index": i, "error": format!("{:#}", e.0) })),
        }
    }
    audit_data(
        &state,
        Some(current.user.id),
        "record.batch_created",
        "",
        json!({ "table_id": table_id, "created": created.len(), "failed": errors.len() }),
    )
    .await?;
    // G7: hàng loạt lớn thì báo client tải lại view; ít thì đổi từng dòng.
    if created.len() > 20 {
        state.hub.publish_record(
            table_id,
            "reload",
            None,
            current.user.id,
            &current.user.username,
        );
    } else {
        for rec in &created {
            if let Some(id) = rec
                .get("id")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok())
            {
                notify::record_changed(
                    &state,
                    table_id,
                    "created",
                    id,
                    current.user.id,
                    &current.user.username,
                )
                .await;
            }
        }
    }
    Ok((
        StatusCode::CREATED,
        Json(json!({ "created": created, "errors": errors })),
    )
        .into_response())
}

pub async fn update_record(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((table_id, record_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<RecordBody>,
) -> Result<Response, AppError> {
    if !current.can(crate::authz::RECORD_EDIT) {
        return Ok((
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "không có quyền sửa bản ghi" })),
        )
            .into_response());
    }
    let Some(schema) = state.meta.schema(&state.pool, table_id).await? else {
        return Ok(not_found());
    };
    if table_denied(&state, &current, table_id).await? {
        return Ok(base_denied());
    }
    match data::update_record(&state.pool, &schema, current.user.id, record_id, &body.data).await {
        Ok(r) => {
            audit_data(
                &state,
                Some(current.user.id),
                "record.updated",
                &r.label.to_string(),
                json!({ "table_id": table_id, "record_id": record_id }),
            )
            .await?;
            notify::record_changed(
                &state,
                table_id,
                "updated",
                record_id,
                current.user.id,
                &current.user.username,
            )
            .await;
            Ok(ok_json(
                json!({ "id": r.id, "label": r.label, "data": r.data }),
            ))
        }
        Err(e) => Ok(bad_request(user_msg(&e))),
    }
}

// ---------- thùng rác / khôi phục / prefs ----------

#[derive(Deserialize)]
pub struct BulkTrashBody {
    pub ids: Vec<Uuid>,
}

/// G17 — xoá nhiều bản ghi một lệnh: dưới ngưỡng (hoặc chính sách tắt) thì
/// chạy thẳng; đạt ngưỡng thì trả 202 kèm id yêu cầu phê duyệt, dữ liệu
/// chưa bị đụng tới.
pub async fn bulk_trash_records(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(table_id): Path<Uuid>,
    Json(body): Json<BulkTrashBody>,
) -> Result<Response, AppError> {
    if !current.can(crate::authz::RECORD_EDIT) {
        return Ok((
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "không có quyền xoá bản ghi" })),
        )
            .into_response());
    }
    if table_denied(&state, &current, table_id).await? {
        return Ok(base_denied());
    }
    if body.ids.is_empty() {
        return Ok(bad_request("danh sách id bản ghi rỗng"));
    }
    match crate::approvals::bulk_trash(&state, current.user.id, table_id, &body.ids).await? {
        crate::approvals::BulkOutcome::Executed(n) => {
            audit_data(
                &state,
                Some(current.user.id),
                "record.bulk_trashed",
                "",
                json!({ "table_id": table_id, "count": n, "via": "api" }),
            )
            .await?;
            Ok(ok_json(json!({ "trashed": n })))
        }
        crate::approvals::BulkOutcome::AwaitingApproval(id) => Ok((
            StatusCode::ACCEPTED,
            Json(json!({
                "approval_id": id,
                "status": "awaiting_approval",
                "message": "Số bản ghi vượt ngưỡng — chờ phê duyệt, chưa xoá bản ghi nào.",
            })),
        )
            .into_response()),
    }
}

pub async fn trash_record(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((table_id, record_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, AppError> {
    if !current.can(crate::authz::RECORD_EDIT) {
        return Ok((
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "không có quyền xoá bản ghi" })),
        )
            .into_response());
    }
    if table_denied(&state, &current, table_id).await? {
        return Ok(base_denied());
    }
    match records_extra::trash_record_by_id(&state.pool, Some(current.user.id), table_id, record_id)
        .await
    {
        Ok(Ok(true)) => {
            audit_data(
                &state,
                Some(current.user.id),
                "record.trashed",
                "",
                json!({ "table_id": table_id, "record_id": record_id }),
            )
            .await?;
            notify::record_changed(
                &state,
                table_id,
                "trashed",
                record_id,
                current.user.id,
                &current.user.username,
            )
            .await;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        Ok(Ok(false)) => Ok(not_found()),
        Ok(Err(e)) => Ok(bad_request(e)),
        Err(e) => Ok(bad_request(user_msg(&e))),
    }
}

pub async fn restore_record(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((table_id, record_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, AppError> {
    if !current.can(crate::authz::RECORD_EDIT) {
        return Ok((
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "không có quyền khôi phục bản ghi" })),
        )
            .into_response());
    }
    if table_denied(&state, &current, table_id).await? {
        return Ok(base_denied());
    }
    match records_extra::restore_record_by_id(
        &state.pool,
        Some(current.user.id),
        table_id,
        record_id,
    )
    .await
    {
        Ok(Ok(true)) => {
            audit_data(
                &state,
                Some(current.user.id),
                "record.restored",
                "",
                json!({ "table_id": table_id, "record_id": record_id }),
            )
            .await?;
            notify::record_changed(
                &state,
                table_id,
                "restored",
                record_id,
                current.user.id,
                &current.user.username,
            )
            .await;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        Ok(Ok(false)) => Ok(not_found()),
        Ok(Err(e)) => Ok(bad_request(e)),
        Err(e) => Ok(bad_request(user_msg(&e))),
    }
}

pub async fn purge_record(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((table_id, record_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, AppError> {
    if !current.can(crate::authz::RECORD_EDIT) {
        return Ok((
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "không có quyền xoá vĩnh viễn" })),
        )
            .into_response());
    }
    let Some(schema) = state.meta.schema(&state.pool, table_id).await? else {
        return Ok(not_found());
    };
    if table_denied(&state, &current, table_id).await? {
        return Ok(base_denied());
    }
    match records_extra::purge_record(&state.pool, &schema, record_id).await {
        Ok(true) => {
            audit_data(
                &state,
                Some(current.user.id),
                "record.purged",
                "",
                json!({ "table_id": table_id, "record_id": record_id }),
            )
            .await?;
            notify::record_changed(
                &state,
                table_id,
                "purged",
                record_id,
                current.user.id,
                &current.user.username,
            )
            .await;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        Ok(false) => Ok(not_found()),
        Err(e) => Ok(bad_request(user_msg(&e))),
    }
}

pub async fn get_prefs(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(table_id): Path<Uuid>,
) -> Result<Response, AppError> {
    let prefs = records_extra::get_table_prefs(&state.pool, current.user.id, table_id).await?;
    Ok(ok_json(prefs))
}

pub async fn put_prefs(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(table_id): Path<Uuid>,
    Json(body): Json<PrefsBody>,
) -> Result<Response, AppError> {
    records_extra::set_table_prefs(&state.pool, current.user.id, table_id, &body.prefs).await?;
    Ok(ok_json(body.prefs))
}

// ---------- tính toán lại ----------

/// Tính lại toàn bộ trường formula của một bảng theo dữ liệu hiện tại
/// (tiêu chí nghiệm thu: đúng trên bộ test cố định).
pub async fn recompute_table(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(table_id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !current.can(crate::authz::RECORD_EDIT) {
        return Ok((
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "không có quyền tính lại" })),
        )
            .into_response());
    }
    let Some(schema) = state.meta.schema(&state.pool, table_id).await? else {
        return Ok(not_found());
    };
    if table_denied(&state, &current, table_id).await? {
        return Ok(base_denied());
    }
    // G18: bảng mirror federation chỉ đọc — không tính lại trường.
    crate::federation::ensure_table_writable(&state.pool, table_id).await?;
    // (key, expression) của từng trường formula — đủ dữ liệu để tính lại.
    let formulas: Vec<(String, String)> = schema
        .fields
        .iter()
        .filter(|f| f.field_type == "formula")
        .filter_map(|f| {
            f.config
                .get("expression")
                .and_then(|v| v.as_str())
                .map(|e| (f.key.clone(), e.to_owned()))
        })
        .collect();
    if formulas.is_empty() {
        return Ok(ok_json(json!({ "recomputed": 0 })));
    }
    // Duyệt hết bảng theo con trỏ, mỗi khối 500 — sắp xếp mặc định là
    // created_at desc + id, hai cột không đổi khi ghi trường tính toán nên
    // con trỏ đứng giữa chừng vẫn chính xác.
    let mut recomputed = 0usize;
    let mut cursor: Option<(Vec<Value>, Uuid)> = None;
    loop {
        let params = ListParams {
            limit: 500,
            cursor: cursor.clone(),
            ..Default::default()
        };
        let (records, next) = data::list_records(&state.pool, &schema, &params).await?;
        for rec in &records {
            let mut patch = serde_json::Map::new();
            for (key, expr_str) in &formulas {
                if let Ok(expr) = compute::parse_formula(expr_str) {
                    if let Ok(v) = compute::compute_formula(&expr, &rec.data, &schema) {
                        patch.insert(key.clone(), v);
                    }
                }
            }
            if patch.is_empty() {
                continue;
            }
            let update = serde_json::Value::Object(patch);
            // Ghi kết quả tính toán thẳng vào JSONB, không qua validate
            // (trường tính toán bị validate chặn giá trị tay — hợp lý).
            data::update_computed(&state.pool, &schema, rec.id, &update).await?;
            recomputed += 1;
        }
        match next {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    audit_data(
        &state,
        Some(current.user.id),
        "table.recomputed",
        "",
        json!({ "table_id": table_id, "recomputed": recomputed }),
    )
    .await?;
    // G7: tính lại đổi hàng loạt — client đang mở view tải lại cho khớp.
    state.hub.publish_record(
        table_id,
        "reload",
        None,
        current.user.id,
        &current.user.username,
    );
    Ok(ok_json(json!({ "recomputed": recomputed })))
}

// ---------- bình luận / dòng thời gian / thông báo (G6) ----------

#[derive(Deserialize)]
pub struct CommentBody {
    pub body: String,
}

fn comment_json(c: &comments::CommentRow) -> Value {
    json!({
        "id": c.id,
        "author": c.author,
        "author_id": c.author_id,
        "body": c.body,
        "mentions": c.mentions,
        "created_at": c.created_at.to_rfc3339(),
    })
}

fn activity_json(a: &crate::activity::ActivityRow) -> Value {
    json!({
        "action": a.action,
        "label": crate::activity::activity_label(&a.action),
        "actor": a.actor,
        "detail": a.detail,
        "created_at": a.created_at.to_rfc3339(),
    })
}

pub async fn list_record_comments(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((table_id, record_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, AppError> {
    if table_denied(&state, &current, table_id).await? {
        return Ok(base_denied());
    }
    let target = comments::Target::Record {
        table_id,
        record_id,
    };
    let rows = comments::list_comments(&state.pool, target).await?;
    let unread = comments::unread_count(&state.pool, current.user.id, target).await?;
    let out: Vec<_> = rows.iter().map(comment_json).collect();
    Ok(ok_json(json!({ "comments": out, "unread": unread })))
}

/// Bình luận trên bản ghi: chỉ cần đăng nhập — người xem vẫn thảo luận được.
/// Tác giả được đánh dấu đọc ngay bình luận của mình.
pub async fn create_record_comment(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((table_id, record_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<CommentBody>,
) -> Result<Response, AppError> {
    if table_denied(&state, &current, table_id).await? {
        return Ok(base_denied());
    }
    let target = comments::Target::Record {
        table_id,
        record_id,
    };
    let row = match comments::create_comment(&state.pool, current.user.id, target, &body.body).await
    {
        Ok(r) => r,
        Err(e) => return Ok(bad_request(user_msg(&e))),
    };
    comments::mark_read(&state.pool, current.user.id, target).await?;
    audit_data(
        &state,
        Some(current.user.id),
        "comment.created",
        "",
        json!({ "table_id": table_id, "record_id": record_id }),
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "comment": comment_json(&row) })),
    )
        .into_response())
}

pub async fn list_record_activity(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((table_id, record_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, AppError> {
    if table_denied(&state, &current, table_id).await? {
        return Ok(base_denied());
    }
    let rows = crate::activity::record_timeline(&state.pool, table_id, record_id, 100).await?;
    let out: Vec<_> = rows.iter().map(activity_json).collect();
    Ok(ok_json(json!({ "activities": out })))
}

/// Bình luận trên tệp: chỉ chủ sở hữu hoặc admin (file.manage) thấy và viết.
async fn file_for_comment(
    state: &AppState,
    current: &CurrentUser,
    file_id: Uuid,
) -> Result<Option<Response>, AppError> {
    let Some(f) = files::file_of(&state.pool, file_id).await? else {
        return Ok(Some(not_found()));
    };
    if f.owner_id != current.user.id && !current.can(crate::authz::FILE_MANAGE) {
        return Ok(Some(
            (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "tệp không thuộc về bạn" })),
            )
                .into_response(),
        ));
    }
    Ok(None)
}

pub async fn list_file_comments(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(file_id): Path<Uuid>,
) -> Result<Response, AppError> {
    if let Some(res) = file_for_comment(&state, &current, file_id).await? {
        return Ok(res);
    }
    let target = comments::Target::File { file_id };
    let rows = comments::list_comments(&state.pool, target).await?;
    let unread = comments::unread_count(&state.pool, current.user.id, target).await?;
    let out: Vec<_> = rows.iter().map(comment_json).collect();
    Ok(ok_json(json!({ "comments": out, "unread": unread })))
}

pub async fn create_file_comment(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(file_id): Path<Uuid>,
    Json(body): Json<CommentBody>,
) -> Result<Response, AppError> {
    if let Some(res) = file_for_comment(&state, &current, file_id).await? {
        return Ok(res);
    }
    let target = comments::Target::File { file_id };
    let row = match comments::create_comment(&state.pool, current.user.id, target, &body.body).await
    {
        Ok(r) => r,
        Err(e) => return Ok(bad_request(user_msg(&e))),
    };
    comments::mark_read(&state.pool, current.user.id, target).await?;
    audit_data(
        &state,
        Some(current.user.id),
        "comment.created",
        "",
        json!({ "file_id": file_id }),
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "comment": comment_json(&row) })),
    )
        .into_response())
}

pub async fn list_file_activity(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(file_id): Path<Uuid>,
) -> Result<Response, AppError> {
    if let Some(res) = file_for_comment(&state, &current, file_id).await? {
        return Ok(res);
    }
    let rows = crate::activity::file_timeline(&state.pool, file_id, 100).await?;
    let out: Vec<_> = rows.iter().map(activity_json).collect();
    Ok(ok_json(json!({ "activities": out })))
}

/// Xoá bình luận: tác giả hoặc admin (file.manage) — dùng cho cả hai loại đích.
pub async fn delete_comment(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(comment_id): Path<Uuid>,
) -> Result<Response, AppError> {
    match comments::delete_comment(
        &state.pool,
        current.user.id,
        current.can(crate::authz::FILE_MANAGE),
        comment_id,
    )
    .await
    {
        Ok(true) => Ok(StatusCode::NO_CONTENT.into_response()),
        Ok(false) => Ok(not_found()),
        Err(e) => Err(e),
    }
}

pub async fn list_notifications(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Response, AppError> {
    let rows = comments::list_notifications(&state.pool, current.user.id, 50).await?;
    let unread = comments::unread_notifications(&state.pool, current.user.id).await?;
    let out: Vec<_> = rows
        .iter()
        .map(|n| {
            json!({
                "id": n.id,
                "kind": n.kind,
                "body": n.body,
                "link": n.link,
                "read": n.read_at.is_some(),
                "created_at": n.created_at.to_rfc3339(),
            })
        })
        .collect();
    Ok(ok_json(json!({ "notifications": out, "unread": unread })))
}

/// Đánh dấu mọi thông báo của người dùng là đã đọc.
pub async fn read_notifications(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Response, AppError> {
    let read = comments::mark_all_read(&state.pool, current.user.id).await?;
    Ok(ok_json(json!({ "read": read })))
}

// ---------- view (G4) ----------

#[derive(Deserialize)]
pub struct CreateViewBody {
    pub name: String,
    pub view_type: String,
    #[serde(default)]
    pub config: serde_json::Value,
}

#[derive(Deserialize)]
pub struct UpdateViewBody {
    pub name: Option<String>,
    pub config: Option<serde_json::Value>,
}

#[derive(Deserialize)]
pub struct LockBody {
    pub locked: bool,
}

#[derive(Deserialize)]
pub struct ViewRecordsQuery {
    pub limit: Option<i64>,
    pub cursor: Option<String>,
    pub cursor_id: Option<String>,
    pub trashed: Option<bool>,
}

fn view_json(v: &crate::views::ViewRow) -> serde_json::Value {
    json!({
        "id": v.id,
        "table_id": v.table_id,
        "name": v.name,
        "view_type": v.view_type,
        "config": v.config,
        "position": v.position,
        "is_locked": v.is_locked,
        "is_shared": v.share_token_hash.is_some(),
    })
}

pub async fn list_views_api(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(table_id): Path<Uuid>,
) -> Result<Response, AppError> {
    if table_denied(&state, &current, table_id).await? {
        return Ok(base_denied());
    }
    let views = crate::views::list_views(&state.pool, table_id).await?;
    let out: Vec<_> = views.iter().map(view_json).collect();
    Ok(ok_json(json!({ "views": out })))
}

pub async fn create_view_api(
    State(state): State<AppState>,
    current: Access<crate::authz::RecordEdit>,
    Path(table_id): Path<Uuid>,
    Json(body): Json<CreateViewBody>,
) -> Result<Response, AppError> {
    if table_denied(&state, &current.current, table_id).await? {
        return Ok(base_denied());
    }
    let Some(schema) = state.meta.schema(&state.pool, table_id).await? else {
        return Ok(not_found());
    };
    match crate::views::create_view(
        &state.pool,
        &schema,
        current.current.user.id,
        &body.name,
        &body.view_type,
        &body.config,
    )
    .await
    {
        Ok(id) => {
            audit_data(
                &state,
                Some(current.current.user.id),
                "view.created",
                body.name.trim(),
                json!({ "table_id": table_id, "view_id": id, "view_type": body.view_type }),
            )
            .await?;
            let view = crate::views::load_view(&state.pool, id)
                .await?
                .ok_or_else(|| AppError(anyhow::anyhow!("dạng xem vừa tạo không tìm thấy")))?;
            Ok((StatusCode::CREATED, Json(view_json(&view))).into_response())
        }
        Err(e) => Ok(bad_request(e)),
    }
}

pub async fn get_view_api(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(view_id): Path<Uuid>,
) -> Result<Response, AppError> {
    match crate::views::load_view(&state.pool, view_id).await? {
        Some(v) => {
            if table_denied(&state, &current, v.table_id).await? {
                return Ok(base_denied());
            }
            Ok(ok_json(view_json(&v)))
        }
        None => Ok(not_found()),
    }
}

/// Sửa tên / cấu hình view; view bị khóa chỉ admin (base.admin) sửa được.
pub async fn patch_view_api(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(view_id): Path<Uuid>,
    Json(body): Json<UpdateViewBody>,
) -> Result<Response, AppError> {
    if !current.can(crate::authz::RECORD_EDIT) {
        return Ok((
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "không có quyền sửa dạng xem" })),
        )
            .into_response());
    }
    let Some(view) = crate::views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found());
    };
    if table_denied(&state, &current, view.table_id).await? {
        return Ok(base_denied());
    }
    let is_admin = current.can(crate::authz::BASE_ADMIN);
    if let Err(msg) = crate::views::check_modifiable(&view, is_admin) {
        audit_data(
            &state,
            Some(current.user.id),
            "access.denied",
            &view.name,
            json!({ "required": crate::authz::BASE_ADMIN, "reason": "view_locked" }),
        )
        .await?;
        return Ok((StatusCode::FORBIDDEN, Json(json!({ "error": msg }))).into_response());
    }
    if let Some(name) = &body.name {
        if let Err(e) = crate::views::rename_view(&state.pool, &view, is_admin, name).await {
            return Ok(bad_request(e));
        }
        audit_data(
            &state,
            Some(current.user.id),
            "view.renamed",
            name.trim(),
            json!({ "view_id": view_id }),
        )
        .await?;
    }
    if let Some(config) = &body.config {
        let Some(schema) = state.meta.schema(&state.pool, view.table_id).await? else {
            return Ok(not_found());
        };
        match crate::views::save_view_config(&state.pool, &schema, &view, is_admin, config).await {
            Ok(_) => {
                audit_data(
                    &state,
                    Some(current.user.id),
                    "view.updated",
                    &view.name,
                    json!({ "view_id": view_id }),
                )
                .await?;
            }
            Err(e) => return Ok(bad_request(e)),
        }
    }
    let updated = crate::views::load_view(&state.pool, view_id)
        .await?
        .ok_or_else(|| AppError(anyhow::anyhow!("dạng xem không tìm thấy sau khi sửa")))?;
    Ok(ok_json(view_json(&updated)))
}

pub async fn delete_view_api(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(view_id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !current.can(crate::authz::RECORD_EDIT) {
        return Ok((
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "không có quyền xoá dạng xem" })),
        )
            .into_response());
    }
    let Some(view) = crate::views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found());
    };
    if table_denied(&state, &current, view.table_id).await? {
        return Ok(base_denied());
    }
    let is_admin = current.can(crate::authz::BASE_ADMIN);
    if let Err(msg) = crate::views::check_modifiable(&view, is_admin) {
        audit_data(
            &state,
            Some(current.user.id),
            "access.denied",
            &view.name,
            json!({ "required": crate::authz::BASE_ADMIN, "reason": "view_locked" }),
        )
        .await?;
        return Ok((StatusCode::FORBIDDEN, Json(json!({ "error": msg }))).into_response());
    }
    if let Err(e) = crate::views::delete_view(&state.pool, &view, is_admin).await {
        return Ok(bad_request(e));
    }
    audit_data(
        &state,
        Some(current.user.id),
        "view.deleted",
        &view.name,
        json!({ "view_id": view_id, "table_id": view.table_id }),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Bật chia sẻ: trả về token để ghép thành /share/<token>.
pub async fn share_view_api(
    State(state): State<AppState>,
    current: Access<crate::authz::ShareCreate>,
    Path(view_id): Path<Uuid>,
) -> Result<Response, AppError> {
    let Some(view) = crate::views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found());
    };
    // Bật share công khai view của người khác: phải thuộc base của view
    // trước khi đụng vào token chia sẻ (audit 1.1b — biến thể nguy hiểm nhất).
    if table_denied(&state, &current.current, view.table_id).await? {
        return Ok(base_denied());
    }
    let is_admin = current.current.can(crate::authz::BASE_ADMIN);
    if let Err(msg) = crate::views::check_modifiable(&view, is_admin) {
        audit_data(
            &state,
            Some(current.current.user.id),
            "access.denied",
            &view.name,
            json!({ "required": crate::authz::BASE_ADMIN, "reason": "view_locked" }),
        )
        .await?;
        return Ok((StatusCode::FORBIDDEN, Json(json!({ "error": msg }))).into_response());
    }
    let token = match crate::views::enable_share(&state.pool, &view).await {
        Ok(t) => t,
        Err(e) => return Ok(bad_request(e)),
    };
    audit_data(
        &state,
        Some(current.current.user.id),
        "view.shared",
        &view.name,
        json!({ "view_id": view_id, "via": "api" }),
    )
    .await?;
    Ok(ok_json(json!({ "url": format!("/share/{token}") })))
}

pub async fn unshare_view_api(
    State(state): State<AppState>,
    current: Access<crate::authz::ShareCreate>,
    Path(view_id): Path<Uuid>,
) -> Result<Response, AppError> {
    let Some(view) = crate::views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found());
    };
    if table_denied(&state, &current.current, view.table_id).await? {
        return Ok(base_denied());
    }
    let is_admin = current.current.can(crate::authz::BASE_ADMIN);
    if let Err(msg) = crate::views::check_modifiable(&view, is_admin) {
        audit_data(
            &state,
            Some(current.current.user.id),
            "access.denied",
            &view.name,
            json!({ "required": crate::authz::BASE_ADMIN, "reason": "view_locked" }),
        )
        .await?;
        return Ok((StatusCode::FORBIDDEN, Json(json!({ "error": msg }))).into_response());
    }
    match crate::views::disable_share(&state.pool, &view).await {
        Ok(()) => {}
        Err(e) => return Ok(bad_request(e)),
    }
    audit_data(
        &state,
        Some(current.current.user.id),
        "view.unshared",
        &view.name,
        json!({ "view_id": view_id }),
    )
    .await?;
    Ok(ok_json(json!({ "shared": false })))
}

/// Khóa / mở khóa cấu hình — chỉ admin.
pub async fn lock_view_api(
    State(state): State<AppState>,
    current: Access<crate::authz::BaseAdmin>,
    Path(view_id): Path<Uuid>,
    Json(body): Json<LockBody>,
) -> Result<Response, AppError> {
    let Some(view) = crate::views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found());
    };
    if table_denied(&state, &current.current, view.table_id).await? {
        return Ok(base_denied());
    }
    crate::views::set_locked(&state.pool, &view, body.locked).await?;
    audit_data(
        &state,
        Some(current.current.user.id),
        if body.locked {
            "view.locked"
        } else {
            "view.unlocked"
        },
        &view.name,
        json!({ "view_id": view_id }),
    )
    .await?;
    Ok(ok_json(json!({ "locked": body.locked })))
}

/// Danh sách bản ghi theo đúng bộ lọc – sắp xếp của view.
pub async fn view_records_api(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(view_id): Path<Uuid>,
    Query(q): Query<ViewRecordsQuery>,
) -> Result<Response, AppError> {
    let Some(view) = crate::views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found());
    };
    if table_denied(&state, &current, view.table_id).await? {
        return Ok(base_denied());
    }
    let Some(schema) = state.meta.schema(&state.pool, view.table_id).await? else {
        return Ok(not_found());
    };
    let cfg =
        crate::views::ViewConfig::parse(&view.config).map_err(|e| AppError(anyhow::anyhow!(e)))?;
    let cursor = match (&q.cursor, &q.cursor_id) {
        (Some(cv), Some(cid)) => {
            let value = serde_json::from_str::<Value>(cv).unwrap_or(Value::String(cv.clone()));
            let values = match value {
                Value::Array(arr) => arr,
                other => vec![other],
            };
            let id = Uuid::parse_str(cid)
                .map_err(|_| AppError(anyhow::anyhow!("cursor_id không hợp lệ")))?;
            Some((values, id))
        }
        _ => None,
    };
    let params = ListParams {
        sorts: cfg.sorts,
        limit: q.limit.unwrap_or(100).clamp(1, 500),
        cursor,
        trashed: q.trashed.unwrap_or(false),
        search: None,
        filters: cfg.filters,
    };
    let (mut records, next) = match data::list_records(&state.pool, &schema, &params).await {
        Ok(r) => r,
        Err(e) => return Ok(bad_request(user_msg(&e))),
    };
    enrich_attachments(&state, &schema, &mut records).await?;
    let items: Vec<_> = records
        .iter()
        .map(|r| json!({ "id": r.id, "label": r.label, "data": r.data }))
        .collect();
    let next_json = next.map(|(values, id)| json!({ "cursor": values, "cursor_id": id }));
    Ok(ok_json(json!({ "records": items, "next": next_json })))
}

#[cfg(test)]
mod guard_tests {
    use super::{guard_outbound_url, normalize_ipv4};

    #[test]
    fn ipv4_shorthand_normalizes_like_whatwg() {
        // Bốn dạng viết tắt WHATWG đều phải quy về IP đầy đủ.
        assert_eq!(
            normalize_ipv4("127.1").map(|v| v.to_string()),
            Some("127.0.0.1".into())
        );
        assert_eq!(
            normalize_ipv4("10.1").map(|v| v.to_string()),
            Some("10.0.0.1".into())
        );
        assert_eq!(
            normalize_ipv4("192.168.1").map(|v| v.to_string()),
            Some("192.168.0.1".into())
        );
        assert_eq!(
            normalize_ipv4("0x7f.1").map(|v| v.to_string()),
            Some("127.0.0.1".into())
        );
        assert_eq!(
            normalize_ipv4("3232235777").map(|v| v.to_string()),
            Some("192.168.1.1".into())
        );
        // Tên miền thường không bị nhầm là IPv4 viết tắt.
        assert_eq!(normalize_ipv4("hook.example.com"), None);
        assert_eq!(normalize_ipv4("localhost"), None);
    }

    #[test]
    fn guard_blocks_ipv4_shorthands() {
        // `127.1` từng lọt guard vì std::net::IpAddr không parse được —
        // client (reqwest/WHATWG) vẫn diễn dịch thành 127.0.0.1.
        for url in [
            "http://127.1:6379/",
            "http://0x7f.1/",
            "http://10.1/",
            "http://192.168.1/",
            "http://3232235777/",
        ] {
            assert!(guard_outbound_url(url).is_err(), "phải chặn {url}");
        }
    }

    #[test]
    fn guard_still_allows_public_hosts() {
        assert!(guard_outbound_url("https://hook.example.com/path").is_ok());
        assert!(guard_outbound_url("http://8.8.8.8/").is_ok());
        // Tên nội bộ ngắn vẫn chặn như cũ.
        assert!(guard_outbound_url("http://db:5432/").is_err());
        assert!(guard_outbound_url("http://localhost/").is_err());
    }
}
