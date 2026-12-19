//! Trang web của G4: dạng xem dữ liệu — grid / kanban / gallery / calendar / form.
//!
//! Theo nguyên tắc API-first, các trang này dựng trên cùng tầng `data` và
//! `views` mà REST API dùng. Grid sửa ô trực tiếp qua HTMX; mọi trang vẫn dùng
//! được ở mức cơ bản khi JS bị tắt nhờ form POST + trang panel đầy đủ.

use std::collections::HashMap;

use chrono::Datelike;

use askama::Template as _;
use axum::extract::{ConnectInfo, Path, Query, RawForm, RawQuery, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::AssertSqlSafe;
use uuid::Uuid;

use crate::auth::audit;
use crate::authz::{self, Access, BaseAdmin, CurrentUser, DenyReason, RecordEdit, ShareCreate};
use crate::comments;
use crate::data::{self, FilterCond, ListParams, SortSpec, TableSchema};
use crate::error::AppError;
use crate::files;
use crate::notify;
use crate::records_extra;
use crate::state::AppState;
use crate::templates::{
    ActivityView, AttachmentChip, CellDisplayTemplate, CellEditTemplate, CommentView,
    GalleryFileCtx, GridRowsTemplate, HtmlTemplate, NotFoundTemplate, PanelPageTemplate,
    PanelTemplate, PublicFormDoneTemplate, PublicFormTemplate, SharePageTemplate, UserOption,
    UserView, ViewConfigTemplate, ViewDisplayTemplate, ViewPageTemplate,
};
use crate::views::{self, DisplayPrefs, ViewConfig};

/// Số dòng mỗi khối của grid (tải thêm theo khối).
const GRID_BLOCK: i64 = 50;
/// Giới hạn nạp cho kanban / gallery / calendar trong một trang.
const BOARD_LIMIT: i64 = 500;

/// V2-31: board (kanban/gallery/calendar) nhận limit từ query — mặc định
/// 500, trần 2000; badge đếm cột giờ tính theo COUNT thật (như API) thay vì
/// số dòng hiển thị.
const BOARD_LIMIT_MAX: i64 = 2000;
/// Tối đa dòng khi xuất CSV nhanh.
const CSV_MAX: usize = 10_000;
/// Form công khai: tối đa 10 lần gửi mỗi 5 phút cho một IP.
const FORM_SUBMIT_ATTEMPTS: usize = 10;
const FORM_WINDOW: std::time::Duration = std::time::Duration::from_secs(300);

// ---------- trợ giúp chung ----------

fn user_view(current: &CurrentUser) -> UserView {
    let u = &current.user;
    UserView {
        username: u.username.clone(),
        email: u.email.clone(),
        display_name: u.display_name.clone(),
        role_name: u
            .role_name
            .clone()
            .unwrap_or_else(|| "Thành viên".to_owned()),
        role_key: u.role_key.clone().unwrap_or_else(|| "member".to_owned()),
        can_manage_members: current.can(authz::MEMBER_MANAGE),
        can_read_audit: current.can(authz::AUDIT_READ),
        csrf: current.user.csrf_secret.clone(),
        locale: current.user.locale.clone().unwrap_or_else(|| "vi".into()),
    }
}

fn not_found_page() -> Response {
    (StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response()
}

fn is_htmx(headers: &HeaderMap) -> bool {
    headers
        .get("hx-request")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
}

/// Trường có nhập liệu được không (không tính tự sinh / tính toán).
fn field_editable(field_type: &str) -> bool {
    !crate::fields::AUTO_TYPES.contains(&field_type)
        && !crate::fields::COMPUTED_TYPES.contains(&field_type)
}

/// Loại input HTML cho một kiểu trường (dùng ở cell edit, panel, form).
fn input_kind(field_type: &str) -> &'static str {
    match field_type {
        "single_line" => "text",
        "long_text" => "textarea",
        "number" => "number",
        "decimal" | "currency" | "percent" | "duration" => "decimal",
        "date" => "date",
        "datetime" => "datetime",
        "checkbox" => "checkbox",
        "single_select" => "select",
        "multi_select" => "multi",
        "user" => "user",
        // G6: chips tệp hiện tại + bộ chọn từ kho, không phải ô nhập tay.
        "attachment" => "attachment",
        _ => "text",
    }
}

/// Giá trị JSON → chuỗi hiển thị trong ô lưới.
fn cell_text(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(if *b { "✓".into() } else { "—".into() }),
        Value::Array(arr) => Some(
            arr.iter()
                .map(|x| x.as_str().unwrap_or_default().to_owned())
                .collect::<Vec<_>>()
                .join(", "),
        ),
        other => Some(other.to_string()),
    }
}

/// Giá trị một trường hiển thị trong lưới / thẻ: người dùng hiện tên, tệp hiện tên.
/// `file_names` (G6) tra file_id → tên tệp từ kho dùng chung.
fn display_value(
    field_type: &str,
    v: Option<&Value>,
    user_names: &HashMap<String, String>,
    file_names: &HashMap<String, String>,
) -> Option<String> {
    let v = v?;
    if v.is_null() {
        return None;
    }
    match field_type {
        "user" | "created_by" | "modified_by" => v.as_str().and_then(|id| {
            user_names
                .get(id)
                .cloned()
                .or_else(|| Some(format!("{}…", id.chars().take(8).collect::<String>())))
        }),
        "datetime" | "created_time" | "modified_time" => v.as_str().and_then(|s| {
            // Lưới hiện thời gian theo múi giờ đã cấu hình (mặc định
            // Asia/Ho_Chi_Minh) — không đổ nguyên chuỗi RFC3339 dài xuống ô.
            chrono::DateTime::parse_from_rfc3339(s)
                .ok()
                .map(|t| {
                    let tz = crate::config::TZ_FALLBACK
                        .get_or_init(|| chrono_tz::Asia::Ho_Chi_Minh);
                    t.with_timezone(tz).format("%d/%m/%Y %H:%M").to_string()
                })
                .or_else(|| cell_text(v))
        }),
        "attachment" => v.as_array().map(|arr| {
            let names: Vec<String> = arr
                .iter()
                .map(|f| {
                    f.get("file_id")
                        .and_then(Value::as_str)
                        .and_then(|id| file_names.get(id).cloned())
                        .unwrap_or_else(|| "tệp đã bị xoá".to_owned())
                })
                .collect();
            if names.is_empty() {
                "—".into()
            } else if names.len() == 1 {
                names[0].clone()
            } else {
                format!("{} tệp", names.len())
            }
        }),
        _ => cell_text(v),
    }
}

/// Giá trị JSON → chuỗi điền sẵn vào input của form.
fn value_string(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => {
            if *b {
                "true".into()
            } else {
                "false".into()
            }
        }
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", "),
        Some(other) => other.to_string(),
    }
}

/// Cắt tối đa n ký tự (không phải byte) — an toàn với tiếng Việt.
fn truncate_chars(s: &str, n: usize) -> String {
    s.char_indices()
        .nth(n)
        .map(|(i, _)| s[..i].to_owned())
        .unwrap_or_else(|| s.to_owned())
}

/// Chuỗi giờ lưu (RFC 3339, có thể kèm chênh múi giờ) → (`YYYY-MM-DDTHH:MM[:SS]`
/// theo UTC để điền vào `datetime-local`, có giây lẻ không). Form không có JS hiểu
/// đầu vào là giờ UTC, nên điền đúng giờ UTC sẽ không làm lệch giá trị; khi có
/// JS, `value_utc` (chuỗi gốc) được đổi sang giờ máy người dùng.
fn datetime_local(value: &str) -> (String, bool) {
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(value) {
        let t = t.with_timezone(&chrono::Utc);
        let full = t.format("%Y-%m-%dT%H:%M:%S").to_string();
        if t.timestamp_subsec_nanos() == 0 && full.ends_with(":00") {
            (full[..16].to_owned(), false)
        } else {
            (full, true)
        }
    } else if value.is_empty() {
        (String::new(), false)
    } else {
        // Giá trị cũ không đúng RFC 3339: giữ nguyên phần đầu để người dùng sửa.
        (truncate_chars(value, 19), false)
    }
}

/// Chuỗi nhập của datetime-local (không múi giờ) → RFC 3339 UTC. Giờ có chênh
/// múi giờ được chuẩn hoá về UTC; giờ trần không kèm chênh hiểu là UTC (form
/// không có JS).
fn normalize_datetime_input(s: &str) -> String {
    let s = s.trim();
    if s.is_empty() {
        return String::new();
    }
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(s) {
        let t = t.with_timezone(&chrono::Utc);
        if t.timestamp_subsec_nanos() == 0 {
            return t.format("%Y-%m-%dT%H:%M:%SZ").to_string();
        }
        return t.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true);
    }
    if s.len() == 16 {
        format!("{s}:00Z")
    } else if s.len() == 19 {
        format!("{s}Z")
    } else {
        s.to_owned()
    }
}

/// Chuỗi form → giá trị JSON đúng kiểu trường; Err kèm thông báo tiếng Việt.
/// Dùng chung cho sửa ô, panel và import CSV / XLSX / JSON (G8).
pub(crate) fn parse_form_value(field_type: &str, raw: &str) -> Result<Value, String> {
    let raw = raw.trim();
    match field_type {
        // V2-28: link_to_record qua form web — chuỗi UUID phân tách bằng
        // phẩy / dòng / khoảng trắng; rỗng xoá sạch liên kết.
        "link_to_record" => {
            if raw.is_empty() {
                return Ok(Value::Array(vec![]));
            }
            let ids: Vec<Value> = raw
                .split([',', '\n', ' '])
                .map(|t| t.trim())
                .filter(|t| !t.is_empty())
                .map(|t| {
                    Uuid::parse_str(t)
                        .map_err(|_| format!("cần id bản ghi UUID, nhận \"{t}\""))
                        .map(|u| Value::String(u.to_string()))
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Value::Array(ids))
        }

        "number" => {
            if raw.is_empty() {
                return Ok(Value::Null);
            }
            raw.parse::<i64>()
                .map(Value::from)
                .map_err(|_| "cần số nguyên".to_owned())
        }
        "decimal" | "currency" | "percent" | "duration" => {
            if raw.is_empty() {
                return Ok(Value::Null);
            }
            raw.parse::<f64>()
                .map(Value::from)
                .map_err(|_| "cần số thập phân".to_owned())
        }
        "checkbox" => Ok(Value::Bool(raw == "true" || raw == "on" || raw == "1")),
        "datetime" => {
            if raw.is_empty() {
                return Ok(Value::Null);
            }
            let norm = normalize_datetime_input(raw);
            chrono::DateTime::parse_from_rfc3339(&norm)
                .map(|_| Value::String(norm))
                .map_err(|_| "cần thời gian ISO 8601 (vd 2026-12-10T09:00:00Z)".to_owned())
        }
        "multi_select" => {
            if raw.is_empty() {
                return Ok(Value::Null);
            }
            let arr: Vec<Value> = raw
                .split(',')
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(|s| Value::String(s.to_owned()))
                .collect();
            if arr.is_empty() {
                return Ok(Value::Null);
            }
            Ok(Value::Array(arr))
        }
        _ if raw.is_empty() => Ok(Value::Null),
        _ => Ok(Value::String(raw.to_owned())),
    }
}

/// Tra tên hiển thị của các user id xuất hiện trong dữ liệu đang xem.
async fn user_names_for(
    pool: &sqlx::PgPool,
    ids: &[String],
) -> Result<HashMap<String, String>, AppError> {
    let mut map = HashMap::new();
    // Bind đúng kiểu uuid[] để so sánh uuid = uuid, không phải uuid = text.
    let unique: Vec<Uuid> = {
        let mut seen = std::collections::HashSet::new();
        ids.iter()
            .filter_map(|id| Uuid::parse_str(id).ok())
            .filter(|id| seen.insert(*id))
            .collect()
    };
    if unique.is_empty() {
        return Ok(map);
    }
    let rows: Vec<(Uuid, String)> =
        sqlx::query_as("select id, username from users where id = any($1)")
            .bind(&unique)
            .fetch_all(pool)
            .await?;
    for (id, username) in rows {
        map.insert(id.to_string(), username);
    }
    Ok(map)
}

/// Tất cả người dùng đang hoạt động — cho dropdown user / di chuyển thẻ kanban.
async fn all_users(pool: &sqlx::PgPool) -> Result<Vec<UserOption>, AppError> {
    let rows: Vec<(Uuid, String)> =
        sqlx::query_as("select id, username from users where is_active order by username")
            .fetch_all(pool)
            .await?;
    Ok(rows
        .into_iter()
        .map(|(id, username)| UserOption {
            id: id.to_string(),
            username,
        })
        .collect())
}

// ---------- trợ giúp G6: tệp đính kèm, bình luận, dòng thời gian ----------

/// Loại hiển thị của tệp theo content_type — khớp cách trang kho tệp dùng.
fn content_kind_of(f: &files::FileRow) -> &'static str {
    let ct = f.content_type.as_str();
    if ct.starts_with("image/") {
        "image"
    } else if ct == "application/pdf" {
        "pdf"
    } else if ct.starts_with("text/") || ct.contains("json") || ct.contains("xml") {
        "text"
    } else {
        "other"
    }
}

/// Tra bảng file_id → tệp cho mọi attachment xuất hiện trong danh sách bản ghi.
async fn attachment_files(
    pool: &sqlx::PgPool,
    schema: &TableSchema,
    records: &[&data::RecordOut],
) -> Result<HashMap<String, files::FileRow>, AppError> {
    let mut ids: Vec<Uuid> = vec![];
    for r in records {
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
    let found = files::files_by_ids(pool, &ids).await?;
    Ok(found.into_iter().map(|f| (f.id.to_string(), f)).collect())
}

/// Tên gọi hiển thị cho một giá trị attachment đã tra được.
fn attachment_chip(f: &files::FileRow) -> AttachmentChip {
    AttachmentChip {
        id: f.id.to_string(),
        name: f.name.clone(),
        size: files::human_bytes(f.size),
        kind: content_kind_of(f),
        is_trashed: f.deleted_at.is_some(),
    }
}

/// Chuyển dòng bình luận sang view cho template (nút xoá hiện với tác giả
/// hoặc admin file.manage).
fn comment_views(
    rows: Vec<comments::CommentRow>,
    current: Uuid,
    is_admin: bool,
) -> Vec<CommentView> {
    rows.into_iter()
        .map(|c| CommentView {
            id: c.id.to_string(),
            author: c.author,
            time: c.created_at.format("%H:%M %d/%m/%Y").to_string(),
            body: c.body,
            can_delete: is_admin || c.author_id == current,
        })
        .collect()
}

/// Chuyển dòng thời gian sang view kèm tóm tắt chi tiết dễ đọc.
fn activity_views(rows: Vec<crate::activity::ActivityRow>) -> Vec<ActivityView> {
    rows.into_iter()
        .map(|a| {
            let mut summary = String::new();
            if let Some(fields) = a.detail.get("fields").and_then(Value::as_array) {
                // record.updated: liệt kê tên các trường đã đổi.
                let names: Vec<&str> = fields
                    .iter()
                    .filter_map(|f| f.get("name").and_then(Value::as_str))
                    .collect();
                if !names.is_empty() {
                    summary = names.join(", ");
                }
            }
            if summary.is_empty() {
                if let Some(name) = a.detail.get("name").and_then(Value::as_str) {
                    summary = name.to_owned();
                } else if let Some(v) = a.detail.get("version").and_then(Value::as_i64) {
                    summary = format!("phiên bản {v}");
                }
            }
            ActivityView {
                actor: a.actor.unwrap_or_else(|| "—".into()),
                label: crate::activity::activity_label(&a.action).to_owned(),
                summary,
                time: a.created_at.format("%H:%M %d/%m/%Y").to_string(),
            }
        })
        .collect()
}

use crate::security::safe_back;

/// Chuyển giá trị chuỗi của form sang giá trị filter JSON đúng kiểu.
fn filter_value_json(field_type: &str, raw: &str) -> Result<Value, String> {
    match field_type {
        "number" | "auto_number" => raw
            .parse::<i64>()
            .map(Value::from)
            .map_err(|_| "giá trị lọc cần số nguyên".to_owned()),
        "decimal" | "currency" | "percent" | "duration" => raw
            .parse::<f64>()
            .map(Value::from)
            .map_err(|_| "giá trị lọc cần số".to_owned()),
        _ => Ok(Value::String(raw.to_owned())),
    }
}

/// Mã hoá chuỗi cho tham số URL (dùng cho cursor JSON trong liên kết).
/// V2-65: giải mã nhãn nhóm `gh` từ query string (đối xứng url_encode).
fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() + 1 && i + 2 <= bytes.len() - 1
                || (b'%' == bytes[i] && i + 2 < bytes.len()) =>
            {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
                match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(b) => {
                        out.push(b);
                        i += 3;
                    }
                    None => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            _ => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Một ô CSV: bọc trong ngoặc kép khi chứa dấu phẩy / ngoặc / xuống dòng.
fn csv_escape(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') || s.contains('\r') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_owned()
    }
}

/// Decode một thành phần query: %XX và '+'.
fn decode_component(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut buf: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                if let Ok(b) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                    buf.push(b);
                    i += 3;
                } else {
                    buf.push(bytes[i]);
                    i += 1;
                }
            }
            b'+' => {
                buf.push(b' ');
                i += 1;
            }
            b => {
                buf.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// Parse query string thô thành các cặp key-value (hỗ trợ key trùng).
fn parse_query_pairs(raw: &str) -> Vec<(String, String)> {
    let mut out = vec![];
    for pair in raw.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        out.push((decode_component(k), decode_component(v)));
    }
    out
}

