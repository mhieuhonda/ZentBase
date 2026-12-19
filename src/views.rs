//! Lõi dạng xem dữ liệu G4: mỗi bảng có nhiều view (grid / kanban / gallery /
//! calendar / form), cấu hình bộ lọc – sắp xếp – nhóm dạng chồng lưu theo view.
//!
//! Chia sẻ bằng link chỉ đọc tắt được bất cứ lúc nào; view bị khóa thì chỉ
//! admin (permission `base.admin`) sửa được cấu hình. Tất cả thao tác ghi đi
//! qua hàm ở module này — UI và API cùng gọi, đúng nguyên tắc API-first.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::data::{self, FilterCond, SortSpec, TableSchema};
use crate::error::AppError;

/// Năm kiểu dạng xem của G4, theo đúng ROADMAP.
pub const VIEW_TYPES: &[&str] = &["grid", "kanban", "gallery", "calendar", "form"];

/// Nhãn tiếng Việt của từng kiểu view.
pub fn view_type_label(t: &str) -> &'static str {
    match t {
        "grid" => "Lưới",
        "kanban" => "Kanban",
        "gallery" => "Thư viện",
        "calendar" => "Lịch",
        "form" => "Biểu mẫu",
        _ => "Dạng xem",
    }
}

// ---------- mô hình đọc từ DB ----------

#[derive(sqlx::FromRow)]
pub struct ViewRow {
    pub id: Uuid,
    pub table_id: Uuid,
    pub name: String,
    pub view_type: String,
    pub config: Value,
    pub position: i32,
    pub is_locked: bool,
    pub share_token_hash: Option<String>,
}

