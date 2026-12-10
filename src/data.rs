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
        "select id, base_id, name, physical_name from db_tables where id = $1",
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
    sqlx::query("update db_tables set name = $2 where id = $1")
        .bind(table_id)
        .bind(new_name)
        .execute(pool)
        .await?;
    Ok(())
}

/// Xoá hẳn bảng: DROP bảng vật lý, dọn link nối, rồi xoá metadata.
pub async fn drop_table(pool: &PgPool, table_id: Uuid) -> Result<(), AppError> {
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

/// Điều kiện danh sách bản ghi: cursor + sắp xếp.
pub struct ListParams {
    pub sort_field: String,
    pub sort_desc: bool,
    pub limit: i64,
    /// Con trỏ của dòng cuối trang trước: (giá trị sắp xếp, id).
    pub cursor: Option<(Value, Uuid)>,
    /// Chỉ lấy thùng rác thay vì bản ghi sống.
    pub trashed: bool,
    /// Lọc theo giá trị trường chính chứa chuỗi (tìm kiếm nhanh).
    pub search: Option<String>,
}

impl Default for ListParams {
    fn default() -> Self {
        Self {
            sort_field: "created_at".into(),
            sort_desc: true,
            limit: 100,
            cursor: None,
            trashed: false,
            search: None,
        }
    }
}

/// Cột vật lý dùng để sắp xếp / cursor: ánh xạ tên逻辑 sang cột thật.
fn sort_column(schema: &TableSchema, key: &str) -> Result<String, AppError> {
    match key {
        "created_at" | "modified_at" | "seq" | "id" => Ok(key.to_owned()),
        _ => {
            let f = schema
                .field(key)
                .ok_or_else(|| AppError(anyhow::anyhow!("trường sắp xếp {key} không tồn tại")))?;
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
            if let (Some(target), Value::Array(arr)) =
                (f.config.get("target_table_id").and_then(Value::as_str), v)
            {
                if let Ok(tid) = Uuid::parse_str(target) {
                    links.push((
                        f.id,
                        tid,
                        arr.iter()
                            .filter_map(|x| x.as_str().map(str::to_owned))
                            .collect(),
                    ));
                }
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
fn bind_col<'q>(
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
    let clean = validate_write(schema, data)?;
    let id = Uuid::new_v4();
    let physical = &schema.table.physical_name;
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
    let mut query = sqlx::query(AssertSqlSafe(sql.as_str()))
        .bind(id)
        .bind(user)
        .bind(user);
    for (_, v) in &col_binds {
        query = bind_col(query, v);
    }
    query = bind_col(query, &json_bind.1);
    query
        .execute(pool)
        .await
        .map_err(|e| map_db_error(e, "tạo bản ghi"))?;

    // Link-to-record: ghi vào bảng nối.
    for (field_id, target_table, targets) in &split.links {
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
            .execute(pool)
            .await?;
        }
    }
    get_record(pool, schema, id)
        .await?
        .ok_or_else(|| AppError(anyhow::anyhow!("bản ghi vừa tạo không tìm thấy")))
}

pub async fn update_record(
    pool: &PgPool,
    schema: &TableSchema,
    user: Uuid,
    id: Uuid,
    data: &Value,
) -> Result<RecordOut, AppError> {
    let clean = validate_write(schema, data)?;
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
    let rows = query
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(|e| map_db_error(e, "sửa bản ghi"))?;
    if rows.is_none() {
        return Err(AppError(anyhow::anyhow!(
            "bản ghi không tồn tại hoặc đã bị xoá"
        )));
    }

    // Link-to-record: thay toàn bộ link cũ của từng trường link trong bản ghi.
    for (field_id, target_table, targets) in &split.links {
        sqlx::query("delete from record_links where field_id = $1 and source_id = $2")
            .bind(field_id)
            .bind(id)
            .execute(pool)
            .await?;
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
            .execute(pool)
            .await?;
        }
    }
    get_record(pool, schema, id)
        .await?
        .ok_or_else(|| AppError(anyhow::anyhow!("bản ghi không tìm thấy sau khi sửa")))
}

fn map_db_error(e: sqlx::Error, what: &str) -> AppError {
    AppError(anyhow::anyhow!("{what}: {e}"))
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

/// Đọc danh sách bản ghi: phân trang cursor + sắp xếp ổn định (khóa phụ id).
pub async fn list_records(
    pool: &PgPool,
    schema: &TableSchema,
    params: &ListParams,
) -> Result<(Vec<RecordOut>, Option<(Value, Uuid)>), AppError> {
    let physical = &schema.table.physical_name;
    let sort_col = sort_column(schema, &params.sort_field)?;
    let dir = if params.sort_desc { "desc" } else { "asc" };
    // Sắp xếp ổn định: khóa chính là cột sắp xếp, khóa phụ luôn là id.
    let order = format!("{sort_col} {dir}, id {dir}");

    let mut where_parts: Vec<String> = vec![if params.trashed {
        "deleted_at is not null".into()
    } else {
        "deleted_at is null".into()
    }];
    let mut binds: Vec<Value> = vec![];
    if let Some(search) = &params.search {
        binds.push(Value::String(format!("%{search}%")));
        where_parts.push(format!(
            "coalesce({}::text, '') like $1",
            primary_expr(schema)
        ));
    }
    if let Some((cv, cid)) = &params.cursor {
        binds.push(cv.clone());
        binds.push(Value::String(cid.to_string()));
        let cmp = if params.sort_desc { "<" } else { ">" };
        // Cast chuỗi cursor sang đúng kiểu cột sắp xếp trước khi so sánh;
        // giá trị số hoặc boolean đi thẳng không cần cast chuỗi trung gian.
        let n = binds.len();
        let cv_param = match cv {
            Value::String(_) => format!(
                "${}::text::{}",
                n - 1,
                cursor_cast(schema, &params.sort_field)
            ),
            _ => format!("${}", n - 1),
        };
        where_parts.push(format!("({sort_col}, id) {cmp} ({cv_param}, ${}::uuid)", n));
    }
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
        records
            .last()
            .map(|r| (record_sort_value(schema, r, &params.sort_field), r.id))
    } else {
        None
    };
    Ok((records, next))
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
fn primary_expr(schema: &TableSchema) -> String {
    schema
        .primary_field()
        .map(|p| fields::column_name(&p.key))
        .unwrap_or_else(|| "id::text".into())
}

/// Cast giá trị cursor theo kiểu cột sắp xếp.
fn cursor_cast(schema: &TableSchema, key: &str) -> &'static str {
    let f = schema.field(key);
    match f.map(|f| f.field_type.as_str()) {
        Some("number") | Some("auto_number") => "bigint",
        Some("decimal" | "currency" | "percent" | "duration") => "float8",
        Some("date") => "date",
        Some("datetime") | Some("created_time" | "modified_time") => "timestamptz",
        Some("checkbox") => "boolean",
        Some("user" | "created_by" | "modified_by") => "uuid",
        _ => "text",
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
