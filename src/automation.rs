//! G17 — tự động hoá: rule theo sự kiện (bản ghi / tệp / mention trong chat),
//! điều kiện dựng lại bằng đúng bộ lọc dạng xem của G4, hành động chạy trên
//! worker nền với lịch retry như webhook G8.
//!
//! Chống chạy loạn: hành động ghi dữ liệu (update_field / create_record) sinh
//! sự kiện mới ở độ sâu +1 (task-local CHAIN_DEPTH); tới trần MAX_CHAIN_DEPTH
//! thì lần chạy kế bị đánh dấu skipped — hai rule móc nhau cũng chỉ đụng trần
//! này. Mỗi lần chạy có một hàng trong automation_runs; rule chết liên tiếp
//! tự tắt và chủ sở hữu nhận thông báo.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Redirect, Response};
use axum::routing::{delete, get, post};
use axum::Router;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::audit;
use crate::authz::CurrentUser;
use crate::data::{self, FilterCond, TableSchema};
use crate::error::AppError;
use crate::state::AppState;
use crate::templates::{
    AutomationTemplate, HtmlTemplate, RuleActionRowView, RuleCondRowView, RuleFormView,
    RuleRunView, RuleView, UserView,
};

/// Sự kiện rule hiện hỗ trợ: bốn mốc bản ghi, tệp tải lên, mention trong chat.
pub const EVENTS: &[&str] = &[
    "record.created",
    "record.updated",
    "record.trashed",
    "record.restored",
    "file.uploaded",
    "chat.mention",
];

/// Nhãn tiếng Việt hiển thị trên giao diện và nhật ký.
pub fn event_label(e: &str) -> &'static str {
    match e {
        "record.created" => "Bản ghi được tạo",
        "record.updated" => "Bản ghi được sửa",
        "record.trashed" => "Bản ghi vào thùng rác",
        "record.restored" => "Bản ghi được khôi phục",
        "file.uploaded" => "Tệp được tải lên",
        "chat.mention" => "Mention trong chat",
        _ => "Sự kiện",
    }
}

/// Lịch retry sau mỗi lần chạy thất bại; hết mảng thì coi như chết.
const RETRY_SCHEDULE_SECS: &[i64] = &[15, 60, 300, 900, 3600];
/// Số lần chạy chết liền nhau trước khi rule tự tắt.
const DISABLE_AFTER_DEAD: i32 = 5;
/// Số lần chạy mỗi vòng quét của worker — cùng cơ chế giới hạn tần suất của
/// webhook G8: chừng này thao tác mỗi 10 giây, thừa thì vòng sau tự đến.
const RUN_BATCH: i64 = 20;
/// Trần độ sâu chuỗi rule → rule → rule; từ mức này trở đi chỉ ghi skipped.
pub const MAX_CHAIN_DEPTH: i32 = 3;
/// Số run đang chờ tối đa của một rule — chống lũ lụt khi sự kiện dồn dập.
const MAX_PENDING_PER_RULE: i64 = 500;
/// Số điều kiện lọc tối đa cho một rule (như dạng xem G4).
const MAX_CONDITIONS: usize = 10;
/// Số hành động tối đa cho một rule.
const MAX_ACTIONS: usize = 5;

// ---------- độ sâu chuỗi rule ----------

// Độ sâu chuỗi của ngữ cảnh hiện tại: hành động ghi dữ liệu của một lần
// chạy được bọc trong scope depth+1 nên sự kiện nó sinh ra enqueue ở đúng
// độ sâu kế tiếp. Ngoài worker, mặc định 0 (sự kiện do người dùng gây ra).
tokio::task_local! {
    static CHAIN_DEPTH: i32;
}

/// Độ sâu chuỗi hiệu dụng của task hiện tại (0 khi không nằm trong scope).
fn current_depth() -> i32 {
    CHAIN_DEPTH.try_with(|d| *d).unwrap_or(0)
}

// ---------- mô hình hành động ----------

/// Một hành động của rule, parse từ JSON cấu hình.
#[derive(Debug, Clone)]
pub struct RuleAction {
    /// notify | email | webhook | update_field | create_record
    pub kind: String,
    /// notify: danh sách id người nhận thông báo trong app.
    pub user_ids: Vec<Uuid>,
    /// notify / email: nội dung gửi.
    pub message: String,
    /// email: danh sách địa chỉ (chuỗi gốc, phân tách dấu phẩy).
    pub to: String,
    /// email: chủ đề.
    pub subject: String,
    /// webhook: URL đích.
    pub url: String,
    /// update_field: trường cần đổi trên bản ghi nguồn.
    pub field: String,
    /// update_field: giá trị mới (đã đúng kiểu JSON của trường).
    pub value: Value,
    /// create_record: bảng đích.
    pub table_id: Option<Uuid>,
    /// create_record: dữ liệu bản ghi mới (đã qua validate_write).
    pub record_data: Map<String, Value>,
}

// Serialize thủ công: chỉ xuất các trường theo loại hành động để JSON gọn.
impl serde::Serialize for RuleAction {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = Map::new();
        m.insert("type".into(), Value::String(self.kind.clone()));
        match self.kind.as_str() {
            "notify" => {
                m.insert(
                    "user_ids".into(),
                    Value::Array(self.user_ids.iter().map(|u| json!(u)).collect()),
                );
                m.insert("message".into(), Value::String(self.message.clone()));
            }
            "email" => {
                m.insert("to".into(), Value::String(self.to.clone()));
                m.insert("subject".into(), Value::String(self.subject.clone()));
                m.insert("message".into(), Value::String(self.message.clone()));
            }
            "webhook" => {
                m.insert("url".into(), Value::String(self.url.clone()));
            }
            "update_field" => {
                m.insert("field".into(), Value::String(self.field.clone()));
                m.insert("value".into(), self.value.clone());
            }
            "create_record" => {
                m.insert("table_id".into(), json!(self.table_id));
                m.insert("data".into(), Value::Object(self.record_data.clone()));
            }
            _ => {}
        }
        Value::Object(m).serialize(s)
    }
}

impl RuleAction {
    /// Parse + kiểm tra một hành động thô từ JSON/API. `schema` là schema của
    /// bảng nguồn (cho update_field); None khi sự kiện không gắn bảng.
    fn parse(raw: &Value, event: &str, schema: Option<&TableSchema>) -> Result<Self, String> {
        let kind = raw
            .get("type")
            .and_then(Value::as_str)
            .ok_or("hành động thiếu `type`")?
            .to_owned();
        let record_event = event.starts_with("record.");
        Ok(match kind.as_str() {
            "notify" => {
                let ids: Vec<Uuid> = raw
                    .get("user_ids")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().and_then(|s| Uuid::parse_str(s).ok()))
                            .collect()
                    })
                    .unwrap_or_default();
                if ids.is_empty() || ids.len() > 20 {
                    return Err("hành động thông báo cần 1–20 người nhận".into());
                }
                Self {
                    kind,
                    user_ids: ids,
                    message: text_of(raw, "message", 500)?,
                    to: String::new(),
                    subject: String::new(),
                    url: String::new(),
                    field: String::new(),
                    value: Value::Null,
                    table_id: None,
                    record_data: Map::new(),
                }
            }
            "email" => {
                let to = text_of(raw, "to", 500)?;
                // Chặn CR/LF từ đầu vào: địa chỉ nhúng xuống dòng sẽ chèn lệnh
                // SMTP ở phiên gửi thư (dash_worker đã lọc lần nữa — hai lớp).
                let bad = to
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .find(|s| {
                        !s.contains('@') || s.len() > 254 || s.contains('\r') || s.contains('\n')
                    });
                if bad.is_some() || to.trim().is_empty() {
                    return Err("địa chỉ email không hợp lệ".into());
                }
                let subject = text_of(raw, "subject", 120)?;
                if subject.contains('\r') || subject.contains('\n') {
                    return Err("tiêu đề thư không chứa được ký tự xuống dòng".into());
                }
                Self {
                    kind,
                    user_ids: vec![],
                    message: text_of(raw, "message", 2000)?,
                    to,
                    subject,
                    url: String::new(),
                    field: String::new(),
                    value: Value::Null,
                    table_id: None,
                    record_data: Map::new(),
                }
            }
            "webhook" => {
                let url = text_of(raw, "url", 500)?;
                if !(url.starts_with("http://") || url.starts_with("https://")) {
                    return Err("URL webhook cần bắt đầu bằng http:// hoặc https://".into());
                }
                crate::api::guard_outbound_url(&url)?;
                Self {
                    kind,
                    user_ids: vec![],
                    message: String::new(),
                    to: String::new(),
                    subject: String::new(),
                    url,
                    field: String::new(),
                    value: Value::Null,
                    table_id: None,
                    record_data: Map::new(),
                }
            }
            "update_field" => {
                if !record_event {
                    return Err("cập nhật trường chỉ dùng cho sự kiện bản ghi".into());
                }
                let schema = schema.ok_or("sự kiện bản ghi cần bảng cụ thể")?;
                let field = text_of(raw, "field", 100)?;
                schema
                    .field(&field)
                    .ok_or_else(|| format!("trường {field} không tồn tại trong bảng"))?;
                let value = raw.get("value").cloned().unwrap_or(Value::Null);
                // Kiểm tra giá trị đúng kiểu: ghép {field: value} rồi validate
                // một phần như một bản vá bản ghi thật.
                let mut patch = Map::new();
                patch.insert(field.clone(), value.clone());
                data::validate_patch(schema, &Value::Object(patch))
                    .map_err(|e| format!("giá trị cập nhật không hợp lệ: {e:#}"))?;
                Self {
                    kind,
                    user_ids: vec![],
                    message: String::new(),
                    to: String::new(),
                    subject: String::new(),
                    url: String::new(),
                    field,
                    value,
                    table_id: None,
                    record_data: Map::new(),
                }
            }
            "create_record" => {
                let tid = raw
                    .get("table_id")
                    .and_then(Value::as_str)
                    .and_then(|s| Uuid::parse_str(s).ok())
                    .ok_or("hành động tạo bản ghi cần table_id")?;
                Self {
                    kind,
                    user_ids: vec![],
                    message: String::new(),
                    to: String::new(),
                    subject: String::new(),
                    url: String::new(),
                    field: String::new(),
                    value: Value::Null,
                    table_id: Some(tid),
                    record_data: Map::new(),
                }
            }
            other => return Err(format!("loại hành động không hỗ trợ: {other}")),
        })
    }
}