// ---------- tham số trang ----------

#[derive(Deserialize, Default)]
pub struct ViewPageQuery {
    pub trash: Option<String>,
    pub cursor: Option<String>,
    pub cursor_id: Option<String>,
    pub month: Option<String>,
    pub ok: Option<String>,
    /// V2-31: số bản ghi tối đa cho board (kanban/gallery/calendar).
    pub limit: Option<String>,
    /// V2-65: nhãn nhóm của dòng cuối trang trước — để "Tải thêm" không lặp
    /// group header giữa chừng nhóm.
    pub gh: Option<String>,
    /// Deep-link mở panel bản ghi: /app/views/{id}?record_id=... chuyển hướng
    /// tới trang panel đầy đủ.
    pub record_id: Option<String>,
}

fn parse_cursor(q: &ViewPageQuery) -> Option<(Vec<Value>, Uuid)> {
    let cv = q.cursor.as_deref()?;
    let cid = q.cursor_id.as_deref()?;
    let id = Uuid::parse_str(cid).ok()?;
    let value = serde_json::from_str::<Value>(cv).unwrap_or(Value::String(cv.to_owned()));
    let values = match value {
        Value::Array(arr) => arr,
        other => vec![other],
    };
    Some((values, id))
}

// ---------- dựng ngữ cảnh các kiểu view ----------

use crate::templates::{
    CalEventCtx, CellCtx, DayCtx, FormCtx, GalleryCardCtx, GalleryCtx, GridCol, GridCtx,
    GridRowCtx, KanbanCardCtx, KanbanColCtx, KanbanCtx, PanelField, ViewCtx, ViewTab,
};

/// Stack sắp xếp hiệu dụng: nhóm đứng trước các mức sắp xếp đã cấu hình.
fn effective_sorts(cfg: &ViewConfig) -> Vec<SortSpec> {
    let mut sorts = cfg.sorts.clone();
    if let Some(g) = &cfg.group_field {
        if !sorts.iter().any(|s| s.field == *g) {
            sorts.insert(
                0,
                SortSpec {
                    field: g.clone(),
                    dir: "asc".into(),
                },
            );
        }
    }
    if sorts.is_empty() {
        sorts.push(SortSpec {
            field: "created_at".into(),
            dir: "desc".into(),
        });
    }
    sorts
}

/// Tên nhóm hiển thị của một bản ghi theo trường nhóm.
fn group_label(
    field_type: &str,
    v: Option<&Value>,
    user_names: &HashMap<String, String>,
) -> String {
    let Some(v) = v else {
        return "(Không có giá trị)".into();
    };
    match v {
        Value::Null => "(Không có giá trị)".into(),
        Value::String(s) if field_type == "user" => user_names
            .get(s)
            .cloned()
            .unwrap_or_else(|| format!("{}…", s.chars().take(8).collect::<String>())),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Các cột hiển thị của grid sau khi áp cột ẩn + độ rộng của người dùng.
fn visible_fields(schema: &TableSchema, prefs: &DisplayPrefs) -> Vec<GridCol> {
    let hidden: std::collections::HashSet<&String> = prefs.hidden.iter().collect();
    schema
        .fields
        .iter()
        .filter(|f| !hidden.contains(&f.key))
        .map(|f| GridCol {
            key: f.key.clone(),
            name: f.name.clone(),
            width: prefs.widths.get(&f.key).copied().unwrap_or(0),
        })
        .collect()
}

/// Các ô hiển thị của một dòng — dùng chung cho grid đầy đủ và dòng realtime.
fn row_cells(
    schema: &TableSchema,
    fields: &[GridCol],
    r: &data::RecordOut,
    user_names: &HashMap<String, String>,
    file_names: &HashMap<String, String>,
    can_edit: bool,
) -> Vec<CellCtx> {
    // Bảng E2EE (V2-1): data chỉ chứa {enc, iv} — mọi ô hiển thị nhãn cố định,
    // không nhả ciphertext thô ra grid; ô không gắn đường sửa plaintext vì
    // server chỉ nhận ciphertext từ client đã mã hoá.
    if schema.table.e2ee_base {
        return fields
            .iter()
            .map(|c| CellCtx {
                key: c.key.clone(),
                text: Some("••••••".into()),
                editable: false,
            })
            .collect();
    }
    fields
        .iter()
        .map(|c| {
            let f = schema.field(&c.key);
            CellCtx {
                key: c.key.clone(),
                text: f
                    .and_then(|f| {
                        display_value(&f.field_type, r.data.get(&f.key), user_names, file_names)
                    })
                    .or_else(|| {
                        // Trường ẩn tên (auto) vẫn hiển thị giá trị thô.
                        r.data.get(&c.key).and_then(cell_text)
                    }),
                // Attachment sửa ở panel (chọn tệp từ kho), không gõ ở ô.
                editable: can_edit
                    && f.map(|f| field_editable(&f.field_type) && f.field_type != "attachment")
                        .unwrap_or(false),
            }
        })
        .collect()
}

/// Tra tên user / tên tệp cho một bản ghi (dòng realtime của G7).
async fn names_for_record(
    state: &AppState,
    schema: &TableSchema,
    r: &data::RecordOut,
) -> Result<(HashMap<String, String>, HashMap<String, String>), AppError> {
    let mut user_ids = vec![];
    for f in &schema.fields {
        if matches!(f.field_type.as_str(), "user" | "created_by" | "modified_by") {
            if let Some(Value::String(id)) = r.data.get(&f.key) {
                user_ids.push(id.clone());
            }
        }
    }
    let user_names = user_names_for(&state.pool, &user_ids).await?;
    let file_map = attachment_files(&state.pool, schema, &[r]).await?;
    let file_names: HashMap<String, String> = file_map
        .iter()
        .map(|(id, f)| (id.clone(), f.name.clone()))
        .collect();
    Ok((user_names, file_names))
}

/// Một dòng grid hoàn chỉnh cho realtime: đổi đúng dòng đang thấy mà không
/// tải lại cả view (không kèm header nhóm — view có nhóm thì tải lại cả view).
#[allow(clippy::too_many_arguments)]
async fn grid_row_ctx(
    state: &AppState,
    schema: &TableSchema,
    fields: &[GridCol],
    r: &data::RecordOut,
    can_edit: bool,
) -> Result<GridRowCtx, AppError> {
    let (user_names, file_names) = names_for_record(state, schema, r).await?;
    Ok(GridRowCtx {
        id: r.id.to_string(),
        group_header: None,
        cells: row_cells(schema, fields, r, &user_names, &file_names, can_edit),
    })
}

/// Bí mật CSRF cho template render — rỗng khi trang công khai (không phiên).
fn csrf_of(current: Option<&CurrentUser>) -> &str {
    current.map(|c| c.user.csrf_secret.as_str()).unwrap_or("")
}

#[allow(clippy::too_many_arguments)]
async fn build_grid(
    state: &AppState,
    schema: &TableSchema,
    view_id: Uuid,
    cfg: &ViewConfig,
    prefs: &DisplayPrefs,
    trashed: bool,
    cursor: Option<(Vec<Value>, Uuid)>,
    can_edit: bool,
    csrf: &str,
) -> Result<crate::templates::GridFrag, AppError> {
    build_grid_seeded(
        state, schema, view_id, cfg, prefs, trashed, cursor, can_edit, csrf, None,
    )
    .await
}

/// V2-65: giống build_grid nhưng nhận nhãn nhóm cuối của trang TRƯỚC —
/// "Tải thêm" không còn lặp group header giữa chừng một nhóm.
#[allow(clippy::too_many_arguments)]
async fn build_grid_seeded(
    state: &AppState,
    schema: &TableSchema,
    view_id: Uuid,
    cfg: &ViewConfig,
    prefs: &DisplayPrefs,
    trashed: bool,
    cursor: Option<(Vec<Value>, Uuid)>,
    can_edit: bool,
    csrf: &str,
    last_group_seed: Option<String>,
) -> Result<crate::templates::GridFrag, AppError> {
    let sorts = effective_sorts(cfg);
    let params = ListParams {
        sorts: sorts.clone(),
        limit: GRID_BLOCK,
        cursor,
        trashed,
        search: None,
        filters: cfg.filters.clone(),
    };
    let (records, next) = data::list_records(&state.pool, schema, &params).await?;

    // Tên người dùng cho các trường user và tên tệp cho attachment (G6).
    let mut user_ids = vec![];
    for r in &records {
        for f in &schema.fields {
            if matches!(f.field_type.as_str(), "user" | "created_by" | "modified_by") {
                if let Some(Value::String(id)) = r.data.get(&f.key) {
                    user_ids.push(id.clone());
                }
            }
        }
    }
    let user_names = user_names_for(&state.pool, &user_ids).await?;
    let file_map =
        attachment_files(&state.pool, schema, &records.iter().collect::<Vec<_>>()).await?;
    let file_names: HashMap<String, String> = file_map
        .iter()
        .map(|(id, f)| (id.clone(), f.name.clone()))
        .collect();

    let fields = visible_fields(schema, prefs);

    let mut rows: Vec<GridRowCtx> = vec![];
    // V2-65: khởi tạo từ nhãn nhóm của trang trước (qua query `gh`).
    let mut last_group: Option<String> = last_group_seed;
    for r in &records {
        let header = cfg.group_field.as_ref().and_then(|g| {
            let f = schema.field(g)?;
            let label = group_label(&f.field_type, r.data.get(g), &user_names);
            if last_group.as_ref() != Some(&label) {
                last_group = Some(label.clone());
                Some(label)
            } else {
                None
            }
        });
        let cells = row_cells(schema, &fields, r, &user_names, &file_names, can_edit);
        rows.push(GridRowCtx {
            id: r.id.to_string(),
            group_header: header,
            cells,
        });
    }
    let next_cursor = next.map(|(values, id)| {
        (
            url_encode(&serde_json::to_string(&values).unwrap_or_default()),
            id.to_string(),
        )
    });
    Ok(crate::templates::GridFrag {
        csrf: csrf.to_owned(),
        g: GridCtx {
            // +1 cột hành động, +1 cột chọn hàng loạt (G17) — chỉ cộng khi
            // quyền cho phép; viewer/chia sẻ công khai không có hai cột này.
            col_span: fields.len() + usize::from(can_edit) + usize::from(can_edit && !trashed),
            fields,
            rows,
            row_height: if prefs.row_height.is_empty() {
                "normal".into()
            } else {
                prefs.row_height.clone()
            },
            next_cursor,
            // V2-65: encode sẵn cho query string (askama không có urlencode).
            last_group: last_group.map(|g| url_encode(&g)),
        },
        view_id: view_id.to_string(),
        load_more: false,
        can_edit,
        trashed,
        read_only: !can_edit,
    })
}

async fn build_kanban(
    state: &AppState,
    schema: &TableSchema,
    cfg: &ViewConfig,
    limit: i64,
) -> Result<KanbanCtx, AppError> {
    let Some(group_key) = cfg.group_field.clone() else {
        return Ok(KanbanCtx {
            columns: vec![],
            needs_config: true,
            truncated: false,
            shown: 0,
            total: 0,
        });
    };
    let Some(gf) = schema.field(&group_key) else {
        return Ok(KanbanCtx {
            columns: vec![],
            needs_config: true,
            truncated: false,
            shown: 0,
            total: 0,
        });
    };
    let params = ListParams {
        sorts: effective_sorts(cfg),
        limit,
        cursor: None,
        trashed: false,
        search: None,
        filters: cfg.filters.clone(),
    };
    let (records, _) = data::list_records(&state.pool, schema, &params).await?;

    let users = if gf.field_type == "user" {
        all_users(&state.pool).await?
    } else {
        vec![]
    };
    let user_name = |id: &str| -> String {
        users
            .iter()
            .find(|u| u.id == id)
            .map(|u| u.username.clone())
            .unwrap_or_else(|| format!("{}…", id.chars().take(8).collect::<String>()))
    };

    // Cột: theo lựa chọn của trường select; nhóm theo user thì V2-67 phải
    // dựng cột cho MỌI người dùng active — bảng mới chưa ai được phân công
    // vẫn đủ cột để kéo thẻ sang người chưa xuất hiện trong dữ liệu.
    let mut columns: Vec<KanbanColCtx> = match gf.field_type.as_str() {
        "single_select" => crate::fields::select_options(&gf.config)
            .into_iter()
            .map(|o| KanbanColCtx {
                label: o.clone(),
                value: Some(o),
                count: 0,
                cards: vec![],
            })
            .collect(),
        "user" => users
            .iter()
            .map(|u| KanbanColCtx {
                label: u.username.clone(),
                value: Some(u.id.clone()),
                count: 0,
                cards: vec![],
            })
            .collect(),
        _ => vec![],
    };
    columns.push(KanbanColCtx {
        label: "(Trống)".into(),
        value: None,
        count: 0,
        cards: vec![],
    });

    let primary_key = schema
        .primary_field()
        .map(|p| p.key.clone())
        .unwrap_or_default();
    // V2-31: badge đếm cột tính bằng COUNT(*) trên bảng — không lệch khi
    // bảng lớn hơn limit hiển thị (đếm trước đây = số thẻ hiển thị).
    let count_col: HashMap<String, i64> = (|| async {
        let (col, _) = data::aggregate_col_typed(schema, &group_key).ok()?;
        let physical = &schema.table.physical_name;
        let rows: Vec<(Option<String>, i64)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "select {col}::text as g, count(*) from {physical}
             where deleted_at is null group by {col}::text",
        )))
        .fetch_all(&state.pool)
        .await
        .ok()?;
        Some(
            rows.into_iter()
                .filter_map(|(g, c)| g.map(|g| (g, c)))
                .collect::<HashMap<String, i64>>(),
        )
    })()
    .await
    .unwrap_or_default();
    let mut extra_ids: Vec<String> = vec![];
    for r in &records {
        if let Some(Value::String(id)) = r.data.get(&group_key) {
            extra_ids.push(id.clone());
        }
    }
    let name_map = if gf.field_type == "user" {
        user_names_for(&state.pool, &extra_ids).await?
    } else {
        HashMap::new()
    };

    for r in &records {
        let value = r.data.get(&group_key).and_then(Value::as_str);
        let label = r
            .data
            .get(&primary_key)
            .and_then(cell_text)
            .unwrap_or_else(|| r.id.to_string());
        let current_group = value.map(str::to_owned);
        let move_options: Vec<(String, String, bool)> = columns
            .iter()
            .map(|c| {
                (
                    c.value.clone().unwrap_or_default(),
                    c.label.clone(),
                    c.value == current_group,
                )
            })
            .collect();
        let card = KanbanCardCtx {
            record_id: r.id.to_string(),
            label,
            subtitle: r.created_at[..10].to_owned(),
            move_options,
        };
        // Cột khớp theo giá trị; giá trị lạ (user chưa có cột) tạo cột mới.
        let idx = match value {
            Some(v) => {
                let pos = columns.iter().position(|c| c.value.as_deref() == Some(v));
                match pos {
                    Some(i) => i,
                    None => {
                        let col_label = if gf.field_type == "user" {
                            name_map.get(v).cloned().unwrap_or_else(|| user_name(v))
                        } else {
                            v.to_owned()
                        };
                        columns.insert(
                            columns.len() - 1,
                            KanbanColCtx {
                                label: col_label,
                                value: Some(v.to_owned()),
                                count: 0,
                                cards: vec![],
                            },
                        );
                        columns.len() - 2
                    }
                }
            }
            None => columns.len() - 1,
        };
        columns[idx].cards.push(card);
    }
    // V2-31: badge = tổng thật theo count_col; số thẻ hiển thị có thể ít hơn.
    for c in columns.iter_mut() {
        c.count = match c.value.as_deref() {
            Some(v) => *count_col.get(v).unwrap_or(&0),
            None => 0,
        };
    }
    // V2-31: tổng = SUM(count thật); shown = số thẻ render trong limit.
    let total: i64 = count_col.values().sum();
    let shown: i64 = columns.iter().map(|c| c.cards.len() as i64).sum();
    let truncated = shown < total;
    Ok(KanbanCtx {
        columns,
        needs_config: false,
        truncated,
        shown,
        total,
    })
}

