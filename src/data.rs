//! Lõi dữ liệu G3: base → table → field → record.
//!
//! Mỗi bảng dữ liệu có một bảng vật lý `rec_<hex32>` riêng, dựng bằng DDL
//! động khi tạo bảng. Dữ liệu thường nằm ở cột riêng (`f_<key>`); trường động
//! (select, attachment, link) và trường tính toán nằm trong cột JSONB `data`.
//! Bản ghi dùng soft delete (`deleted_at`) để có thùng rác và khôi phục.
//!
//! DDL động chỉ chứa định danh nội bộ (tên bảng hex, key trường đã qua
//! `valid_key`); mọi giá trị người dùng đi qua tham số bind — không nối chuỗi.

use serde::Deserialize;
use serde::Serialize;
use serde_json::{Map, Value};
use sqlx::postgres::PgArguments;
use sqlx::PgPool;
use sqlx::{AssertSqlSafe, Column, Row};
use uuid::Uuid;

use crate::error::AppError;
use crate::fields;

// ---------- mô hình đọc từ DB ----------

#[derive(sqlx::FromRow)]
pub struct TableRow {
    pub id: Uuid,
    #[allow(dead_code)] // base_id cần cho tra cứu base của bảng ở UI.
    pub base_id: Uuid,
    pub name: String,
    pub physical_name: String,
    /// Bảng thuộc base E2EE: dữ liệu từng bản ghi là ciphertext client mã
    /// hoá; server không validate giá trị plaintext (G13, audit V2-1).
    #[sqlx(default)]
    pub e2ee_base: bool,
}

#[derive(sqlx::FromRow)]
pub struct FieldRow {
    pub id: Uuid,
    #[allow(dead_code)] // table_id dùng đối chiếu khi kiểm tra field thuộc bảng.
    pub table_id: Uuid,
    pub key: String,
    pub name: String,
    pub field_type: String,
    pub config: Value,
    pub is_primary: bool,
    pub required: bool,
    pub position: i32,
}

/// Bảng + toàn bộ trường của nó, tải một lần cho mỗi thao tác trên bảng.
pub struct TableSchema {
    pub table: TableRow,
    pub fields: Vec<FieldRow>,
}

impl TableSchema {
    pub fn field(&self, key: &str) -> Option<&FieldRow> {
        self.fields.iter().find(|f| f.key == key)
    }

    /// Trường chính dùng làm nhãn bản ghi; thiếu thì dùng cột id.
    pub fn primary_field(&self) -> Option<&FieldRow> {
        self.fields.iter().find(|f| f.is_primary)
    }
}

pub async fn load_schema(pool: &PgPool, table_id: Uuid) -> Result<Option<TableSchema>, AppError> {
    let table = sqlx::query_as::<_, TableRow>(
        "select id, base_id, name, physical_name, e2ee_base from db_tables where id = $1",
    )
    .bind(table_id)
    .fetch_optional(pool)
    .await?;
    let Some(table) = table else {
        return Ok(None);
    };
    let fields = sqlx::query_as::<_, FieldRow>(
        "select id, table_id, key, name, field_type, config, is_primary, required, position
         from fields where table_id = $1 order by position, created_at",
    )
    .bind(table_id)
    .fetch_all(pool)
    .await?;
    Ok(Some(TableSchema { table, fields }))
}

// ---------- tạo / xoá bảng vật lý ----------

/// Sinh tên bảng vật lý không thể đoán từ tên người dùng đặt: rec_<hex32>.
fn new_physical_name() -> String {
    use rand_core::{OsRng, RngCore};
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    format!("rec_{}", crate::auth::hex32(&bytes))
}

/// DDL tạo bảng vật lý: cột hệ thống + cột riêng cho từng trường vô hướng.
fn create_table_ddl(physical_name: &str, defs: &[FieldDef]) -> String {
    let mut cols = vec![
        "id uuid primary key default gen_random_uuid()".to_owned(),
        "data jsonb not null default '{}'::jsonb".to_owned(),
        "created_at timestamptz not null default now()".to_owned(),
        "modified_at timestamptz not null default now()".to_owned(),
        "created_by uuid".to_owned(),
        "modified_by uuid".to_owned(),
        "deleted_at timestamptz".to_owned(),
        // V2-10: xoá vĩnh viễn = soft-delete hai tầng; mốc này truyền qua
        // delta sync federation để mirror gỡ bản ghi đúng lúc.
        "purged_at timestamptz".to_owned(),
        "seq bigint generated always as identity unique".to_owned(),
    ];
    for def in defs {
        if let Some(ddl) = fields::ddl_for(&def.key, &def.field_type) {
            cols.push(ddl);
        }
    }
    format!("create table {physical_name} ({})", cols.join(", "))
}

// ---------- API: base ----------

#[derive(sqlx::FromRow)]
pub struct BaseRow {
    pub id: Uuid,
    pub name: String,
    pub description: String,
}

pub async fn create_base(
    pool: &PgPool,
    owner: Uuid,
    name: &str,
    description: &str,
) -> Result<Uuid, AppError> {
    let id: Uuid = sqlx::query_scalar(
        "insert into bases (name, description, owner_id) values ($1, $2, $3) returning id",
    )
    .bind(name)
    .bind(description)
    .bind(owner)
    .fetch_one(pool)
    .await?;
    Ok(id)
}