/// Chuỗi tương ứng cho một khoá; rỗng → lỗi. Giới hạn max ký tự.
fn text_of(raw: &Value, key: &str, max: usize) -> Result<String, String> {
    let s = raw
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    if s.is_empty() {
        return Err(format!("hành động thiếu nội dung `{key}`"));
    }
    if s.chars().count() > max {
        return Err(format!("`{key}` tối đa {max} ký tự"));
    }
    Ok(s)
}

/// Một rule đọc từ DB.
#[derive(sqlx::FromRow)]
pub struct RuleRow {
    pub id: Uuid,
    pub user_id: Uuid,
    pub name: String,
    pub table_id: Option<Uuid>,
    pub trigger_event: String,
    pub conditions: Value,
    pub actions: Value,
    pub is_active: bool,
    pub consecutive_failures: i32,
    pub run_count: i64,
    pub last_run_at: Option<chrono::DateTime<chrono::Utc>>,
    pub disabled_at: Option<chrono::DateTime<chrono::Utc>>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

impl RuleRow {
    pub fn conditions(&self) -> Vec<FilterCond> {
        serde_json::from_value(self.conditions.clone()).unwrap_or_default()
    }
    /// Hành động đã lưu (đã kiểm tra lúc tạo): parse mềm, thiếu gì bỏ qua.
    pub fn actions(&self) -> Vec<RuleAction> {
        self.actions
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|r| RuleAction::from_stored(r, &self.trigger_event))
                    .collect()
            })
            .unwrap_or_default()
    }
}

impl RuleAction {
    /// Khôi phục hành động từ JSON đã lưu (không kiểm tra lại — dữ liệu này
    /// đã qua create_rule lúc tạo; schema bảng có thể đã đổi, lỗi sẽ hiện ra
    /// ở lần chạy và đi theo cơ chế retry).
    fn from_stored(raw: &Value, event: &str) -> Option<RuleAction> {
        let kind = raw.get("type")?.as_str()?.to_owned();
        let str_of = |k: &str| {
            raw.get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        match kind.as_str() {
            "notify" => {
                let ids = raw
                    .get("user_ids")?
                    .as_array()?
                    .iter()
                    .filter_map(|v| v.as_str().and_then(|s| Uuid::parse_str(s).ok()))
                    .collect::<Vec<_>>();
                (!ids.is_empty()).then_some(Self {
                    kind,
                    user_ids: ids,
                    message: str_of("message"),
                    to: String::new(),
                    subject: String::new(),
                    url: String::new(),
                    field: String::new(),
                    value: Value::Null,
                    table_id: None,
                    record_data: Map::new(),
                })
            }
            "email" => Some(Self {
                kind,
                user_ids: vec![],
                message: str_of("message"),
                to: str_of("to"),
                subject: str_of("subject"),
                url: String::new(),
                field: String::new(),
                value: Value::Null,
                table_id: None,
                record_data: Map::new(),
            })
            .filter(|a| !a.to.is_empty() && !a.message.is_empty()),
            "webhook" => Some(Self {
                kind,
                user_ids: vec![],
                message: String::new(),
                to: String::new(),
                subject: String::new(),
                url: str_of("url"),
                field: String::new(),
                value: Value::Null,
                table_id: None,
                record_data: Map::new(),
            })
            .filter(|a| !a.url.is_empty()),
            "update_field" => {
                if !event.starts_with("record.") {
                    return None;
                }
                Some(Self {
                    kind,
                    user_ids: vec![],
                    message: String::new(),
                    to: String::new(),
                    subject: String::new(),
                    url: String::new(),
                    field: str_of("field"),
                    value: raw.get("value").cloned().unwrap_or(Value::Null),
                    table_id: None,
                    record_data: Map::new(),
                })
                .filter(|a| !a.field.is_empty())
            }
            "create_record" => {
                let tid = raw
                    .get("table_id")
                    .and_then(Value::as_str)
                    .and_then(|s| Uuid::parse_str(s).ok());
                let data = raw.get("data").and_then(Value::as_object).cloned()?;
                tid.map(|t| Self {
                    kind,
                    user_ids: vec![],
                    message: String::new(),
                    to: String::new(),
                    subject: String::new(),
                    url: String::new(),
                    field: String::new(),
                    value: Value::Null,
                    table_id: Some(t),
                    record_data: data,
                })
            }
            _ => None,
        }
    }
}

// ---------- tạo / xoá rule ----------

/// Tạo rule sau khi kiểm tra toàn bộ cấu hình. `actor` là người tạo; ai có
/// quyền sửa bản ghi mới được tạo rule có hành động ghi dữ liệu.
pub async fn create_rule(
    state: &AppState,
    actor: Uuid,
    name: &str,
    event: &str,
    table_id: Option<Uuid>,
    conditions: &[FilterCond],
    actions: &[Value],
) -> Result<RuleRow, String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 60 {
        return Err("tên rule cần 1–60 ký tự".into());
    }
    if !EVENTS.contains(&event) {
        return Err(format!("sự kiện {event} không hỗ trợ"));
    }
    let record_event = event.starts_with("record.");
    if record_event != table_id.is_some() {
        return Err(if record_event {
            "sự kiện bản ghi cần chọn bảng cụ thể".into()
        } else {
            "sự kiện tệp / mention áp dụng cho toàn hệ thống, không chọn bảng".into()
        });
    }
    // Schema bảng nguồn: điều kiện + update_field gắn với nó (Arc từ cache G10).
    let schema = match table_id {
        Some(t) => {
            // Người tạo rule phải thuộc base của bảng nguồn — không thì rule
            // đọc payload mọi bản ghi của bảng private mỗi khi nó thay đổi
            // (audit 1.1c).
            let base: Option<Uuid> =
                sqlx::query_scalar("select base_id from db_tables where id = $1")
                    .bind(t)
                    .fetch_optional(&state.pool)
                    .await
                    .map_err(|e| format!("không tra được bảng: {e:#}"))?
                    .flatten();
            let Some(base_id) = base else {
                return Err("bảng không tồn tại".into());
            };
            let allowed: bool = sqlx::query_scalar(
                "select exists (
                    select 1 from bases b
                    where b.id = $2 and (
                        b.owner_id = $1
                        or exists (select 1 from user_roles ur
                                   where ur.user_id = $1 and ur.base_id = b.id)
                        or exists (select 1 from role_permissions rp
                                   join user_roles ur2 on ur2.role_id = rp.role_id
                                   join permissions p on p.id = rp.permission_id
                                   where ur2.user_id = $1 and ur2.base_id is null
                                     and p.key = 'base.admin')
                    )
                )",
            )
            .bind(actor)
            .bind(base_id)
            .fetch_one(&state.pool)
            .await
            .map_err(|e| format!("không kiểm tra được quyền base: {e:#}"))?;
            if !allowed {
                return Err("bảng không thuộc base bạn có quyền".into());
            }
            let s = state
                .meta
                .schema(&state.pool, t)
                .await
                .map_err(|e| format!("không đọc được bảng: {e:#}"))?
                .ok_or("bảng không tồn tại")?;
            // Bảng trong base E2EE: server chỉ thấy ciphertext — điều kiện và
            // hành động ghi dữ liệu đều vô nghĩa, từ chối thẳng.
            if crate::e2ee::space_of(&state.pool, "base", s.table.base_id)
                .await
                .map_err(|e| format!("không kiểm tra được E2EE: {e:#}"))?
                .is_some()
            {
                return Err("bảng thuộc base riêng tư (E2EE) — rule không đọc được dữ liệu".into());
            }
            Some(s)
        }
        None => None,
    };
    if conditions.len() > MAX_CONDITIONS {
        return Err(format!("tối đa {MAX_CONDITIONS} điều kiện lọc"));
    }
    for c in conditions {
        let s = schema
            .as_deref()
            .ok_or("điều kiện lọc chỉ dùng cho sự kiện bản ghi")?;
        crate::views::validate_filter_cond(s, c)?;
    }
    if actions.is_empty() || actions.len() > MAX_ACTIONS {
        return Err(format!("rule cần 1–{MAX_ACTIONS} hành động"));
    }
    let mut parsed = Vec::new();
    for raw in actions {
        parsed.push(RuleAction::parse(raw, event, schema.as_deref())?);
    }
    // Hành động ghi dữ liệu yêu cầu quyền sửa bản ghi.
    if parsed
        .iter()
        .any(|a| a.kind == "update_field" || a.kind == "create_record")
    {
        // Kiểm tra ở tầng handler (có CurrentUser); ở đây chỉ kiểm dữ liệu:
        // bảng đích của create_record phải tồn tại và không thuộc base E2EE.
        for a in &parsed {
            if a.kind == "create_record" {
                let tid = a.table_id.expect("create_record luôn có table_id");
                let ts = state
                    .meta
                    .schema(&state.pool, tid)
                    .await
                    .map_err(|e| format!("không đọc được bảng đích: {e:#}"))?
                    .ok_or("bảng đích của hành động tạo bản ghi không tồn tại")?;
                // Bảng đích cũng phải là bảng người tạo có quyền ghi (1.1c).
                let dst_ok: bool = sqlx::query_scalar(
                    "select exists (
                        select 1 from bases b
                        where b.id = ts_base.base_id and (
                            b.owner_id = $1
                            or exists (select 1 from user_roles ur
                                       where ur.user_id = $1 and ur.base_id = b.id)
                            or exists (select 1 from role_permissions rp
                                       join user_roles ur2 on ur2.role_id = rp.role_id
                                       join permissions p on p.id = rp.permission_id
                                       where ur2.user_id = $1 and ur2.base_id is null
                                         and p.key = 'base.admin')
                        )
                    ) from (select base_id from db_tables where id = $2) ts_base",
                )
                .bind(actor)
                .bind(tid)
                .fetch_one(&state.pool)
                .await
                .map_err(|e| format!("không kiểm tra được bảng đích: {e:#}"))?;
                if !dst_ok {
                    return Err("bảng đích không thuộc base bạn có quyền".into());
                }
                if crate::e2ee::space_of(&state.pool, "base", ts.table.base_id)
                    .await
                    .map_err(|e| format!("không kiểm tra được E2EE: {e:#}"))?
                    .is_some()
                {
                    return Err(
                        "bảng đích thuộc base riêng tư (E2EE) — không tạo được bản ghi từ rule"
                            .into(),
                    );
                }
            }
        }
    }
    // Tên trùng: báo lỗi thân thiện thay vì để unique constraint nổ.
    let taken: bool = sqlx::query_scalar(
        "select exists(select 1 from automation_rules where user_id = $1 and name = $2)",
    )
    .bind(actor)
    .bind(name)
    .fetch_one(&state.pool)
    .await
    .map_err(|e| format!("không tra cứu được rule: {e}"))?;
    if taken {
        return Err(format!("bạn đã có rule tên {name}"));
    }
    let row = sqlx::query_as::<_, RuleRow>(
        "insert into automation_rules (user_id, name, table_id, trigger_event, conditions, actions)
         values ($1, $2, $3, $4, $5::jsonb, $6::jsonb)
         returning id, user_id, name, table_id, trigger_event, conditions, actions,
                   is_active, consecutive_failures, run_count, last_run_at, disabled_at, created_at",
    )
    .bind(actor)
    .bind(name)
    .bind(table_id)
    .bind(event)
    .bind(serde_json::to_value(conditions).unwrap_or(json!([])))
    .bind(serde_json::to_value(&parsed).unwrap_or(json!([])))
    .fetch_one(&state.pool)
    .await
    .map_err(|e| format!("không tạo được rule: {e}"))?;
    Ok(row)
}

