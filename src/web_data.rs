//! Trang web của G3: danh sách base, chi tiết base và grid bản ghi.
//!
//! Theo nguyên tắc API-first, các trang này dựng trên cùng tầng `data` mà
//! REST API dùng — không có logic nghiệp vụ riêng ở UI.

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;
use sqlx::AssertSqlSafe;
use uuid::Uuid;

use crate::auth::audit;
use crate::authz::CurrentUser;
use crate::data;
use crate::error::AppError;
use crate::notify;
use crate::records_extra;
use crate::state::AppState;
use crate::templates::{
    BaseDetailView, BaseListTemplate, BaseTableCount, HtmlTemplate, TableViewTemplate, UserView,
};

// ---------- cấu trúc request ----------

#[derive(Deserialize)]
pub struct CreateBaseForm {
    pub name: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Deserialize)]
pub struct CreateTableForm {
    pub name: String,
}

#[derive(Deserialize)]
pub struct CreateRecordForm {
    /// Mọi cặp key=value của form; key là khoá trường trong bảng.
    #[serde(flatten)]
    pub rest: std::collections::HashMap<String, String>,
}

#[derive(Deserialize)]
pub struct TablePageQuery {
    pub trashed: Option<String>,
    pub cursor: Option<String>,
    pub cursor_id: Option<String>,
}

// ---------- trang base ----------

/// Trang danh sách base; mọi người đã đăng nhập đều thấy.
pub async fn bases_page(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Response, AppError> {
    render_bases(&state, &current, String::new(), String::new(), None).await
}

async fn render_bases(
    state: &AppState,
    current: &CurrentUser,
    error: String,
    ok: String,
    created_name: Option<String>,
) -> Result<Response, AppError> {
    // Danh sách base scope theo người dùng: trước đây liệt kê mọi base của
    // toàn instance (tên + mô tả) cho bất kỳ ai đăng nhập (audit 1.1a).
    // admin (base.admin) vẫn thấy hết; người thường chỉ thấy base mình là
    // chủ hoặc được gắn vai.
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
    let mut views = vec![];
    for b in bases {
        let n: i64 = sqlx::query_scalar("select count(*) from db_tables where base_id = $1")
            .bind(b.id)
            .fetch_one(&state.pool)
            .await?;
        views.push(BaseTableCount {
            id: b.id.to_string(),
            name: b.name,
            description: b.description,
            table_count: n,
        });
    }
    Ok(HtmlTemplate(BaseListTemplate {
        user: user_view(current),
        bases: views,
        error,
        ok,
        created_name: created_name.unwrap_or_default(),
    })
    .into_response())
}

pub async fn create_base_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    axum::Form(form): axum::Form<CreateBaseForm>,
) -> Result<Response, AppError> {
    // Trang này dùng cho người đã đăng nhập; quyền tạo base vẫn cần extractor.
    if !current.can(crate::authz::BASE_CREATE) {
        return Ok(render_bases(
            &state,
            &current,
            crate::i18n::tr("Bạn không có quyền tạo base."),
            String::new(),
            None,
        )
        .await?
        .into_response());
    }
    let name = form.name.trim().to_owned();
    if name.is_empty() || name.chars().count() > 80 {
        return Ok(render_bases(
            &state,
            &current,
            crate::i18n::tr("Tên base cần 1–80 ký tự."),
            String::new(),
            None,
        )
        .await?
        .into_response());
    }
    let id = data::create_base(&state.pool, current.user.id, &name, &form.description).await?;
    audit(
        &state.pool,
        Some(current.user.id),
        "base.created",
        &name,
        serde_json::json!({ "base_id": id, "via": "ui" }),
        None,
    )
    .await?;
    Ok(Redirect::to("/app/bases").into_response())
}

// ---------- trang chi tiết base ----------