async fn build_gallery(
    state: &AppState,
    schema: &TableSchema,
    cfg: &ViewConfig,
    limit: i64,
) -> Result<GalleryCtx, AppError> {
    // G6: trường thẻ phải là attachment để gallery thành thư viện ảnh;
    // chưa cấu hình thì tự lấy attachment đầu tiên của bảng.
    let card_key = cfg
        .card_field
        .clone()
        .filter(|k| {
            schema
                .field(k)
                .is_some_and(|f| f.field_type == "attachment")
        })
        .or_else(|| {
            schema
                .fields
                .iter()
                .find(|f| f.field_type == "attachment")
                .map(|f| f.key.clone())
        })
        .unwrap_or_default();
    let has_card = !card_key.is_empty();
    let params = ListParams {
        sorts: effective_sorts(cfg),
        limit,
        cursor: None,
        trashed: false,
        search: None,
        filters: cfg.filters.clone(),
    };
    let (records, _) = data::list_records(&state.pool, schema, &params).await?;
    let primary_key = schema
        .primary_field()
        .map(|p| p.key.clone())
        .unwrap_or_default();
    let file_map =
        attachment_files(&state.pool, schema, &records.iter().collect::<Vec<_>>()).await?;
    let mut cards = vec![];
    for r in &records {
        let files: Vec<GalleryFileCtx> = r
            .data
            .get(&card_key)
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        let id = item.get("file_id").and_then(Value::as_str)?;
                        let f = file_map.get(id)?;
                        Some(GalleryFileCtx {
                            id: f.id.to_string(),
                            name: f.name.clone(),
                            is_image: f.content_type.starts_with("image/"),
                            is_trashed: f.deleted_at.is_some(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        cards.push(GalleryCardCtx {
            record_id: r.id.to_string(),
            label: r
                .data
                .get(&primary_key)
                .and_then(cell_text)
                .unwrap_or_else(|| r.id.to_string()),
            files,
        });
    }
    Ok(GalleryCtx { has_card, cards })
}

async fn build_calendar(
    state: &AppState,
    schema: &TableSchema,
    cfg: &ViewConfig,
    month: Option<&str>,
    limit: i64,
) -> Result<crate::templates::CalendarCtx, AppError> {
    let Some(date_key) = cfg.date_field.clone() else {
        return Ok(crate::templates::CalendarCtx {
            month_label: String::new(),
            prev_month: String::new(),
            next_month: String::new(),
            weeks: vec![],
            undated: vec![],
            needs_config: true,
        });
    };
    let Some(df) = schema.field(&date_key) else {
        return Ok(crate::templates::CalendarCtx {
            month_label: String::new(),
            prev_month: String::new(),
            next_month: String::new(),
            weeks: vec![],
            undated: vec![],
            needs_config: true,
        });
    };
    // Tháng hiển thị: query param YYYY-MM, mặc định tháng hiện tại (UTC).
    let today = chrono::Utc::now().date_naive();
    let (year, month) = match month.and_then(parse_month) {
        Some(ym) => ym,
        None => (today.year(), today.month()),
    };
    let first = chrono::NaiveDate::from_ymd_opt(year, month, 1)
        .ok_or_else(|| AppError(anyhow::anyhow!("tháng không hợp lệ")))?;
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let (prev_year, prev_month) = if month == 1 {
        (year - 1, 12)
    } else {
        (year, month - 1)
    };
    let next_first = chrono::NaiveDate::from_ymd_opt(next_year, next_month, 1).unwrap_or(first);
    // Lọc bản ghi về đúng tháng đang xem: thêm hai điều kiện khoảng thời gian.
    let value_of = |d: chrono::NaiveDate| -> Value {
        if matches!(df.field_type.as_str(), "date") {
            Value::String(d.format("%Y-%m-%d").to_string())
        } else {
            Value::String(format!("{}T00:00:00Z", d.format("%Y-%m-%d")))
        }
    };
    let mut filters = cfg.filters.clone();
    filters.push(FilterCond {
        field: date_key.clone(),
        op: "gte".into(),
        value: value_of(first),
    });
    filters.push(FilterCond {
        field: date_key.clone(),
        op: "lt".into(),
        value: value_of(next_first),
    });
    let params = ListParams {
        sorts: effective_sorts(cfg),
        limit,
        cursor: None,
        trashed: false,
        search: None,
        filters,
    };
    let (records, _) = data::list_records(&state.pool, schema, &params).await?;
    let primary_key = schema
        .primary_field()
        .map(|p| p.key.clone())
        .unwrap_or_default();

    let mut by_day: HashMap<String, Vec<CalEventCtx>> = HashMap::new();
    let mut undated: Vec<CalEventCtx> = vec![];
    // V2-32: bản ghi CHƯA CÓ NGÀY bị filter gte/lt loại NULL ngay từ truy
    // vấn — nhánh "Chưa có ngày" phía dưới là code chết. Query riêng: op
    // "is_empty" của trống/NULL (không qua khoảng thời gian).
    {
        let mut empty_filters = cfg.filters.clone();
        empty_filters.push(FilterCond {
            field: date_key.clone(),
            op: "is_empty".into(),
            value: Value::Null,
        });
        let empty_params = ListParams {
            sorts: effective_sorts(cfg),
            limit,
            cursor: None,
            trashed: false,
            search: None,
            filters: empty_filters,
        };
        let (undated_records, _) = data::list_records(&state.pool, schema, &empty_params).await?;
        for r in &undated_records {
            let label = r
                .data
                .get(&primary_key)
                .and_then(cell_text)
                .unwrap_or_else(|| r.id.to_string());
            undated.push(CalEventCtx {
                record_id: r.id.to_string(),
                label,
            });
        }
    }
    for r in &records {
        let label = r
            .data
            .get(&primary_key)
            .and_then(cell_text)
            .unwrap_or_else(|| r.id.to_string());
        let event = CalEventCtx {
            record_id: r.id.to_string(),
            label,
        };
        let date_part = match df.field_type.as_str() {
            "date" => r
                .data
                .get(&date_key)
                .and_then(Value::as_str)
                .map(str::to_owned),
            // V2-33: cắt 10 ký tự UTC làm sự kiện lệch ngày với mọi người
            // dùng ngoài UTC (VN: +7 — tối muộn chạy sang ngày sau). Chuyển
            // về múi giờ hiển thị trước khi lấy ngày.
            "datetime" => r.data.get(&date_key).and_then(Value::as_str).map(|s| {
                chrono::DateTime::parse_from_rfc3339(s)
                    .map(|dt| {
                        dt.with_timezone(&state.config.tz())
                            .date_naive()
                            .format("%Y-%m-%d")
                            .to_string()
                    })
                    .unwrap_or_else(|_| s[..10.min(s.len())].to_owned())
            }),
            "created_time" => Some(
                chrono::DateTime::parse_from_rfc3339(&r.created_at)
                    .map(|dt| {
                        dt.with_timezone(&state.config.tz())
                            .date_naive()
                            .format("%Y-%m-%d")
                            .to_string()
                    })
                    .unwrap_or_else(|_| r.created_at[..10].to_owned()),
            ),
            "modified_time" => Some(
                chrono::DateTime::parse_from_rfc3339(&r.modified_at)
                    .map(|dt| {
                        dt.with_timezone(&state.config.tz())
                            .date_naive()
                            .format("%Y-%m-%d")
                            .to_string()
                    })
                    .unwrap_or_else(|_| r.modified_at[..10].to_owned()),
            ),
            _ => None,
        };
        match date_part {
            Some(d) if chrono::NaiveDate::parse_from_str(&d, "%Y-%m-%d").is_ok() => {
                by_day.entry(d).or_default().push(event);
            }
            _ => undated.push(event),
        }
    }

    // Lưới 6 tuần × 7 ngày, tuần bắt đầu từ thứ Hai.
    let days_before = first.weekday().num_days_from_monday();
    let grid_start = first - chrono::Duration::days(days_before as i64);
    let mut weeks: Vec<Vec<DayCtx>> = vec![];
    for w in 0..6 {
        let mut days = vec![];
        for d in 0..7 {
            let date = grid_start + chrono::Duration::days(w * 7 + d);
            let key = date.format("%Y-%m-%d").to_string();
            let mut events = by_day.remove(&key).unwrap_or_default();
            events.sort_by(|a, b| a.label.cmp(&b.label));
            days.push(DayCtx {
                day: date.day().to_string(),
                is_today: date == today,
                in_month: date.month() == month,
                events,
            });
        }
        weeks.push(days);
    }
    Ok(crate::templates::CalendarCtx {
        month_label: format!("Tháng {month}/{year}"),
        prev_month: format!("{prev_year:04}-{prev_month:02}"),
        next_month: format!("{next_year:04}-{next_month:02}"),
        weeks,
        undated,
        needs_config: false,
    })
}

fn parse_month(s: &str) -> Option<(i32, u32)> {
    let (y, m) = s.split_once('-')?;
    let y: i32 = y.parse().ok()?;
    let m: u32 = m.parse().ok()?;
    if (1..=12).contains(&m) && (1970..=2999).contains(&y) {
        Some((y, m))
    } else {
        None
    }
}

fn build_form_ctx(
    schema: &TableSchema,
    cfg: &ViewConfig,
    users: Vec<UserOption>,
    public_url: Option<String>,
    form: Option<&HashMap<String, String>>,
) -> FormCtx {
    let fields: Vec<PanelField> = cfg
        .form_fields
        .iter()
        .filter_map(|key| schema.field(key))
        // Attachment cần kho tệp của người dùng — không đưa vào biểu mẫu.
        .filter(|f| f.field_type != "attachment")
        .map(|f| {
            let value = form
                .map(|form| form.get(&f.key).cloned().unwrap_or_default())
                .unwrap_or_default();
            let _ = &value;
            let (value_local, has_seconds) = datetime_local(&value);
            PanelField {
                key: f.key.clone(),
                name: f.name.clone(),
                input_kind: input_kind(&f.field_type),
                value: value.clone(),
                value_local,
                value_utc: value.clone(),
                has_seconds,
                options: crate::fields::select_options(&f.config)
                    .into_iter()
                    .map(|o| (o.clone(), o == value))
                    .collect(),
                user_options: if f.field_type == "user" {
                    users
                        .iter()
                        .map(|u| (u.id.clone(), u.username.clone(), u.id == value))
                        .collect()
                } else {
                    vec![]
                },
                attachments: vec![],
                file_options: vec![],
                required: f.required,
                hint: match f.field_type.as_str() {
                    "multi_select" => "nhiều lựa chọn phân tách bằng dấu phẩy".into(),
                    "datetime" => "nhập theo giờ của máy bạn".into(),
                    _ => String::new(),
                },
            }
        })
        .collect();
    let has_fields = !fields.is_empty();
    let _ = public_url;
    FormCtx {
        title: cfg
            .form_title
            .clone()
            .unwrap_or_else(|| schema.table.name.clone()),
        description: cfg.form_description.clone().unwrap_or_default(),
        fields,
        latest: vec![],
        has_fields,
    }
}

// ---------- dựng trang view ----------

/// Tải mọi thứ cần cho một trang view; dùng chung cho trang app và link chia sẻ.
#[allow(clippy::too_many_arguments)]
async fn build_view_ctx(
    state: &AppState,
    current: Option<&CurrentUser>,
    view: &views::ViewRow,
    q: &ViewPageQuery,
    share_link: Option<String>,
    error: String,
) -> Result<ViewCtx, AppError> {
    let Some(schema) = state.meta.schema(&state.pool, view.table_id).await? else {
        return Err(AppError(anyhow::anyhow!("bảng của dạng xem không tồn tại")));
    };
    let cfg = ViewConfig::parse(&view.config).unwrap_or_default();
    let read_only = current.is_none();
    let can_edit = current.map(|c| c.can(authz::RECORD_EDIT)).unwrap_or(false);
    let can_admin = current.map(|c| c.can(authz::BASE_ADMIN)).unwrap_or(false);
    let can_share = current.map(|c| c.can(authz::SHARE_CREATE)).unwrap_or(false);

    let trashed = q.trash.as_deref() == Some("1") && view.view_type == "grid";
    let prefs = match current {
        Some(c) => views::get_view_prefs(&state.pool, c.user.id, view.id).await?,
        None => DisplayPrefs::default(),
    };

    let grid_frag = if view.view_type == "grid" {
        build_grid(
            state,
            &schema,
            view.id,
            &cfg,
            &prefs,
            trashed,
            parse_cursor(q),
            can_edit,
            csrf_of(current),
        )
        .await?
    } else {
        crate::templates::GridFrag {
            csrf: csrf_of(current).to_owned(),
            g: GridCtx {
                fields: vec![],
                rows: vec![],
                row_height: "normal".into(),
                next_cursor: None,
                last_group: None,
                col_span: 2,
            },
            view_id: view.id.to_string(),
            load_more: false,
            can_edit: false,
            trashed: false,
            read_only: true,
        }
    };

    // V2-31: board views nhận ?limit= để nạp thêm khi bảng lớn (mặc định
    // 500 — trước đây cắt lặng lẽ, badge cột sai số).
    let board_limit = q
        .limit
        .as_deref()
        .and_then(|l| l.parse::<i64>().ok())
        .map(|l| l.clamp(50, BOARD_LIMIT_MAX))
        .unwrap_or(BOARD_LIMIT);
    let kanban = if view.view_type == "kanban" {
        build_kanban(state, &schema, &cfg, board_limit).await?
    } else {
        KanbanCtx {
            columns: vec![],
            needs_config: false,
            truncated: false,
            shown: 0,
            total: 0,
        }
    };
    let gallery = if view.view_type == "gallery" {
        build_gallery(state, &schema, &cfg, board_limit).await?
    } else {
        GalleryCtx {
            has_card: false,
            cards: vec![],
        }
    };
    let calendar = if view.view_type == "calendar" {
        build_calendar(state, &schema, &cfg, q.month.as_deref(), board_limit).await?
    } else {
        crate::templates::CalendarCtx {
            month_label: String::new(),
            prev_month: String::new(),
            next_month: String::new(),
            weeks: vec![],
            undated: vec![],
            needs_config: false,
        }
    };

    // Form: tiêu đề, mô tả, trường nhập; bản ghi mới nhất để nhập nhanh có ngữ cảnh.
    let mut form = if view.view_type == "form" {
        build_form_ctx(&schema, &cfg, vec![], None, None)
    } else {
        FormCtx {
            title: String::new(),
            description: String::new(),
            fields: vec![],
            latest: vec![],
            has_fields: false,
        }
    };
    if view.view_type == "form" && !read_only {
        let params = ListParams {
            limit: 10,
            ..Default::default()
        };
        if let Ok((latest, _)) = data::list_records(&state.pool, &schema, &params).await {
            let primary_key = schema
                .primary_field()
                .map(|p| p.key.clone())
                .unwrap_or_default();
            form.latest = latest
                .iter()
                .map(|r| {
                    (
                        r.data
                            .get(&primary_key)
                            .and_then(cell_text)
                            .unwrap_or_else(|| r.id.to_string()),
                        truncate_chars(&r.created_at, 16).replace('T', " "),
                    )
                })
                .collect();
        }
    }

    // Đếm bản ghi sống / thùng rác cho nhãn trang.
    // V2-69: nhãn trước đây đếm tổng bảng bỏ qua filter của view — người
    // dùng thấy "N bản ghi" vô nghĩa khi view lọc còn một phần. Đếm theo
    // đúng filter; thùng rác giữ tổng (đúng ngữ nghĩa "còn N trong rác").
    let physical = &schema.table.physical_name;
    let count_params = data::ListParams {
        trashed: false,
        filters: cfg.filters.clone(),
        ..Default::default()
    };
    let record_count: i64 = if read_only {
        0
    } else {
        data::count_records(&state.pool, &schema, &count_params).await?
    };
    let trashed_count: i64 = if read_only {
        0
    } else {
        sqlx::query_scalar(AssertSqlSafe(format!(
            "select count(*) from {physical} where deleted_at is not null"
        )))
        .fetch_one(&state.pool)
        .await?
    };
    let _ = &physical;

    // Tabs: trang chia sẻ công khai chỉ thấy view hiện tại.
    let tabs: Vec<ViewTab> = if read_only {
        vec![ViewTab {
            id: view.id.to_string(),
            name: view.name.clone(),
            type_label: views::view_type_label(&view.view_type).to_owned(),
            active: true,
        }]
    } else {
        views::list_views(&state.pool, view.table_id)
            .await?
            .into_iter()
            .map(|v| ViewTab {
                id: v.id.to_string(),
                name: v.name,
                type_label: views::view_type_label(&v.view_type).to_owned(),
                active: v.id == view.id,
            })
            .collect()
    };

    let base_name: Option<String> = sqlx::query_scalar("select name from bases where id = $1")
        .bind(schema.table.base_id)
        .fetch_optional(&state.pool)
        .await?;

    // Tóm tắt bộ lọc / sắp xếp / nhóm đang áp dụng.
    let mut filter_summary = vec![];
    for c in &cfg.filters {
        let label = schema
            .field(&c.field)
            .map(|f| f.name.clone())
            .unwrap_or_else(|| c.field.clone());
        let op_label = views::ops_for_field(
            schema
                .field(&c.field)
                .map(|f| f.field_type.as_str())
                .unwrap_or(""),
        )
        .iter()
        .find(|(k, _)| *k == c.op)
        .map(|(_, l)| l.to_string())
        .unwrap_or_else(|| c.op.clone());
        let value = match &c.value {
            Value::Null => String::new(),
            Value::String(s) => format!("“{s}”"),
            other => format!("“{other}”"),
        };
        filter_summary.push(format!("{label} {op_label} {value}"));
    }
    for s in &cfg.sorts {
        let label = schema
            .field(&s.field)
            .map(|f| f.name.clone())
            .unwrap_or_else(|| s.field.clone());
        filter_summary.push(format!(
            "sắp xếp {label} {}",
            if s.dir == "desc" { "↓" } else { "↑" }
        ));
    }
    if let Some(g) = &cfg.group_field {
        let label = schema
            .field(g)
            .map(|f| f.name.clone())
            .unwrap_or_else(|| g.clone());
        filter_summary.push(format!("nhóm theo {label}"));
    }

    Ok(ViewCtx {
        csrf: csrf_of(current).to_owned(),
        table_id: schema.table.id.to_string(),
        table_name: schema.table.name.clone(),
        base_id: schema.table.base_id.to_string(),
        base_name: base_name.unwrap_or_default(),
        views: tabs,
        view_id: view.id.to_string(),
        view_name: view.name.clone(),
        view_type: view.view_type.clone(),
        view_type_label: views::view_type_label(&view.view_type).to_owned(),
        is_locked: view.is_locked,
        shared: view.share_token_hash.is_some(),
        can_edit,
        can_admin,
        can_share,
        read_only,
        record_count,
        trashed_count,
        trashed,
        grouped: cfg.group_field.is_some(),
        filter_summary,
        share_link,
        grid_frag,
        kanban,
        gallery,
        calendar,
        form,
        error,
        ok: q.ok.clone().unwrap_or_default(),
    })
}

/// Điều hướng từ bảng sang view đầu tiên (bảng mới luôn có sẵn view lưới).
pub async fn table_redirect(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(table_id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !table_base_gate(&state, &current, table_id).await? {
        return Ok(not_found_page());
    }
    let mut all = views::list_views(&state.pool, table_id).await?;
    if all.is_empty() {
        views::create_default_grid_view(&state.pool, table_id).await?;
        all = views::list_views(&state.pool, table_id).await?;
    }
    match all.first() {
        Some(v) => Ok(Redirect::to(&format!("/app/views/{}", v.id)).into_response()),
        None => Ok(not_found_page()),
    }
}

/// Tra base_id của view + chặn người không thuộc base (404 như không tồn tại,
/// không tiết lộ sự tồn tại của view riêng tư). Dùng chung cho mọi handler
/// đọc / ghi qua view_id.
async fn view_base_gate(
    state: &AppState,
    current: &CurrentUser,
    view: &views::ViewRow,
) -> Result<bool, AppError> {
    table_base_gate(state, current, view.table_id).await
}

/// Chặn người không thuộc base của bảng (404 như không tồn tại). Dùng chung
/// cho mọi handler nhận table_id / record_id trực tiếp từ URL — trước đây
/// chỉ 3 handler đi qua view_base_gate, phần còn lại chỉ check permission
/// toàn cục (IDOR xuyên base, audit 1.1a).
async fn table_base_gate(
    state: &AppState,
    current: &CurrentUser,
    table_id: Uuid,
) -> Result<bool, AppError> {
    Ok(authz::can_access_table(&state.pool, current, table_id).await?)
}

pub async fn view_page(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(view_id): Path<Uuid>,
    Query(q): Query<ViewPageQuery>,
) -> Result<Response, AppError> {
    let Some(view) = views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found_page());
    };
    if !view_base_gate(&state, &current, &view).await? {
        return Ok(not_found_page());
    }
    // Deep-link mở bản ghi: ?record_id=... dẫn tới trang panel đầy đủ thay vì
    // lặng lẽ bỏ qua (trước đây link chia sẻ kiểu này chỉ hiện grid thường).
    if let Some(rid) = q.record_id.as_deref() {
        if let Ok(record_id) = Uuid::parse_str(rid.trim()) {
            return Ok(axum::response::Redirect::to(&format!(
                "/app/views/{view_id}/records/{record_id}/panel"
            ))
            .into_response());
        }
    }
    let ctx = build_view_ctx(&state, Some(&current), &view, &q, None, String::new()).await?;
    Ok(HtmlTemplate(ViewPageTemplate {
        user: user_view(&current),
        v: ctx,
    })
    .into_response())
}

/// Khối dòng grid cho "Tải thêm": trả về các <tr> + nút tải mới (hx-swap-oob).
pub async fn rows_fragment(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(view_id): Path<Uuid>,
    Query(q): Query<ViewPageQuery>,
) -> Result<Response, AppError> {
    let Some(view) = views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found_page());
    };
    if !view_base_gate(&state, &current, &view).await? {
        return Ok(not_found_page());
    }
    let Some(schema) = state.meta.schema(&state.pool, view.table_id).await? else {
        return Ok(not_found_page());
    };
    let cfg = ViewConfig::parse(&view.config).unwrap_or_default();
    let prefs = views::get_view_prefs(&state.pool, current.user.id, view.id).await?;
    let trashed = q.trash.as_deref() == Some("1");
    let mut frag = build_grid_seeded(
        &state,
        &schema,
        view.id,
        &cfg,
        &prefs,
        trashed,
        parse_cursor(&q),
        current.can(authz::RECORD_EDIT),
        &current.user.csrf_secret,
        // `gh` đến từ URL (đã encode) — decode về nhãn thô để so khớp.
        q.gh.as_deref().map(url_decode),
    )
    .await?;
    frag.load_more = true;
    frag.trashed = trashed;
    // Phản hồi gồm: các <tr> (đích chính) + nút tải mới (hx-swap-oob).
    let rows = GridRowsTemplate {
        v: crate::templates::GridRowsView {
            grid_frag: frag.clone(),
        },
    }
    .render()
    .map_err(|e| AppError(anyhow::anyhow!("lỗi render dòng grid: {e}")))?;
    let button = crate::templates::LoadMoreTemplate { f: frag, oob: true }
        .render()
        .map_err(|e| AppError(anyhow::anyhow!("lỗi render nút tải thêm: {e}")))?;
    Ok((
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        format!("{rows}{button}"),
    )
        .into_response())
}