pub async fn delete_rule(pool: &PgPool, owner: Uuid, id: Uuid) -> Result<bool, AppError> {
    let rows = sqlx::query("delete from automation_rules where id = $1 and user_id = $2")
        .bind(id)
        .bind(owner)
        .execute(pool)
        .await?;
    Ok(rows.rows_affected() > 0)
}

// ---------- xếp hàng ----------

/// Sự kiện bản ghi vừa xảy ra: xếp hàng cho mọi rule bật đúng sự kiện của
/// đúng bảng này. Bảng trong base E2EE bỏ qua (server chỉ thấy ciphertext).
pub async fn enqueue_record(
    state: &AppState,
    table_id: Uuid,
    event: &str,
    record_id: Uuid,
    payload: Value,
) {
    let base: Option<Uuid> = sqlx::query_scalar("select base_id from db_tables where id = $1")
        .bind(table_id)
        .fetch_optional(&state.pool)
        .await
        .ok()
        .flatten();
    let Some(base) = base else { return };
    if crate::e2ee::space_of(&state.pool, "base", base)
        .await
        .map(|s| s.is_some())
        .unwrap_or(true)
    {
        return; // base E2EE hoặc lỗi tra cứu: không kích hoạt rule.
    }
    enqueue_inner(state, event, Some(table_id), Some(record_id), payload, None).await;
}

/// Sự kiện tệp tải lên: chỉ rule của chính chủ tệp (như webhook G8).
pub async fn enqueue_for_owner(state: &AppState, owner: Uuid, payload: Value) {
    enqueue_inner(state, "file.uploaded", None, None, payload, Some(owner)).await;
}

/// Mention trong chat: payload chỉ mang room / tác giả / người được nhắc,
/// không có nội dung (phòng riêng tư là ciphertext — rule không nghe từ đó).
pub async fn enqueue_mention(state: &AppState, payload: Value) {
    if payload.get("e2ee").and_then(Value::as_bool) == Some(true) {
        return;
    }
    enqueue_inner(state, "chat.mention", None, None, payload, None).await;
}