pub async fn load_view(pool: &PgPool, id: Uuid) -> Result<Option<ViewRow>, AppError> {
    let row = sqlx::query_as::<_, ViewRow>(
        "select id, table_id, name, view_type, config, position, is_locked, share_token_hash
         from db_views where id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn list_views(pool: &PgPool, table_id: Uuid) -> Result<Vec<ViewRow>, AppError> {
    let rows = sqlx::query_as::<_, ViewRow>(
        "select id, table_id, name, view_type, config, position, is_locked, share_token_hash
         from db_views where table_id = $1 order by position, created_at",
    )
    .bind(table_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

// ---------- cấu hình view ----------

/// Cấu hình một view: bộ lọc – sắp xếp dạng chồng, nhóm và tham số riêng từng kiểu.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ViewConfig {
    /// Bộ lọc dạng chồng: các điều kiện AND với nhau.
    #[serde(default)]
    pub filters: Vec<FilterCond>,
    /// Sắp xếp dạng chồng: áp dụng lần lượt, id luôn là khóa phụ ổn định.
    #[serde(default)]
    pub sorts: Vec<SortSpec>,
    /// Trường nhóm: single_select / user cho grid và kanban.
    #[serde(default)]
    pub group_field: Option<String>,
    /// Gallery: trường attachment hiển thị làm thẻ.
    #[serde(default)]
    pub card_field: Option<String>,
    /// Calendar: trường date / datetime đặt sự kiện lên lịch.
    #[serde(default)]
    pub date_field: Option<String>,
    /// Form: các trường người dùng có thể nhập (không gồm trường tự sinh / tính toán).
    #[serde(default)]
    pub form_fields: Vec<String>,
    #[serde(default)]
    pub form_title: Option<String>,
    #[serde(default)]
    pub form_description: Option<String>,
    /// Form công khai qua link chia sẻ (kèm chống spam cơ bản).
    #[serde(default)]
    pub form_public: bool,
}

impl ViewConfig {
    pub fn parse(v: &Value) -> Result<Self, String> {
        if v.is_null() {
            return Ok(Self::default());
        }
        serde_json::from_value::<Self>(v.clone())
            .map_err(|e| format!("cấu hình view không hợp lệ: {e}"))
    }

    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Object(Default::default()))
    }
}

/// Danh sách kiểu trường có thể nhóm (grid / kanban).
fn groupable(f: &data::FieldRow) -> bool {
    matches!(f.field_type.as_str(), "single_select" | "user")
}

/// Kiểm tra cấu hình view khớp với schema của bảng.
pub fn validate_config(
    schema: &TableSchema,
    view_type: &str,
    cfg: &ViewConfig,
) -> Result<(), String> {
    if !VIEW_TYPES.contains(&view_type) {
        return Err(format!("kiểu dạng xem {view_type} không hỗ trợ"));
    }
    for f in &cfg.filters {
        validate_filter_cond(schema, f)?;
    }
    if cfg.filters.len() > 10 {
        return Err("tối đa 10 điều kiện lọc cho một dạng xem".into());
    }
    if cfg.sorts.len() > 5 {
        return Err("tối đa 5 mức sắp xếp cho một dạng xem".into());
    }
    for s in &cfg.sorts {
        validate_sort(schema, s)?;
    }
    match view_type {
        "kanban" => {
            let Some(key) = cfg.group_field.as_deref() else {
                return Err("kanban cần chọn trường nhóm (single select hoặc người dùng)".into());
            };
            let f = schema.field(key).ok_or("trường nhóm không tồn tại")?;
            if !groupable(f) {
                return Err(format!(
                    "kanban chỉ nhóm được theo single select hoặc user, không phải {}",
                    f.field_type
                ));
            }
        }
        "calendar" => {
            let Some(key) = cfg.date_field.as_deref() else {
                return Err("calendar cần chọn trường ngày (date / datetime)".into());
            };
            let f = schema.field(key).ok_or("trường ngày không tồn tại")?;
            if !matches!(
                f.field_type.as_str(),
                "date" | "datetime" | "created_time" | "modified_time"
            ) {
                return Err(format!(
                    "calendar chỉ dùng được với date / datetime, không phải {}",
                    f.field_type
                ));
            }
        }
        "gallery" => {
            if let Some(key) = cfg.card_field.as_deref() {
                let f = schema.field(key).ok_or("trường thẻ không tồn tại")?;
                if f.field_type != "attachment" {
                    return Err(format!(
                        "thẻ thư viện cần trường attachment, không phải {}",
                        f.field_type
                    ));
                }
            }
        }
        "form" => {
            if cfg.form_fields.is_empty() {
                return Err("biểu mẫu cần ít nhất một trường nhập".into());
            }
            for key in &cfg.form_fields {
                let f = schema
                    .field(key)
                    .ok_or_else(|| format!("trường {key} không tồn tại trong bảng"))?;
                if crate::fields::AUTO_TYPES.contains(&f.field_type.as_str())
                    || crate::fields::COMPUTED_TYPES.contains(&f.field_type.as_str())
                {
                    return Err(format!("trường {key} tự sinh / tính toán, không nhập được"));
                }
            }
            if let Some(t) = cfg.form_title.as_deref() {
                if t.chars().count() > 80 {
                    return Err("tiêu đề biểu mẫu tối đa 80 ký tự".into());
                }
            }
            if let Some(d) = cfg.form_description.as_deref() {
                if d.chars().count() > 300 {
                    return Err("mô tả biểu mẫu tối đa 300 ký tự".into());
                }
            }
        }
        "grid" => {
            if let Some(key) = cfg.group_field.as_deref() {
                let f = schema
                    .field(key)
                    .ok_or_else(|| format!("trường nhóm {key} không tồn tại"))?;
                if !groupable(f) {
                    return Err(format!(
                        "grid chỉ nhóm được theo single select hoặc user, không phải {}",
                        f.field_type
                    ));
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn validate_sort(schema: &TableSchema, s: &SortSpec) -> Result<(), String> {
    match s.field.as_str() {
        "created_at" | "modified_at" | "id" => {}
        other => {
            if schema.field(other).is_none() {
                return Err(format!("trường sắp xếp {} không tồn tại", other));
            }
        }
    }
    if !matches!(s.dir.as_str(), "asc" | "desc") {
        return Err(format!("hướng sắp xếp {} không hợp lệ (asc / desc)", s.dir));
    }
    Ok(())
}

// ---------- bộ lọc: toán tử theo kiểu trường ----------

/// Toán tử lọc cho một kiểu trường: (key, nhãn tiếng Việt).
pub fn ops_for_field(field_type: &str) -> &'static [(&'static str, &'static str)] {
    const TEXT: &[(&str, &str)] = &[
        ("eq", "bằng"),
        ("neq", "không bằng"),
        ("contains", "chứa"),
        ("not_contains", "không chứa"),
        ("starts_with", "bắt đầu bằng"),
        ("is_empty", "rỗng"),
        ("is_not_empty", "không rỗng"),
    ];
    const NUMBER: &[(&str, &str)] = &[
        ("eq", "bằng"),
        ("neq", "không bằng"),
        ("gt", "lớn hơn"),
        ("gte", "lớn hơn hoặc bằng"),
        ("lt", "nhỏ hơn"),
        ("lte", "nhỏ hơn hoặc bằng"),
        ("is_empty", "rỗng"),
        ("is_not_empty", "không rỗng"),
    ];
    const DATE: &[(&str, &str)] = &[
        ("eq", "vào ngày"),
        ("before", "trước"),
        ("after", "sau"),
        ("on_or_before", "trước hoặc vào"),
        ("on_or_after", "vào hoặc sau"),
        ("is_empty", "rỗng"),
        ("is_not_empty", "không rỗng"),
    ];
    const CHECK: &[(&str, &str)] = &[
        ("is_true", "đã chọn"),
        ("is_false", "bỏ chọn"),
        ("is_empty", "rỗng"),
    ];
    const MULTI: &[(&str, &str)] = &[
        ("has", "có nhãn"),
        ("not_has", "không có nhãn"),
        ("is_empty", "rỗng"),
        ("is_not_empty", "không rỗng"),
    ];
    const USER: &[(&str, &str)] = &[
        ("eq", "là"),
        ("neq", "không phải là"),
        ("is_empty", "rỗng"),
        ("is_not_empty", "không rỗng"),
    ];
    const ARRAY: &[(&str, &str)] = &[("is_empty", "không có"), ("is_not_empty", "có")];
    match field_type {
        "single_line" | "long_text" | "single_select" | "formula" | "rollup" => TEXT,
        "number" | "decimal" | "currency" | "percent" | "duration" | "auto_number" => NUMBER,
        "date" | "datetime" | "created_time" | "modified_time" => DATE,
        "checkbox" => CHECK,
        "multi_select" | "lookup" => MULTI,
        "user" | "created_by" | "modified_by" => USER,
        "attachment" | "link_to_record" => ARRAY,
        _ => &[],
    }
}

/// Kiểm tra một điều kiện lọc: trường tồn tại, toán tử hợp lệ cho kiểu trường,
/// giá trị đúng kiểu và nằm trong giới hạn (ví dụ select phải là lựa chọn có sẵn).
pub fn validate_filter_cond(schema: &TableSchema, cond: &FilterCond) -> Result<(), String> {
    let f = schema
        .field(&cond.field)
        .ok_or_else(|| format!("trường lọc {} không tồn tại trong bảng", cond.field))?;
    let ft = f.field_type.as_str();
    let ops = ops_for_field(ft);
    if ops.is_empty() {
        return Err(format!("kiểu trường {} không hỗ trợ lọc", ft));
    }
    if !ops.iter().any(|(k, _)| *k == cond.op) {
        return Err(format!(
            "toán tử {} không dùng được cho trường {}",
            cond.op, cond.field
        ));
    }
    let needs_value = !matches!(
        cond.op.as_str(),
        "is_empty" | "is_not_empty" | "is_true" | "is_false"
    );
    if !needs_value {
        return Ok(());
    }
    if cond.value.is_null() || (cond.value.as_str() == Some("")) {
        return Err(format!("điều kiện lọc {} cần giá trị", cond.field));
    }
    match ft {
        "number" => {
            cond.value.as_i64().ok_or("giá trị lọc cần số nguyên")?;
        }
        "decimal" | "currency" | "percent" | "duration" => {
            cond.value.as_f64().ok_or("giá trị lọc cần số")?;
        }
        "auto_number" => {
            cond.value.as_i64().ok_or("giá trị lọc cần số")?;
        }
        "date" => {
            let s = cond.value.as_str().ok_or("giá trị lọc cần chuỗi ngày")?;
            chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
                .map_err(|_| "giá trị lọc cần ngày dạng YYYY-MM-DD".to_owned())?;
        }
        "datetime" | "created_time" | "modified_time" => {
            let s = cond
                .value
                .as_str()
                .ok_or("giá trị lọc cần chuỗi thời gian")?;
            chrono::DateTime::parse_from_rfc3339(s)
                .map_err(|_| "giá trị lọc cần thời gian ISO 8601".to_owned())?;
        }
        "single_select" => {
            let s = cond.value.as_str().ok_or("giá trị lọc cần một lựa chọn")?;
            let options = crate::fields::select_options(&f.config);
            if !options.iter().any(|o| o == s) {
                return Err(format!(
                    "{} không phải lựa chọn của trường {}",
                    s, cond.field
                ));
            }
        }
        "multi_select" => {
            let s = cond.value.as_str().ok_or("giá trị lọc cần một nhãn")?;
            let options = crate::fields::select_options(&f.config);
            if !options.iter().any(|o| o == s) {
                return Err(format!(
                    "{} không phải lựa chọn của trường {}",
                    s, cond.field
                ));
            }
        }
        // Lookup chứa giá trị động kéo từ bảng khác — không có danh sách lựa chọn
        // cố định để đối chiếu, chỉ cần chuỗi hợp lệ.
        "lookup" => {
            let s = cond.value.as_str().ok_or("giá trị lọc cần một nhãn")?;
            if s.chars().count() > 500 {
                return Err("giá trị lọc tối đa 500 ký tự".into());
            }
        }
        "user" | "created_by" | "modified_by" => {
            let s = cond.value.as_str().ok_or("giá trị lọc cần id người dùng")?;
            Uuid::parse_str(s).map_err(|_| "giá trị lọc cần id người dùng hợp lệ".to_owned())?;
        }
        _ => {
            let s = cond.value.as_str().ok_or("giá trị lọc cần chuỗi")?;
            if s.chars().count() > 500 {
                return Err("giá trị lọc tối đa 500 ký tự".into());
            }
        }
    }
    Ok(())
}

// ---------- ghi / xoá view ----------

/// Sinh vị trí tiếp theo cho view mới của một bảng.
async fn next_position(pool: &PgPool, table_id: Uuid) -> Result<i32, AppError> {
    let n: i32 = sqlx::query_scalar(
        "select coalesce(max(position), -1) + 1 from db_views where table_id = $1",
    )
    .bind(table_id)
    .fetch_one(pool)
    .await?;
    Ok(n)
}

/// View mặc định "Lưới chính" tạo sẵn cho bảng mới (G3 không có view).
pub async fn create_default_grid_view(pool: &PgPool, table_id: Uuid) -> Result<(), AppError> {
    sqlx::query(
        "insert into db_views (table_id, name, view_type, config, position)
         values ($1, 'Lưới chính', 'grid', '{}'::jsonb, 0)
         on conflict (table_id, name) do nothing",
    )
    .bind(table_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn create_view(
    pool: &PgPool,
    schema: &TableSchema,
    user: Uuid,
    name: &str,
    view_type: &str,
    config: &Value,
) -> Result<Uuid, String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 80 {
        return Err("tên dạng xem cần 1–80 ký tự".into());
    }
    if !VIEW_TYPES.contains(&view_type) {
        return Err(format!("kiểu dạng xem {view_type} không hỗ trợ"));
    }
    let cfg = ViewConfig::parse(config)?;
    validate_config(schema, view_type, &cfg)?;
    let taken: bool = sqlx::query_scalar(
        "select exists(select 1 from db_views where table_id = $1 and name = $2)",
    )
    .bind(schema.table.id)
    .bind(name)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("lỗi tra cứu dạng xem: {e}"))?;
    if taken {
        return Err(format!("bảng đã có dạng xem tên {name}"));
    }
    let position = match next_position(pool, schema.table.id).await {
        Ok(p) => p,
        Err(e) => return Err(format!("lỗi thứ tự dạng xem: {:#}", e.0)),
    };
    let id: Uuid = sqlx::query_scalar(
        "insert into db_views (table_id, name, view_type, config, position, created_by)
         values ($1, $2, $3, $4, $5, $6) returning id",
    )
    .bind(schema.table.id)
    .bind(name)
    .bind(view_type)
    .bind(cfg.to_value())
    .bind(position)
    .bind(user)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("lỗi tạo dạng xem: {e}"))?;
    Ok(id)
}

/// Quy tắc khóa: view bị khóa thì chỉ người có base.admin sửa được cấu hình.
pub fn check_modifiable(view: &ViewRow, is_admin: bool) -> Result<(), String> {
    if view.is_locked && !is_admin {
        return Err(format!(
            "dạng xem {} đã bị khóa cấu hình, chỉ quản trị viên được sửa",
            view.name
        ));
    }
    Ok(())
}

pub async fn rename_view(
    pool: &PgPool,
    view: &ViewRow,
    is_admin: bool,
    new_name: &str,
) -> Result<(), String> {
    check_modifiable(view, is_admin)?;
    let name = new_name.trim();
    if name.is_empty() || name.chars().count() > 80 {
        return Err("tên dạng xem cần 1–80 ký tự".into());
    }
    sqlx::query("update db_views set name = $2, updated_at = now() where id = $1")
        .bind(view.id)
        .bind(name)
        .execute(pool)
        .await
        .map_err(|e| format!("lỗi đổi tên dạng xem: {e}"))?;
    Ok(())
}

pub async fn save_view_config(
    pool: &PgPool,
    schema: &TableSchema,
    view: &ViewRow,
    is_admin: bool,
    config: &Value,
) -> Result<ViewConfig, String> {
    check_modifiable(view, is_admin)?;
    let cfg = ViewConfig::parse(config)?;
    validate_config(schema, &view.view_type, &cfg)?;
    sqlx::query("update db_views set config = $2, updated_at = now() where id = $1")
        .bind(view.id)
        .bind(cfg.to_value())
        .execute(pool)
        .await
        .map_err(|e| format!("lỗi lưu cấu hình: {e}"))?;
    Ok(cfg)
}

pub async fn delete_view(pool: &PgPool, view: &ViewRow, is_admin: bool) -> Result<(), String> {
    check_modifiable(view, is_admin)?;
    sqlx::query("delete from db_views where id = $1")
        .bind(view.id)
        .execute(pool)
        .await
        .map_err(|e| format!("lỗi xoá dạng xem: {e}"))?;
    Ok(())
}

pub async fn set_locked(pool: &PgPool, view: &ViewRow, locked: bool) -> Result<(), AppError> {
    sqlx::query("update db_views set is_locked = $2, updated_at = now() where id = $1")
        .bind(view.id)
        .bind(locked)
        .execute(pool)
        .await?;
    Ok(())
}

// ---------- chia sẻ link chỉ đọc ----------

/// Bật chia sẻ: sinh token ngẫu nhiên, chỉ lưu SHA-256 trong DB.
pub async fn enable_share(pool: &PgPool, view: &ViewRow) -> Result<String, String> {
    // G18: bảng mirror federation không bật link chia sẻ công khai — nội dung
    // chỉ dành cho máy chủ được bên gốc tin tưởng, không xuất bản lại ra ngoài.
    if let Err(e) = crate::federation::ensure_table_writable(pool, view.table_id).await {
        return Err(format!("{:#}", e.0));
    }
    let token = crate::auth::new_session_token();
    sqlx::query(
        "update db_views set share_token_hash = $2, shared_at = now(), updated_at = now() where id = $1",
    )
    .bind(view.id)
    .bind(crate::auth::token_hash(&token))
    .execute(pool)
    .await
    .map_err(|e| format!("lỗi bật chia sẻ: {e}"))?;
    Ok(token)
}

/// Tắt chia sẻ: đường link cũ lập tức hết dùng (token không còn khớp hash).
pub async fn disable_share(pool: &PgPool, view: &ViewRow) -> Result<(), String> {
    sqlx::query("update db_views set share_token_hash = null, shared_at = null, updated_at = now() where id = $1")
        .bind(view.id)
        .execute(pool)
        .await
        .map_err(|e| format!("lỗi tắt chia sẻ: {e}"))?;
    Ok(())
}

/// Tra cứu view từ token chia sẻ; None khi tắt hoặc token sai.
pub async fn resolve_share(pool: &PgPool, token: &str) -> Result<Option<ViewRow>, AppError> {
    let row = sqlx::query_as::<_, ViewRow>(
        "select id, table_id, name, view_type, config, position, is_locked, share_token_hash
         from db_views where share_token_hash = $1",
    )
    .bind(crate::auth::token_hash(token))
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

// ---------- tùy chọn hiển thị theo người dùng ----------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DisplayPrefs {
    /// Các cột bị ẩn (key trường).
    #[serde(default)]
    pub hidden: Vec<String>,
    /// Độ rộng cột theo key: pixels.
    #[serde(default)]
    pub widths: std::collections::HashMap<String, i64>,
    /// compact / normal / tall.
    #[serde(default = "default_row_height")]
    pub row_height: String,
}

fn default_row_height() -> String {
    "normal".into()
}

impl Default for DisplayPrefs {
    fn default() -> Self {
        Self {
            hidden: vec![],
            widths: Default::default(),
            row_height: default_row_height(),
        }
    }
}

impl DisplayPrefs {
    pub fn parse(v: &Value) -> Self {
        serde_json::from_value(v.clone()).unwrap_or_default()
    }

    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Object(Default::default()))
    }
}

pub async fn get_view_prefs(
    pool: &PgPool,
    user: Uuid,
    view_id: Uuid,
) -> Result<DisplayPrefs, AppError> {
    let prefs: Option<Value> =
        sqlx::query_scalar("select prefs from view_prefs where user_id = $1 and view_id = $2")
            .bind(user)
            .bind(view_id)
            .fetch_optional(pool)
            .await?;
    Ok(prefs.as_ref().map(DisplayPrefs::parse).unwrap_or_default())
}

pub async fn set_view_prefs(
    pool: &PgPool,
    user: Uuid,
    view_id: Uuid,
    prefs: &DisplayPrefs,
) -> Result<(), AppError> {
    sqlx::query(
        "insert into view_prefs (user_id, view_id, prefs, updated_at)
         values ($1, $2, $3, now())
         on conflict (user_id, view_id) do update set prefs = $3, updated_at = now()",
    )
    .bind(user)
    .bind(view_id)
    .bind(prefs.to_value())
    .execute(pool)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{FieldRow, TableRow};
    use serde_json::json;

    /// Một schema mẫu: bảng kho hàng với đủ loại trường hay dùng.
    fn sample_schema() -> TableSchema {
        let field = |key: &str, name: &str, t: &str, config: Value| FieldRow {
            id: Uuid::new_v4(),
            table_id: Uuid::nil(),
            key: key.into(),
            name: name.into(),
            field_type: t.into(),
            config,
            is_primary: false,
            required: false,
            position: 0,
        };
        TableSchema {
            table: TableRow {
                id: Uuid::nil(),
                base_id: Uuid::nil(),
                name: "Sản phẩm".into(),
                physical_name: "rec_abc".into(),
                e2ee_base: false,
            },
            fields: vec![
                FieldRow {
                    is_primary: true,
                    ..field("ten_sp", "Tên sản phẩm", "single_line", json!({}))
                },
                field(
                    "trang_thai",
                    "Trạng thái",
                    "single_select",
                    json!({"options": ["moi", "dang_ban", "ngung"]}),
                ),
                field(
                    "nhan",
                    "Nhãn",
                    "multi_select",
                    json!({"options": ["giamgia", "noibat"]}),
                ),
                field("so_luong", "Số lượng", "number", json!({})),
                field("gia_ban", "Giá bán", "currency", json!({})),
                field("con_hang", "Còn hàng", "checkbox", json!({})),
                field("han_dung", "Hạn dùng", "date", json!({})),
                field("nhap_kho", "Nhập kho", "datetime", json!({})),
                field("tep", "Tệp đính kèm", "attachment", json!({})),
                field("nguoi_pt", "Người phụ trách", "user", json!({})),
                field(
                    "gia_tri",
                    "Giá trị",
                    "formula",
                    json!({"expression": "so_luong * 2"}),
                ),
                field("created_at", "Thời điểm tạo", "created_time", json!({})),
            ],
        }
    }

    #[test]
    fn view_types_cover_roadmap() {
        assert_eq!(
            VIEW_TYPES,
            &["grid", "kanban", "gallery", "calendar", "form"]
        );
        assert_eq!(view_type_label("kanban"), "Kanban");
        assert_eq!(view_type_label("khong-co"), "Dạng xem");
    }

    #[test]
    fn config_parses_from_json_with_defaults() {
        let cfg = ViewConfig::parse(&json!({
            "filters": [{"field": "so_luong", "op": "gte", "value": 10}],
            "sorts": [{"field": "ten_sp", "dir": "asc"}],
            "group_field": "trang_thai"
        }))
        .unwrap();
        assert_eq!(cfg.filters.len(), 1);
        assert_eq!(cfg.sorts[0].dir, "asc");
        assert_eq!(cfg.group_field.as_deref(), Some("trang_thai"));
        assert!(!cfg.form_public);
        // Object rỗng parse thành mặc định trống.
        let empty = ViewConfig::parse(&json!({})).unwrap();
        assert!(empty.filters.is_empty());
        // Giá trị lạ bị từ chối rõ ràng.
        assert!(ViewConfig::parse(&json!("khong phai object")).is_err());
    }

    #[test]
    fn filter_validation_rejects_bad_field_op_value() {
        let schema = sample_schema();
        // Đủ điều kiện hợp lệ.
        assert!(validate_filter_cond(
            &schema,
            &FilterCond {
                field: "so_luong".into(),
                op: "gte".into(),
                value: json!(10),
            }
        )
        .is_ok());
        // Trường không tồn tại.
        assert!(validate_filter_cond(
            &schema,
            &FilterCond {
                field: "khong_co".into(),
                op: "eq".into(),
                value: json!(1),
            }
        )
        .is_err());
        // Toán tử sai kiểu cho number.
        assert!(validate_filter_cond(
            &schema,
            &FilterCond {
                field: "so_luong".into(),
                op: "contains".into(),
                value: json!("mười"),
            }
        )
        .is_err());
        // Giá trị select ngoài danh sách.
        assert!(validate_filter_cond(
            &schema,
            &FilterCond {
                field: "trang_thai".into(),
                op: "eq".into(),
                value: json!("tuyet"),
            }
        )
        .is_err());
        // Thiếu giá trị với toán tử cần giá trị.
        assert!(validate_filter_cond(
            &schema,
            &FilterCond {
                field: "ten_sp".into(),
                op: "contains".into(),
                value: json!(null),
            }
        )
        .is_err());
        // is_empty không cần giá trị.
        assert!(validate_filter_cond(
            &schema,
            &FilterCond {
                field: "tep".into(),
                op: "is_empty".into(),
                value: json!(null),
            }
        )
        .is_ok());
    }

    #[test]
    fn config_validation_per_view_type() {
        let schema = sample_schema();
        // Kanban bắt buộc nhóm theo select / user.
        assert!(validate_config(&schema, "kanban", &ViewConfig::default()).is_err());
        let ok_kanban = ViewConfig {
            group_field: Some("trang_thai".into()),
            ..Default::default()
        };
        assert!(validate_config(&schema, "kanban", &ok_kanban).is_ok());
        let bad_group = ViewConfig {
            group_field: Some("so_luong".into()),
            ..Default::default()
        };
        assert!(validate_config(&schema, "kanban", &bad_group).is_err());
        // Calendar cần trường ngày.
        assert!(validate_config(&schema, "calendar", &ViewConfig::default()).is_err());
        let cal = ViewConfig {
            date_field: Some("han_dung".into()),
            ..Default::default()
        };
        assert!(validate_config(&schema, "calendar", &cal).is_ok());
        let cal_bad = ViewConfig {
            date_field: Some("ten_sp".into()),
            ..Default::default()
        };
        assert!(validate_config(&schema, "calendar", &cal_bad).is_err());
        // Gallery: card_field phải là attachment.
        let gal_bad = ViewConfig {
            card_field: Some("ten_sp".into()),
            ..Default::default()
        };
        assert!(validate_config(&schema, "gallery", &gal_bad).is_err());
        // Form: cần trường nhập được.
        assert!(validate_config(&schema, "form", &ViewConfig::default()).is_err());
        let form_bad = ViewConfig {
            form_fields: vec!["created_at".into()],
            ..Default::default()
        };
        assert!(validate_config(&schema, "form", &form_bad).is_err());
        let form_ok = ViewConfig {
            form_fields: vec!["ten_sp".into(), "so_luong".into()],
            ..Default::default()
        };
        assert!(validate_config(&schema, "form", &form_ok).is_ok());
        // Grid: nhóm là tuỳ chọn.
        assert!(validate_config(&schema, "grid", &ViewConfig::default()).is_ok());
    }

    #[test]
    fn ops_cover_meaningful_types() {
        let schema = sample_schema();
        for key in [
            "ten_sp",
            "so_luong",
            "han_dung",
            "con_hang",
            "trang_thai",
            "nhan",
            "tep",
        ] {
            let f = schema.field(key).unwrap();
            assert!(
                !ops_for_field(&f.field_type).is_empty(),
                "{key} thiếu toán tử"
            );
        }
    }

    #[test]
    fn display_prefs_roundtrip() {
        let mut prefs = DisplayPrefs::default();
        prefs.hidden.push("mo_ta".into());
        prefs.widths.insert("ten_sp".into(), 220);
        prefs.row_height = "compact".into();
        let v = prefs.to_value();
        assert_eq!(DisplayPrefs::parse(&v).hidden, vec!["mo_ta".to_owned()]);
        assert_eq!(DisplayPrefs::parse(&v).widths["ten_sp"], 220);
        assert_eq!(DisplayPrefs::parse(&v).row_height, "compact");
        // JSON lạ trở về mặc định an toàn.
        let fallback = DisplayPrefs::parse(&json!("sai"));
        assert!(fallback.hidden.is_empty());
        assert_eq!(fallback.row_height, "normal");
    }

    #[test]
    fn lock_rule_blocks_non_admin() {
        let mut view = ViewRow {
            id: Uuid::nil(),
            table_id: Uuid::nil(),
            name: "Quan trọng".into(),
            view_type: "grid".into(),
            config: json!({}),
            position: 0,
            is_locked: true,
            share_token_hash: None,
        };
        assert!(check_modifiable(&view, false).is_err());
        assert!(check_modifiable(&view, true).is_ok());
        view.is_locked = false;
        assert!(check_modifiable(&view, false).is_ok());
    }
}