// ---------- sửa ô trực tiếp (HTMX) ----------

/// GET ô: form sửa (mặc định) hoặc ô hiển thị (?display=1).
pub async fn cell_edit_get(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((view_id, record_id, field_key)): Path<(Uuid, Uuid, String)>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Result<Response, AppError> {
    if !current.can(authz::RECORD_EDIT) {
        return Ok(authz::forbidden_page());
    }
    let Some(view) = views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found_page());
    };
    if !view_base_gate(&state, &current, &view).await? {
        return Ok(not_found_page());
    }
    let Some(schema) = state.meta.schema(&state.pool, view.table_id).await? else {
        return Ok(not_found_page());
    };
    let Some(f) = schema.field(&field_key) else {
        return Ok(not_found_page());
    };
    let Some(r) = data::get_record(&state.pool, &schema, record_id).await? else {
        return Ok(not_found_page());
    };

    if q.contains_key("display") {
        let mut user_ids = vec![];
        if matches!(f.field_type.as_str(), "user" | "created_by" | "modified_by") {
            if let Some(Value::String(id)) = r.data.get(&f.key) {
                user_ids.push(id.clone());
            }
        }
        let names = user_names_for(&state.pool, &user_ids).await?;
        let file_map = attachment_files(&state.pool, &schema, &[&r]).await?;
        let file_names: HashMap<String, String> = file_map
            .iter()
            .map(|(id, f)| (id.clone(), f.name.clone()))
            .collect();
        return Ok(HtmlTemplate(CellDisplayTemplate {
            view_id: view_id.to_string(),
            record_id: record_id.to_string(),
            field_key: field_key.clone(),
            text: display_value(&f.field_type, r.data.get(&f.key), &names, &file_names),
            editable: true,
        })
        .into_response());
    }

    let users = if f.field_type == "user" {
        all_users(&state.pool).await?
    } else {
        vec![]
    };
    let value = value_string(r.data.get(&f.key));
    Ok(HtmlTemplate(CellEditTemplate {
        csrf: current.user.csrf_secret.clone(),
        view_id: view_id.to_string(),
        record_id: record_id.to_string(),
        error: String::new(),
        f: panel_field_for(f, &value, &users, vec![], vec![]),
    })
    .into_response())
}

/// POST ô: lưu một trường của bản ghi, trả về ô hiển thị mới.
/// Lỗi hiển thị lại form sửa kèm thông báo — không chạm tới dữ liệu.
pub async fn cell_save(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((view_id, record_id, field_key)): Path<(Uuid, Uuid, String)>,
    axum::Form(form): axum::Form<std::collections::HashMap<String, String>>,
) -> Result<Response, AppError> {
    if !current.can(authz::RECORD_EDIT) {
        return Ok(authz::forbidden_page());
    }
    let Some(view) = views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found_page());
    };
    if !view_base_gate(&state, &current, &view).await? {
        return Ok(not_found_page());
    }
    let Some(schema) = state.meta.schema(&state.pool, view.table_id).await? else {
        return Ok(not_found_page());
    };
    let Some(f) = schema.field(&field_key) else {
        return Ok(not_found_page());
    };
    let raw = form.get("value").cloned().unwrap_or_default();
    let render_error = |message: String| -> Response {
        HtmlTemplate(CellEditTemplate {
            csrf: current.user.csrf_secret.clone(),
            view_id: view_id.to_string(),
            record_id: record_id.to_string(),
            error: message,
            f: panel_field_for(f, &raw, &[], vec![], vec![]),
        })
        .into_response()
    };
    let value = match parse_form_value(&f.field_type, &raw) {
        Ok(v) => v,
        Err(e) => return Ok(render_error(format!("Trường {}: {}", f.name, e))),
    };
    let patch = json!({ field_key.clone(): value });
    match data::update_record(&state.pool, &schema, current.user.id, record_id, &patch).await {
        Ok(r) => {
            audit(
                &state.pool,
                Some(current.user.id),
                "record.updated",
                "",
                json!({ "table_id": view.table_id, "record_id": record_id, "fields": [field_key.clone()], "via": "cell" }),
                None,
            )
            .await?;
            // G7: đẩy thay đổi tới mọi người đang mở view của bảng này.
            notify::record_changed(
                &state,
                view.table_id,
                "updated",
                record_id,
                current.user.id,
                &current.user.username,
            )
            .await;
            let mut user_ids = vec![];
            if matches!(f.field_type.as_str(), "user" | "created_by" | "modified_by") {
                if let Some(Value::String(id)) = r.data.get(&f.key) {
                    user_ids.push(id.clone());
                }
            }
            let names = user_names_for(&state.pool, &user_ids).await?;
            let file_map = attachment_files(&state.pool, &schema, &[&r]).await?;
            let file_names: HashMap<String, String> = file_map
                .iter()
                .map(|(id, f)| (id.clone(), f.name.clone()))
                .collect();
            Ok(HtmlTemplate(CellDisplayTemplate {
                view_id: view_id.to_string(),
                record_id: record_id.to_string(),
                field_key: field_key.clone(),
                text: display_value(&f.field_type, r.data.get(&f.key), &names, &file_names),
                editable: true,
            })
            .into_response())
        }
        Err(e) => Ok(render_error(format!("{:#}", e.0))),
    }
}

// ---------- panel chi tiết bản ghi ----------

/// Dựng PanelField cho một ô / panel từ giá trị chuỗi hiện tại.
/// `chips` / `options`: dữ liệu attachment (G6); rỗng với các kiểu khác.
fn panel_field_for(
    f: &data::FieldRow,
    value: &str,
    users: &[UserOption],
    chips: Vec<AttachmentChip>,
    options: Vec<(String, String, bool)>,
) -> PanelField {
    let (value_local, has_seconds) = datetime_local(value);
    PanelField {
        key: f.key.clone(),
        name: f.name.clone(),
        input_kind: input_kind(&f.field_type),
        value: value.to_owned(),
        value_local,
        value_utc: value.to_owned(),
        has_seconds,
        options: crate::fields::select_options(&f.config)
            .into_iter()
            .map(|o| (o.clone(), o == value))
            .collect(),
        user_options: if f.field_type == "user" {
            users
                .iter()
                .map(|u| (u.id.clone(), u.username.clone(), u.id == value))
                .collect()
        } else {
            vec![]
        },
        attachments: chips,
        file_options: options,
        required: f.required,
        hint: match f.field_type.as_str() {
            "multi_select" => "nhiều lựa chọn phân tách bằng dấu phẩy".into(),
            "datetime" => "nhập theo giờ của máy bạn".into(),
            _ => String::new(),
        },
    }
}

/// Danh sách file_id của giá trị attachment hiện tại.
fn attachment_ids(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.get("file_id").and_then(Value::as_str))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Nguồn giá trị để dựng panel: từ bản ghi đang có, hoặc từ form người dùng
/// vừa gửi — giữ nguyên công sức nhập khi phải cảnh báo xung đột (G7).
#[derive(Default)]
struct FieldInputs {
    /// key → chuỗi giá trị của trường.
    values: HashMap<String, String>,
    /// key → các file_id đang chọn của attachment.
    attach: HashMap<String, Vec<String>>,
}

impl FieldInputs {
    fn from_record(schema: &TableSchema, record: &data::RecordOut) -> Self {
        let mut values = HashMap::new();
        let mut attach = HashMap::new();
        for f in &schema.fields {
            if f.field_type == "attachment" {
                attach.insert(f.key.clone(), attachment_ids(record.data.get(&f.key)));
            } else {
                values.insert(f.key.clone(), value_string(record.data.get(&f.key)));
            }
        }
        Self { values, attach }
    }

    fn from_form(schema: &TableSchema, form: &HashMap<String, Vec<String>>) -> Self {
        let mut values = HashMap::new();
        let mut attach = HashMap::new();
        for f in &schema.fields {
            if f.field_type == "attachment" {
                attach.insert(f.key.clone(), form.get(&f.key).cloned().unwrap_or_default());
                continue;
            }
            let raw = form
                .get(&f.key)
                .and_then(|vals| vals.first().cloned())
                .unwrap_or_default();
            // Checkbox không gửi gì khi bỏ chọn — hiển thị lại thành false.
            let raw = if f.field_type == "checkbox" && raw.is_empty() {
                "false".to_owned()
            } else {
                raw
            };
            values.insert(f.key.clone(), raw);
        }
        Self { values, attach }
    }
}

/// Dựng mọi PanelField cho panel, kèm picker tệp từ kho cho attachment (G6):
/// tệp của chính người dùng, mới cập nhật trước, tối đa 200 tệp.
async fn panel_fields_for(
    state: &AppState,
    user: Uuid,
    schema: &TableSchema,
    inputs: &FieldInputs,
    users: &[UserOption],
) -> Result<Vec<PanelField>, AppError> {
    let wants_attach = schema.fields.iter().any(|f| f.field_type == "attachment");
    let picker: HashMap<String, files::FileRow> = if wants_attach {
        files::recent_files_of(&state.pool, user, 200)
            .await?
            .into_iter()
            .map(|f| (f.id.to_string(), f))
            .collect()
    } else {
        HashMap::new()
    };

    let mut ids: Vec<Uuid> = vec![];
    for selected in inputs.attach.values() {
        for id in selected {
            if let Ok(id) = Uuid::parse_str(id) {
                ids.push(id);
            }
        }
    }
    ids.sort_unstable();
    ids.dedup();
    let current: HashMap<String, files::FileRow> = files::files_by_ids(&state.pool, &ids)
        .await?
        .into_iter()
        .map(|f| (f.id.to_string(), f))
        .collect();

    let mut out = vec![];
    for f in &schema.fields {
        if !field_editable(&f.field_type) {
            continue;
        }
        let value = inputs.values.get(&f.key).cloned().unwrap_or_default();
        let (chips, options): (Vec<AttachmentChip>, Vec<(String, String, bool)>) =
            if f.field_type == "attachment" {
                let selected = inputs.attach.get(&f.key).cloned().unwrap_or_default();
                let chips = selected
                    .iter()
                    .filter_map(|id| current.get(id).map(attachment_chip))
                    .collect();
                let options = picker
                    .values()
                    .map(|file| {
                        (
                            file.id.to_string(),
                            format!("{} · {}", file.name, files::human_bytes(file.size)),
                            selected.contains(&file.id.to_string()),
                        )
                    })
                    .collect();
                (chips, options)
            } else {
                (vec![], vec![])
            };
        out.push(panel_field_for(f, &value, users, chips, options));
    }
    Ok(out)
}