/// Chèn hàng đợi chạy cho các rule khớp; bỏ qua khi đã tới trần độ sâu chuỗi
/// hoặc một rule đang ôm quá nhiều hàng chờ (chống lũ lụt).
async fn enqueue_inner(
    state: &AppState,
    event: &str,
    table_id: Option<Uuid>,
    record_id: Option<Uuid>,
    payload: Value,
    owner: Option<Uuid>,
) {
    let depth = current_depth();
    if depth > MAX_CHAIN_DEPTH {
        return;
    }
    let res: Result<(), sqlx::Error> = async {
        // Khóa rule theo thứ tự cố định. Câu lệnh sau lấy snapshot mới để
        // thấy các run đã commit trong lúc giao dịch này chờ khóa.
        let mut tx = state
            .pool
            .begin_with("begin isolation level read committed")
            .await?;
        let rule_ids: Vec<Uuid> = sqlx::query_scalar(
            "select id from automation_rules
             where is_active
               and trigger_event = $1
               and ($2::uuid is null or user_id = $2)
               and (table_id = $3 or ($3::uuid is null and table_id is null))
             order by id
             for no key update",
        )
        .bind(event)
        .bind(owner)
        .bind(table_id)
        .fetch_all(&mut *tx)
        .await?;

        if !rule_ids.is_empty() {
            sqlx::query(
                "insert into automation_runs (rule_id, event, table_id, record_id, payload, chain_depth)
                 select matched.id, $1, $2, $3, $4, $5
                 from unnest($6::uuid[]) as matched(id)
                 where (select count(*) from automation_runs
                        where rule_id = matched.id and status = 'pending') < $7",
            )
            .bind(event)
            .bind(table_id)
            .bind(record_id)
            .bind(&payload)
            .bind(depth)
            .bind(&rule_ids)
            .bind(MAX_PENDING_PER_RULE)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await
    }
    .await;
    if let Err(e) = res {
        tracing::warn!(%e, event, "xếp hàng rule lỗi");
    }
}

// ---------- worker ----------

/// Vòng quét worker: thực thi các lần chạy đến hạn, hẹn retry hoặc chết,
/// và tự tắt rule lỗi kéo dài.
pub async fn automation_loop(state: AppState) {
    // Không theo redirect: URL rule chỉ được guard lúc tạo, một redirect
    // (domain hết hạn bị mua lại) có thể kéo payload bản ghi đi chỗ khác.
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("không dựng được HTTP client cho rule");
    let mut since_sweep = chrono::Utc::now();
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        if let Err(e) = run_round(&state, &client).await {
            tracing::warn!(%e, "vòng chạy rule lỗi");
        }
        // Dọn định kỳ (mỗi giờ, audit 4-L5): bảng ghi chạy đã chốt quá 90
        // ngày, audit log quá 180 ngày, thông báo đã đọc quá 30 ngày — không
        // để ba bảng này lớn vô hạn theo thời gian vận hành.
        if chrono::Utc::now() - since_sweep >= chrono::Duration::hours(1) {
            since_sweep = chrono::Utc::now();
            if let Err(e) = retention_sweep(&state).await {
                tracing::warn!(%e, "vòng dọn dữ liệu cũ lỗi");
            }
        }
    }
}

/// Xoá bản ghi quá hạn giữ lại. Chạy trong nền, lỗi không chặn worker.
async fn retention_sweep(state: &AppState) -> sqlx::Result<()> {
    let runs: u64 = sqlx::query("delete from automation_runs where created_at < now() - interval '90 days' and status in ('done', 'skipped', 'dead')")
        .execute(&state.pool)
        .await?
        .rows_affected();
    let audit: u64 =
        sqlx::query("delete from audit_log where created_at < now() - interval '180 days'")
            .execute(&state.pool)
            .await?
            .rows_affected();
    let notif: u64 = sqlx::query(
        "delete from notifications where created_at < now() - interval '30 days' and read_at is not null",
    )
    .execute(&state.pool)
    .await?
    .rows_affected();
    // V2-21: ba bảng phình nhanh nhất hệ thống trước đây không có lệnh
    // DELETE nào — webhook_deliveries sinh hàng mỗi thay đổi bản ghi × mỗi
    // webhook; import/plugin Runs giữ lại trọn lịch sử chạy.
    let deliveries: u64 = sqlx::query(
        "delete from webhook_deliveries where created_at < now() - interval '30 days' and status in ('done', 'dead')",
    )
    .execute(&state.pool)
    .await?
    .rows_affected();
    let imports: u64 = sqlx::query(
        "delete from import_jobs where created_at < now() - interval '90 days' and status in ('done', 'failed')",
    )
    .execute(&state.pool)
    .await?
    .rows_affected();
    let plugin_runs: u64 = sqlx::query(
        "delete from plugin_runs where created_at < now() - interval '90 days' and status in ('done', 'failed', 'timeout')",
    )
    .execute(&state.pool)
    .await?
    .rows_affected();
    if runs + audit + notif + deliveries + imports + plugin_runs > 0 {
        tracing::info!(
            runs,
            audit,
            notif,
            deliveries,
            imports,
            plugin_runs,
            "dọn dữ liệu cũ: runs/audit/notifications/deliveries/imports/plugin_runs"
        );
    }
    Ok(())
}

#[derive(sqlx::FromRow)]
struct RunRow {
    id: Uuid,
    rule_id: Uuid,
    event: String,
    table_id: Option<Uuid>,
    record_id: Option<Uuid>,
    payload: Value,
    chain_depth: i32,
    attempts: i32,
    actions_done: Value,
}

async fn run_round(state: &AppState, client: &reqwest::Client) -> sqlx::Result<()> {
    let due: Vec<RunRow> = sqlx::query_as::<_, RunRow>(
        "select id, rule_id, event, table_id, record_id, payload, chain_depth, attempts, actions_done
         from automation_runs
         where status = 'pending' and next_attempt_at <= now()
         order by created_at
         limit $1",
    )
    .bind(RUN_BATCH)
    .fetch_all(&state.pool)
    .await?;

    // Mốc bắt đầu xử lý của cả lượt — cột started_at trước đây không bao giờ được ghi.
    if !due.is_empty() {
        let ids: Vec<Uuid> = due.iter().map(|r| r.id).collect();
        let _ = sqlx::query("update automation_runs set started_at = now() where id = any($1)")
            .bind(&ids)
            .execute(&state.pool)
            .await;
    }
    // Xử lý các run song song (audit 4-M3): một rule chậm (webhook treo,
    // SMTP lag) không được chặn toàn bộ automation của hệ thống. Mỗi run độc
    // lập về DB; task-local CHAIN_DEPTH được scope trong từng future nên
    // vẫn đúng ở chế độ song song.
    let futs: Vec<_> = due
        .into_iter()
        .map(|run| async move { process_run(state, client, run).await })
        .collect();
    futures_util::future::join_all(futs).await;
    Ok(())
}

/// Xử lý một run pending: nạp rule, kiểm tra điều kiện, thực thi hành động,
/// ghi kết quả / lên lịch retry.
async fn process_run(state: &AppState, client: &reqwest::Client, run: RunRow) -> sqlx::Result<()> {
    let rule: Option<RuleRow> = sqlx::query_as::<_, RuleRow>(
        "select id, user_id, name, table_id, trigger_event, conditions, actions,
                is_active, consecutive_failures, run_count, last_run_at, disabled_at, created_at
         from automation_rules where id = $1",
    )
    .bind(run.rule_id)
    .fetch_optional(&state.pool)
    .await?;
    let Some(rule) = rule else {
        mark_skipped(state, run.id, "rule đã bị xoá").await;
        return Ok(());
    };
    if !rule.is_active {
        mark_skipped(state, run.id, "rule đang tắt").await;
        return Ok(());
    }
    if run.chain_depth >= MAX_CHAIN_DEPTH {
        mark_skipped(state, run.id, "chạm trần độ sâu chuỗi rule").await;
        return Ok(());
    }
    // Điều kiện lọc: đúng bộ lọc của dạng xem G4, áp lên chính bản ghi
    // gây sự kiện bằng một truy vấn exists.
    let conds = rule.conditions();
    if !conds.is_empty() {
        match conditions_match(state, run.table_id, run.record_id, &conds).await {
            Ok(true) => {}
            Ok(false) => {
                mark_skipped(state, run.id, "bản ghi không khớp điều kiện").await;
                return Ok(());
            }
            Err(e) => {
                schedule_failure(state, &rule, &run, &e).await?;
                return Ok(());
            }
        }
    }
    // Thực thi hành động trong scope depth+1: sự kiện sinh ra từ hành
    // động sẽ enqueue ở độ sâu kế tiếp.
    let actions = rule.actions();
    let done: Vec<usize> = run
        .actions_done
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_u64().map(|n| n as usize))
                .collect()
        })
        .unwrap_or_default();
    let result = CHAIN_DEPTH
        .scope(run.chain_depth + 1, async {
            execute_actions(state, &rule, &run, &actions, &done, client).await
        })
        .await;
    match result {
        Ok(done) => {
            let _ = sqlx::query(
                "update automation_runs
                 set status = 'done', attempts = attempts + 1, finished_at = now(),
                     actions_done = $2::jsonb
                 where id = $1",
            )
            .bind(run.id)
            .bind(json!(done))
            .execute(&state.pool)
            .await;
            let _ = sqlx::query(
                "update automation_rules
                 set consecutive_failures = 0, run_count = run_count + 1, last_run_at = now()
                 where id = $1",
            )
            .bind(rule.id)
            .execute(&state.pool)
            .await;
        }
        Err(e) => {
            schedule_failure(state, &rule, &run, &e).await?;
        }
    }
    Ok(())
}