pub async fn base_detail_page(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(base_id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !crate::authz::can_access_base(&state.pool, &current, base_id).await? {
        return Ok(not_found_page());
    }
    let Some(base) = data::list_bases(&state.pool)
        .await?
        .into_iter()
        .find(|b| b.id == base_id)
    else {
        return Ok(not_found_page());
    };
    let tables = data::list_tables(&state.pool, base_id).await?;
    let mut views = vec![];
    for t in tables {
        let Some(schema) = data::load_schema(&state.pool, t.id).await? else {
            continue;
        };
        let physical = &schema.table.physical_name;
        let n: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "select count(*) from {physical} where deleted_at is null"
        )))
        .fetch_one(&state.pool)
        .await?;
        views.push(BaseTableCount {
            id: t.id.to_string(),
            name: t.name,
            description: String::new(),
            table_count: n,
        });
    }
    Ok(HtmlTemplate(BaseDetailView {
        user: user_view(&current),
        base_id: base.id.to_string(),
        base_name: base.name,
        base_description: if base.description.is_empty() {
            "Chưa có mô tả.".into()
        } else {
            base.description
        },
        tables: views,
        error: String::new(),
    })
    .into_response())
}

pub async fn create_table_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(base_id): Path<Uuid>,
    axum::Form(form): axum::Form<CreateTableForm>,
) -> Result<Response, AppError> {
    if !current.can(crate::authz::RECORD_EDIT) {
        return Ok(crate::authz::forbidden_page());
    }
    // Tạo bảng trong base của người khác = ghi cấu trúc vào base private.
    if !crate::authz::can_access_base(&state.pool, &current, base_id).await? {
        return Ok(not_found_page());
    }
    let name = form.name.trim().to_owned();
    if name.is_empty() || name.chars().count() > 80 {
        return Ok(Redirect::to(&format!("/app/bases/{base_id}")).into_response());
    }
    // Bảng mới có một trường chính "ten" kiểu dòng đơn; các trường khác thêm sau.
    let defs = vec![data::FieldDef {
        key: "ten".into(),
        name: "Tên".into(),
        field_type: "single_line".into(),
        config: serde_json::json!({}),
        is_primary: true,
        required: false,
    }];
    match data::create_table(&state.pool, base_id, &name, &defs).await {
        Ok(table_id) => {
            audit(
                &state.pool,
                Some(current.user.id),
                "table.created",
                &name,
                serde_json::json!({ "base_id": base_id, "table_id": table_id, "via": "ui" }),
                None,
            )
            .await?;
            Ok(Redirect::to(&format!("/app/tables/{table_id}")).into_response())
        }
        Err(e) => Err(e),
    }
}

// ---------- trang bảng ----------

/// Một cột hiển thị của grid.
pub struct GridField {
    pub key: String,
    pub name: String,
    pub required: bool,
    /// Có nhập liệu được ở form thêm bản ghi hay không.
    pub editable: bool,
    /// Loại input HTML cho form: text / number / date / datetime / checkbox / select / textarea.
    pub input_kind: &'static str,
    /// Gợi ý placeholder.
    pub hint: String,
    /// Danh sách lựa chọn cho select.
    pub options: Vec<String>,
}

fn grid_fields(schema: &data::TableSchema) -> Vec<GridField> {
    schema
        .fields
        .iter()
        .map(|f| {
            let editable = !crate::fields::AUTO_TYPES.contains(&f.field_type.as_str())
                && !crate::fields::COMPUTED_TYPES.contains(&f.field_type.as_str());
            let input_kind = match f.field_type.as_str() {
                "single_line" => "text",
                "long_text" => "textarea",
                "number" | "decimal" | "currency" | "percent" | "duration" => "number",
                "date" => "date",
                "datetime" => "datetime",
                "checkbox" => "checkbox",
                "single_select" | "multi_select" => "select",
                _ => "text",
            };
            let hint = match f.field_type.as_str() {
                "number" => "số nguyên",
                "decimal" | "currency" | "percent" | "duration" => "số thập phân",
                "datetime" => "ISO 8601, vd 2026-12-10T09:00:00Z",
                _ => "",
            };
            GridField {
                key: f.key.clone(),
                name: f.name.clone(),
                required: f.required,
                editable,
                input_kind,
                hint: hint.into(),
                options: crate::fields::select_options(&f.config),
            }
        })
        .collect()
}

/// Giá trị một ô grid dạng chuỗi hiển thị; None hiển thị gạch ngang.
fn cell_text(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::Null => None,
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Bool(b) => Some(if *b { "✓".into() } else { "—".into() }),
        serde_json::Value::Array(arr) => Some(
            arr.iter()
                .map(|x| x.as_str().unwrap_or_default().to_owned())
                .collect::<Vec<_>>()
                .join(", "),
        ),
        other => Some(other.to_string()),
    }
}