/// Đọc form panel thành dữ liệu JSON: checkbox không gửi = bỏ chọn;
/// attachment gửi nhiều checkbox trùng tên, mỗi giá trị một file_id (G6).
fn collect_panel_data(
    form: &HashMap<String, Vec<String>>,
    schema: &TableSchema,
) -> Result<Value, String> {
    let mut obj = serde_json::Map::new();
    for f in &schema.fields {
        if !field_editable(&f.field_type) {
            continue;
        }
        if f.field_type == "attachment" {
            let arr: Vec<Value> = form
                .get(&f.key)
                .map(|vals| {
                    vals.iter()
                        .filter(|v| !v.trim().is_empty())
                        .map(|v| json!({ "file_id": v.trim() }))
                        .collect()
                })
                .unwrap_or_default();
            obj.insert(f.key.clone(), Value::Array(arr));
            continue;
        }
        let raw = match form.get(&f.key).and_then(|vals| vals.first()) {
            Some(v) => v.clone(),
            None if f.field_type == "checkbox" => "false".to_owned(),
            None => continue,
        };
        let value =
            parse_form_value(&f.field_type, &raw).map_err(|e| format!("Trường {}: {e}", f.name))?;
        obj.insert(f.key.clone(), value);
    }
    Ok(Value::Object(obj))
}

/// Nâng form một-giá-trị-mỗi-tên lên dạng nhiều giá trị để dùng chung với
/// `collect_panel_data` (form quick-entry không có picker attachment).
fn multi_form(form: &HashMap<String, String>) -> HashMap<String, Vec<String>> {
    form.iter()
        .map(|(k, v)| (k.clone(), vec![v.clone()]))
        .collect()
}

/// Nguồn dựng panel sửa: bản ghi từ DB, hoặc form vừa gửi khi cảnh báo xung đột.
enum PanelSource<'a> {
    Record(&'a data::RecordOut),
    /// Bản ghi mới nhất từ DB (baseline, bình luận) + form người dùng vừa gửi
    /// (giữ giá trị họ đang nhập, không mất công sức).
    Conflict {
        record: &'a data::RecordOut,
        form: &'a HashMap<String, Vec<String>>,
    },
}

/// Dựng PanelCtx đầy đủ cho một bản ghi đang có: form + bình luận + dòng
/// thời gian (G6). Panel mở ra coi như đã đọc hết bình luận hiện tại.
async fn record_panel_ctx(
    state: &AppState,
    current: &CurrentUser,
    view: &views::ViewRow,
    schema: &TableSchema,
    source: PanelSource<'_>,
    error: String,
    ok: (String, String),
) -> Result<crate::templates::PanelCtx, AppError> {
    let (record, inputs, can_force) = match &source {
        PanelSource::Record(r) => (*r, FieldInputs::from_record(schema, r), false),
        PanelSource::Conflict { record, form } => {
            (*record, FieldInputs::from_form(schema, form), true)
        }
    };
    let label = cell_text(&record.label).unwrap_or_else(|| record.id.to_string());
    let target = comments::Target::Record {
        table_id: view.table_id,
        record_id: record.id,
    };
    let unread = comments::unread_count(&state.pool, current.user.id, target).await?;
    let cmts = comment_views(
        comments::list_comments(&state.pool, target).await?,
        current.user.id,
        current.can(authz::FILE_MANAGE),
    );
    comments::mark_read(&state.pool, current.user.id, target).await?;
    let timeline = activity_views(
        crate::activity::record_timeline(&state.pool, view.table_id, record.id, 30).await?,
    );
    Ok(crate::templates::PanelCtx {
        csrf: current.user.csrf_secret.clone(),
        view_id: view.id.to_string(),
        action_url: format!("/app/views/{}/records/{}/panel", view.id, record.id),
        title: format!("Chi tiết: {label}"),
        fields: panel_fields_for(
            state,
            current.user.id,
            schema,
            &inputs,
            &all_users(&state.pool).await?,
        )
        .await?,
        error,
        ok: ok.0,
        ok_message: ok.1,
        is_new: false,
        can_edit: current.can(authz::RECORD_EDIT),
        close_url: format!("/app/views/{}", view.id),
        // Baseline cho lần lưu kế tiếp: bản ghi mới nhất hiện có.
        modified_at: record.modified_at.clone(),
        can_force,
        table_id: view.table_id.to_string(),
        record_id: record.id.to_string(),
        comments: cmts,
        comment_unread: unread,
        timeline,
    })
}

pub async fn record_panel_get(
    State(state): State<AppState>,
    current: CurrentUser,
    headers: HeaderMap,
    Path((view_id, record_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, AppError> {
    let Some(view) = views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found_page());
    };
    if !view_base_gate(&state, &current, &view).await? {
        return Ok(not_found_page());
    }
    let Some(schema) = state.meta.schema(&state.pool, view.table_id).await? else {
        return Ok(not_found_page());
    };
    let Some(r) = data::get_record(&state.pool, &schema, record_id).await? else {
        return Ok(not_found_page());
    };
    let p = record_panel_ctx(
        &state,
        &current,
        &view,
        &schema,
        PanelSource::Record(&r),
        String::new(),
        Default::default(),
    )
    .await?;
    if is_htmx(&headers) {
        Ok(HtmlTemplate(PanelTemplate { p }).into_response())
    } else {
        Ok(HtmlTemplate(PanelPageTemplate {
            user: user_view(&current),
            p,
        })
        .into_response())
    }
}

/// Form HTML gửi mỗi tên một hoặc nhiều giá trị (checkbox attachment lặp
/// tên). Đọc qua RawForm rồi gộp tay: serde_urlencoded không dựng được Vec từ
/// một giá trị duy nhất, nên Form<HashMap<String, Vec<String>>> vỡ với mọi
/// form một-giá-trị của trình duyệt. G17 (automation) dùng lại cho form rule.
pub fn parse_multi_form(raw: &axum::body::Bytes) -> HashMap<String, Vec<String>> {
    form_urlencoded::parse(raw.as_ref())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .fold(HashMap::new(), |mut acc, (k, v)| {
            acc.entry(k).or_default().push(v);
            acc
        })
}

/// Lưu panel. G7: nếu bản ghi đã bị người khác sửa từ lúc panel mở
/// (`expected_modified` lệch), trả 409 kèm cảnh báo và giá trị người dùng
/// đang nhập; chọn "Ghi đè" (force) thì last-write-wins.
pub async fn record_panel_save(
    State(state): State<AppState>,
    current: CurrentUser,
    headers: HeaderMap,
    Path((view_id, record_id)): Path<(Uuid, Uuid)>,
    RawForm(raw): RawForm,
) -> Result<Response, AppError> {
    if !current.can(authz::RECORD_EDIT) {
        return Ok(authz::forbidden_page());
    }
    let form = parse_multi_form(&raw);
    let Some(view) = views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found_page());
    };
    if !view_base_gate(&state, &current, &view).await? {
        return Ok(not_found_page());
    }
    let Some(schema) = state.meta.schema(&state.pool, view.table_id).await? else {
        return Ok(not_found_page());
    };
    let expected = form
        .get("expected_modified")
        .and_then(|v| v.first().cloned())
        .unwrap_or_default();
    let force = form
        .get("force")
        .and_then(|v| v.first().map(String::as_str))
        .is_some_and(|v| v == "1");
    if !expected.is_empty() && !force {
        if let Some(latest) = data::get_record(&state.pool, &schema, record_id).await? {
            if latest.modified_at != expected {
                let p = record_panel_ctx(
                    &state,
                    &current,
                    &view,
                    &schema,
                    PanelSource::Conflict {
                        record: &latest,
                        form: &form,
                    },
                    crate::i18n::tr("Bản ghi đã bị người khác sửa từ lúc bạn mở panel. Kiểm tra lại giá trị mới rồi lưu, hoặc chọn “Ghi đè thay đổi”."),
                    Default::default(),
                )
                .await?;
                let mut res = if is_htmx(&headers) {
                    HtmlTemplate(PanelTemplate { p }).into_response()
                } else {
                    HtmlTemplate(PanelPageTemplate {
                        user: user_view(&current),
                        p,
                    })
                    .into_response()
                };
                *res.status_mut() = StatusCode::CONFLICT;
                return Ok(res);
            }
        }
    }
    let data_value = match collect_panel_data(&form, &schema) {
        Ok(v) => v,
        Err(e) => {
            return panel_error(&state, &current, &view, &schema, record_id, e, &headers).await
        }
    };
    match data::update_record(
        &state.pool,
        &schema,
        current.user.id,
        record_id,
        &data_value,
    )
    .await
    {
        Ok(r) => {
            audit(
                &state.pool,
                Some(current.user.id),
                "record.updated",
                "",
                json!({ "table_id": view.table_id, "record_id": record_id, "via": "panel" }),
                None,
            )
            .await?;
            // G7: đẩy thay đổi tới mọi người đang mở view của bảng này.
            notify::record_changed(
                &state,
                view.table_id,
                "updated",
                record_id,
                current.user.id,
                &current.user.username,
            )
            .await;
            let p = record_panel_ctx(
                &state,
                &current,
                &view,
                &schema,
                PanelSource::Record(&r),
                String::new(),
                ("saved".into(), "Đã lưu thay đổi.".into()),
            )
            .await?;
            if is_htmx(&headers) {
                Ok(HtmlTemplate(PanelTemplate { p }).into_response())
            } else {
                Ok(Redirect::to(&format!("/app/views/{}", view.id)).into_response())
            }
        }
        Err(e) => {
            panel_error(
                &state,
                &current,
                &view,
                &schema,
                record_id,
                format!("{:#}", e.0),
                &headers,
            )
            .await
        }
    }
}

async fn panel_error(
    state: &AppState,
    current: &CurrentUser,
    view: &views::ViewRow,
    schema: &TableSchema,
    record_id: Uuid,
    message: String,
    headers: &HeaderMap,
) -> Result<Response, AppError> {
    match data::get_record(&state.pool, schema, record_id).await? {
        Some(r) => {
            let p = record_panel_ctx(
                state,
                current,
                view,
                schema,
                PanelSource::Record(&r),
                message,
                Default::default(),
            )
            .await?;
            let mut res = if is_htmx(headers) {
                HtmlTemplate(PanelTemplate { p }).into_response()
            } else {
                HtmlTemplate(PanelPageTemplate {
                    user: user_view(current),
                    p,
                })
                .into_response()
            };
            *res.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
            Ok(res)
        }
        None => Ok(not_found_page()),
    }
}

/// Panel tạo bản ghi mới.
/// Panel tạo bản ghi mới — không có bình luận / dòng thời gian.
async fn new_panel_ctx(
    state: &AppState,
    current: &CurrentUser,
    view: &views::ViewRow,
    schema: &TableSchema,
    error: String,
    ok: (String, String),
) -> Result<crate::templates::PanelCtx, AppError> {
    Ok(crate::templates::PanelCtx {
        csrf: current.user.csrf_secret.clone(),
        view_id: view.id.to_string(),
        action_url: format!("/app/views/{}/records/new/panel", view.id),
        title: crate::i18n::tr("Thêm bản ghi"),
        fields: panel_fields_for(
            state,
            current.user.id,
            schema,
            &FieldInputs::default(),
            &all_users(&state.pool).await?,
        )
        .await?,
        error,
        ok: ok.0,
        ok_message: ok.1,
        is_new: true,
        can_edit: current.can(authz::RECORD_EDIT),
        close_url: format!("/app/views/{}", view.id),
        modified_at: String::new(),
        can_force: false,
        table_id: view.table_id.to_string(),
        record_id: String::new(),
        comments: vec![],
        comment_unread: 0,
        timeline: vec![],
    })
}

pub async fn record_new_get(
    State(state): State<AppState>,
    current: CurrentUser,
    headers: HeaderMap,
    Path(view_id): Path<Uuid>,
) -> Result<Response, AppError> {
    let Some(view) = views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found_page());
    };
    if !view_base_gate(&state, &current, &view).await? {
        return Ok(not_found_page());
    }
    let Some(schema) = state.meta.schema(&state.pool, view.table_id).await? else {
        return Ok(not_found_page());
    };
    let p = new_panel_ctx(
        &state,
        &current,
        &view,
        &schema,
        String::new(),
        Default::default(),
    )
    .await?;
    if is_htmx(&headers) {
        Ok(HtmlTemplate(PanelTemplate { p }).into_response())
    } else {
        Ok(HtmlTemplate(PanelPageTemplate {
            user: user_view(&current),
            p,
        })
        .into_response())
    }
}

pub async fn record_new_save(
    State(state): State<AppState>,
    current: CurrentUser,
    headers: HeaderMap,
    Path(view_id): Path<Uuid>,
    RawForm(raw): RawForm,
) -> Result<Response, AppError> {
    if !current.can(authz::RECORD_EDIT) {
        return Ok(authz::forbidden_page());
    }
    let form = parse_multi_form(&raw);
    let Some(view) = views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found_page());
    };
    if !view_base_gate(&state, &current, &view).await? {
        return Ok(not_found_page());
    }
    let Some(schema) = state.meta.schema(&state.pool, view.table_id).await? else {
        return Ok(not_found_page());
    };
    let data_value = match collect_panel_data(&form, &schema) {
        Ok(v) => v,
        Err(e) => {
            return new_panel_error(&state, &current, &view, &schema, e, &headers).await;
        }
    };
    match data::insert_record(&state.pool, &schema, current.user.id, &data_value).await {
        Ok(r) => {
            audit(
                &state.pool,
                Some(current.user.id),
                "record.created",
                &r.label.to_string(),
                json!({ "table_id": view.table_id, "record_id": r.id, "via": "panel" }),
                None,
            )
            .await?;
            notify::record_changed(
                &state,
                view.table_id,
                "created",
                r.id,
                current.user.id,
                &current.user.username,
            )
            .await;
            if is_htmx(&headers) {
                let p = new_panel_ctx(
                    &state,
                    &current,
                    &view,
                    &schema,
                    String::new(),
                    (
                        "created".into(),
                        crate::i18n::tr("Đã tạo bản ghi. Đóng panel để thấy nó trong bảng."),
                    ),
                )
                .await?;
                Ok(HtmlTemplate(PanelTemplate { p }).into_response())
            } else {
                Ok(Redirect::to(&format!("/app/views/{}", view.id)).into_response())
            }
        }
        Err(e) => {
            new_panel_error(
                &state,
                &current,
                &view,
                &schema,
                format!("{:#}", e.0),
                &headers,
            )
            .await
        }
    }
}

async fn new_panel_error(
    state: &AppState,
    current: &CurrentUser,
    view: &views::ViewRow,
    schema: &TableSchema,
    message: String,
    headers: &HeaderMap,
) -> Result<Response, AppError> {
    let p = new_panel_ctx(state, current, view, schema, message, Default::default()).await?;
    let mut res = if is_htmx(headers) {
        HtmlTemplate(PanelTemplate { p }).into_response()
    } else {
        HtmlTemplate(PanelPageTemplate {
            user: user_view(current),
            p,
        })
        .into_response()
    };
    *res.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    Ok(res)
}

/// Làm rỗng chỗ chứa panel — đích của nút "Đóng".
pub async fn panel_close() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], "")
}

// ---------- thao tác trên bản ghi từ view ----------

/// Di chuyển thẻ kanban: đổi giá trị trường nhóm của bản ghi.
pub async fn move_record(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((view_id, record_id)): Path<(Uuid, Uuid)>,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    if !current.can(authz::RECORD_EDIT) {
        return Ok(authz::forbidden_page());
    }
    let Some(view) = views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found_page());
    };
    if !view_base_gate(&state, &current, &view).await? {
        return Ok(not_found_page());
    }
    let cfg = ViewConfig::parse(&view.config).unwrap_or_default();
    let Some(group_key) = cfg.group_field else {
        return Ok(not_found_page());
    };
    let Some(schema) = state.meta.schema(&state.pool, view.table_id).await? else {
        return Ok(not_found_page());
    };
    let value = form.get("value").cloned().unwrap_or_default();
    let v = if value.is_empty() {
        Value::Null
    } else {
        Value::String(value)
    };
    let patch = json!({ group_key.clone(): v });
    if let Err(e) =
        data::update_record(&state.pool, &schema, current.user.id, record_id, &patch).await
    {
        let ctx = build_view_ctx(
            &state,
            Some(&current),
            &view,
            &ViewPageQuery::default(),
            None,
            format!("{:#}", e.0),
        )
        .await?;
        let mut res = HtmlTemplate(ViewPageTemplate {
            user: user_view(&current),
            v: ctx,
        })
        .into_response();
        *res.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
        return Ok(res);
    }
    audit(
        &state.pool,
        Some(current.user.id),
        "record.updated",
        "",
        json!({ "table_id": view.table_id, "record_id": record_id, "fields": [group_key], "via": "kanban" }),
        None,
    )
    .await?;
    notify::record_changed(
        &state,
        view.table_id,
        "updated",
        record_id,
        current.user.id,
        &current.user.username,
    )
    .await;
    Ok(Redirect::to(&format!("/app/views/{view_id}")).into_response())
}