/// Điều kiện lọc của rule có khớp bản ghi nguồn không: dựng WHERE bằng đúng
/// `filter_where` của G4 rồi exists trên id bản ghi.
async fn conditions_match(
    state: &AppState,
    table_id: Option<Uuid>,
    record_id: Option<Uuid>,
    conds: &[FilterCond],
) -> Result<bool, String> {
    let (Some(table_id), Some(record_id)) = (table_id, record_id) else {
        return Err("lần chạy thiếu bảng / bản ghi để đánh giá điều kiện".into());
    };
    let schema = state
        .meta
        .schema(&state.pool, table_id)
        .await
        .map_err(|e| format!("không nạp được schema bảng: {e:#}"))?
        .ok_or("bảng không tồn tại")?;
    let (cond_sql, binds) = data::filter_where(&schema, conds)
        .map_err(|e| format!("điều kiện lọc không hợp lệ: {e}"))?;
    let where_sql = if cond_sql.is_empty() {
        format!("id = ${}", binds.len() + 1)
    } else {
        format!("({cond_sql}) and id = ${}", binds.len() + 1)
    };
    let sql = format!(
        "select exists(select 1 from {} where {where_sql})",
        schema.table.physical_name
    );
    let mut q = sqlx::query_scalar::<_, bool>(sqlx::AssertSqlSafe(sql));
    for b in &binds {
        // Cùng cách bind như list_records (bind_col nhận Query thường, còn
        // đây là QueryScalar): Value::String → TEXT — bind Value thẳng
        // sẽ thành jsonb và vấp `text = jsonb` trên cột text.
        q = match b {
            Value::Null => q.bind(Option::<String>::None),
            Value::String(v) => q.bind(v.clone()),
            Value::Number(n) => match n.as_i64() {
                Some(i) => q.bind(i),
                None => q.bind(n.as_f64()),
            },
            Value::Bool(v) => q.bind(*v),
            other => q.bind(other.to_string()),
        };
    }
    q.bind(record_id)
        .fetch_one(&state.pool)
        .await
        .map_err(|e| format!("đánh giá điều kiện lỗi: {e}"))
}

/// Thực thi danh sách hành động của một lần chạy; trả về danh sách chỉ số
/// hành động đã xong (bỏ qua những hành động đã xong ở lần thử trước để
/// không gửi trùng thông báo / email).
async fn execute_actions(
    state: &AppState,
    rule: &RuleRow,
    run: &RunRow,
    actions: &[RuleAction],
    done: &[usize],
    client: &reqwest::Client,
) -> Result<Vec<usize>, String> {
    let mut completed: Vec<usize> = done.to_vec();
    for (i, a) in actions.iter().enumerate() {
        if done.contains(&i) {
            continue;
        }
        execute_one(state, rule, run, a, client).await?;
        completed.push(i);
        // Ghi ngay từng hành động đã xong để lần retry kế không làm lại.
        let _ = sqlx::query("update automation_runs set actions_done = $2::jsonb where id = $1")
            .bind(run.id)
            .bind(json!(completed))
            .execute(&state.pool)
            .await;
    }
    Ok(completed)
}

async fn execute_one(
    state: &AppState,
    rule: &RuleRow,
    run: &RunRow,
    a: &RuleAction,
    client: &reqwest::Client,
) -> Result<(), String> {
    match a.kind.as_str() {
        "notify" => {
            let label = run
                .payload
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let link = run
                .payload
                .get("link")
                .and_then(Value::as_str)
                .unwrap_or("/app")
                .to_owned();
            let body = if label.is_empty() {
                format!("{} — {}", rule.name, a.message)
            } else {
                format!("{} — {}: {}", rule.name, a.message, label)
            };
            for uid in &a.user_ids {
                // V2-77: user đã deactivate bỏ qua — notification vô địch
                // read_at NULL dồn vô hạn.
                let _ = sqlx::query(
                    "insert into notifications (user_id, kind, body, link)
                     select $1, 'automation', $2, $3
                     where exists(select 1 from users where id = $1 and is_active)",
                )
                .bind(uid)
                .bind(&body)
                .bind(&link)
                .execute(&state.pool)
                .await;
            }
            Ok(())
        }
        "email" => {
            let label = run
                .payload
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let to: Vec<String> =
                a.to.split(',')
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect();
            let subject_ascii = crate::dash_worker::strip_diacritics(&a.subject);
            let date = chrono::Utc::now().to_rfc2822();
            let from_hdr = crate::dash_worker::smtp_header_value(&state.config.smtp_from);
            let to_hdr = crate::dash_worker::smtp_header_value(&to.join(", "));
            let mut body = String::new();
            body.push_str(&format!("From: ZentBase <{from_hdr}>\r\n"));
            body.push_str(&format!("To: {to_hdr}\r\n"));
            body.push_str(&format!("Subject: [ZentBase] {subject_ascii}\r\n"));
            body.push_str(&format!("Date: {date}\r\n"));
            body.push_str("MIME-Version: 1.0\r\n");
            body.push_str("Content-Type: text/plain; charset=utf-8\r\n\r\n");
            body.push_str(&format!(
                "Rule \"{name}\" ({event}):\r\n\r\n{msg}\r\n",
                name = rule.name,
                event = event_label(&run.event),
                msg = a.message
            ));
            if !label.is_empty() {
                body.push_str(&format!("\r\nĐối tượng: {label}\r\n"));
            }
            let cfg = &state.config;
            let host = cfg.smtp_host.clone();
            let port = cfg.smtp_port;
            let user = cfg.smtp_user.clone();
            let pass = cfg.smtp_pass.clone();
            let from = cfg.smtp_from.clone();
            let rcpt = to.clone();
            let b = body.clone();
            tokio::task::spawn_blocking(move || {
                crate::dash_worker::smtp_session(&host, port, &user, &pass, &from, &rcpt, &b)
            })
            .await
            .map_err(|e| e.to_string())?
        }
        "webhook" => {
            // Soát lại URL ngay trước khi gửi: domain hết hạn / đổi DNS sau
            // lúc tạo rule không được đưa payload đi vào mạng nội bộ.
            crate::api::guard_outbound_url(&a.url)?;
            let resp = client
                .post(&a.url)
                .header("Content-Type", "application/json")
                .header("X-ZentBase-Event", &run.event)
                .header("X-ZentBase-Rule", rule.name.as_str())
                .body(run.payload.to_string())
                .send()
                .await
                .map_err(|e| format!("lỗi kết nối: {e}"))?;
            let status = resp.status();
            if !status.is_success() {
                return Err(format!("HTTP {status}"));
            }
            Ok(())
        }
        "update_field" => {
            let (Some(table_id), Some(record_id)) = (run.table_id, run.record_id) else {
                return Err("cập nhật trường cần sự kiện bản ghi".into());
            };
            let schema = state
                .meta
                .schema(&state.pool, table_id)
                .await
                .map_err(|e| format!("không nạp được schema bảng: {e:#}"))?
                .ok_or("bảng không tồn tại")?;
            let mut patch = Map::new();
            patch.insert(a.field.clone(), a.value.clone());
            let rec = data::update_record(
                &state.pool,
                &schema,
                rule.user_id,
                record_id,
                &Value::Object(patch),
            )
            .await
            .map_err(|e| format!("không cập nhật được trường: {e:#}"))?;
            let actor = owner_name(state, rule.user_id).await;
            crate::notify::record_changed(
                state,
                table_id,
                "updated",
                record_id,
                rule.user_id,
                &actor,
            )
            .await;
            tracing::debug!(rule = %rule.name, record = %rec.id, "rule cập nhật trường");
            Ok(())
        }
        "create_record" => {
            let tid = a.table_id.ok_or("hành động thiếu bảng đích")?;
            let schema = state
                .meta
                .schema(&state.pool, tid)
                .await
                .map_err(|e| format!("không nạp được bảng đích: {e:#}"))?
                .ok_or("bảng đích không tồn tại")?;
            let rec = data::insert_record(
                &state.pool,
                &schema,
                rule.user_id,
                &Value::Object(a.record_data.clone()),
            )
            .await
            .map_err(|e| format!("không tạo được bản ghi: {e:#}"))?;
            let actor = owner_name(state, rule.user_id).await;
            crate::notify::record_changed(state, tid, "created", rec.id, rule.user_id, &actor)
                .await;
            Ok(())
        }
        other => Err(format!("loại hành động lạ: {other}")),
    }
}

/// Tên hiển thị của chủ rule (dùng làm actor cho hành động ghi dữ liệu).
async fn owner_name(state: &AppState, user: Uuid) -> String {
    let row: Option<(String, String)> =
        sqlx::query_as("select username, display_name from users where id = $1")
            .bind(user)
            .fetch_optional(&state.pool)
            .await
            .ok()
            .flatten();
    match row {
        Some((_username, display)) if !display.trim().is_empty() => display,
        Some((username, _)) => username,
        None => "rule".into(),
    }
}