pub async fn list_bases(pool: &PgPool) -> Result<Vec<BaseRow>, AppError> {
    let rows = sqlx::query_as::<_, BaseRow>(
        "select id, name, description from bases order by created_at desc",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

// ---------- API: table ----------

/// Định nghĩa trường gửi từ API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FieldDef {
    pub key: String,
    pub name: String,
    pub field_type: String,
    #[serde(default)]
    pub config: Value,
    #[serde(default)]
    pub is_primary: bool,
    #[serde(default)]
    pub required: bool,
}

impl FieldDef {
    fn system(key: &str, name: &str, field_type: &str) -> Self {
        Self {
            key: key.into(),
            name: name.into(),
            field_type: field_type.into(),
            config: Value::Object(Map::new()),
            is_primary: false,
            required: false,
        }
    }
}

/// Bốn trường hệ thống tự sinh có sẵn ở mọi bảng, theo mô hình NocoDB.
pub const SYSTEM_FIELD_KEYS: &[&str] = &["created_at", "modified_at", "created_by", "modified_by"];

pub async fn create_table(
    pool: &PgPool,
    base_id: Uuid,
    name: &str,
    field_defs: &[FieldDef],
) -> Result<Uuid, AppError> {
    if field_defs.is_empty() {
        return Err(AppError(anyhow::anyhow!("bảng cần ít nhất một trường")));
    }
    let primary_count = field_defs.iter().filter(|f| f.is_primary).count();
    if primary_count != 1 {
        return Err(AppError(anyhow::anyhow!("bảng cần đúng một trường chính")));
    }
    for def in field_defs {
        check_field_def(def)?;
    }

    let physical = new_physical_name();
    let mut tx = pool.begin().await?;
    let position: i32 = sqlx::query_scalar(
        "select coalesce(max(position), -1) + 1 from db_tables where base_id = $1",
    )
    .bind(base_id)
    .fetch_one(&mut *tx)
    .await?;
    let table_id: Uuid = sqlx::query_scalar(
        "insert into db_tables (base_id, name, physical_name, position)
         values ($1, $2, $3, $4) returning id",
    )
    .bind(base_id)
    .bind(name)
    .bind(&physical)
    .bind(position)
    .fetch_one(&mut *tx)
    .await?;

    // Trường người dùng + 4 trường hệ thống tự sinh.
    let mut all: Vec<FieldDef> = field_defs.to_vec();
    all.push(FieldDef::system(
        "created_at",
        "Thời điểm tạo",
        "created_time",
    ));
    all.push(FieldDef::system(
        "modified_at",
        "Thời điểm sửa cuối",
        "modified_time",
    ));
    all.push(FieldDef::system("created_by", "Người tạo", "created_by"));
    all.push(FieldDef::system(
        "modified_by",
        "Người sửa cuối",
        "modified_by",
    ));
    for (i, def) in all.iter().enumerate() {
        sqlx::query(
            "insert into fields (table_id, key, name, field_type, config, is_primary, required, position)
             values ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(table_id)
        .bind(&def.key)
        .bind(&def.name)
        .bind(&def.field_type)
        .bind(&def.config)
        .bind(def.is_primary)
        .bind(def.required)
        .bind(i as i32)
        .execute(&mut *tx)
        .await?;
    }

    sqlx::query(AssertSqlSafe(create_table_ddl(&physical, &all)))
        .execute(&mut *tx)
        .await?;
    sqlx::query(AssertSqlSafe(format!(
        "create index {physical}_data_gin on {physical} using gin (data)"
    )))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    // Bảng mới có ngay một view lưới mặc định để mở được từ G4.
    crate::views::create_default_grid_view(pool, table_id).await?;
    Ok(table_id)
}

fn check_field_def(def: &FieldDef) -> Result<(), AppError> {
    if !fields::valid_key(&def.key) {
        return Err(AppError(anyhow::anyhow!(
            "key trường {} không hợp lệ (chữ thường, số, gạch dưới, không bắt đầu bằng số)",
            def.key
        )));
    }
    if !fields::is_valid_type(&def.field_type) {
        return Err(AppError(anyhow::anyhow!(
            "kiểu trường {} không hỗ trợ",
            def.field_type
        )));
    }
    if fields::AUTO_TYPES.contains(&def.field_type.as_str()) {
        return Err(AppError(anyhow::anyhow!(
            "trường tự sinh {} được thêm sẵn ở mọi bảng",
            def.key
        )));
    }
    fields::validate_config(&def.key, &def.field_type, &def.config)
        .map_err(|e| AppError(anyhow::anyhow!(e)))?;
    Ok(())
}

pub async fn list_tables(pool: &PgPool, base_id: Uuid) -> Result<Vec<TableRow>, AppError> {
    let rows = sqlx::query_as::<_, TableRow>(
        "select id, base_id, name, physical_name from db_tables where base_id = $1 order by position",
    )
    .bind(base_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn rename_table(pool: &PgPool, table_id: Uuid, new_name: &str) -> Result<(), AppError> {
    // G18: bảng mirror federation giữ nguyên cấu trúc gốc.
    crate::federation::ensure_table_writable(pool, table_id).await?;
    sqlx::query("update db_tables set name = $2 where id = $1")
        .bind(table_id)
        .bind(new_name)
        .execute(pool)
        .await?;
    Ok(())
}

/// Xoá hẳn bảng: DROP bảng vật lý, dọn mọi thứ treo theo table_id, rồi xoá
/// metadata. FK cascade đã lo db_views / comments / comment_reads / activities /
/// table_prefs / webhook / automation / dash_table_stats — xoá tường minh để
/// rõ ý và không phụ thuộc thứ tự; widget dashboard tham chiếu qua config
/// JSONB nên phải dọn theo tay.
pub async fn drop_table(pool: &PgPool, table_id: Uuid) -> Result<(), AppError> {
    // G18: bảng mirror federation gỡ qua federation, không xoá tay.
    crate::federation::ensure_table_writable(pool, table_id).await?;
    let schema = load_schema(pool, table_id)
        .await?
        .ok_or_else(|| AppError(anyhow::anyhow!("bảng không tồn tại")))?;
    let physical = schema.table.physical_name;
    let mut tx = pool.begin().await?;
    sqlx::query(
        "delete from record_links where target_table_id = $1 or exists (
        select 1 from fields f where f.id = record_links.field_id and f.table_id = $1
    )",
    )
    .bind(table_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query("delete from db_views where table_id = $1")
        .bind(table_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("delete from comments where table_id = $1")
        .bind(table_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("delete from comment_reads where table_id = $1")
        .bind(table_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("delete from activities where table_id = $1")
        .bind(table_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("delete from table_prefs where table_id = $1")
        .bind(table_id)
        .execute(&mut *tx)
        .await?;
    // Widget dashboard giữ table_id trong config JSONB — không có FK, dọn tay.
    sqlx::query("delete from dash_widgets where config->>'table_id' = $1")
        .bind(table_id.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query("delete from fields where table_id = $1")
        .bind(table_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("delete from db_tables where id = $1")
        .bind(table_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(AssertSqlSafe(format!("drop table if exists {physical}")))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

// ---------- API: field ----------

pub async fn add_field(pool: &PgPool, table_id: Uuid, def: &FieldDef) -> Result<Uuid, AppError> {
    // G18: bảng mirror federation đổi cấu trúc theo máy chủ gốc.
    crate::federation::ensure_table_writable(pool, table_id).await?;
    check_field_def(def)?;
    let schema = load_schema(pool, table_id)
        .await?
        .ok_or_else(|| AppError(anyhow::anyhow!("bảng không tồn tại")))?;
    if schema.fields.iter().any(|f| f.key == def.key) {
        return Err(AppError(anyhow::anyhow!(
            "key trường {} đã tồn tại",
            def.key
        )));
    }

    let position: i32 = sqlx::query_scalar(
        "select coalesce(max(position), -1) + 1 from fields where table_id = $1",
    )
    .bind(table_id)
    .fetch_one(pool)
    .await?;

    let mut tx = pool.begin().await?;
    let field_id: Uuid = sqlx::query_scalar(
        "insert into fields (table_id, key, name, field_type, config, is_primary, required, position)
         values ($1, $2, $3, $4, $5, $6, $7, $8) returning id",
    )
    .bind(table_id)
    .bind(&def.key)
    .bind(&def.name)
    .bind(&def.field_type)
    .bind(&def.config)
    .bind(false)
    .bind(def.required)
    .bind(position)
    .fetch_one(&mut *tx)
    .await?;
    if let Some(ddl) = fields::ddl_for(&def.key, &def.field_type) {
        sqlx::query(AssertSqlSafe(format!(
            "alter table {} add column {ddl}",
            schema.table.physical_name
        )))
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(field_id)
}

pub async fn remove_field(pool: &PgPool, table_id: Uuid, field_id: Uuid) -> Result<(), AppError> {
    // G18: bảng mirror federation đổi cấu trúc theo máy chủ gốc.
    crate::federation::ensure_table_writable(pool, table_id).await?;
    let schema = load_schema(pool, table_id)
        .await?
        .ok_or_else(|| AppError(anyhow::anyhow!("bảng không tồn tại")))?;
    let Some(f) = schema.fields.iter().find(|f| f.id == field_id) else {
        return Err(AppError(anyhow::anyhow!("trường không tồn tại")));
    };
    if SYSTEM_FIELD_KEYS.contains(&f.key.as_str()) {
        return Err(AppError(anyhow::anyhow!(
            "không thể xoá trường hệ thống {}",
            f.key
        )));
    }
    if f.is_primary {
        return Err(AppError(anyhow::anyhow!(
            "không thể xoá trường chính {}",
            f.key
        )));
    }
    let physical = schema.table.physical_name;
    let mut tx = pool.begin().await?;
    sqlx::query("delete from fields where id = $1")
        .bind(field_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(AssertSqlSafe(format!(
        "alter table {physical} drop column if exists {}",
        fields::column_name(&f.key)
    )))
    .execute(&mut *tx)
    .await?;
    // V2-27: view còn sort/filter/group theo field vừa xoá thì mọi lần load
    // Err → 500 cho cả nhóm dùng view. Dọn ngay trong cùng transaction: bỏ
    // đúng mục dính tới field, giữ nguyên phần còn lại của config.
    let views: Vec<(Uuid, String)> = sqlx::query_as(
        "select id, config from db_views v
         join db_tables t on t.id = v.table_id where t.id = $1",
    )
    .bind(table_id)
    .fetch_all(&mut *tx)
    .await?;
    for (vid, cfg_json) in views {
        if let Ok(mut cfg) = serde_json::from_str::<serde_json::Value>(&cfg_json) {
            let mut changed = false;
            for key in ["sorts", "filters"] {
                if let Some(arr) = cfg.get_mut(key).and_then(|v| v.as_array_mut()) {
                    let before = arr.len();
                    arr.retain(|item| {
                        item.get("field").and_then(|f| f.as_str()) != Some(f.key.as_str())
                    });
                    if arr.len() != before {
                        changed = true;
                    }
                }
            }
            for key in ["group_field", "card_field", "date_field"] {
                if cfg.get(key).and_then(|v| v.as_str()) == Some(f.key.as_str()) {
                    cfg.as_object_mut().unwrap().remove(key);
                    changed = true;
                }
            }
            if let Some(arr) = cfg.get_mut("form_fields").and_then(|v| v.as_array_mut()) {
                let before = arr.len();
                arr.retain(|v| v.as_str() != Some(f.key.as_str()));
                if arr.len() != before {
                    changed = true;
                }
            }
            if changed {
                let _ = sqlx::query("update db_views set config = $2 where id = $1")
                    .bind(vid)
                    .bind(cfg.to_string())
                    .execute(&mut *tx)
                    .await;
            }
        }
    }
    tx.commit().await?;
    Ok(())
}

// ---------- API: record ----------

/// Một bản ghi trả về cho API: id + nhãn + dữ liệu các trường.
#[derive(Serialize)]
pub struct RecordOut {
    pub id: Uuid,
    /// Giá trị trường chính (hoặc id) — nhãn bản ghi dùng ở UI và danh sách.
    pub label: Value,
    pub data: Map<String, Value>,
    pub created_at: String,
    pub modified_at: String,
}

/// Một điều kiện lọc dạng chồng: trường + toán tử + giá trị (xem views.rs cho
/// danh sách toán tử hợp lệ theo kiểu trường).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FilterCond {
    pub field: String,
    pub op: String,
    pub value: Value,
}

/// Một mức sắp xếp trong stack của view; cuối luôn là id làm khóa phụ ổn định.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SortSpec {
    pub field: String,
    #[serde(default = "default_sort_dir")]
    pub dir: String,
}

fn default_sort_dir() -> String {
    "asc".into()
}

/// Điều kiện danh sách bản ghi: sắp xếp chồng + lọc chồng + cursor.
pub struct ListParams {
    /// Stack sắp xếp; rỗng thì lấy created_at desc.
    pub sorts: Vec<SortSpec>,
    pub limit: i64,
    /// Con trỏ của dòng cuối khối trước: giá trị các cột sắp xếp theo thứ tự + id.
    pub cursor: Option<(Vec<Value>, Uuid)>,
    /// Chỉ lấy thùng rác thay vì bản ghi sống.
    pub trashed: bool,
    /// Lọc theo giá trị trường chính chứa chuỗi (tìm kiếm nhanh).
    pub search: Option<String>,
    /// Bộ lọc dạng chồng (AND), áp cùng lúc với `search`.
    pub filters: Vec<FilterCond>,
}

impl Default for ListParams {
    fn default() -> Self {
        Self {
            sorts: vec![SortSpec {
                field: "created_at".into(),
                dir: "desc".into(),
            }],
            limit: 100,
            cursor: None,
            trashed: false,
            search: None,
            filters: vec![],
        }
    }
}

impl ListParams {
    /// Stack sắp xếp hiệu dụng: luôn có ít nhất một mức + id ở cuối.
    fn effective_sorts(&self, schema: &TableSchema) -> Result<Vec<SortSpec>, AppError> {
        let base = if self.sorts.is_empty() {
            vec![SortSpec {
                field: "created_at".into(),
                dir: "desc".into(),
            }]
        } else {
            self.sorts.clone()
        };
        for s in &base {
            sort_column(schema, &s.field)?;
        }
        Ok(base)
    }
}

/// Biểu thức cột vật lý dùng trong lọc theo kiểu trường.
enum FilterCol {
    /// Cột riêng f_<key>, kèm kiểu Postgres để cast giá trị bind.
    Own { col: String, pg_type: &'static str },
    /// Cột hệ thống của bảng (created_at, seq, created_by…).
    System { col: String, pg_type: &'static str },
    /// data->>'key' — so sánh dạng text.
    JsonText(String),
    /// data->'key' — so sánh trực tiếp giá trị JSON (mảng, số).
    JsonValue(String),
}

fn filter_col(schema: &TableSchema, key: &str) -> Result<FilterCol, String> {
    let f = schema
        .field(key)
        .ok_or_else(|| format!("trường lọc {key} không tồn tại"))?;
    let col = fields::column_name(&f.key);
    Ok(match f.field_type.as_str() {
        "single_line" | "long_text" => FilterCol::Own {
            col,
            pg_type: "text",
        },
        "number" => FilterCol::Own {
            col,
            pg_type: "bigint",
        },
        "decimal" | "currency" | "percent" | "duration" => FilterCol::Own {
            col,
            pg_type: "float8",
        },
        "date" => FilterCol::Own {
            col,
            pg_type: "date",
        },
        "datetime" => FilterCol::Own {
            col,
            pg_type: "timestamptz",
        },
        "checkbox" => FilterCol::Own {
            col,
            pg_type: "boolean",
        },
        "user" => FilterCol::Own {
            col,
            pg_type: "uuid",
        },
        "auto_number" => FilterCol::System {
            col: "seq".into(),
            pg_type: "bigint",
        },
        "created_time" => FilterCol::System {
            col: "created_at".into(),
            pg_type: "timestamptz",
        },
        "modified_time" => FilterCol::System {
            col: "modified_at".into(),
            pg_type: "timestamptz",
        },
        "created_by" => FilterCol::System {
            col: "created_by".into(),
            pg_type: "uuid",
        },
        "modified_by" => FilterCol::System {
            col: "modified_by".into(),
            pg_type: "uuid",
        },
        "single_select" | "formula" | "rollup" => {
            FilterCol::JsonText(format!("data->>'{}'", f.key))
        }
        "multi_select" | "lookup" | "attachment" | "link_to_record" => {
            FilterCol::JsonValue(format!("data->'{}'", f.key))
        }
        other => return Err(format!("kiểu trường {other} không hỗ trợ lọc")),
    })
}

/// Sinh điều kiện SQL tham số hoá cho một điều kiện lọc; giá trị bind được
/// đẩy vào `binds`, placeholder lấy số theo vị trí trong đó.
/// Gọi views::validate_filter_cond trước để chắc chắn cặp (op, value) hợp lệ.
fn filter_condition(
    schema: &TableSchema,
    cond: &FilterCond,
    binds: &mut Vec<Value>,
) -> Result<String, String> {
    let col = filter_col(schema, &cond.field)?;
    let param = |v: Value, binds: &mut Vec<Value>| -> String {
        binds.push(v);
        format!("${}", binds.len())
    };
    // Pattern LIKE từ giá trị người dùng: thoát ký tự đại diện trong CHUỔI
    // (không phải trong SQL) rồi chỉ thêm % do hệ thống kiểm soát. escape() chỉ
    // thoát chuỗi literal; hệ số thoát mặc định của Postgres là 1 ký tự '\'.
    let like_param = |v: &Value, binds: &mut Vec<Value>| -> String {
        match v.as_str() {
            Some(s) => {
                let escaped: String = s
                    .replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_");
                param(Value::String(escaped), binds)
            }
            None => param(v.clone(), binds),
        }
    };
    Ok(match (&col, cond.op.as_str()) {
        // Text trên JSONB (select / formula / rollup): so sánh dạng chuỗi.
        (FilterCol::JsonText(col), "eq") => {
            let p = param(cond.value.clone(), binds);
            format!("{col} = {p}")
        }
        (FilterCol::JsonText(col), "neq") => {
            let p = param(cond.value.clone(), binds);
            format!("{col} is distinct from {p}")
        }
        (FilterCol::JsonText(col), "contains" | "not_contains" | "starts_with") => {
            let p = like_param(&cond.value, binds);
            let pat = if cond.op == "starts_with" {
                format!("{p} || '%'")
            } else {
                format!("'%' || {p} || '%'")
            };
            let neg = if cond.op == "not_contains" {
                "not "
            } else {
                ""
            };
            format!("coalesce({col}, '') {neg}ilike {pat}")
        }
        (
            FilterCol::Own { col, pg_type } | FilterCol::System { col, pg_type },
            "contains" | "not_contains" | "starts_with",
        ) => {
            let p = like_param(&cond.value, binds);
            let pat = if cond.op == "starts_with" {
                format!("{p} || '%'")
            } else {
                format!("'%' || {p} || '%'")
            };
            let neg = if cond.op == "not_contains" {
                "not "
            } else {
                ""
            };
            format!("coalesce({col}::{pg_type}::text, '') {neg}ilike {pat}")
        }
        // So sánh trực tiếp trên cột (text / số / ngày / uuid).
        (
            FilterCol::Own { col, pg_type } | FilterCol::System { col, pg_type },
            "eq" | "neq" | "gt" | "gte" | "lt" | "lte",
        ) => {
            let p = param(cond.value.clone(), binds);
            let op = match cond.op.as_str() {
                "eq" => "=",
                "neq" => "is distinct from",
                "gt" => ">",
                "gte" => ">=",
                "lt" => "<",
                _ => "<=",
            };
            format!("{col} {op} {p}::{pg_type}")
        }
        (FilterCol::JsonText(col), "is_empty") => format!("({col} is null or {col} = '')"),
        (FilterCol::JsonText(col), "is_not_empty") => {
            format!("({col} is not null and {col} <> '')")
        }
        // Ngày: trước / sau / trong khoảng.
        (
            FilterCol::Own { col, pg_type } | FilterCol::System { col, pg_type },
            "before" | "after" | "on_or_before" | "on_or_after",
        ) => {
            let p = param(cond.value.clone(), binds);
            let op = match cond.op.as_str() {
                "before" => "<",
                "after" => ">",
                "on_or_before" => "<=",
                _ => ">=",
            };
            format!("{col} {op} {p}::{pg_type}")
        }
        // Checkbox: null coi như chưa chọn.
        (FilterCol::Own { col, .. }, "is_true") => format!("{col} is true"),
        (FilterCol::Own { col, .. }, "is_false") => format!("({col} is false or {col} is null)"),
        // Mảng JSONB (multi select / lookup / attachment / link).
        (FilterCol::JsonValue(col), "has") => {
            let p = param(cond.value.clone(), binds);
            format!("{col} @> to_jsonb({p}::text)")
        }
        (FilterCol::JsonValue(col), "not_has") => {
            let p = param(cond.value.clone(), binds);
            format!("not coalesce({col}, '[]'::jsonb) @> to_jsonb({p}::text)")
        }
        // Rỗng / không rỗng theo kiểu cột.
        (FilterCol::Own { col, .. } | FilterCol::System { col, .. }, "is_empty") => {
            format!("{col} is null")
        }
        (FilterCol::Own { col, .. } | FilterCol::System { col, .. }, "is_not_empty") => {
            format!("{col} is not null")
        }
        (FilterCol::JsonValue(col), "is_empty") => {
            format!("coalesce(jsonb_array_length({col}), 0) = 0")
        }
        (FilterCol::JsonValue(col), "is_not_empty") => {
            format!("coalesce(jsonb_array_length({col}), 0) > 0")
        }
        _ => {
            return Err(format!(
                "toán tử {} không dùng được cho trường {}",
                cond.op, cond.field
            ))
        }
    })
}

/// G16 — dựng chuỗi WHERE của một stack bộ lọc cho truy vấn tổng hợp của
/// dashboard. Dùng đúng `filter_condition` của dạng xem (G4): widget không
/// học cú pháp lọc mới, kể cả khi đè thêm bộ lọc riêng.
/// Trả về (điều kiện, bind) để ghép vào câu tổng hợp; rỗng khi không lọc.
pub fn filter_where(
    schema: &TableSchema,
    filters: &[FilterCond],
) -> Result<(String, Vec<Value>), String> {
    let mut binds: Vec<Value> = vec![];
    let parts: Vec<String> = filters
        .iter()
        .map(|c| filter_condition(schema, c, &mut binds))
        .collect::<Result<Vec<_>, _>>()?;
    Ok((parts.join(" and "), binds))
}

/// Cột vật lý + kiểu PG của một trường, dùng ghép select tổng hợp của G16.
/// Trả về (cột, pg_type); cột JSONB đã là biểu thức `data->>'key'`.
pub fn aggregate_col_typed(
    schema: &TableSchema,
    key: &str,
) -> Result<(String, &'static str), String> {
    let f = schema
        .field(key)
        .ok_or_else(|| format!("trường {key} không tồn tại"))?;
    let col = fields::column_name(&f.key);
    let t: &'static str = match f.field_type.as_str() {
        "single_line" | "long_text" => "text",
        "number" | "auto_number" => "bigint",
        "decimal" | "currency" | "percent" | "duration" => "float8",
        "date" => "date",
        "datetime" | "created_time" | "modified_time" => "timestamptz",
        "checkbox" => "boolean",
        "user" | "created_by" | "modified_by" => "uuid",
        "single_select" | "formula" | "rollup" => "text",
        _ => return Err(format!("trường {} không tổng hợp được", f.name)),
    };
    let c = match f.field_type.as_str() {
        "auto_number" => "seq".to_owned(),
        "created_time" => "created_at".to_owned(),
        "modified_time" => "modified_at".to_owned(),
        "created_by" => "created_by".to_owned(),
        "modified_by" => "modified_by".to_owned(),
        "single_select" | "formula" | "rollup" => format!("data->>'{}'", f.key),
        _ => col,
    };
    Ok((c, t))
}

/// Cột vật lý dùng để sắp xếp / cursor: ánh xạ tên logic sang cột thật.
fn sort_column(schema: &TableSchema, key: &str) -> Result<String, AppError> {
    match key {
        "created_at" | "modified_at" | "seq" | "id" => Ok(key.to_owned()),
        _ => {
            let f = schema
                .field(key)
                .ok_or_else(|| AppError(anyhow::anyhow!("trường sắp xếp {key} không tồn tại")))?;
            // V2-25: created_by/modified_by là CỘT HỆ THỐNG — trước đây rơi
            // vào nhánh JSONB data->>'key' (luôn NULL) làm sort vô tác dụng
            // và cursor phân trang trùng/skip.
            if matches!(f.field_type.as_str(), "created_by" | "modified_by") {
                return Ok(f.field_type.clone());
            }
            if fields::ddl_for(&f.key, &f.field_type).is_some() {
                Ok(fields::column_name(&f.key))
            } else if f.field_type == "auto_number" {
                Ok("seq".into())
            } else {
                // Trường JSONB sắp xếp bằng biểu thức ->>'key'.
                Ok(format!("data->>'{}'", f.key))
            }
        }
    }
}

/// Câu SELECT cột cần đọc cho một bản ghi: cột riêng + mở gói JSONB.
fn record_select(schema: &TableSchema, physical: &str) -> String {
    let mut cols: Vec<String> = vec![
        "id".into(),
        "created_at".into(),
        "modified_at".into(),
        "created_by".into(),
        "modified_by".into(),
        "seq".into(),
        "data".into(),
    ];
    for f in &schema.fields {
        if fields::ddl_for(&f.key, &f.field_type).is_some() {
            cols.push(fields::column_name(&f.key));
        }
    }
    format!("select {} from {physical}", cols.join(", "))
}

/// Đóng gói dòng vật lý thành RecordOut: gộp cột riêng + JSONB + cột tự sinh.
#[allow(clippy::too_many_arguments)]
fn pack_record(
    schema: &TableSchema,
    id: Uuid,
    created_at: chrono::DateTime<chrono::Utc>,
    modified_at: chrono::DateTime<chrono::Utc>,
    created_by: Option<Uuid>,
    modified_by: Option<Uuid>,
    seq: i64,
    data: Value,
    row_cols: &[Option<Value>],
) -> RecordOut {
    let mut map = Map::new();
    let mut data_obj = data.as_object().cloned().unwrap_or_default();
    let mut col_index = 0usize;
    for f in schema.fields.iter() {
        match f.field_type.as_str() {
            "auto_number" => {
                map.insert(f.key.clone(), Value::from(seq));
            }
            "created_time" => {
                map.insert(f.key.clone(), Value::String(created_at.to_rfc3339()));
            }
            "modified_time" => {
                map.insert(f.key.clone(), Value::String(modified_at.to_rfc3339()));
            }
            "created_by" => {
                map.insert(
                    f.key.clone(),
                    created_by
                        .map(|u| Value::String(u.to_string()))
                        .unwrap_or(Value::Null),
                );
            }
            "modified_by" => {
                map.insert(
                    f.key.clone(),
                    modified_by
                        .map(|u| Value::String(u.to_string()))
                        .unwrap_or(Value::Null),
                );
            }
            // Trường JSONB: lấy từ cột data.
            t if fields::JSONB_TYPES.contains(&t) => {
                if let Some(v) = data_obj.remove(&f.key) {
                    map.insert(f.key.clone(), v);
                }
            }
            // Trường cột riêng: lấy theo vị trí tương ứng trong row_cols.
            _ => {
                let v = row_cols
                    .get(col_index)
                    .cloned()
                    .flatten()
                    .unwrap_or(Value::Null);
                map.insert(f.key.clone(), v);
                col_index += 1;
            }
        }
    }
    let label = schema
        .primary_field()
        .and_then(|p| map.get(&p.key).cloned())
        .unwrap_or(Value::String(id.to_string()));
    RecordOut {
        id,
        label,
        data: map,
        created_at: created_at.to_rfc3339(),
        modified_at: modified_at.to_rfc3339(),
    }
}

/// Kiểm tra dữ liệu ghi: chỉ nhận key là trường hợp lệ, không nhận trường tự sinh.
fn validate_write(schema: &TableSchema, data: &Value) -> Result<Map<String, Value>, AppError> {
    let clean = validate_patch(schema, data)?;
    // Trường bắt buộc không gửi lên cũng tính là thiếu.
    for f in &schema.fields {
        if f.required && !clean.contains_key(&f.key) {
            return Err(AppError(anyhow::anyhow!(
                "trường {} là bắt buộc, không được để trống",
                f.key
            )));
        }
    }
    Ok(clean)
}

/// G6: tệp đính kèm phải là tệp còn sống trong kho; người thường chỉ gắn được
/// tệp của mình, admin (file.manage) gắn được cả tệp của người khác.
/// Kiểm tra tại lớp data nên API, web và biểu mẫu công khai đều như nhau.
async fn check_attachments(
    pool: &PgPool,
    user: Uuid,
    schema: &TableSchema,
    clean: &Map<String, Value>,
) -> Result<(), AppError> {
    let mut ids: Vec<Uuid> = vec![];
    for f in &schema.fields {
        if f.field_type != "attachment" {
            continue;
        }
        let Some(Value::Array(arr)) = clean.get(&f.key) else {
            continue;
        };
        for item in arr {
            match item.get("file_id").and_then(Value::as_str) {
                Some(s) => match Uuid::parse_str(s) {
                    Ok(id) => ids.push(id),
                    Err(_) => {
                        return Err(AppError(anyhow::anyhow!(
                            "trường {}: tệp đính kèm cần file_id hợp lệ",
                            f.key
                        )))
                    }
                },
                None => {
                    return Err(AppError(anyhow::anyhow!(
                        "trường {}: từng tệp đính kèm cần có file_id",
                        f.key
                    )))
                }
            }
        }
    }
    if ids.is_empty() {
        return Ok(());
    }
    let admin = crate::authz::load_permissions(pool, user)
        .await?
        .contains(crate::authz::FILE_MANAGE);
    let rows: Vec<(Uuid, Uuid)> =
        sqlx::query_as("select id, owner_id from files where id = any($1) and deleted_at is null")
            .bind(&ids)
            .fetch_all(pool)
            .await?;
    for id in &ids {
        match rows.iter().find(|(fid, _)| fid == id) {
            None => {
                return Err(AppError(anyhow::anyhow!(
                    "tệp đính kèm {id} không tồn tại hoặc đã bị xoá"
                )))
            }
            Some((_, owner)) if *owner != user && !admin => {
                return Err(AppError(anyhow::anyhow!(
                    "tệp {id} không thuộc về bạn, không gắn được làm đính kèm"
                )));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Hình dạng bản ghi mã hoá đầu-cuối (G13): client gửi duy nhất một cặp
/// `{enc, iv}` — toàn bộ giá trị trường đã được AES-GCM bằng DEK không gian.
/// Server không validate gì thêm: không thấy gì để validate.
pub fn validate_encrypted_record(data: &Value) -> Result<Map<String, Value>, AppError> {
    let obj = data
        .as_object()
        .ok_or_else(|| AppError(anyhow::anyhow!("dữ liệu bản ghi cần là đối tượng")))?;
    let enc = obj
        .get("enc")
        .and_then(Value::as_str)
        .ok_or_else(|| AppError(anyhow::anyhow!("bảng E2EE: thiếu ciphertext `enc`")))?;
    let iv = obj
        .get("iv")
        .and_then(Value::as_str)
        .ok_or_else(|| AppError(anyhow::anyhow!("bảng E2EE: thiếu nonce `iv`")))?;
    if enc.is_empty() || enc.len() > 8192 {
        return Err(AppError(anyhow::anyhow!("ciphertext bản ghi quá lớn")));
    }
    if iv.is_empty() || iv.len() > 64 {
        return Err(AppError(anyhow::anyhow!("nonce bản ghi không hợp lệ")));
    }
    let mut clean = Map::new();
    clean.insert("enc".into(), Value::String(enc.into()));
    clean.insert("iv".into(), Value::String(iv.into()));
    Ok(clean)
}

/// Kiểm tra bản vá một phần (G4: sửa ô / panel): mỗi trường gửi lên đều phải
/// hợp lệ, nhưng không bắt buộc gửi đủ trường bắt buộc như khi tạo mới.
pub fn validate_patch(schema: &TableSchema, data: &Value) -> Result<Map<String, Value>, AppError> {
    let obj = data
        .as_object()
        .ok_or_else(|| AppError(anyhow::anyhow!("dữ liệu bản ghi cần là đối tượng")))?;
    let mut clean = Map::new();
    for (key, value) in obj {
        let f = schema
            .field(key)
            .ok_or_else(|| AppError(anyhow::anyhow!("trường {key} không tồn tại trong bảng")))?;
        fields::validate_value(key, &f.field_type, &f.config, value, f.required)
            .map_err(|e| AppError(anyhow::anyhow!(e)))?;
        clean.insert(key.clone(), value.clone());
    }
    Ok(clean)
}

/// Tách dữ liệu sạch thành (cột riêng, JSONB, link nối).
struct WriteSplit<'a> {
    cols: Vec<(&'a FieldRow, Value)>,
    json: Map<String, Value>,
    links: Vec<(Uuid, Uuid, Vec<String>)>,
}

fn split_write<'a>(schema: &'a TableSchema, clean: &Map<String, Value>) -> WriteSplit<'a> {
    let mut cols = vec![];
    let mut json = Map::new();
    let mut links = vec![];
    for f in &schema.fields {
        let Some(v) = clean.get(&f.key) else { continue };
        if f.field_type == "link_to_record" {
            // V2-36: null / mảng rỗng vẫn đẩy vào links (rỗng) để caller xoá
            // record_links cũ — trước đây ghi null không dọn, mồ côi tích tụ.
            let target = f
                .config
                .get("target_table_id")
                .and_then(Value::as_str)
                .and_then(|t| Uuid::parse_str(t).ok());
            match (target, v) {
                (Some(tid), Value::Array(arr)) => {
                    // V2-36: id phải là UUID thật (lọc rác ngay, không câm lặng).
                    arr.iter()
                        .filter_map(|x| x.as_str())
                        .filter(|x| Uuid::parse_str(x).is_ok())
                        .for_each(|x| {
                            let _ = x;
                        });
                    links.push((
                        f.id,
                        tid,
                        arr.iter()
                            .filter_map(|x| x.as_str().map(str::to_owned))
                            .filter(|x| Uuid::parse_str(x).is_ok())
                            .collect(),
                    ));
                }
                (Some(_), Value::Null) => {
                    // xoá sạch link của trường này.
                    links.push((f.id, Uuid::nil(), vec![]));
                }
                _ => {}
            }
            json.insert(f.key.clone(), v.clone());
        } else if fields::JSONB_TYPES.contains(&f.field_type.as_str()) {
            json.insert(f.key.clone(), v.clone());
        } else if fields::ddl_for(&f.key, &f.field_type).is_some() {
            cols.push((f, v.clone()));
        }
    }
    WriteSplit { cols, json, links }
}

/// Bind giá trị JSON vào tham số theo kiểu cột; cast bằng ::type trong SQL.
pub fn bind_col<'q>(
    query: sqlx::query::Query<'q, sqlx::Postgres, PgArguments>,
    v: &Value,
) -> sqlx::query::Query<'q, sqlx::Postgres, PgArguments> {
    match v {
        Value::Null => query.bind(Option::<String>::None),
        Value::String(s) => query.bind(s.clone()),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                query.bind(i)
            } else {
                query.bind(n.as_f64())
            }
        }
        Value::Bool(b) => query.bind(*b),
        _ => query.bind(v.to_string()),
    }
}

pub async fn insert_record(
    pool: &PgPool,
    schema: &TableSchema,
    user: Uuid,
    data: &Value,
) -> Result<RecordOut, AppError> {
    // G18: bảng mirror federation chỉ đọc — chặn trước khi validate.
    crate::federation::ensure_table_writable(pool, schema.table.id).await?;
    let id = Uuid::new_v4();
    let physical = &schema.table.physical_name;
    if schema.table.e2ee_base {
        // V2-1: base E2EE — dữ liệu là ciphertext client mã hoá, ghi thẳng
        // cột data; validate trường / attachment / công thức đều không áp
        // dụng (server không thấy plaintext).
        let clean = validate_encrypted_record(data)?;
        let mut tx = pool.begin().await?;
        sqlx::query(AssertSqlSafe(format!(
            "insert into {physical} (id, created_by, modified_by, data) values ($1, $2, $3, $4::jsonb)"
        ).as_str()))
        .bind(id)
        .bind(user)
        .bind(user)
        .bind(Value::Object(clean))
        .execute(&mut *tx)
        .await
        .map_err(|e| map_db_error(e, "tạo bản ghi E2EE"))?;
        tx.commit().await?;
        if user != Uuid::nil() {
            crate::activity::log_record(
                pool,
                Some(user),
                schema.table.id,
                id,
                "record.created",
                serde_json::json!({ "e2ee": true }),
            )
            .await;
        }
        return get_record(pool, schema, id)
            .await?
            .ok_or_else(|| AppError(anyhow::anyhow!("bản ghi vừa tạo không tìm thấy")));
    }
    let clean = validate_write(schema, data)?;
    check_attachments(pool, user, schema, &clean).await?;
    let split = split_write(schema, &clean);

    let mut col_list: Vec<String> = vec!["id".into(), "created_by".into(), "modified_by".into()];
    let mut casts: Vec<String> = vec!["$1::uuid".into(), "$2::uuid".into(), "$3::uuid".into()];
    let mut n = 3;

    let mut col_binds: Vec<(usize, Value)> = vec![];
    for (f, v) in &split.cols {
        n += 1;
        col_list.push(fields::column_name(&f.key));
        casts.push(format!("${n}::{}", fields::column_pg_type(&f.field_type)));
        col_binds.push((n, v.clone()));
    }
    n += 1;
    col_list.push("data".into());
    casts.push(format!("${n}::jsonb"));
    let json_bind = (n, Value::Object(split.json.clone()));

    let sql = format!(
        "insert into {physical} ({}) values ({})",
        col_list.join(", "),
        casts.join(", ")
    );
    // Bản ghi và các link-to-record nằm trong cùng một transaction: đứt giữa
    // chừng thì cả hai rơi khỏi DB, không còn bản ghi sống mà thiếu link.
    let mut tx = pool.begin().await?;
    let mut query = sqlx::query(AssertSqlSafe(sql.as_str()))
        .bind(id)
        .bind(user)
        .bind(user);
    for (_, v) in &col_binds {
        query = bind_col(query, v);
    }
    query = bind_col(query, &json_bind.1);
    query
        .execute(&mut *tx)
        .await
        .map_err(|e| map_db_error(e, "tạo bản ghi"))?;

    // Link-to-record: ghi vào bảng nối.
    for (field_id, target_table, targets) in &split.links {
        // V2-36: cờ wipe (target nil) — bản ghi tạo mới không có link cũ để
        // xoá nhưng giữ nhánh thống nhất với update.
        for t in targets {
            let Ok(tid) = Uuid::parse_str(t) else {
                continue;
            };
            sqlx::query(
                "insert into record_links (field_id, source_id, target_table_id, target_id)
                 values ($1, $2, $3, $4) on conflict do nothing",
            )
            .bind(field_id)
            .bind(id)
            .bind(target_table)
            .bind(tid)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    get_record(pool, schema, id)
        .await?
        .ok_or_else(|| AppError(anyhow::anyhow!("bản ghi vừa tạo không tìm thấy")))?;
    // Dòng thời gian: bản ghi mới ra đời (bỏ actor rỗng của biểu mẫu công khai).
    let rec = finalize_computed(pool, schema, id).await?;
    if user != Uuid::nil() {
        crate::activity::log_record(
            pool,
            Some(user),
            schema.table.id,
            id,
            "record.created",
            serde_json::json!({ "label": truncate_label(&rec.label) }),
        )
        .await;
    }
    Ok(rec)
}

pub async fn update_record(
    pool: &PgPool,
    schema: &TableSchema,
    user: Uuid,
    id: Uuid,
    data: &Value,
) -> Result<RecordOut, AppError> {
    // G18: bảng mirror federation chỉ đọc.
    crate::federation::ensure_table_writable(pool, schema.table.id).await?;
    if schema.table.e2ee_base {
        // V2-1: sửa bản ghi E2EE = thay toàn bộ ciphertext (client luôn gửi
        // lại {enc, iv} của cả bản ghi sau khi giải — sửa ô tái mã hoá cả khối).
        let clean = validate_encrypted_record(data)?;
        let physical = &schema.table.physical_name;
        let result = sqlx::query(AssertSqlSafe(
            format!(
                "update {physical} set modified_at = now(), modified_by = $1, data = $2::jsonb
             where id = $3::uuid and deleted_at is null"
            )
            .as_str(),
        ))
        .bind(user)
        .bind(Value::Object(clean))
        .bind(id)
        .execute(pool)
        .await
        .map_err(|e| map_db_error(e, "sửa bản ghi E2EE"))?;
        if result.rows_affected() == 0 {
            return Err(AppError(anyhow::anyhow!(
                "bản ghi không tồn tại hoặc đã bị xoá"
            )));
        }
        crate::activity::log_record(
            pool,
            Some(user),
            schema.table.id,
            id,
            "record.updated",
            serde_json::json!({ "e2ee": true }),
        )
        .await;
        return get_record(pool, schema, id)
            .await?
            .ok_or_else(|| AppError(anyhow::anyhow!("bản ghi không tồn tại hoặc đã bị xoá")));
    }
    // G4: bản vá một phần — chỉ các trường gửi lên mới được đổi.
    let clean = validate_patch(schema, data)?;
    check_attachments(pool, user, schema, &clean).await?;
    // Bản ghi cũ để tính diff cho dòng thời gian; thiếu nghĩa là không tồn tại.
    let old = get_record(pool, schema, id)
        .await?
        .ok_or_else(|| AppError(anyhow::anyhow!("bản ghi không tồn tại hoặc đã bị xoá")))?;
    let physical = &schema.table.physical_name;
    let split = split_write(schema, &clean);

    // Cập nhật JSONB: gộp trường JSONB mới (không đè cột riêng).
    let json_only: Map<String, Value> = split
        .json
        .iter()
        .filter(|(k, _)| {
            fields::JSONB_TYPES
                .contains(&schema.field(k).map(|f| f.field_type.as_str()).unwrap_or(""))
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    let mut sets: Vec<String> = vec![
        "modified_at = now()".into(),
        "modified_by = $1::uuid".into(),
    ];
    let mut n = 1;
    let mut ordered_binds: Vec<Value> = vec![Value::String(user.to_string())];
    for (f, v) in &split.cols {
        n += 1;
        sets.push(format!(
            "{} = ${n}::{}",
            fields::column_name(&f.key),
            fields::column_pg_type(&f.field_type)
        ));
        ordered_binds.push(v.clone());
    }
    if !json_only.is_empty() {
        n += 1;
        sets.push(format!("data = data || ${n}::jsonb"));
        ordered_binds.push(Value::Object(json_only.clone()));
    }
    n += 1;
    let sql = format!(
        "update {physical} set {} where id = ${n}::uuid and deleted_at is null",
        sets.join(", ")
    );
    let mut query = sqlx::query(AssertSqlSafe(sql.as_str()));
    for v in &ordered_binds {
        query = bind_col(query, v);
    }
    // UPDATE + thay link trong cùng transaction: không còn trạng thái nửa vời
    // khi link cũ đã xoá mà link mới chưa kịp ghi.
    let mut tx = pool.begin().await?;
    // execute + rows_affected: UPDATE không RETURNING không trả dòng nào,
    // fetch_optional sẽ báo None ngay cả khi đã ghi thành công.
    let result = query
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| map_db_error(e, "sửa bản ghi"))?;
    if result.rows_affected() == 0 {
        return Err(AppError(anyhow::anyhow!(
            "bản ghi không tồn tại hoặc đã bị xoá"
        )));
    }

    // Link-to-record: thay toàn bộ link cũ của từng trường link trong bản ghi.
    // V2-36: delete TRƯỚC mọi trường có trong payload (kể cả giá trị null)
    // — ghi null giờ dọn mồ côi đúng nghĩa.
    for (field_id, target_table, targets) in &split.links {
        sqlx::query("delete from record_links where field_id = $1 and source_id = $2")
            .bind(field_id)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        if *target_table == Uuid::nil() {
            continue; // wipe: chỉ dọn, không ghi mới
        }
        for t in targets {
            let Ok(tid) = Uuid::parse_str(t) else {
                continue;
            };
            sqlx::query(
                "insert into record_links (field_id, source_id, target_table_id, target_id)
                 values ($1, $2, $3, $4) on conflict do nothing",
            )
            .bind(field_id)
            .bind(id)
            .bind(target_table)
            .bind(tid)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    // Dòng thời gian: chỉ ghi khi giá trị thật sự đổi.
    if user != Uuid::nil() {
        let diff = crate::activity::change_diff(schema, &old.data, &clean);
        if !diff["fields"].as_array().is_some_and(|a| a.is_empty()) {
            crate::activity::log_record(
                pool,
                Some(user),
                schema.table.id,
                id,
                "record.updated",
                diff,
            )
            .await;
        }
    }
    get_record(pool, schema, id)
        .await?
        .ok_or_else(|| AppError(anyhow::anyhow!("bản ghi không tìm thấy sau khi sửa")))?;
    finalize_computed(pool, schema, id).await
}

/// Tính lại các trường formula cho một bản ghi vừa ghi (G4: grid phải hiển thị
/// giá trị mới ngay sau khi sửa ô, không chờ gọi recompute tay).
/// Tra (bảng vật lý, khoá trường đích) từ link_field_id + target_field_id
/// trong config của lookup/rollup (V2-26) — trả None khi cấu hình chưa đủ.
async fn lookup_target(
    pool: &PgPool,
    schema: &TableSchema,
    f: &FieldRow,
) -> Result<Option<(String, String, String)>, AppError> {
    let Some(link_field_id) = f.config.get("link_field_id").and_then(Value::as_str) else {
        return Ok(None);
    };
    let Some(target_field_id) = f.config.get("target_field_id").and_then(Value::as_str) else {
        return Ok(None);
    };
    let Some(link_field) = schema
        .fields
        .iter()
        .find(|lf| lf.id.to_string() == link_field_id)
    else {
        return Ok(None);
    };
    let link_key = link_field.key.clone();
    let Some(target_table) = link_field
        .config
        .get("target_table_id")
        .and_then(Value::as_str)
    else {
        return Ok(None);
    };
    // Bảng vật lý + khoá trường đích theo UUID trong db_tables / fields.
    let physical: Option<String> =
        sqlx::query_scalar("select physical_name from db_tables where id = $1")
            .bind(target_table)
            .fetch_optional(pool)
            .await?;
    let Some(physical) = physical else {
        return Ok(None);
    };
    let target_key: Option<String> = sqlx::query_scalar("select key from fields where id = $1")
        .bind(target_field_id)
        .fetch_optional(pool)
        .await?;
    let Some(target_key) = target_key else {
        return Ok(None);
    };
    Ok(Some((physical, link_key, target_key)))
}

/// Giá trị lookup: mảng giá trị trường đích của các bản ghi được liên kết.
async fn compute_lookup_value(
    pool: &PgPool,
    schema: &TableSchema,
    rec: &RecordOut,
    f: &FieldRow,
) -> Result<Option<Value>, AppError> {
    let Some((physical, link_key, target_key)) = lookup_target(pool, schema, f).await? else {
        return Ok(None);
    };
    let ids: Vec<Uuid> = rec
        .data
        .get(&link_key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .filter_map(|s| Uuid::parse_str(s).ok())
                .collect()
        })
        .unwrap_or_default();
    if ids.is_empty() {
        return Ok(Some(Value::Array(vec![])));
    }
    // Cột riêng f_<key> hoặc JSONB data->>'key': đọc cả hai theo hình dạng
    // select của bản ghi thường — dùng data (JSONB) cho gọn, đủ cho hiển thị.
    let rows: Vec<(Uuid, Value)> = sqlx::query_as(AssertSqlSafe(format!(
        "select id::text, data from (select id, data from {physical}) t where id = any($1)"
    )))
    .bind(&ids)
    .fetch_all(pool)
    .await
    .map_err(|e| AppError(anyhow::anyhow!("lookup: {e}")))?;
    let values: Vec<Value> = rows
        .iter()
        .map(|(_, data)| data.get(&target_key).cloned().unwrap_or(Value::Null))
        .collect();
    Ok(Some(Value::Array(values)))
}

/// Giá trị rollup: tổng hợp số (sum/avg/min/max/count) trên trường đích của
/// các bản ghi liên kết (V2-26).
async fn compute_rollup_value(
    pool: &PgPool,
    schema: &TableSchema,
    rec: &RecordOut,
    f: &FieldRow,
) -> Result<Option<Value>, AppError> {
    let agg = f
        .config
        .get("aggregate")
        .and_then(Value::as_str)
        .unwrap_or("sum");
    let Some((physical, link_key, target_key)) = lookup_target(pool, schema, f).await? else {
        return Ok(None);
    };
    let ids: Vec<Uuid> = rec
        .data
        .get(&link_key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .filter_map(|s| Uuid::parse_str(s).ok())
                .collect()
        })
        .unwrap_or_default();
    if ids.is_empty() {
        // Không có liên kết: count = 0, agg khác không có gì để tính.
        return Ok(if agg == "count" {
            Some(Value::from(0i64))
        } else {
            None
        });
    }
    let rows: Vec<(Uuid, Value)> = sqlx::query_as(AssertSqlSafe(format!(
        "select id::text, data from (select id, data from {physical}) t where id = any($1)"
    )))
    .bind(&ids)
    .fetch_all(pool)
    .await
    .map_err(|e| AppError(anyhow::anyhow!("rollup: {e}")))?;
    let values: Vec<f64> = rows
        .iter()
        .filter_map(|(_, data)| data.get(&target_key))
        .filter_map(Value::as_number)
        .filter_map(|n| n.as_f64())
        .collect();
    let out =
        crate::compute::rollup_aggregate(agg, &values).map_err(|e| AppError(anyhow::anyhow!(e)))?;
    Ok(Some(out))
}

async fn finalize_computed(
    pool: &PgPool,
    schema: &TableSchema,
    id: Uuid,
) -> Result<RecordOut, AppError> {
    let Some(rec) = get_record(pool, schema, id).await? else {
        return Err(AppError(anyhow::anyhow!("bản ghi không tìm thấy")));
    };
    let mut patch = Map::new();
    for f in &schema.fields {
        match f.field_type.as_str() {
            "formula" => {
                let Some(expr_str) = f.config.get("expression").and_then(Value::as_str) else {
                    continue;
                };
                if let Ok(expr) = crate::compute::parse_formula(expr_str) {
                    if let Ok(v) = crate::compute::compute_formula(&expr, &rec.data, schema) {
                        patch.insert(f.key.clone(), v);
                    }
                }
            }
            // V2-26: lookup/rollup từng chỉ được viết mà không bao giờ được
            // tính (cả 4 hàm compute allow(dead_code)) — nối vào pipeline ở
            // đây: đọc liên kết của bản ghi, nạp hàng đích rồi tra поле.
            "lookup" => {
                if let Some(v) = compute_lookup_value(pool, schema, &rec, f).await? {
                    patch.insert(f.key.clone(), v);
                }
            }
            "rollup" => {
                if let Some(v) = compute_rollup_value(pool, schema, &rec, f).await? {
                    patch.insert(f.key.clone(), v);
                }
            }
            _ => {}
        }
    }
    let mut rec = rec;
    if !patch.is_empty() {
        update_computed(pool, schema, id, &Value::Object(patch.clone())).await?;
        for (k, v) in patch {
            rec.data.insert(k, v);
        }
    }
    // V2-34: formula tham chiếu formula khác tính trên snapshot cũ — stale
    // một nhịp sau mỗi lần lưu. Lặp lại cho tới hội tụ (patch rỗng), tối đa
    // 5 vòng chống chuỗi dài/đệ quy vô hạn.
    for _round in 0..5 {
        let mut again = Map::new();
        for f in &schema.fields {
            if f.field_type != "formula" {
                continue;
            }
            let Some(expr_str) = f.config.get("expression").and_then(Value::as_str) else {
                continue;
            };
            if let Ok(expr) = crate::compute::parse_formula(expr_str) {
                if let Ok(v) = crate::compute::compute_formula(&expr, &rec.data, schema) {
                    // chỉ giá trị đổi mới cần ghi lại.
                    if rec.data.get(&f.key) != Some(&v) {
                        again.insert(f.key.clone(), v);
                    }
                }
            }
        }
        if again.is_empty() {
            break;
        }
        update_computed(pool, schema, id, &Value::Object(again.clone())).await?;
        for (k, v) in again {
            rec.data.insert(k, v);
        }
    }
    Ok(rec)
}

fn map_db_error(e: sqlx::Error, what: &str) -> AppError {
    AppError(anyhow::anyhow!("{what}: {e}"))
}

/// Nhãn bản ghi rút gọn cho dòng thời gian, an toàn với chuỗi Unicode.
fn truncate_label(v: &Value) -> String {
    let s = match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    s.chars().take(80).collect()
}

/// Đọc một bản ghi theo id nhưng chỉ trả về khi nó khớp bộ lọc của view
/// (G7: realtime đổi đúng dòng đang hiển thị, không lộ dòng bị lọc ra).
pub async fn record_in_view(
    pool: &PgPool,
    schema: &TableSchema,
    filters: &[FilterCond],
    trashed: bool,
    id: Uuid,
) -> Result<Option<RecordOut>, AppError> {
    let physical = &schema.table.physical_name;
    let mut where_parts: Vec<String> = vec![if trashed {
        "deleted_at is not null".into()
    } else {
        "deleted_at is null".into()
    }];
    let mut binds = vec![Value::String(id.to_string())];
    where_parts.push("id = $1::uuid".into());
    for cond in filters {
        let sql =
            filter_condition(schema, cond, &mut binds).map_err(|e| AppError(anyhow::anyhow!(e)))?;
        where_parts.push(sql);
    }
    let sql = format!(
        "{} where {} limit 1",
        record_select(schema, physical),
        where_parts.join(" and ")
    );
    let mut query = sqlx::query(AssertSqlSafe(sql.as_str()));
    for b in &binds {
        query = bind_col(query, b);
    }
    let row = query
        .fetch_optional(pool)
        .await
        .map_err(|e| map_db_error(e, "đọc bản ghi trong view"))?;
    Ok(row.map(|r| row_to_record(schema, r)))
}

/// Đọc một bản ghi theo id (kể cả trong thùng rác).
pub async fn get_record(
    pool: &PgPool,
    schema: &TableSchema,
    id: Uuid,
) -> Result<Option<RecordOut>, AppError> {
    let physical = &schema.table.physical_name;
    let sql = format!("{} where id = $1::uuid", record_select(schema, physical));
    let row = sqlx::query(AssertSqlSafe(sql.as_str()))
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(|e| map_db_error(e, "đọc bản ghi"))?;
    let Some(row) = row else { return Ok(None) };
    let mut it = row.columns().iter().enumerate();
    let _ = &mut it;
    Ok(Some(row_to_record(schema, row)))
}

/// Đọc danh sách bản ghi: lọc chồng + sắp xếp chồng + phân trang cursor ổn định.
/// Đếm số dòng sống (hoặc thùng rác) khớp đúng bộ lọc/sort của view — dùng
/// cho nhãn trang (V2-69: nhãn trước đây là tổng bảng, bỏ qua filter).
pub async fn count_records(
    pool: &PgPool,
    schema: &TableSchema,
    params: &ListParams,
) -> Result<i64, AppError> {
    let physical = &schema.table.physical_name;
    let mut where_parts: Vec<String> = vec![if params.trashed {
        "deleted_at is not null".into()
    } else {
        "deleted_at is null".into()
    }];
    // Ghép điều kiện filter bằng filter_where chuẩn (bind theo thứ tự).
    if !params.filters.is_empty() {
        if let Ok((cond, binds)) = filter_where(schema, &params.filters) {
            if !cond.is_empty() {
                where_parts.push(cond);
                let sql = AssertSqlSafe(format!(
                    "select count(*) from {physical} where {}",
                    where_parts.join(" and ")
                ));
                let mut q = sqlx::query_scalar::<_, i64>(sql);
                for b in binds {
                    q = q.bind(b);
                }
                let n = q.fetch_one(pool).await?;
                return Ok(n);
            }
        }
    }
    let sql = AssertSqlSafe(format!(
        "select count(*) from {physical} where {}",
        where_parts.join(" and ")
    ));
    let n: i64 = sqlx::query_scalar(sql).fetch_one(pool).await?;
    Ok(n)
}

pub async fn list_records(
    pool: &PgPool,
    schema: &TableSchema,
    params: &ListParams,
) -> Result<(Vec<RecordOut>, Option<(Vec<Value>, Uuid)>), AppError> {
    let physical = &schema.table.physical_name;
    let sorts = params.effective_sorts(schema)?;

    let mut where_parts: Vec<String> = vec![if params.trashed {
        "deleted_at is not null".into()
    } else {
        "deleted_at is null".into()
    }];
    let mut binds: Vec<Value> = vec![];
    if let Some(search) = &params.search {
        // Thoát wildcard trong chuỗi tìm để "%"/"_" của người dùng chỉ là ký tự
        // thường — % bao ngoài là của hệ thống.
        let escaped = search
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        binds.push(Value::String(format!("%{escaped}%")));
        where_parts.push(format!(
            // V2-68: ilike cho nhất quán với filter views (like phân biệt
            // hoa thường → kết quả thiếu không nhất quán giữa hai đường).
            "coalesce({}::text, '') ilike $1",
            primary_expr(schema)
        ));
    }
    // Bộ lọc dạng chồng: mỗi điều kiện một SQL tham số hoá, AND với nhau.
    for cond in &params.filters {
        let sql =
            filter_condition(schema, cond, &mut binds).map_err(|e| AppError(anyhow::anyhow!(e)))?;
        where_parts.push(sql);
    }
    // Con trỏ: chỉ giữ các dòng đứng SAU con trỏ theo thứ tự sắp xếp
    // (c1 op v1 or (c1 = v1 and (c2 op v2 or … id > vid))) — trang kế tiếp.
    if let Some((values, rid)) = &params.cursor {
        if values.len() == sorts.len() {
            let base = binds.len();
            for v in values {
                binds.push(v.clone());
            }
            binds.push(Value::String(rid.to_string()));
            where_parts.push(cursor_chain(schema, &sorts, base, values)?);
        }
    }
    // Sắp xếp ổn định: các mức theo thứ tự, id luôn là khóa phụ cuối.
    let mut order_parts: Vec<String> = vec![];
    for s in &sorts {
        let col = sort_column(schema, &s.field)?;
        order_parts.push(format!(
            "{col} {}",
            if s.dir == "desc" { "desc" } else { "asc" }
        ));
    }
    order_parts.push("id".into());
    let order = order_parts.join(", ");
    let sql = format!(
        "{} where {} order by {} limit {}",
        record_select(schema, physical),
        where_parts.join(" and "),
        order,
        params.limit
    );
    let mut query = sqlx::query(AssertSqlSafe(sql.as_str()));
    for b in &binds {
        query = bind_col(query, b);
    }
    let rows = query
        .fetch_all(pool)
        .await
        .map_err(|e| map_db_error(e, "liệt kê bản ghi"))?;
    let records: Vec<RecordOut> = rows.into_iter().map(|r| row_to_record(schema, r)).collect();
    let next = if records.len() as i64 == params.limit {
        records.last().map(|r| {
            (
                sorts
                    .iter()
                    .map(|s| record_sort_value(schema, r, &s.field))
                    .collect(),
                r.id,
            )
        })
    } else {
        None
    };
    Ok((records, next))
}

/// Điều kiện WHERE chỉ giữ các dòng đứng **sau** con trỏ theo thứ tự sắp xếp
/// (điều kiện "trang kế tiếp"). Phép so sánh theo hướng của từng cột: sắp xếp
/// desc thì trang sau gồm giá trị nhỏ hơn, asc thì lớn hơn; id luôn là khóa
/// phụ tăng dần nên so `id > vid`.
///
/// Bug từng bị (G3, phát hiện khi đóng G10): điều kiện bị phủ định `not (…)`
/// khiến trang sau trả lại chính các dòng đã thấy. Hàm tách riêng để unit
/// test khoá chặt hướng so sánh.
fn cursor_chain(
    schema: &TableSchema,
    sorts: &[SortSpec],
    base: usize,
    values: &[Value],
) -> Result<String, AppError> {
    // Placeholder cho vị trí i: giá trị cursor là chuỗi thì cast qua text
    // trước khi sang kiểu cột (giữ hành vi cũ của bộ bind).
    let ph = |i: usize| -> String {
        let idx = base + i + 1;
        match &values[i] {
            Value::String(_) => format!("${idx}::text::{}", sort_cast(schema, &sorts[i].field)),
            _ => format!("${idx}::{}", sort_cast(schema, &sorts[i].field)),
        }
    };
    let id_ph = format!("${}::uuid", base + sorts.len() + 1);
    let mut chain = format!("id > {id_ph}");
    for i in (0..sorts.len()).rev() {
        let col = sort_column(schema, &sorts[i].field)?;
        let cmp = if sorts[i].dir == "desc" { "<" } else { ">" };
        let p = ph(i);
        // 2.12: giá trị cột sort NULL làm cả chuỗi UNKNOWN (col < NULL =
        // NULL) → trang sau rỗng vĩnh viễn. Xử lý tường minh ba nhánh NULL:
        //   - cả hai NULL: coi bằng nhau (đi sâu chuỗi id như "=").
        //   - cursor NULL, cột không NULL: NULL sắp trước mọi giá trị theo
        //     Postgres (NULLS FIRST khi ASC) → "đứng sau" khi ASC là đúng.
        //   - cursor không NULL, cột NULL: cột đứng trước → không thoả.
        let null_cmp = if sorts[i].dir == "desc" {
            // DESC: NULLS LAST — NULL lớn hơn mọi giá trị: cursor NULL thì
            // mọi giá trị thật đều "đứng sau"; cột NULL chỉ bằng chuỗi khi
            // cursor cũng NULL.
            format!("({col} is not null and {col} {cmp} {p} or ({col} is null and {p} is null))")
        } else {
            format!(
                "({col} {cmp} {p} or ({col} is null and {p} is null) or ({col} is not null and {p} is null))"
            )
        };
        chain = format!("({null_cmp} or ({col} = {p} and {chain}))");
    }
    Ok(chain)
}

/// Giá trị sắp xếp của một bản ghi để dựng cursor cho trang sau.
fn record_sort_value(schema: &TableSchema, r: &RecordOut, key: &str) -> Value {
    match key {
        "created_at" => Value::String(r.created_at.clone()),
        "modified_at" => Value::String(r.modified_at.clone()),
        "seq" => r
            .data
            .get(
                schema
                    .fields
                    .iter()
                    .find(|f| f.field_type == "auto_number")
                    .map(|f| f.key.as_str())
                    .unwrap_or("auto_number"),
            )
            .cloned()
            .unwrap_or(Value::Null),
        "id" => Value::String(r.id.to_string()),
        _ => r.data.get(key).cloned().unwrap_or(Value::Null),
    }
}

/// Biểu thức giá trị trường chính trong SQL (dùng cho tìm kiếm).
/// Trường nằm trong JSONB (select / formula / lookup / link…) phải đọc qua
/// `data->>'key'` — trỏ thẳng cột f_<key> sẽ báo cột không tồn tại.
fn primary_expr(schema: &TableSchema) -> String {
    schema
        .primary_field()
        .map(|p| match p.field_type.as_str() {
            "auto_number" => "seq".to_owned(),
            "created_time" => "created_at".to_owned(),
            "modified_time" => "modified_at".to_owned(),
            "created_by" => "created_by".to_owned(),
            "modified_by" => "modified_by".to_owned(),
            t if fields::ddl_for(&p.key, t).is_some() => fields::column_name(&p.key),
            _ => format!("data->>'{}'", p.key),
        })
        .unwrap_or_else(|| "id::text".into())
}

/// Kiểu Postgres dùng cast giá trị cursor theo cột sắp xếp; bao gồm cả cột hệ thống.
fn sort_cast(schema: &TableSchema, key: &str) -> &'static str {
    match key {
        "created_at" | "modified_at" => "timestamptz",
        "seq" => "bigint",
        "id" => "uuid",
        _ => match schema.field(key).map(|f| f.field_type.as_str()) {
            Some("number") | Some("auto_number") => "bigint",
            Some("decimal" | "currency" | "percent" | "duration") => "float8",
            Some("date") => "date",
            Some("datetime") | Some("created_time" | "modified_time") => "timestamptz",
            Some("checkbox") => "boolean",
            Some("user" | "created_by" | "modified_by") => "uuid",
            _ => "text",
        },
    }
}

/// Chuyển dòng truy vấn vật lý thành RecordOut.
fn row_to_record(schema: &TableSchema, row: sqlx::postgres::PgRow) -> RecordOut {
    let mut id = Uuid::nil();
    let mut created_at = chrono::DateTime::<chrono::Utc>::UNIX_EPOCH;
    let mut modified_at = chrono::DateTime::<chrono::Utc>::UNIX_EPOCH;
    let mut created_by: Option<Uuid> = None;
    let mut modified_by: Option<Uuid> = None;
    let mut seq = 0i64;
    let mut data = Value::Object(Map::new());
    // Cột riêng theo đúng thứ tự trong record_select: bỏ qua 7 cột hệ thống đầu.
    let mut col_values: Vec<Option<Value>> = vec![];

    for (i, col) in row.columns().iter().enumerate() {
        let name = col.name();
        match name {
            "id" => id = row.get(i),
            "created_at" => created_at = row.get(i),
            "modified_at" => modified_at = row.get(i),
            "created_by" => created_by = row.get(i),
            "modified_by" => modified_by = row.get(i),
            "seq" => seq = row.get(i),
            "data" => data = row.get(i),
            _ => {
                let v = row.try_get::<Option<serde_json::Value>, _>(i);
                // Giữ nguyên kiểu gốc: uuid / date / timestamp cần chuyển dạng.
                col_values.push(match v {
                    Ok(v) => v,
                    Err(_) => {
                        // Thử các kiểu phổ biến khác trước khi bỏ thành null.
                        row.try_get::<Option<String>, _>(i)
                            .ok()
                            .flatten()
                            .map(Value::String)
                            .or_else(|| {
                                row.try_get::<Option<chrono::NaiveDate>, _>(i)
                                    .ok()
                                    .flatten()
                                    .map(|d| Value::String(d.to_string()))
                            })
                            .or_else(|| {
                                row.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>(i)
                                    .ok()
                                    .flatten()
                                    .map(|d| Value::String(d.to_rfc3339()))
                            })
                            .or_else(|| {
                                row.try_get::<Option<bool>, _>(i)
                                    .ok()
                                    .flatten()
                                    .map(Value::Bool)
                            })
                            .or_else(|| {
                                row.try_get::<Option<uuid::Uuid>, _>(i)
                                    .ok()
                                    .flatten()
                                    .map(|u| Value::String(u.to_string()))
                            })
                            .or_else(|| {
                                row.try_get::<Option<i64>, _>(i)
                                    .ok()
                                    .flatten()
                                    .map(Value::from)
                            })
                            .or_else(|| {
                                row.try_get::<Option<f64>, _>(i)
                                    .ok()
                                    .flatten()
                                    .map(Value::from)
                            })
                    }
                });
            }
        }
    }
    pack_record(
        schema,
        id,
        created_at,
        modified_at,
        created_by,
        modified_by,
        seq,
        data,
        &col_values,
    )
}

/// Ghi đè giá trị trường tính toán vào JSONB (formula / lookup / rollup).
/// Chỉ dùng cho kết quả tính lại — người dùng không gọi trực tiếp được.
pub async fn update_computed(
    pool: &PgPool,
    schema: &TableSchema,
    id: Uuid,
    patch: &Value,
) -> Result<(), AppError> {
    let physical = &schema.table.physical_name;
    let rows = sqlx::query(AssertSqlSafe(format!(
        "update {physical} set data = data || $1::jsonb, modified_at = now() where id = $2::uuid"
    )))
    .bind(patch)
    .bind(id)
    .execute(pool)
    .await?;
    if rows.rows_affected() == 0 {
        return Err(AppError(anyhow::anyhow!("bản ghi không tồn tại")));
    }
    Ok(())
}

#[cfg(test)]
mod g4_filter_tests {
    use super::*;

    fn schema() -> TableSchema {
        let field = |key: &str, t: &str, config: Value| FieldRow {
            id: Uuid::new_v4(),
            table_id: Uuid::nil(),
            key: key.into(),
            name: key.into(),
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
                name: "T".into(),
                physical_name: "rec_x".into(),
                e2ee_base: false,
            },
            fields: vec![
                FieldRow {
                    is_primary: true,
                    ..field("ten", "single_line", json_default())
                },
                field("sl", "number", json_default()),
                field(
                    "tt",
                    "single_select",
                    serde_json::json!({"options": ["a", "b"]}),
                ),
                field(
                    "nhan",
                    "multi_select",
                    serde_json::json!({"options": ["x"]}),
                ),
                field("ngay", "date", json_default()),
                field("gio", "datetime", json_default()),
                field("check", "checkbox", json_default()),
            ],
        }
    }

    fn json_default() -> Value {
        serde_json::json!({})
    }

    fn cond(field: &str, op: &str, value: Value) -> FilterCond {
        FilterCond {
            field: field.into(),
            op: op.into(),
            value,
        }
    }

    fn sql_of(field: &str, op: &str, value: Value) -> String {
        let s = schema();
        let mut binds = vec![];
        filter_condition(&s, &cond(field, op, value), &mut binds).unwrap()
    }

    #[test]
    fn comparison_ops_map_to_sql_operators() {
        // Bug từng bị: op key "gte" nối thẳng vào SQL thay vì ">=".
        assert!(sql_of("sl", "gte", serde_json::json!(30)).contains(">="));
        assert!(sql_of("sl", "gt", serde_json::json!(30)).contains(">"));
        assert!(sql_of("sl", "lt", serde_json::json!(30)).contains("<"));
        assert!(sql_of("sl", "lte", serde_json::json!(30)).contains("<="));
        assert!(sql_of("sl", "eq", serde_json::json!(30)).contains("="));
        let neq = sql_of("sl", "neq", serde_json::json!(30));
        assert!(neq.contains("is distinct from"));
    }

    #[test]
    fn date_and_datetime_filters_cast_params() {
        assert!(sql_of("ngay", "after", serde_json::json!("2026-12-31")).contains("::date"));
        assert!(
            sql_of("gio", "before", serde_json::json!("2026-12-31T09:00:00Z"))
                .contains("::timestamptz")
        );
    }

    #[test]
    fn select_and_multi_filters_use_jsonb() {
        assert!(sql_of("tt", "eq", serde_json::json!("a")).contains("data->>'tt'"));
        let has = sql_of("nhan", "has", serde_json::json!("x"));
        assert!(has.contains("data->'nhan'") && has.contains("@>"));
        let empty = sql_of("nhan", "is_empty", serde_json::json!(null));
        assert!(empty.contains("jsonb_array_length"));
    }

    #[test]
    fn checkbox_and_text_ops() {
        assert!(sql_of("check", "is_true", serde_json::json!(null)).contains("is true"));
        assert!(sql_of("ten", "contains", serde_json::json!("gạo")).contains("ilike"));
        assert!(sql_of("ten", "is_empty", serde_json::json!(null)).contains("is null"));
    }

    #[test]
    fn khong_con_truy_van_bo_sau() {
        // G10: mọi danh sách dùng cursor keyset; kiểu phân trang "nhảy cóc"
        // (bỏ qua N dòng đầu) bị cấm hẳn trong SQL của src. Từ khoá bị cấm
        // ghép tại chỗ để chính test này không tự vướng.
        let banned = concat!("off", "set");
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/src");
        let mut found: Vec<String> = vec![];
        for entry in std::fs::read_dir(dir).expect("mở thư mục src") {
            let path = entry.expect("đọc mục").path();
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let content = std::fs::read_to_string(&path).expect("đọc tập tin nguồn");
            for (i, line) in content.lines().enumerate() {
                // Tách token theo ký tự định danh Rust (chữ, số, gạch dưới)
                // để biến chứa từ này như một phần tên không bị tính là từ khoá SQL.
                let hits_banned = line
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .any(|tok| tok.eq_ignore_ascii_case(banned));
                if hits_banned {
                    found.push(format!("{}:{}", path.display(), i + 1));
                }
            }
        }
        assert!(
            found.is_empty(),
            "truy vấn liệt kê không được dùng phân trang bỏ-sau (deep skip) — đổi sang cursor keyset ở: {found:?}"
        );
    }

    #[test]
    fn cursor_condition_keeps_rows_after_the_pointer() {
        // Bug từng bị (G3, phát hiện khi đóng G10): điều kiện con trỏ bị phủ
        // định `not (…)` khiến trang sau trả lại chính các dòng đã thấy.
        // Điều kiện đúng là giữ nguyên chuỗi so sánh — trang sau gồm các dòng
        // đứng sau con trỏ theo hướng sắp xếp.
        let s = schema();
        let sorts = vec![SortSpec {
            field: "created_at".into(),
            dir: "desc".into(),
        }];
        let values = vec![Value::String("2026-01-01T00:00:00Z".into())];
        let chain = cursor_chain(&s, &sorts, 1, &values).unwrap();
        assert!(
            chain.contains("created_at < $2::text::timestamptz"),
            "desc: trang sau phải là dòng cũ hơn, chuỗi: {chain}"
        );
        assert!(
            chain.contains("id > $3::uuid"),
            "khóa phụ id tăng dần, chuỗi: {chain}"
        );
        assert!(!chain.starts_with("not "), "không được phủ định điều kiện");

        let sorts_asc = vec![SortSpec {
            field: "sl".into(),
            dir: "asc".into(),
        }];
        let values_asc = vec![serde_json::json!(5)];
        let chain_asc = cursor_chain(&s, &sorts_asc, 1, &values_asc).unwrap();
        assert!(
            chain_asc.contains("f_sl > $2::bigint"),
            "asc: trang sau phải là dòng có giá trị lớn hơn, chuỗi: {chain_asc}"
        );

        // Sắp xếp chồng: điều kiện từ điển hai mức — cột đầu bằng mới xét cột hai.
        let sorts_stack = vec![
            SortSpec {
                field: "ngay".into(),
                dir: "asc".into(),
            },
            SortSpec {
                field: "sl".into(),
                dir: "desc".into(),
            },
        ];
        let values_stack = vec![serde_json::json!("2026-01-02"), serde_json::json!(7)];
        let chain_stack = cursor_chain(&s, &sorts_stack, 1, &values_stack).unwrap();
        // 2.12: chuỗi cursor giờ xử lý NULL tường minh — cột asc so sánh
        // trước `$n`, nhánh NULL-nếu-cả-hai-bằng, và cột null đứng trước.
        assert!(
            chain_stack.contains("f_ngay > $2::text::date"),
            "cột đầu asc: chuỗi {chain_stack}"
        );
        assert!(
            chain_stack.contains("f_ngay is null and $2::text::date is null"),
            "cả hai NULL coi bằng (asc): chuỗi {chain_stack}"
        );
        assert!(
            chain_stack.contains("f_sl < $3::bigint"),
            "chồng hai mức: chuỗi {chain_stack}"
        );
        assert!(
            chain_stack.contains("id > $4::uuid"),
            "khóa phụ nằm sau hết: chuỗi {chain_stack}"
        );
    }
}