/// Phần thân dùng chung của trang bảng: vẽ grid, form thêm bản ghi, thùng rác.
async fn table_page_inner(
    state: &AppState,
    current: &CurrentUser,
    table_id: Uuid,
    q: &TablePageQuery,
    error: Option<String>,
) -> Result<Response, AppError> {
    let Some(schema) = data::load_schema(&state.pool, table_id).await? else {
        return Ok(not_found_page());
    };
    // Trang bảng cũ (grid G3) cũng phải qua cánh cửa base như trang view G4.
    if !crate::authz::can_access_table(&state.pool, current, table_id).await? {
        return Ok(not_found_page());
    }
    let trashed = q.trashed.as_deref() == Some("1");
    let params = data::ListParams {
        trashed,
        limit: 50,
        cursor: match (&q.cursor, &q.cursor_id) {
            (Some(cv), Some(cid)) => Uuid::parse_str(cid)
                .ok()
                .map(|id| (vec![serde_json::Value::String(cv.clone())], id)),
            _ => None,
        },
        ..Default::default()
    };
    let (records, next) = data::list_records(&state.pool, &schema, &params).await?;

    // Đếm bản ghi sống và trong thùng rác cho nhãn trang.
    let physical = &schema.table.physical_name;
    let live_count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "select count(*) from {physical} where deleted_at is null"
    )))
    .fetch_one(&state.pool)
    .await?;
    let trashed_count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "select count(*) from {physical} where deleted_at is not null"
    )))
    .fetch_one(&state.pool)
    .await?;

    let grid = grid_fields(&schema);
    let headers: Vec<String> = schema.fields.iter().map(|f| f.name.clone()).collect();
    let rows: Vec<crate::templates::GridRow> = records
        .iter()
        .map(|r| crate::templates::GridRow {
            id: r.id.to_string(),
            cells: schema
                .fields
                .iter()
                .map(|f| r.data.get(&f.key).and_then(cell_text))
                .collect(),
        })
        .collect();

    // Tên base để đường "← base" hiển thị đúng.
    let base_name: Option<String> = sqlx::query_scalar("select name from bases where id = $1")
        .bind(schema.table.base_id)
        .fetch_optional(&state.pool)
        .await?;

    Ok(HtmlTemplate(TableViewTemplate {
        user: user_view(current),
        table_id: table_id.to_string(),
        table_name: schema.table.name.clone(),
        base_id: schema.table.base_id.to_string(),
        base_name: base_name.unwrap_or_default(),
        field_count: schema.fields.len(),
        record_count: live_count,
        trashed_count,
        trashed,
        fields: grid,
        headers,
        records: rows,
        next_cursor: next.map(|(values, id)| {
            (
                match values.first() {
                    Some(serde_json::Value::String(s)) => s.clone(),
                    _ => serde_json::to_string(&values).unwrap_or_default(),
                },
                id.to_string(),
            )
        }),
        error: error.unwrap_or_default(),
        ok: String::new(),
        ok_message: String::new(),
    })
    .into_response())
}