/// Đánh dấu lần chạy bị bỏ qua (không tính là lỗi).
async fn mark_skipped(state: &AppState, run_id: Uuid, reason: &str) {
    let _ = sqlx::query(
        "update automation_runs
         set status = 'skipped', skip_reason = $2, finished_at = now()
         where id = $1",
    )
    .bind(run_id)
    .bind(reason)
    .execute(&state.pool)
    .await;
}

/// Lần chạy thất bại: hẹn retry theo lịch, hết lịch thì chết và đếm toward
/// việc tự tắt rule.
async fn schedule_failure(
    state: &AppState,
    rule: &RuleRow,
    run: &RunRow,
    error: &str,
) -> sqlx::Result<()> {
    let attempts = run.attempts + 1;
    // `<=`: lịch có 5 mức thì mức cuối (3600s) phải được dùng trước khi chết.
    if (attempts as usize) <= RETRY_SCHEDULE_SECS.len() {
        let wait = RETRY_SCHEDULE_SECS[(attempts - 1) as usize];
        sqlx::query(
            "update automation_runs
             set attempts = $1, last_error = $2,
                 next_attempt_at = now() + make_interval(secs => $3)
             where id = $4",
        )
        .bind(attempts)
        .bind(error)
        .bind(wait)
        .bind(run.id)
        .execute(&state.pool)
        .await?;
        return Ok(());
    }
    // Hết lịch retry → chết; đếm số lần chết liền nhau của rule.
    sqlx::query(
        "update automation_runs
         set status = 'dead', attempts = $1, last_error = $2, finished_at = now()
         where id = $3",
    )
    .bind(attempts)
    .bind(error)
    .bind(run.id)
    .execute(&state.pool)
    .await?;
    let dead: i32 = sqlx::query_scalar(
        "update automation_rules
         set consecutive_failures = consecutive_failures + 1
         where id = $1
         returning consecutive_failures",
    )
    .bind(rule.id)
    .fetch_one(&state.pool)
    .await?;
    if dead >= DISABLE_AFTER_DEAD {
        sqlx::query(
            "update automation_rules set is_active = false, disabled_at = now() where id = $1",
        )
        .bind(rule.id)
        .execute(&state.pool)
        .await?;
        let _ = sqlx::query(
            "insert into notifications (user_id, kind, body, link)
             select $1, 'rule_disabled', $2, '/app/automation'
             where exists(select 1 from users where id = $1 and is_active)",
        )
        .bind(rule.user_id)
        .bind(format!(
            "Rule “{}” đã bị tắt tạm sau {dead} lần chạy thất bại liên tiếp.",
            rule.name
        ))
        .execute(&state.pool)
        .await;
        let _ = audit(
            &state.pool,
            Some(rule.user_id),
            "rule.auto_disabled",
            &rule.name,
            json!({ "rule_id": rule.id, "dead_runs": dead }),
            None,
        )
        .await;
    }
    Ok(())
}

// ---------- REST /api/v1 ----------

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/automation/rules", get(list_api).post(create_api))
        .route("/api/v1/automation/rules/{id}", delete(delete_api))
        .route("/api/v1/automation/rules/{id}/toggle", post(toggle_api))
        .route("/api/v1/automation/rules/{id}/runs", get(runs_api))
}

/// Có hành động ghi dữ liệu (update_field / create_record) thì cần quyền
/// sửa bản ghi — rule không được cách nào để vượt qua RBAC.
fn has_write_actions(actions: &[Value]) -> bool {
    actions.iter().any(|a| {
        matches!(
            a.get("type").and_then(Value::as_str),
            Some("update_field") | Some("create_record")
        )
    })
}

async fn list_of(pool: &PgPool, user: Uuid) -> Result<Vec<RuleRow>, AppError> {
    let rows = sqlx::query_as::<_, RuleRow>(
        "select id, user_id, name, table_id, trigger_event, conditions, actions,
                is_active, consecutive_failures, run_count, last_run_at, disabled_at, created_at
         from automation_rules where user_id = $1 order by created_at desc",
    )
    .bind(user)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

fn rule_json(r: &RuleRow) -> Value {
    json!({
        "id": r.id,
        "name": r.name,
        "table_id": r.table_id,
        "event": r.trigger_event,
        "conditions": r.conditions,
        "actions": r.actions,
        "is_active": r.is_active,
        "consecutive_failures": r.consecutive_failures,
        "run_count": r.run_count,
        "last_run_at": r.last_run_at.map(|v| v.to_rfc3339()),
        "disabled_at": r.disabled_at.map(|v| v.to_rfc3339()),
        "created_at": r.created_at.to_rfc3339(),
    })
}

async fn list_api(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Response, AppError> {
    let rules = list_of(&state.pool, current.user.id).await?;
    Ok(Json(json!({ "rules": rules.iter().map(rule_json).collect::<Vec<_>>() })).into_response())
}

#[derive(Deserialize)]
pub struct CreateRuleBody {
    pub name: String,
    pub event: String,
    #[serde(default)]
    pub table_id: Option<Uuid>,
    #[serde(default)]
    pub conditions: Vec<FilterCond>,
    #[serde(default)]
    pub actions: Vec<Value>,
}

async fn create_api(
    State(state): State<AppState>,
    current: CurrentUser,
    axum::Json(body): axum::Json<CreateRuleBody>,
) -> Result<Response, AppError> {
    if has_write_actions(&body.actions) && !current.can(crate::authz::RECORD_EDIT) {
        return Ok((
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "rule có hành động ghi dữ liệu cần quyền sửa bản ghi" })),
        )
            .into_response());
    }
    match create_rule(
        &state,
        current.user.id,
        &body.name,
        &body.event,
        body.table_id,
        &body.conditions,
        &body.actions,
    )
    .await
    {
        Ok(row) => {
            audit(
                &state.pool,
                Some(current.user.id),
                "rule.created",
                &row.name,
                json!({ "rule_id": row.id, "event": row.trigger_event, "via": "api" }),
                None,
            )
            .await?;
            Ok((
                StatusCode::CREATED,
                Json(json!({ "id": row.id, "is_active": row.is_active })),
            )
                .into_response())
        }
        Err(e) => Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": e })),
        )
            .into_response()),
    }
}

async fn delete_api(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !delete_rule(&state.pool, current.user.id, id).await? {
        return Ok((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "không có rule" })),
        )
            .into_response());
    }
    audit(
        &state.pool,
        Some(current.user.id),
        "rule.deleted",
        "",
        json!({ "rule_id": id, "via": "api" }),
        None,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn toggle_api(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    let active: Option<bool> = sqlx::query_scalar(
        "update automation_rules
         set is_active = not is_active, consecutive_failures = 0, disabled_at = null
         where id = $1 and user_id = $2
         returning is_active",
    )
    .bind(id)
    .bind(current.user.id)
    .fetch_optional(&state.pool)
    .await?;
    match active {
        Some(v) => Ok(Json(json!({ "id": id, "is_active": v })).into_response()),
        None => Ok((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "không có rule" })),
        )
            .into_response()),
    }
}

/// Nhật ký lần chạy của một rule (mới nhất trước).
/// Một dòng nhật ký lần chạy: tên rule, trạng thái, nhịp retry, mốc giờ.
type RunLogRow = (
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    i32,
    i32,
    chrono::DateTime<chrono::Utc>,
);

async fn runs_api(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    let rows: Vec<RunLogRow> = sqlx::query_as(
        "select r.event, r.status, coalesce(r.skip_reason, ''), r.last_error,
                r.actions_done::text, r.chain_depth, r.attempts, r.created_at
         from automation_runs r
         join automation_rules ru on ru.id = r.rule_id
         where r.rule_id = $1 and ru.user_id = $2
         order by r.created_at desc limit 50",
    )
    .bind(id)
    .bind(current.user.id)
    .fetch_all(&state.pool)
    .await?;
    let runs: Vec<Value> = rows
        .into_iter()
        .map(
            |(event, status, skip, error, done, depth, attempts, created)| {
                json!({
                    "event": event,
                    "status": status,
                    "skip_reason": skip,
                    "last_error": error,
                    "actions_done": done,
                    "chain_depth": depth,
                    "attempts": attempts,
                    "created_at": created.to_rfc3339(),
                })
            },
        )
        .collect();
    Ok(Json(json!({ "runs": runs })).into_response())
}

// ---------- trang web ----------