pub async fn trash_record(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((view_id, record_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, AppError> {
    if !current.can(authz::RECORD_EDIT) {
        return Ok(authz::forbidden_page());
    }
    let Some(view) = views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found_page());
    };
    if !view_base_gate(&state, &current, &view).await? {
        return Ok(not_found_page());
    }
    // Thất bại (bản ghi không còn, bảng không tồn tại) thì không audit, không phát realtime.
    match records_extra::trash_record_by_id(
        &state.pool,
        Some(current.user.id),
        view.table_id,
        record_id,
    )
    .await?
    {
        Ok(true) => {}
        Ok(false) | Err(_) => return Ok(not_found_page()),
    }
    audit(
        &state.pool,
        Some(current.user.id),
        "record.trashed",
        "",
        json!({ "table_id": view.table_id, "record_id": record_id, "via": "view" }),
        None,
    )
    .await?;
    notify::record_changed(
        &state,
        view.table_id,
        "trashed",
        record_id,
        current.user.id,
        &current.user.username,
    )
    .await;
    Ok(Redirect::to(&format!("/app/views/{view_id}")).into_response())
}

/// G17 — xoá nhiều bản ghi chọn trong lưới: dưới ngưỡng thì chạy thẳng, đạt
/// ngưỡng thì dựng yêu cầu phê duyệt (dữ liệu chưa đụng tới).
pub async fn bulk_trash_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(view_id): Path<Uuid>,
    axum::extract::RawForm(raw): axum::extract::RawForm,
) -> Result<Response, AppError> {
    if !current.can(authz::RECORD_EDIT) {
        return Ok(authz::forbidden_page());
    }
    let Some(view) = views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found_page());
    };
    if !view_base_gate(&state, &current, &view).await? {
        return Ok(not_found_page());
    }
    let form = parse_multi_form(&raw);
    let mut ids: Vec<Uuid> = form
        .get("ids")
        // Không có JS: checkbox tự mang name="ids", mỗi ô một giá trị; có JS:
        // một input ẩn gộp "id1,id2". Gộp cả hai đường rồi khử trùng lặp.
        .map(|v| v.join(","))
        .map(|s| {
            s.split(',')
                .filter_map(|p| Uuid::parse_str(p.trim()).ok())
                .collect()
        })
        .unwrap_or_default();
    ids.sort();
    ids.dedup();
    if ids.is_empty() {
        return Ok(Redirect::to(&format!("/app/views/{view_id}")).into_response());
    }
    match crate::approvals::bulk_trash(&state, current.user.id, view.table_id, &ids).await? {
        crate::approvals::BulkOutcome::Executed(n) => {
            audit(
                &state.pool,
                Some(current.user.id),
                "record.bulk_trashed",
                "",
                json!({ "table_id": view.table_id, "count": n, "via": "view" }),
                None,
            )
            .await?;
            Ok(Redirect::to(&format!("/app/views/{view_id}?ok=bulk")).into_response())
        }
        crate::approvals::BulkOutcome::AwaitingApproval(_) => {
            Ok(Redirect::to(&format!("/app/views/{view_id}?ok=pending_approval")).into_response())
        }
    }
}

pub async fn restore_record(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((view_id, record_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, AppError> {
    if !current.can(authz::RECORD_EDIT) {
        return Ok(authz::forbidden_page());
    }
    let Some(view) = views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found_page());
    };
    if !view_base_gate(&state, &current, &view).await? {
        return Ok(not_found_page());
    }
    match records_extra::restore_record_by_id(
        &state.pool,
        Some(current.user.id),
        view.table_id,
        record_id,
    )
    .await?
    {
        Ok(true) => {}
        Ok(false) | Err(_) => return Ok(not_found_page()),
    }
    audit(
        &state.pool,
        Some(current.user.id),
        "record.restored",
        "",
        json!({ "table_id": view.table_id, "record_id": record_id, "via": "view" }),
        None,
    )
    .await?;
    notify::record_changed(
        &state,
        view.table_id,
        "restored",
        record_id,
        current.user.id,
        &current.user.username,
    )
    .await;
    Ok(Redirect::to(&format!("/app/views/{view_id}?trash=1")).into_response())
}

// ---------- bình luận và xoá bình luận (G6) ----------

/// Gửi bình luận cho một bản ghi từ form trong panel; quay về `back` (panel).
pub async fn record_comment_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((table_id, record_id)): Path<(Uuid, Uuid)>,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    let Some(schema) = state.meta.schema(&state.pool, table_id).await? else {
        return Ok(not_found_page());
    };
    // Bình luận của bản ghi cũng là dữ liệu base: người ngoài base không
    // được đọc / viết bình luận về bản ghi private (audit 1.1a).
    if !table_base_gate(&state, &current, table_id).await? {
        return Ok(not_found_page());
    }
    match data::get_record(&state.pool, &schema, record_id).await? {
        Some(_) => {}
        None => return Ok(not_found_page()),
    }
    let target = comments::Target::Record {
        table_id,
        record_id,
    };
    let body = form.get("body").cloned().unwrap_or_default();
    match comments::create_comment(&state.pool, current.user.id, target, &body).await {
        Ok(_) => {
            comments::mark_read(&state.pool, current.user.id, target).await?;
            audit(
                &state.pool,
                Some(current.user.id),
                "comment.created",
                "",
                json!({ "table_id": table_id, "record_id": record_id }),
                None,
            )
            .await?;
            let back = safe_back(
                form.get("back").map(String::as_str).unwrap_or_default(),
                &format!("/app/tables/{table_id}"),
            );
            Ok(Redirect::to(&back).into_response())
        }
        Err(e) => {
            let back = safe_back(
                form.get("back").map(String::as_str).unwrap_or_default(),
                &format!("/app/tables/{table_id}"),
            );
            Ok(
                Redirect::to(&format!("{back}?err={}", url_encode(&format!("{:#}", e.0))))
                    .into_response(),
            )
        }
    }
}

/// Xoá bình luận: tác giả hoặc admin (file.manage) — dùng cho cả bản ghi và tệp.
pub async fn comment_delete_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(comment_id): Path<Uuid>,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    comments::delete_comment(
        &state.pool,
        current.user.id,
        current.can(authz::FILE_MANAGE),
        comment_id,
    )
    .await?;
    let back = safe_back(
        form.get("back").map(String::as_str).unwrap_or_default(),
        "/app",
    );
    Ok(Redirect::to(&back).into_response())
}

/// Form view: nhập nhanh cho người đã đăng nhập.
pub async fn form_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(view_id): Path<Uuid>,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    if !current.can(authz::RECORD_EDIT) {
        return Ok(authz::forbidden_page());
    }
    let Some(view) = views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found_page());
    };
    if !view_base_gate(&state, &current, &view).await? {
        return Ok(not_found_page());
    }
    let Some(schema) = state.meta.schema(&state.pool, view.table_id).await? else {
        return Ok(not_found_page());
    };
    let cfg = ViewConfig::parse(&view.config).unwrap_or_default();
    // Chỉ nhận các trường đã chọn cho form, đúng cấu hình.
    let mut form_map = form.clone();
    form_map.retain(|k, _| cfg.form_fields.iter().any(|f| f == k));
    let data_value = match collect_panel_data(&multi_form(&form_map), &schema) {
        Ok(v) => v,
        Err(e) => {
            let q = ViewPageQuery::default();
            let ctx = build_view_ctx(&state, Some(&current), &view, &q, None, e).await?;
            let mut res = HtmlTemplate(ViewPageTemplate {
                user: user_view(&current),
                v: ctx,
            })
            .into_response();
            *res.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
            return Ok(res);
        }
    };
    match data::insert_record(&state.pool, &schema, current.user.id, &data_value).await {
        Ok(r) => {
            audit(
                &state.pool,
                Some(current.user.id),
                "record.created",
                &r.label.to_string(),
                json!({ "table_id": view.table_id, "record_id": r.id, "via": "form" }),
                None,
            )
            .await?;
            notify::record_changed(
                &state,
                view.table_id,
                "created",
                r.id,
                current.user.id,
                &current.user.username,
            )
            .await;
            Ok(Redirect::to(&format!("/app/views/{view_id}?ok=created")).into_response())
        }
        Err(e) => {
            let q = ViewPageQuery::default();
            let ctx = build_view_ctx(
                &state,
                Some(&current),
                &view,
                &q,
                None,
                format!("{:#}", e.0),
            )
            .await?;
            let mut res = HtmlTemplate(ViewPageTemplate {
                user: user_view(&current),
                v: ctx,
            })
            .into_response();
            *res.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
            Ok(res)
        }
    }
}

// ---------- tạo / xoá / khóa / chia sẻ view ----------

#[derive(Deserialize)]
pub struct CreateViewForm {
    pub name: String,
    pub view_type: String,
}

pub async fn create_view_submit(
    State(state): State<AppState>,
    current: Access<RecordEdit>,
    Path(table_id): Path<Uuid>,
    axum::Form(form): axum::Form<CreateViewForm>,
) -> Result<Response, AppError> {
    if !table_base_gate(&state, &current.current, table_id).await? {
        return Ok(not_found_page());
    }
    let Some(schema) = state.meta.schema(&state.pool, table_id).await? else {
        return Ok(not_found_page());
    };
    match views::create_view(
        &state.pool,
        &schema,
        current.current.user.id,
        &form.name,
        &form.view_type,
        &serde_json::json!({}),
    )
    .await
    {
        Ok(id) => {
            audit(
                &state.pool,
                Some(current.current.user.id),
                "view.created",
                form.name.trim(),
                json!({ "table_id": table_id, "view_id": id, "view_type": form.view_type, "via": "ui" }),
                None,
            )
            .await?;
            Ok(Redirect::to(&format!("/app/views/{id}")).into_response())
        }
        Err(e) => {
            // Tạo hỏng (trùng tên…): về bảng, view đầu tiên hiển thị lỗi.
            let mut all = views::list_views(&state.pool, table_id).await?;
            if all.is_empty() {
                views::create_default_grid_view(&state.pool, table_id).await?;
                all = views::list_views(&state.pool, table_id).await?;
            }
            match all.first() {
                Some(v) => {
                    let q = ViewPageQuery::default();
                    let ctx =
                        build_view_ctx(&state, Some(&current.current), v, &q, None, e).await?;
                    let mut res = HtmlTemplate(ViewPageTemplate {
                        user: user_view(&current.current),
                        v: ctx,
                    })
                    .into_response();
                    *res.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
                    Ok(res)
                }
                None => Ok(not_found_page()),
            }
        }
    }
}

#[derive(Deserialize)]
pub struct RenameViewForm {
    pub name: String,
}

pub async fn rename_view_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(view_id): Path<Uuid>,
    axum::Form(form): axum::Form<RenameViewForm>,
) -> Result<Response, AppError> {
    if !current.can(authz::RECORD_EDIT) {
        return Ok(authz::forbidden_page());
    }
    let Some(view) = views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found_page());
    };
    if !view_base_gate(&state, &current, &view).await? {
        return Ok(not_found_page());
    }
    let is_admin = current.can(authz::BASE_ADMIN);
    if let Err(reason) = views::check_modifiable(&view, is_admin) {
        return deny_view_locked(&state, &current, &view, &reason).await;
    }
    if let Err(e) = views::rename_view(&state.pool, &view, is_admin, &form.name).await {
        let q = ViewPageQuery::default();
        let ctx = build_view_ctx(&state, Some(&current), &view, &q, None, e).await?;
        let mut res = HtmlTemplate(ViewPageTemplate {
            user: user_view(&current),
            v: ctx,
        })
        .into_response();
        *res.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
        return Ok(res);
    }
    audit(
        &state.pool,
        Some(current.user.id),
        "view.renamed",
        form.name.trim(),
        json!({ "view_id": view_id, "via": "ui" }),
        None,
    )
    .await?;
    Ok(Redirect::to(&format!("/app/views/{view_id}")).into_response())
}

pub async fn delete_view_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(view_id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !current.can(authz::RECORD_EDIT) {
        return Ok(authz::forbidden_page());
    }
    let Some(view) = views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found_page());
    };
    if !view_base_gate(&state, &current, &view).await? {
        return Ok(not_found_page());
    }
    let is_admin = current.can(authz::BASE_ADMIN);
    if let Err(reason) = views::check_modifiable(&view, is_admin) {
        return deny_view_locked(&state, &current, &view, &reason).await;
    }
    if let Err(e) = views::delete_view(&state.pool, &view, is_admin).await {
        let q = ViewPageQuery::default();
        let ctx = build_view_ctx(&state, Some(&current), &view, &q, None, e).await?;
        let mut res = HtmlTemplate(ViewPageTemplate {
            user: user_view(&current),
            v: ctx,
        })
        .into_response();
        *res.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
        return Ok(res);
    }
    audit(
        &state.pool,
        Some(current.user.id),
        "view.deleted",
        &view.name,
        json!({ "view_id": view_id, "table_id": view.table_id, "via": "ui" }),
        None,
    )
    .await?;
    Ok(Redirect::to(&format!("/app/tables/{}", view.table_id)).into_response())
}

/// Khóa / mở khóa cấu hình view — chỉ admin, qua extractor Access<BaseAdmin>.
pub async fn lock_view_submit(
    State(state): State<AppState>,
    current: Access<BaseAdmin>,
    Path(view_id): Path<Uuid>,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    let Some(view) = views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found_page());
    };
    let locked = form
        .get("locked")
        .map(|v| v == "1")
        .unwrap_or(!view.is_locked);
    views::set_locked(&state.pool, &view, locked).await?;
    audit(
        &state.pool,
        Some(current.current.user.id),
        if locked {
            "view.locked"
        } else {
            "view.unlocked"
        },
        &view.name,
        json!({ "view_id": view_id, "via": "ui" }),
        None,
    )
    .await?;
    Ok(Redirect::to(&format!("/app/views/{view_id}")).into_response())
}

/// Bật / tắt chia sẻ. Bật xong hiển thị link đúng một lần (token không lưu thô).
pub async fn share_view_submit(
    State(state): State<AppState>,
    current: Access<ShareCreate>,
    Path(view_id): Path<Uuid>,
) -> Result<Response, AppError> {
    let Some(view) = views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found_page());
    };
    if !view_base_gate(&state, &current.current, &view).await? {
        return Ok(not_found_page());
    }
    let is_admin = current.current.can(authz::BASE_ADMIN);
    if let Err(reason) = views::check_modifiable(&view, is_admin) {
        return deny_view_locked(&state, &current.current, &view, &reason).await;
    }
    let share_link = if view.share_token_hash.is_some() {
        views::disable_share(&state.pool, &view)
            .await
            .map_err(|e| AppError(anyhow::anyhow!(e)))?;
        audit(
            &state.pool,
            Some(current.current.user.id),
            "view.unshared",
            &view.name,
            json!({ "view_id": view_id, "via": "ui" }),
            None,
        )
        .await?;
        None
    } else {
        let token = views::enable_share(&state.pool, &view)
            .await
            .map_err(|e| AppError(anyhow::anyhow!(e)))?;
        audit(
            &state.pool,
            Some(current.current.user.id),
            "view.shared",
            &view.name,
            json!({ "view_id": view_id, "via": "ui" }),
            None,
        )
        .await?;
        Some(format!("/share/{token}"))
    };
    let q = ViewPageQuery::default();
    let ctx = build_view_ctx(
        &state,
        Some(&current.current),
        &view,
        &q,
        share_link,
        String::new(),
    )
    .await?;
    Ok(HtmlTemplate(ViewPageTemplate {
        user: user_view(&current.current),
        v: ctx,
    })
    .into_response())
}

/// Từ chối thao tác trên view bị khóa: 403 + audit (nguyên tắc 9).
async fn deny_view_locked(
    state: &AppState,
    current: &CurrentUser,
    view: &views::ViewRow,
    reason: &str,
) -> Result<Response, AppError> {
    let _ = audit(
        &state.pool,
        Some(current.user.id),
        "access.denied",
        &format!("/app/views/{}", view.id),
        json!({ "required": authz::BASE_ADMIN, "reason": DenyReason::ViewLocked.detail(), "detail": reason }),
        None,
    )
    .await;
    Ok(authz::forbidden_page())
}