pub async fn create_record_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(table_id): Path<Uuid>,
    axum::Form(form): axum::Form<CreateRecordForm>,
) -> Result<Response, AppError> {
    if !current.can(crate::authz::RECORD_EDIT) {
        return Ok(forbidden_page());
    }
    let Some(schema) = data::load_schema(&state.pool, table_id).await? else {
        return Ok(not_found_page());
    };
    if !crate::authz::can_access_table(&state.pool, &current, table_id).await? {
        return Ok(not_found_page());
    }
    // Chuyển giá trị form (chuỗi) sang JSON theo đúng kiểu trường.
    // Chuỗi có nội dung mà parse sai kiểu là lỗi — không lặng lẽ bỏ trường.
    let mut obj = serde_json::Map::new();
    let mut form_error: Option<String> = None;
    for f in &schema.fields {
        let Some(raw) = form.rest.get(&f.key) else {
            continue;
        };
        let raw = raw.as_str();
        let v = match f.field_type.as_str() {
            "number" => match raw.parse::<i64>() {
                Ok(n) => serde_json::Value::from(n),
                Err(_) if raw.is_empty() => serde_json::Value::Null,
                Err(_) => {
                    form_error = Some(format!("Trường {} cần số nguyên.", f.key));
                    serde_json::Value::Null
                }
            },
            "decimal" | "currency" | "percent" | "duration" => match raw.parse::<f64>() {
                Ok(n) => serde_json::Value::from(n),
                Err(_) if raw.is_empty() => serde_json::Value::Null,
                Err(_) => {
                    form_error = Some(format!("Trường {} cần số thập phân.", f.key));
                    serde_json::Value::Null
                }
            },
            "checkbox" => serde_json::Value::Bool(raw == "true"),
            _ if raw.is_empty() => serde_json::Value::Null,
            _ => serde_json::Value::String(raw.to_owned()),
        };
        if !v.is_null() {
            obj.insert(f.key.clone(), v);
        }
    }
    if let Some(msg) = form_error {
        return render_table_with_error(&state, &current, table_id, msg).await;
    }
    match data::insert_record(
        &state.pool,
        &schema,
        current.user.id,
        &serde_json::Value::Object(obj),
    )
    .await
    {
        Ok(r) => {
            // G7: bản ghi mới đẩy tới người đang mở view của bảng này.
            notify::record_changed(
                &state,
                table_id,
                "created",
                r.id,
                current.user.id,
                &current.user.username,
            )
            .await;
            Ok(Redirect::to(&format!("/app/tables/{table_id}")).into_response())
        }
        // Lỗi validation hiển thị lại trang bảng kèm thông báo tiếng Việt.
        Err(e) => {
            let msg = format!("{:#}", e.0);
            Ok(render_table_with_error(&state, &current, table_id, msg).await?)
        }
    }
}

/// Vẽ lại trang bảng với một dòng lỗi ở đầu (dùng cho lỗi validation khi thêm bản ghi).
async fn render_table_with_error(
    state: &AppState,
    current: &CurrentUser,
    table_id: Uuid,
    error: String,
) -> Result<Response, AppError> {
    let q = TablePageQuery {
        trashed: None,
        cursor: None,
        cursor_id: None,
    };
    let mut res = match table_page_inner(state, current, table_id, &q, Some(error)).await {
        Ok(res) => res,
        Err(e) => return Err(e),
    };
    *res.status_mut() = axum::http::StatusCode::UNPROCESSABLE_ENTITY;
    Ok(res)
}

pub async fn trash_record_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((table_id, record_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, AppError> {
    if !current.can(crate::authz::RECORD_EDIT) {
        return Ok(forbidden_page());
    }
    if !crate::authz::can_access_table(&state.pool, &current, table_id).await? {
        return Ok(not_found_page());
    }
    // Chỉ ghi audit / phát realtime khi bản ghi thật sự vào thùng rác;
    // bản ghi không còn hoặc đã bị xoá thì trả 404 thay vì giả vờ thành công.
    match records_extra::trash_record_by_id(&state.pool, Some(current.user.id), table_id, record_id)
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
        serde_json::json!({ "table_id": table_id, "record_id": record_id, "via": "ui" }),
        None,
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
    Ok(Redirect::to(&format!("/app/tables/{table_id}")).into_response())
}

pub async fn restore_record_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((table_id, record_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, AppError> {
    if !current.can(crate::authz::RECORD_EDIT) {
        return Ok(forbidden_page());
    }
    if !crate::authz::can_access_table(&state.pool, &current, table_id).await? {
        return Ok(not_found_page());
    }
    match records_extra::restore_record_by_id(
        &state.pool,
        Some(current.user.id),
        table_id,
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
        serde_json::json!({ "table_id": table_id, "record_id": record_id, "via": "ui" }),
        None,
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
    Ok(Redirect::to(&format!("/app/tables/{table_id}?trashed=1")).into_response())
}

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

fn not_found_page() -> Response {
    (
        axum::http::StatusCode::NOT_FOUND,
        HtmlTemplate(crate::templates::NotFoundTemplate),
    )
        .into_response()
}

fn forbidden_page() -> Response {
    (
        axum::http::StatusCode::FORBIDDEN,
        HtmlTemplate(crate::templates::ForbiddenTemplate),
    )
        .into_response()
}