/// Trang rule của người dùng: danh sách, nhật ký chạy và biểu mẫu dựng rule.
/// Biểu mẫu là form GET (select đổi → hx-get vẽ lại như cấu hình dạng xem),
/// nút cuối override sang POST /app/automation/create.
pub async fn page(
    State(state): State<AppState>,
    current: CurrentUser,
    Query(form): Query<std::collections::HashMap<String, String>>,
) -> Result<Response, AppError> {
    render_page(&state, &current, form, String::new()).await
}

#[allow(clippy::type_complexity)]
async fn render_page(
    state: &AppState,
    current: &CurrentUser,
    form: std::collections::HashMap<String, String>,
    error: String,
) -> Result<Response, AppError> {
    let rules = list_of(&state.pool, current.user.id).await?;
    // Nhật ký chạy gần đây của mọi rule của người dùng này.
    let run_rows: Vec<(
        String,
        String,
        String,
        String,
        Option<String>,
        i32,
        i32,
        chrono::DateTime<chrono::Utc>,
    )> = sqlx::query_as(
        "select ru.name, r.event, r.status, coalesce(r.skip_reason, ''), r.last_error,
                r.chain_depth, r.attempts, r.created_at
         from automation_runs r
         join automation_rules ru on ru.id = r.rule_id
         where ru.user_id = $1
         order by r.created_at desc limit 30",
    )
    .bind(current.user.id)
    .fetch_all(&state.pool)
    .await?;
    let runs = run_rows
        .into_iter()
        .map(
            |(rule, event, status, skip, err, depth, attempts, created)| RuleRunView {
                rule_name: rule,
                event_label: event_label(&event).to_owned(),
                status,
                detail: if !skip.is_empty() {
                    skip
                } else {
                    err.unwrap_or_default()
                },
                depth,
                attempts,
                created: created.format("%Y-%m-%d %H:%M").to_string(),
            },
        )
        .collect();
    let views = rules.iter().map(rule_view).collect::<Vec<_>>();
    let form_view = build_form_view(state, &form).await?;
    Ok(HtmlTemplate(AutomationTemplate {
        user: user_view(current),
        rules: views,
        runs,
        form: form_view,
        error,
    })
    .into_response())
}

/// Dựng dữ liệu biểu mẫu tạo rule từ tham số hiện có (để vẽ lại nguyên trạng
/// khi đổi sự kiện / bảng / trường qua hx-get).
#[allow(clippy::type_complexity)]
async fn build_form_view(
    state: &AppState,
    form: &std::collections::HashMap<String, String>,
) -> Result<RuleFormView, AppError> {
    let event = form
        .get("event")
        .cloned()
        .unwrap_or_else(|| "record.created".into());
    let record_event = event.starts_with("record.");
    let table_id = form.get("table_id").cloned().unwrap_or_default();
    let name = form.get("name").cloned().unwrap_or_default();

    // Toàn bộ bảng (bước chọn bảng + hành động tạo bản ghi).
    let tables: Vec<(String, String)> = sqlx::query_as(
        "select t.id::text, b.name || ' / ' || t.name
         from db_tables t join bases b on b.id = t.base_id
         order by b.created_at, t.position",
    )
    .fetch_all(&state.pool)
    .await?;

    // Schema bảng đang chọn (điều kiện lọc + update_field).
    let schema = if record_event {
        match Uuid::parse_str(&table_id) {
            Ok(tid) => state.meta.schema(&state.pool, tid).await?,
            Err(_) => None,
        }
    } else {
        None
    };
    // Thành viên cho hành động thông báo (và bộ lọc user).
    let user_rows: Vec<(Uuid, String)> = sqlx::query_as(
        "select id, username from users where is_active and not is_service order by username",
    )
    .fetch_all(&state.pool)
    .await?;

    let mut cond_rows = Vec::new();
    if let Some(schema) = &schema {
        for i in 0..5 {
            let field = form
                .get(&format!("c{i}_field"))
                .cloned()
                .unwrap_or_default();
            let op = form.get(&format!("c{i}_op")).cloned().unwrap_or_default();
            let value = form
                .get(&format!("c{i}_value"))
                .cloned()
                .unwrap_or_default();
            let ft = schema
                .field(&field)
                .map(|f| f.field_type.clone())
                .unwrap_or_default();
            let ops_raw = crate::views::ops_for_field(&ft);
            let selected_op = if op.is_empty() {
                ops_raw
                    .first()
                    .map(|(k, _)| k.to_string())
                    .unwrap_or_default()
            } else {
                op
            };
            let needs_value = !matches!(
                selected_op.as_str(),
                "is_empty" | "is_not_empty" | "is_true" | "is_false"
            );
            let f = schema.field(&field);
            cond_rows.push(RuleCondRowView {
                field_options: schema
                    .fields
                    .iter()
                    .map(|f| (f.key.clone(), f.name.clone(), f.key == field))
                    .collect(),
                ops: ops_raw
                    .iter()
                    .map(|(k, l)| (k.to_string(), l.to_string(), *k == selected_op))
                    .collect(),
                input_kind: input_kind_of(&ft).to_owned(),
                options: f
                    .map(|f| {
                        crate::fields::select_options(&f.config)
                            .into_iter()
                            .map(|o| (o.clone(), o == value))
                            .collect()
                    })
                    .unwrap_or_default(),
                user_options: user_rows
                    .iter()
                    .map(|(id, un)| (id.to_string(), un.clone(), id.to_string() == value))
                    .collect(),
                value,
                value_is_user: matches!(ft.as_str(), "user" | "created_by" | "modified_by"),
                needs_value,
            });
        }
    }

    let mut action_rows = Vec::new();
    for i in 0..3 {
        let kind = form
            .get(&format!("a{i}_type"))
            .cloned()
            .unwrap_or_else(|| "notify".into());
        let selected_users: Vec<String> = form
            .get(&format!("a{i}_users"))
            .map(|s| s.split(',').map(str::to_owned).collect())
            .unwrap_or_default();
        let field = form
            .get(&format!("a{i}_field"))
            .cloned()
            .unwrap_or_default();
        let field_options: Vec<(String, String, bool)> = schema
            .as_ref()
            .map(|s| {
                s.fields
                    .iter()
                    .map(|f| (f.key.clone(), f.name.clone(), f.key == field))
                    .collect()
            })
            .unwrap_or_default();
        action_rows.push(RuleActionRowView {
            kind: kind.clone(),
            users: user_rows
                .iter()
                .map(|(id, un)| {
                    (
                        id.to_string(),
                        un.clone(),
                        selected_users.contains(&id.to_string()),
                    )
                })
                .collect(),
            message: form
                .get(&format!("a{i}_message"))
                .cloned()
                .unwrap_or_default(),
            to: form.get(&format!("a{i}_to")).cloned().unwrap_or_default(),
            subject: form
                .get(&format!("a{i}_subject"))
                .cloned()
                .unwrap_or_default(),
            url: form.get(&format!("a{i}_url")).cloned().unwrap_or_default(),
            field_options,
            value: form
                .get(&format!("a{i}_value"))
                .cloned()
                .unwrap_or_default(),
            table_options: tables
                .iter()
                .map(|(id, label)| {
                    (
                        id.clone(),
                        label.clone(),
                        id == &form
                            .get(&format!("a{i}_table"))
                            .cloned()
                            .unwrap_or_default(),
                    )
                })
                .collect(),
            record_data: form.get(&format!("a{i}_data")).cloned().unwrap_or_default(),
        });
    }

    Ok(RuleFormView {
        name,
        event,
        table_id,
        record_event,
        cond_rows,
        action_rows,
        tables,
    })
}

/// Loại input cho giá trị lọc theo kiểu trường (rút gọn từ web_views).
fn input_kind_of(field_type: &str) -> &'static str {
    match field_type {
        "number" | "auto_number" => "number",
        "decimal" | "currency" | "percent" | "duration" => "decimal",
        "date" => "date",
        "datetime" | "created_time" | "modified_time" => "datetime",
        "single_select" => "select",
        "multi_select" | "lookup" => "multi",
        _ => "text",
    }
}

/// Ép giá trị lọc nhập dạng chuỗi sang đúng kiểu JSON của trường.
fn coerce_filter_value(field_type: &str, op: &str, raw: &str) -> Value {
    if matches!(op, "is_empty" | "is_not_empty" | "is_true" | "is_false") {
        return Value::Null;
    }
    match field_type {
        "number" | "auto_number" => raw
            .trim()
            .parse::<i64>()
            .map(Value::from)
            .unwrap_or(Value::Null),
        "decimal" | "currency" | "percent" | "duration" => raw
            .trim()
            .parse::<f64>()
            .map(Value::from)
            .unwrap_or(Value::Null),
        _ => Value::String(raw.to_owned()),
    }
}