// ---------- trình chỉnh cấu hình view (lọc / sắp xếp / nhóm) ----------

use crate::templates::{FilterRow, FormPick, SortRow};

/// Trạng thái trình soạn cấu hình: các dòng lọc / sắp xếp đang nhập dở.
struct EditorState {
    filters: Vec<(String, String, String)>, // (field, op, value)
    sorts: Vec<(String, String)>,           // (field, dir)
    group_field: String,
    card_field: String,
    date_field: String,
    form_fields: Vec<String>,
    form_title: String,
    form_description: String,
    form_public: bool,
}

impl EditorState {
    fn from_config(cfg: &ViewConfig) -> Self {
        Self {
            filters: cfg
                .filters
                .iter()
                .map(|c| {
                    (
                        c.field.clone(),
                        c.op.clone(),
                        match &c.value {
                            Value::String(s) => s.clone(),
                            Value::Null => String::new(),
                            other => other.to_string(),
                        },
                    )
                })
                .collect(),
            sorts: cfg
                .sorts
                .iter()
                .map(|s| (s.field.clone(), s.dir.clone()))
                .collect(),
            group_field: cfg.group_field.clone().unwrap_or_default(),
            card_field: cfg.card_field.clone().unwrap_or_default(),
            date_field: cfg.date_field.clone().unwrap_or_default(),
            form_fields: cfg.form_fields.clone(),
            form_title: cfg.form_title.clone().unwrap_or_default(),
            form_description: cfg.form_description.clone().unwrap_or_default(),
            form_public: cfg.form_public,
        }
    }

    /// Đọc trạng thái từ các cặp key-value của query / form (f0_field, f0_op, …).
    fn from_pairs(pairs: &[(String, String)]) -> Self {
        let idx_values = |prefix: &str, suffix: &str| -> Vec<String> {
            let mut rows: Vec<(usize, String)> = pairs
                .iter()
                .filter(|(k, _)| k.starts_with(prefix) && k.ends_with(suffix))
                .filter_map(|(k, v)| {
                    let n = k.trim_start_matches(prefix).trim_end_matches(suffix);
                    n.parse::<usize>().ok().map(|i| (i, v.clone()))
                })
                .collect();
            rows.sort_by_key(|(i, _)| *i);
            rows.into_iter().map(|(_, v)| v).collect()
        };
        let fields = idx_values("f", "_field");
        let ops = idx_values("f", "_op");
        let values = idx_values("f", "_value");
        let filters = fields
            .into_iter()
            .enumerate()
            .map(|(i, f)| {
                (
                    f,
                    ops.get(i).cloned().unwrap_or_default(),
                    values.get(i).cloned().unwrap_or_default(),
                )
            })
            .collect();
        let sort_fields = idx_values("s", "_field");
        let sort_dirs = idx_values("s", "_dir");
        let sorts = sort_fields
            .into_iter()
            .enumerate()
            .map(|(i, f)| (f, sort_dirs.get(i).cloned().unwrap_or_else(|| "asc".into())))
            .collect();
        let get = |key: &str| {
            pairs
                .iter()
                .rev()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        Self {
            filters,
            sorts,
            group_field: get("group_field"),
            card_field: get("card_field"),
            date_field: get("date_field"),
            form_fields: pairs
                .iter()
                .filter(|(k, _)| k.starts_with("ff_"))
                .map(|(k, _)| k.trim_start_matches("ff_").to_owned())
                .collect(),
            form_title: get("form_title"),
            form_description: get("form_description"),
            form_public: get("form_public") == "1",
        }
    }
}

/// Dựng ViewConfig từ trạng thái trình soạn; trả lỗi rõ ràng cho người dùng.
fn editor_to_config(schema: &TableSchema, st: &EditorState) -> Result<ViewConfig, String> {
    let mut cfg = ViewConfig::default();
    for (field, op, value) in &st.filters {
        if field.trim().is_empty() {
            continue;
        }
        let f = schema
            .field(field)
            .ok_or_else(|| format!("trường lọc {field} không tồn tại"))?;
        let ops = views::ops_for_field(&f.field_type);
        let op = if op.is_empty() {
            ops.first().map(|(k, _)| k.to_string()).unwrap_or_default()
        } else {
            op.to_owned()
        };
        let value = if value.trim().is_empty() {
            Value::Null
        } else {
            filter_value_json(&f.field_type, value.trim())?
        };
        cfg.filters.push(FilterCond {
            field: field.to_owned(),
            op,
            value,
        });
    }
    for (field, dir) in &st.sorts {
        if field.trim().is_empty() {
            continue;
        }
        if schema.field(field).is_none()
            && !matches!(field.as_str(), "created_at" | "modified_at" | "id")
        {
            return Err(format!("trường sắp xếp {field} không tồn tại"));
        }
        let dir = if dir == "desc" {
            "desc".into()
        } else {
            "asc".to_owned()
        };
        cfg.sorts.push(data::SortSpec {
            field: field.to_owned(),
            dir,
        });
    }
    cfg.group_field = (!st.group_field.is_empty()).then(|| st.group_field.clone());
    cfg.card_field = (!st.card_field.is_empty()).then(|| st.card_field.clone());
    cfg.date_field = (!st.date_field.is_empty()).then(|| st.date_field.clone());
    cfg.form_fields = st.form_fields.clone();
    cfg.form_title = (!st.form_title.is_empty()).then(|| st.form_title.clone());
    cfg.form_description = (!st.form_description.is_empty()).then(|| st.form_description.clone());
    cfg.form_public = st.form_public;
    Ok(cfg)
}

#[allow(clippy::too_many_arguments)]
fn config_template(
    current: &CurrentUser,
    view: &views::ViewRow,
    schema: &TableSchema,
    st: &EditorState,
    users: &[UserOption],
    error: String,
) -> ViewConfigTemplate {
    let field_type = |key: &str| -> String {
        schema
            .field(key)
            .map(|f| f.field_type.clone())
            .unwrap_or_default()
    };
    let type_label = |t: &str| -> String {
        let labels = [
            ("single_line", "Dòng đơn"),
            ("long_text", "Văn bản dài"),
            ("number", "Số nguyên"),
            ("decimal", "Số thập phân"),
            ("currency", "Tiền tệ"),
            ("percent", "Phần trăm"),
            ("duration", "Thời lượng"),
            ("date", "Ngày"),
            ("datetime", "Ngày giờ"),
            ("checkbox", "Đánh dấu"),
            ("single_select", "Lựa chọn"),
            ("multi_select", "Đa lựa chọn"),
            ("user", "Người dùng"),
            ("attachment", "Tệp đính kèm"),
            ("link_to_record", "Liên kết bản ghi"),
            ("formula", "Công thức"),
            ("lookup", "Tra cứu"),
            ("rollup", "Tổng hợp"),
            ("auto_number", "Số tự sinh"),
            ("created_time", "Lúc tạo"),
            ("modified_time", "Lúc sửa"),
            ("created_by", "Người tạo"),
            ("modified_by", "Người sửa"),
        ];
        labels
            .iter()
            .find(|(k, _)| *k == t)
            .map(|(_, v)| v.to_string())
            .unwrap_or_else(|| t.to_string())
    };
    // Danh sách (key, nhãn, đang chọn) — cờ selected tính sẵn để template khỏi so sánh.
    let field_options = |selected: &str| -> Vec<(String, String, bool)> {
        schema
            .fields
            .iter()
            .map(|f| {
                (
                    f.key.clone(),
                    format!("{} ({})", f.name, type_label(&f.field_type)),
                    f.key == selected,
                )
            })
            .collect()
    };
    let mut filter_rows = vec![];
    for (field, op, value) in &st.filters {
        let ft = field_type(field);
        let ops_raw = views::ops_for_field(&ft);
        let selected_op = if op.is_empty() {
            ops_raw
                .first()
                .map(|(k, _)| k.to_string())
                .unwrap_or_default()
        } else {
            op.clone()
        };
        let ops: Vec<(String, String, bool)> = ops_raw
            .iter()
            .map(|(k, l)| (k.to_string(), l.to_string(), *k == selected_op))
            .collect();
        let f = schema.field(field);
        let value_is_user = matches!(ft.as_str(), "user" | "created_by" | "modified_by");
        let needs_value = !matches!(
            selected_op.as_str(),
            "is_empty" | "is_not_empty" | "is_true" | "is_false"
        );
        filter_rows.push(FilterRow {
            value: value.clone(),
            field_options: field_options(field),
            ops,
            input_kind: input_kind(&ft),
            options: f
                .map(|f| {
                    crate::fields::select_options(&f.config)
                        .into_iter()
                        .map(|o| (o.clone(), o == *value))
                        .collect()
                })
                .unwrap_or_default(),
            user_options: users
                .iter()
                .map(|u| (u.id.clone(), u.username.clone(), u.id == *value))
                .collect(),
            value_is_user,
            needs_value,
        });
    }
    let sort_options = |selected: &str| -> Vec<(String, String, bool)> {
        let mut v: Vec<(String, String, bool)> = vec![
            ("created_at".into(), "Thời điểm tạo".into(), false),
            ("modified_at".into(), "Thời điểm sửa".into(), false),
        ];
        v.extend(
            schema
                .fields
                .iter()
                .map(|f| (f.key.clone(), f.name.clone(), false)),
        );
        for item in v.iter_mut() {
            item.2 = item.0 == selected;
        }
        v
    };
    let sort_rows = st
        .sorts
        .iter()
        .map(|(f, d)| SortRow {
            field_options: sort_options(f),
            dir: d.clone(),
        })
        .collect();
    let eligible =
        |selected: &str, pred: &dyn Fn(&data::FieldRow) -> bool| -> Vec<(String, String, bool)> {
            let mut v: Vec<(String, String, bool)> = schema
                .fields
                .iter()
                .filter(|f| pred(f))
                .map(|f| (f.key.clone(), f.name.clone(), false))
                .collect();
            for item in v.iter_mut() {
                item.2 = item.0 == selected;
            }
            v.insert(0, (String::new(), "— không —".into(), selected.is_empty()));
            v
        };
    let groupable = |f: &data::FieldRow| matches!(f.field_type.as_str(), "single_select" | "user");
    let dateable = |f: &data::FieldRow| {
        matches!(
            f.field_type.as_str(),
            "date" | "datetime" | "created_time" | "modified_time"
        )
    };
    let attachable = |f: &data::FieldRow| f.field_type == "attachment";
    let form_picks: Vec<FormPick> = schema
        .fields
        .iter()
        .filter(|f| field_editable(&f.field_type))
        .map(|f| FormPick {
            key: f.key.clone(),
            name: f.name.clone(),
            checked: st.form_fields.iter().any(|k| k == &f.key),
        })
        .collect();
    ViewConfigTemplate {
        user: user_view(current),
        view_id: view.id.to_string(),
        view_name: view.name.clone(),
        view_type: view.view_type.clone(),
        view_type_label: views::view_type_label(&view.view_type).to_owned(),
        table_name: schema.table.name.clone(),
        is_locked: view.is_locked,
        can_edit: !view.is_locked || current.can(authz::BASE_ADMIN),
        error,
        filter_rows,
        sort_rows,
        group_options: eligible(&st.group_field, &groupable),
        card_options: eligible(&st.card_field, &attachable),
        date_options: eligible(&st.date_field, &dateable),
        form_fields: form_picks,
        form_title: st.form_title.clone(),
        form_description: st.form_description.clone(),
        form_public: st.form_public,
    }
}

pub async fn config_page(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(view_id): Path<Uuid>,
    RawQuery(raw): RawQuery,
) -> Result<Response, AppError> {
    if !current.can(authz::RECORD_EDIT) {
        return Ok(authz::forbidden_page());
    }
    let Some(view) = views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found_page());
    };
    let is_admin = current.can(authz::BASE_ADMIN);
    if let Err(reason) = views::check_modifiable(&view, is_admin) {
        return deny_view_locked(&state, &current, &view, &reason).await;
    }
    let Some(schema) = state.meta.schema(&state.pool, view.table_id).await? else {
        return Ok(not_found_page());
    };
    let cfg = ViewConfig::parse(&view.config).unwrap_or_default();
    let mut st = EditorState::from_config(&cfg);
    let pairs = raw.as_deref().map(parse_query_pairs).unwrap_or_default();
    if !pairs.is_empty() {
        st = EditorState::from_pairs(&pairs);
        // Các nút thêm / bớt dòng: submit form GET với trạng thái hiện tại.
        if pairs.iter().any(|(k, _)| k == "add_filter") {
            st.filters
                .push((String::new(), String::new(), String::new()));
        }
        if let Some((_, n)) = pairs.iter().rev().find(|(k, _)| k == "del_filter") {
            if let Ok(i) = n.parse::<usize>() {
                if i < st.filters.len() {
                    st.filters.remove(i);
                }
            }
        }
        if pairs.iter().any(|(k, _)| k == "add_sort") && st.sorts.len() < 5 {
            st.sorts.push((String::new(), "asc".into()));
        }
        if let Some((_, n)) = pairs.iter().rev().find(|(k, _)| k == "del_sort") {
            if let Ok(i) = n.parse::<usize>() {
                if i < st.sorts.len() {
                    st.sorts.remove(i);
                }
            }
        }
        // Lọc rỗng cuối cùng giữ lại đúng một dòng để người dùng bắt đầu.
        if st.filters.is_empty() {
            st.filters
                .push((String::new(), String::new(), String::new()));
        }
    } else if st.filters.is_empty() {
        st.filters
            .push((String::new(), String::new(), String::new()));
    }
    let users = all_users(&state.pool).await?;
    Ok(HtmlTemplate(config_template(
        &current,
        &view,
        &schema,
        &st,
        &users,
        String::new(),
    ))
    .into_response())
}

pub async fn config_save(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(view_id): Path<Uuid>,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    if !current.can(authz::RECORD_EDIT) {
        return Ok(authz::forbidden_page());
    }
    let Some(view) = views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found_page());
    };
    let is_admin = current.can(authz::BASE_ADMIN);
    if let Err(reason) = views::check_modifiable(&view, is_admin) {
        return deny_view_locked(&state, &current, &view, &reason).await;
    }
    let Some(schema) = state.meta.schema(&state.pool, view.table_id).await? else {
        return Ok(not_found_page());
    };
    let pairs: Vec<(String, String)> = form.into_iter().collect();
    let st = EditorState::from_pairs(&pairs);
    let users = all_users(&state.pool).await?;
    let cfg = match editor_to_config(&schema, &st) {
        Ok(c) => c,
        Err(e) => {
            let tpl = config_template(&current, &view, &schema, &st, &users, e);
            let mut res = HtmlTemplate(tpl).into_response();
            *res.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
            return Ok(res);
        }
    };
    if let Err(e) =
        views::save_view_config(&state.pool, &schema, &view, is_admin, &cfg.to_value()).await
    {
        let tpl = config_template(&current, &view, &schema, &st, &users, e);
        let mut res = HtmlTemplate(tpl).into_response();
        *res.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
        return Ok(res);
    }
    audit(
        &state.pool,
        Some(current.user.id),
        "view.updated",
        &view.name,
        json!({ "view_id": view_id, "via": "ui" }),
        None,
    )
    .await?;
    Ok(Redirect::to(&format!("/app/views/{view_id}")).into_response())
}

// ---------- tùy chọn hiển thị theo người dùng ----------

use crate::templates::DisplayField;

pub async fn display_page(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(view_id): Path<Uuid>,
) -> Result<Response, AppError> {
    let Some(view) = views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found_page());
    };
    let Some(schema) = state.meta.schema(&state.pool, view.table_id).await? else {
        return Ok(not_found_page());
    };
    let prefs = views::get_view_prefs(&state.pool, current.user.id, view_id).await?;
    let fields: Vec<DisplayField> = schema
        .fields
        .iter()
        .map(|f| DisplayField {
            key: f.key.clone(),
            name: f.name.clone(),
            hidden: prefs.hidden.contains(&f.key),
            width: prefs
                .widths
                .get(&f.key)
                .map(|w| w.to_string())
                .unwrap_or_default(),
        })
        .collect();
    Ok(HtmlTemplate(ViewDisplayTemplate {
        user: user_view(&current),
        view_id: view_id.to_string(),
        view_name: view.name.clone(),
        fields,
        row_height: if prefs.row_height.is_empty() {
            "normal".to_owned()
        } else {
            prefs.row_height.clone()
        },
    })
    .into_response())
}