/// Ép giá trị hành động update_field theo kiểu trường đích.
fn coerce_field_value(field_type: &str, raw: &str) -> Value {
    match field_type {
        "number" | "auto_number" => raw
            .trim()
            .parse::<i64>()
            .map(Value::from)
            .unwrap_or(Value::Null),
        "decimal" | "currency" | "percent" | "duration" => raw
            .trim()
            .parse::<f64>()
            .map(Value::from)
            .unwrap_or(Value::Null),
        "checkbox" => Value::Bool(raw == "true"),
        _ => Value::String(raw.to_owned()),
    }
}

/// Chuyển một rule sang mô hình hiển thị của trang web.
fn rule_view(r: &RuleRow) -> RuleView {
    let mut conditions = Vec::new();
    if let Some(arr) = r.conditions.as_array() {
        for c in arr {
            if let (Some(f), Some(o)) = (
                c.get("field").and_then(Value::as_str),
                c.get("op").and_then(Value::as_str),
            ) {
                let v = c.get("value");
                conditions.push(match v {
                    Some(Value::String(s)) if !s.is_empty() => format!("{f} {o} {s}"),
                    Some(v) if !v.is_null() => format!("{f} {o} {v}"),
                    _ => format!("{f} {o}"),
                });
            }
        }
    }
    let mut action_labels = Vec::new();
    if let Some(arr) = r.actions.as_array() {
        for a in arr {
            let label = match a.get("type").and_then(Value::as_str) {
                Some("notify") => "Gửi thông báo".to_owned(),
                Some("email") => "Gửi email".to_owned(),
                Some("webhook") => "Gọi webhook".to_owned(),
                Some("update_field") => format!(
                    "Cập nhật trường {}",
                    a.get("field").and_then(Value::as_str).unwrap_or("?")
                ),
                Some("create_record") => "Tạo bản ghi".to_owned(),
                _ => "Hành động".to_owned(),
            };
            action_labels.push(label);
        }
    }
    RuleView {
        id: r.id.to_string(),
        name: r.name.clone(),
        event_label: event_label(&r.trigger_event).to_owned(),
        scope: r
            .table_id
            .map(|_| "một bảng".to_owned())
            .unwrap_or_else(|| "toàn hệ thống".to_owned()),
        conditions,
        action_labels,
        is_active: r.is_active,
        disabled_note: r
            .disabled_at
            .map(|d| format!("tắt tạm từ {}", d.format("%Y-%m-%d %H:%M UTC")))
            .unwrap_or_default(),
        run_count: r.run_count,
        consecutive_failures: r.consecutive_failures,
        last_run: r
            .last_run_at
            .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
            .unwrap_or_else(|| "chưa chạy".to_owned()),
    }
}

/// Nhấn nút tạo rule: gom lại từ form nhiều giá trị rồi gọi create_rule.
pub async fn create_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    axum::extract::RawForm(raw): axum::extract::RawForm,
) -> Result<Response, AppError> {
    let form = crate::web_views::parse_multi_form(&raw);
    let get1 = |k: &str| {
        form.get(k)
            .and_then(|v| v.first().cloned())
            .unwrap_or_default()
    };
    let name = get1("name");
    let event = get1("event");
    let table_id = Uuid::parse_str(&get1("table_id")).ok();
    let record_event = event.starts_with("record.");

    // Điều kiện lọc: 5 hàng c0..c4, bỏ hàng chưa chọn trường.
    let mut conditions = Vec::new();
    if record_event {
        let schema = match table_id {
            Some(tid) => state.meta.schema(&state.pool, tid).await?,
            None => None,
        };
        for i in 0..5 {
            let field = get1(&format!("c{i}_field"));
            if field.is_empty() {
                continue;
            }
            let op = get1(&format!("c{i}_op"));
            let value_raw = get1(&format!("c{i}_value"));
            let ft = schema
                .as_ref()
                .and_then(|s| s.field(&field))
                .map(|f| f.field_type.clone())
                .unwrap_or_default();
            conditions.push(FilterCond {
                field,
                op: op.clone(),
                value: coerce_filter_value(&ft, &op, &value_raw),
            });
        }
    }

    // Hành động: 3 hàng a0..a2, bỏ hàng kiểu rỗng.
    let schema = if record_event {
        match table_id {
            Some(tid) => state.meta.schema(&state.pool, tid).await?,
            None => None,
        }
    } else {
        None
    };
    let mut actions: Vec<Value> = Vec::new();
    for i in 0..3 {
        let kind = get1(&format!("a{i}_type"));
        if kind.is_empty() {
            continue;
        }
        let users: Vec<String> = form
            .get(&format!("a{i}_users"))
            .cloned()
            .unwrap_or_default();
        let mut act = Map::new();
        act.insert("type".into(), Value::String(kind.clone()));
        match kind.as_str() {
            "notify" => {
                if users.is_empty() {
                    continue;
                }
                act.insert(
                    "user_ids".into(),
                    Value::Array(users.into_iter().map(Value::String).collect()),
                );
                act.insert(
                    "message".into(),
                    Value::String(get1(&format!("a{i}_message"))),
                );
            }
            "email" => {
                act.insert("to".into(), Value::String(get1(&format!("a{i}_to"))));
                act.insert(
                    "subject".into(),
                    Value::String(get1(&format!("a{i}_subject"))),
                );
                act.insert(
                    "message".into(),
                    Value::String(get1(&format!("a{i}_message"))),
                );
            }
            "webhook" => {
                act.insert("url".into(), Value::String(get1(&format!("a{i}_url"))));
            }
            "update_field" => {
                let field = get1(&format!("a{i}_field"));
                if field.is_empty() {
                    continue;
                }
                let ft = schema
                    .as_ref()
                    .and_then(|s| s.field(&field))
                    .map(|f| f.field_type.clone())
                    .unwrap_or_default();
                act.insert("field".into(), Value::String(field));
                act.insert(
                    "value".into(),
                    coerce_field_value(&ft, &get1(&format!("a{i}_value"))),
                );
            }
            "create_record" => {
                let table = get1(&format!("a{i}_table"));
                let data_raw = get1(&format!("a{i}_data"));
                let Ok(data) = serde_json::from_str::<Map<String, Value>>(&data_raw) else {
                    continue;
                };
                act.insert("table_id".into(), Value::String(table));
                act.insert("data".into(), Value::Object(data));
            }
            _ => continue,
        }
        actions.push(Value::Object(act));
    }

    if has_write_actions(&actions) && !current.can(crate::authz::RECORD_EDIT) {
        let mut qform = std::collections::HashMap::new();
        for (k, v) in &form {
            qform.insert(k.clone(), v.first().cloned().unwrap_or_default());
        }
        return render_page(
            &state,
            &current,
            qform,
            "rule có hành động ghi dữ liệu cần quyền sửa bản ghi".into(),
        )
        .await;
    }

    match create_rule(
        &state,
        current.user.id,
        &name,
        &event,
        table_id,
        &conditions,
        &actions,
    )
    .await
    {
        Ok(row) => {
            audit(
                &state.pool,
                Some(current.user.id),
                "rule.created",
                &row.name,
                json!({ "rule_id": row.id, "event": row.trigger_event, "via": "account" }),
                None,
            )
            .await?;
            Ok(Redirect::to("/app/automation").into_response())
        }
        Err(e) => {
            let mut qform = std::collections::HashMap::new();
            for (k, v) in &form {
                qform.insert(k.clone(), v.first().cloned().unwrap_or_default());
            }
            render_page(&state, &current, qform, e).await
        }
    }
}

pub async fn toggle_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    sqlx::query(
        "update automation_rules
         set is_active = not is_active, consecutive_failures = 0, disabled_at = null
         where id = $1 and user_id = $2",
    )
    .bind(id)
    .bind(current.user.id)
    .execute(&state.pool)
    .await?;
    Ok(Redirect::to("/app/automation").into_response())
}

pub async fn delete_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    delete_rule(&state.pool, current.user.id, id).await?;
    Ok(Redirect::to("/app/automation").into_response())
}

/// Thông tin người dùng cho shell — giống các trang web khác.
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
        can_manage_members: current.can(crate::authz::MEMBER_MANAGE),
        can_read_audit: current.can(crate::authz::AUDIT_READ),
        csrf: current.user.csrf_secret.clone(),
        locale: current.user.locale.clone().unwrap_or_else(|| "vi".into()),
    }
}