pub async fn display_save(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(view_id): Path<Uuid>,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    let Some(view) = views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found_page());
    };
    let Some(schema) = state.meta.schema(&state.pool, view.table_id).await? else {
        return Ok(not_found_page());
    };
    let mut prefs = DisplayPrefs::default();
    let row_height = form.get("row_height").cloned().unwrap_or_default();
    prefs.row_height = match row_height.as_str() {
        "compact" | "tall" => row_height,
        _ => "normal".to_owned(),
    };
    for f in &schema.fields {
        if form.contains_key(&format!("hide_{}", f.key)) && f.key != "id" {
            prefs.hidden.push(f.key.clone());
        }
        if let Some(w) = form.get(&format!("w_{}", f.key)) {
            if let Ok(px) = w.trim().parse::<i64>() {
                if (40..=800).contains(&px) {
                    prefs.widths.insert(f.key.clone(), px);
                }
            }
        }
    }
    views::set_view_prefs(&state.pool, current.user.id, view_id, &prefs).await?;
    Ok(Redirect::to(&format!("/app/views/{view_id}")).into_response())
}

// ---------- xuất CSV nhanh ----------

pub async fn export_csv(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(view_id): Path<Uuid>,
) -> Result<Response, AppError> {
    let Some(view) = views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found_page());
    };
    let Some(schema) = state.meta.schema(&state.pool, view.table_id).await? else {
        return Ok(not_found_page());
    };
    let cfg = ViewConfig::parse(&view.config).unwrap_or_default();
    let prefs = views::get_view_prefs(&state.pool, current.user.id, view_id).await?;
    let hidden: std::collections::HashSet<&String> = prefs.hidden.iter().collect();
    let fields: Vec<&data::FieldRow> = schema
        .fields
        .iter()
        .filter(|f| !hidden.contains(&f.key))
        .collect();

    // Cột: id + các trường hiển thị theo đúng thứ tự. Tên trường do người dùng
    // đặt nên phải escape như dữ liệu, và header cũng có thể bị dùng để nhúng công thức.
    let mut lines: Vec<String> = vec![];
    let header: Vec<String> = std::iter::once(csv_escape("id"))
        .chain(
            fields
                .iter()
                .map(|f| csv_escape(&crate::security::csv_safe(&f.name))),
        )
        .collect();
    lines.push(header.join(","));

    let mut cursor = None;
    let mut total = 0usize;
    let mut user_ids: Vec<String> = vec![];
    loop {
        let params = ListParams {
            sorts: effective_sorts(&cfg),
            limit: 500,
            cursor: cursor.clone(),
            trashed: false,
            search: None,
            filters: cfg.filters.clone(),
        };
        let (records, next) = data::list_records(&state.pool, &schema, &params).await?;
        let page_len = records.len();
        for r in &records {
            for f in &fields {
                if matches!(f.field_type.as_str(), "user" | "created_by" | "modified_by") {
                    if let Some(Value::String(id)) = r.data.get(&f.key) {
                        user_ids.push(id.clone());
                    }
                }
            }
        }
        let names = user_names_for(&state.pool, &user_ids).await?;
        user_ids.clear();
        let file_map =
            attachment_files(&state.pool, &schema, &records.iter().collect::<Vec<_>>()).await?;
        let file_names: HashMap<String, String> = file_map
            .iter()
            .map(|(id, f)| (id.clone(), f.name.clone()))
            .collect();
        for r in &records {
            let mut cells = vec![csv_escape(&r.id.to_string())];
            for f in &fields {
                let text = display_value(&f.field_type, r.data.get(&f.key), &names, &file_names)
                    .unwrap_or_default();
                cells.push(csv_escape(&crate::security::csv_safe(&text)));
            }
            lines.push(cells.join(","));
        }
        // V2-66: kiểm trần TRƯỚC khi cộng — trước đây page 500 + total 9.99k
        // vẫn cộng trọn page, vượt CSV_MAX tới 499 dòng.
        if total + page_len > CSV_MAX {
            break;
        }
        total += page_len;
        cursor = next;
        if cursor.is_none() {
            break;
        }
    }

    // BOM để Excel đọc đúng UTF-8.
    let mut body = String::from("\u{feff}");
    body.push_str(&lines.join("\r\n"));
    let safe_name = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
            .collect()
    };
    let filename = format!(
        "{}-{}.csv",
        safe_name(&schema.table.name),
        safe_name(&view.name)
    );
    let encoded = url_encode(&filename);
    let mut res = axum::response::Response::new(axum::body::Body::from(body));
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    if let Ok(v) = axum::http::HeaderValue::from_str(&format!(
        "attachment; filename=\"{filename}\"; filename*=UTF-8''{encoded}"
    )) {
        res.headers_mut().insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(res)
}

// ---------- link chia sẻ chỉ đọc ----------

/// Trường của biểu mẫu công khai: bỏ attachment và user — hai loại này cần
/// tài khoản (chọn tệp trong kho, chọn người dùng) và đưa user vào thì trang
/// công khai lộ toàn bộ id + username của hệ thống. `form` có giá trị khi vẽ
/// lại sau lỗi để giữ gì người khách đã nhập.
fn public_form_fields(
    schema: &TableSchema,
    cfg: &ViewConfig,
    form: Option<&HashMap<String, String>>,
) -> Vec<PanelField> {
    cfg.form_fields
        .iter()
        .filter_map(|key| schema.field(key))
        .filter(|f| !matches!(f.field_type.as_str(), "attachment" | "user"))
        .map(|f| {
            panel_field_for(
                f,
                &form
                    .map(|m| m.get(&f.key).cloned().unwrap_or_default())
                    .unwrap_or_default(),
                &[],
                vec![],
                vec![],
            )
        })
        .collect()
}

pub async fn share_page(
    State(state): State<AppState>,
    Path(token): Path<String>,
    Query(q): Query<ViewPageQuery>,
) -> Result<Response, AppError> {
    let Some(view) = views::resolve_share(&state.pool, &token).await? else {
        // Token sai hoặc chia sẻ đã bị tắt: không tiết lộ gì thêm.
        return Ok(not_found_page());
    };
    // Form view chia sẻ = chính biểu mẫu công khai (nếu bật công khai).
    if view.view_type == "form" {
        let Some(schema) = state.meta.schema(&state.pool, view.table_id).await? else {
            return Ok(not_found_page());
        };
        let cfg = ViewConfig::parse(&view.config).unwrap_or_default();
        if !cfg.form_public {
            return Ok(not_found_page());
        }
        // Khách vãng lai không được thấy danh sách người dùng: trường user và
        // attachment (cần tài khoản) không đưa vào biểu mẫu công khai.
        return Ok(HtmlTemplate(PublicFormTemplate {
            token,
            title: cfg
                .form_title
                .clone()
                .unwrap_or_else(|| schema.table.name.clone()),
            description: cfg.form_description.clone().unwrap_or_default(),
            table_name: schema.table.name.clone(),
            fields: public_form_fields(&schema, &cfg, None),
            error: String::new(),
            t0: chrono::Utc::now().timestamp().to_string(),
        })
        .into_response());
    }
    let ctx = build_view_ctx(&state, None, &view, &q, None, String::new()).await?;
    Ok(HtmlTemplate(SharePageTemplate { v: ctx }).into_response())
}

/// Ghi qua biểu mẫu công khai: honeypot + bẫy thời gian + rate limit theo IP.
pub async fn share_form_submit(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Path(token): Path<String>,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    let ip = authz::client_ip_of(&headers, Some(addr.ip())).unwrap_or_default();
    let bad = |msg: &str| -> Response {
        HtmlTemplate(crate::templates::PublicFormErrorTemplate {
            message: msg.to_owned(),
            token: token.clone(),
        })
        .into_response()
    };
    let Some(view) = views::resolve_share(&state.pool, &token).await? else {
        return Ok(not_found_page());
    };
    if view.view_type != "form" {
        return Ok(not_found_page());
    }
    let Some(schema) = state.meta.schema(&state.pool, view.table_id).await? else {
        return Ok(not_found_page());
    };
    let cfg = ViewConfig::parse(&view.config).unwrap_or_default();
    if !cfg.form_public {
        return Ok(not_found_page());
    }
    let rebuild = |error: String| -> PublicFormTemplate {
        PublicFormTemplate {
            token: token.clone(),
            title: cfg
                .form_title
                .clone()
                .unwrap_or_else(|| schema.table.name.clone()),
            description: cfg.form_description.clone().unwrap_or_default(),
            table_name: schema.table.name.clone(),
            fields: public_form_fields(&schema, &cfg, Some(&form)),
            error,
            t0: chrono::Utc::now().timestamp().to_string(),
        }
    };
    if !state.rate_limiter.check(
        &crate::ratelimit::action_key(
            crate::authz::client_ip_of(&headers, Some(addr.ip()))
                .and_then(|s| s.parse::<std::net::IpAddr>().ok())
                .unwrap_or(addr.ip()),
            "public_form",
        ),
        FORM_SUBMIT_ATTEMPTS,
        FORM_WINDOW,
    ) {
        audit(
            &state.pool,
            None,
            "share.submitted",
            "",
            json!({ "view_id": view.id, "blocked": "rate_limited" }),
            Some(ip.as_str()),
        )
        .await?;
        let mut res = bad("Bạn gửi quá nhanh. Hãy đợi vài phút rồi thử lại.");
        *res.status_mut() = StatusCode::TOO_MANY_REQUESTS;
        return Ok(res);
    }
    // Honeypot: robot thường điền mọi ô trống — trả về trang thành công giả.
    if form
        .get("website")
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
    {
        audit(
            &state.pool,
            None,
            "share.spam",
            "",
            json!({ "view_id": view.id, "blocked": "honeypot" }),
            Some(ip.as_str()),
        )
        .await?;
        return Ok(HtmlTemplate(PublicFormDoneTemplate {
            title: rebuild(String::new()).title,
        })
        .into_response());
    }
    // Bẫy thời gian: người thật cần vài giây để điền form.
    // PH4-1: t0=0 khi bot bỏ trống → `t0 > 0` sai → bẫy tắt hẳn. Thiếu
    // t0 / parse lỗi / mốc vô lý đều coi là bot, chặn như gửi quá nhanh.
    let t0 = form
        .get("t0")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let elapsed = chrono::Utc::now().timestamp() - t0;
    if t0 <= 0 || !(2..=86_400).contains(&elapsed) {
        let mut res = bad("Biểu mẫu gửi quá nhanh hoặc đã quá hạn. Hãy mở lại trang rồi điền lại.");
        *res.status_mut() = StatusCode::TOO_MANY_REQUESTS;
        return Ok(res);
    }
    // Chỉ nhận các trường của form theo cấu hình; trường user / attachment gửi
    // kèm (duyệt form) bị bỏ — khách không được gán người dùng hay tệp.
    let mut form_map = form.clone();
    form_map.retain(|k, _| {
        cfg.form_fields.iter().any(|f| f == k)
            && !schema
                .field(k)
                .is_some_and(|f| matches!(f.field_type.as_str(), "attachment" | "user"))
    });
    let data_value = match collect_panel_data(&multi_form(&form_map), &schema) {
        Ok(v) => v,
        Err(e) => {
            let mut res = HtmlTemplate(rebuild(e)).into_response();
            *res.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
            return Ok(res);
        }
    };
    match data::insert_record(&state.pool, &schema, Uuid::nil(), &data_value).await {
        Ok(r) => {
            audit(
                &state.pool,
                None,
                "share.submitted",
                &r.label.to_string(),
                json!({ "view_id": view.id, "record_id": r.id, "table_id": view.table_id }),
                Some(ip.as_str()),
            )
            .await?;
            Ok(HtmlTemplate(PublicFormDoneTemplate {
                title: rebuild(String::new()).title,
            })
            .into_response())
        }
        Err(e) => {
            let mut res = HtmlTemplate(rebuild(format!("{:#}", e.0))).into_response();
            *res.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
            Ok(res)
        }
    }
}

// ---------- G7: cộng tác thời gian thực ----------

/// Kênh SSE của một view: presence (ai đang xem, ai đang sửa) và thay đổi
/// bản ghi / cấu trúc bảng. Mỗi kết nối là một peer trong hub — đóng tab
/// là rời view, presence tự cập nhật qua vòng quét của hub.
pub async fn view_events(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(view_id): Path<Uuid>,
) -> Result<Response, AppError> {
    let Some(view) = views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found_page());
    };
    // Scoping theo base (audit 3-M7): view nằm trong bảng của base nào thì
    // người dùng phải là chủ base / admin / được gắn vai ở base đó. Không
    // công khai sự kiện realtime cho người ngoài base.
    if !view_base_gate(&state, &current, &view).await? {
        return Ok(not_found_page());
    }
    let Some((_conn, rx)) = state.hub.join(
        view.id,
        view.table_id,
        current.user.id,
        &current.user.username,
        &current.user.display_name,
    ) else {
        return Ok((
            StatusCode::TOO_MANY_REQUESTS,
            "phòng đang quá đông, thử lại sau",
        )
            .into_response());
    };
    // Receiver → stream sự kiện SSE; client đứt kết nối thì body bị thả,
    // kênh đóng và vòng quét của hub tự gỡ peer.
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|ev| {
            let sse = Event::default().event(ev.name).data(ev.data);
            (Ok::<_, std::convert::Infallible>(sse), rx)
        })
    });
    let mut res = Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(std::time::Duration::from_secs(5))
                .text("ping"),
        )
        .into_response();
    // SSE mang presence theo phiên — không cho middleware/proxy cache.
    res.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(res)
}

#[derive(Deserialize)]
pub struct PresenceForm {
    /// id kết nối SSE nhận từ sự kiện hello.
    pub conn: Option<u64>,
    /// Bản ghi đang sửa (panel / ô); rỗng = ngừng sửa.
    pub record: Option<String>,
}

/// Khóa mềm bản ghi (G7): đánh dấu mình đang sửa một bản ghi để người cùng
/// view thấy cảnh báo. Chỉ là tín hiệu hiển thị — không chặn ai ghi.
pub async fn presence_edit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(view_id): Path<Uuid>,
    axum::Form(form): axum::Form<PresenceForm>,
) -> Response {
    // Presence chỉ là tín hiệu hiển thị nhưng vẫn gắn view private — người
    // ngoài base không được đánh dấu mình đang sửa bản ghi của base đó.
    let Ok(Some(view)) = views::load_view(&state.pool, view_id).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if view_base_gate(&state, &current, &view)
        .await
        .unwrap_or(false)
    {
        if let Some(conn) = form.conn {
            state
                .hub
                .set_editing(view_id, conn, current.user.id, record_of(&form));
        }
    }
    StatusCode::NO_CONTENT.into_response()
}

fn record_of(form: &PresenceForm) -> Option<Uuid> {
    form.record.as_deref().and_then(|s| {
        if s.is_empty() {
            None
        } else {
            Uuid::parse_str(s).ok()
        }
    })
}

#[derive(Deserialize)]
pub struct RowQuery {
    pub record_id: Uuid,
    pub trash: Option<String>,
}

/// Một dòng grid (fragment `<tr>`) cho realtime: client đổi đúng dòng đang
/// thấy. Bản ghi không khớp view (bị lọc ra / khác thùng rác) trả 204 rỗng —
/// client không thêm bớt gì cả.
pub async fn row_fragment(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(view_id): Path<Uuid>,
    Query(q): Query<RowQuery>,
) -> Result<Response, AppError> {
    let Some(view) = views::load_view(&state.pool, view_id).await? else {
        return Ok(not_found_page());
    };
    if !view_base_gate(&state, &current, &view).await? {
        return Ok(not_found_page());
    }
    let Some(schema) = state.meta.schema(&state.pool, view.table_id).await? else {
        return Ok(not_found_page());
    };
    let trashed = q.trash.as_deref() == Some("1");
    let cfg = ViewConfig::parse(&view.config).unwrap_or_default();
    let Some(r) =
        data::record_in_view(&state.pool, &schema, &cfg.filters, trashed, q.record_id).await?
    else {
        return Ok(StatusCode::NO_CONTENT.into_response());
    };
    let prefs = views::get_view_prefs(&state.pool, current.user.id, view.id).await?;
    let can_edit = current.can(authz::RECORD_EDIT);
    let fields = visible_fields(&schema, &prefs);
    let row = grid_row_ctx(&state, &schema, &fields, &r, can_edit).await?;
    let frag = crate::templates::GridFrag {
        csrf: current.user.csrf_secret.clone(),
        g: GridCtx {
            col_span: fields.len() + usize::from(can_edit) + usize::from(can_edit && !trashed),
            fields,
            rows: vec![row],
            row_height: if prefs.row_height.is_empty() {
                "normal".into()
            } else {
                prefs.row_height.clone()
            },
            next_cursor: None,
            last_group: None,
        },
        view_id: view.id.to_string(),
        load_more: false,
        can_edit,
        trashed,
        read_only: !can_edit,
    };
    let html = GridRowsTemplate {
        v: crate::templates::GridRowsView { grid_frag: frag },
    }
    .render()
    .map_err(|e| AppError(anyhow::anyhow!("lỗi render dòng realtime: {e}")))?;
    Ok(([(header::CONTENT_TYPE, "text/html; charset=utf-8")], html).into_response())
}
