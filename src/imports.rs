//! G8 — import CSV / XLSX / JSON chạy trên worker nền.
//!
//! Upload xếp job vào bảng `import_jobs`; worker nhận job, so khớp cột với
//! trường hiện có (khớp theo key hoặc tên, không phân biệt hoa thường),
//! nhận dạng kiểu cho cột chưa có khi bật "tự tạo cột", rồi chèn từng dòng
//! và ghi lại lỗi của từng dòng. Import lớn không chặn UI: handler chỉ xếp
//! job và trả về ngay; tiến trình chạy ngầm cập nhật tiến độ theo mảnh.

use std::collections::HashMap;
use std::io::Cursor;

use axum::extract::multipart::Multipart;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use serde_json::{json, Map, Value};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::audit;
use crate::authz::{self, CurrentUser};
use crate::data::{self, FieldDef, TableSchema};
use crate::error::AppError;
use crate::state::AppState;
use crate::templates::{HtmlTemplate, ImportJobView, ImportPageTemplate, UserView};
use crate::web_views::parse_form_value;

/// Giới hạn tệp import (payload multipart).
pub const MAX_IMPORT_BYTES: usize = 64 * 1024 * 1024;
/// Số lỗi từng dòng giữ lại trong báo cáo (đủ để sửa tay phần đầu).
const MAX_ROW_ERRORS: usize = 2000;
/// Cập nhật tiến độ sau mỗi số dòng.
const PROGRESS_EVERY: usize = 500;
/// Số cột mẫu để nhận dạng kiểu khi tự tạo cột.
const TYPE_SAMPLE: usize = 500;

// ---------- mô hình ----------

#[derive(sqlx::FromRow)]
pub struct ImportJob {
    pub id: Uuid,
    pub user_id: Uuid,
    pub table_id: Uuid,
    pub kind: String,
    pub status: String,
    pub total_rows: i32,
    pub ok_rows: i32,
    pub error_rows: i32,
    pub auto_fields: bool,
    pub columns_matched: Value,
    pub columns_skipped: Value,
    pub errors: Value,
    pub error: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub finished_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// Thư mục giữ tệp import chờ worker đọc, dưới gốc storage.
fn import_dir(state: &AppState) -> std::path::PathBuf {
    std::path::Path::new(&state.config.storage_dir).join("imports")
}

// ---------- tạo job ----------

/// Kết quả xếp job: id của job, hoặc lỗi kèm mã HTTP.
pub enum CreateOutcome {
    Job(Uuid),
    Error(StatusCode, String),
}

/// Nhận tệp từ multipart, lưu xuống thư mục import và xếp job.
/// Dùng chung cho REST và form web.
async fn create_job(
    state: &AppState,
    current: &CurrentUser,
    table_id: Uuid,
    mut multipart: Multipart,
) -> Result<CreateOutcome, AppError> {
    if !current.can(authz::RECORD_EDIT) {
        return Ok(CreateOutcome::Error(
            StatusCode::FORBIDDEN,
            "không có quyền import".into(),
        ));
    }
    let Some(_schema) = data::load_schema(&state.pool, table_id).await? else {
        return Ok(CreateOutcome::Error(
            StatusCode::NOT_FOUND,
            "bảng không tồn tại".into(),
        ));
    };
    // Import là đường ghi hàng loạt: người ngoài base không được xếp job
    // vào bảng private (audit 1.1a).
    if !authz::can_access_table(&state.pool, &current, table_id).await? {
        return Ok(CreateOutcome::Error(
            StatusCode::NOT_FOUND,
            "bảng không tồn tại".into(),
        ));
    };

    let mut kind = String::new();
    let mut bytes: Option<(Vec<u8>, String)> = None;
    let mut auto_fields = false;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| AppError(anyhow::anyhow!("đọc multipart lỗi: {e}")))?
    {
        match field.name().unwrap_or("") {
            "auto_fields" => {
                auto_fields = field.text().await.unwrap_or_default() == "on";
            }
            "file" => {
                let name = field.file_name().unwrap_or_default().to_owned();
                let data = field
                    .bytes()
                    .await
                    .map_err(|e| AppError(anyhow::anyhow!("đọc tệp lỗi: {e}")))?;
                if data.len() > MAX_IMPORT_BYTES {
                    return Ok(CreateOutcome::Error(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "tệp import tối đa 64 MB".into(),
                    ));
                }
                kind = name.rsplit('.').next().unwrap_or_default().to_lowercase();
                bytes = Some((data.to_vec(), name));
            }
            _ => {}
        }
    }
    let Some((data, name)) = bytes else {
        return Ok(CreateOutcome::Error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "thiếu trường 'file'".into(),
        ));
    };
    if !matches!(kind.as_str(), "csv" | "xlsx" | "json") {
        return Ok(CreateOutcome::Error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "chỉ nhận tệp .csv, .xlsx hoặc .json".into(),
        ));
    }

    let id = Uuid::new_v4();
    let dir = import_dir(state);
    // PH4-7: ghi 64 MB bằng std::fs trực tiếp trong async treo worker-thread
    // của request khác trên đĩa chậm — chuyển sang spawn_blocking.
    let data_clone = data.clone();
    let kind_clone = kind.clone();
    let path = tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&dir)
            .map_err(|e| anyhow::anyhow!("không tạo được thư mục import: {e}"))?;
        let path = dir.join(format!("{id}.{kind_clone}"));
        std::fs::write(&path, &data_clone)
            .map_err(|e| anyhow::anyhow!("không ghi được tệp import: {e}"))?;
        Ok::<_, anyhow::Error>(path)
    })
    .await
    .map_err(|e| anyhow::anyhow!("task ghi import lỗi: {e}"))?
    .map_err(|e| AppError(e))?;

    sqlx::query(
        "insert into import_jobs (id, user_id, table_id, kind, file_path, auto_fields)
         values ($1, $2, $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(current.user.id)
    .bind(table_id)
    .bind(&kind)
    .bind(path.to_string_lossy().to_string())
    .bind(auto_fields)
    .execute(&state.pool)
    .await
    .map_err(|e| {
        // V2-79: INSERT fail trước đây để tệp mồ côi trong imports/ đầy đĩa
        // chậm — dọn ngay tệp vừa ghi.
        let p = path.clone();
        let _ = std::fs::remove_file(&p);
        AppError(anyhow::anyhow!("không tạo được job import: {e}"))
    })?;
    audit(
        &state.pool,
        Some(current.user.id),
        "import.created",
        &name,
        json!({ "job_id": id, "table_id": table_id, "kind": kind, "bytes": data.len() }),
        None,
    )
    .await?;
    Ok(CreateOutcome::Job(id))
}

/// REST: xếp job import, trả 202 kèm id để theo dõi.
pub async fn create_api(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(table_id): Path<Uuid>,
    multipart: Multipart,
) -> Result<Response, AppError> {
    match create_job(&state, &current, table_id, multipart).await? {
        CreateOutcome::Job(id) => Ok((
            StatusCode::ACCEPTED,
            Json(json!({ "id": id, "status": "pending" })),
        )
            .into_response()),
        CreateOutcome::Error(code, msg) => {
            Ok((code, Json(json!({ "error": msg }))).into_response())
        }
    }
}

fn job_json(j: &ImportJob) -> Value {
    json!({
        "id": j.id,
        "table_id": j.table_id,
        "kind": j.kind,
        "status": j.status,
        "total_rows": j.total_rows,
        "ok_rows": j.ok_rows,
        "error_rows": j.error_rows,
        "auto_fields": j.auto_fields,
        "columns_matched": j.columns_matched,
        "columns_skipped": j.columns_skipped,
        "errors": j.errors,
        "error": j.error,
        "created_at": j.created_at.to_rfc3339(),
        "finished_at": j.finished_at.map(|v| v.to_rfc3339()),
    })
}

async fn status_api(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    let Some(j) = fetch_job(&state.pool, id).await? else {
        return Ok((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "không có job" })),
        )
            .into_response());
    };
    if j.user_id != current.user.id && !current.can(authz::BASE_ADMIN) {
        return Ok((
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "không phải job của bạn" })),
        )
            .into_response());
    }
    Ok(Json(job_json(&j)).into_response())
}

pub async fn fetch_job(pool: &PgPool, id: Uuid) -> Result<Option<ImportJob>, AppError> {
    let row = sqlx::query_as::<_, ImportJob>(
        "select id, user_id, table_id, kind, status, total_rows, ok_rows, error_rows,
                auto_fields, columns_matched, columns_skipped, errors, error, created_at, finished_at
         from import_jobs where id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/tables/{table_id}/import",
            post(create_api).layer(axum::extract::DefaultBodyLimit::max(MAX_IMPORT_BYTES)),
        )
        .route("/api/v1/imports/{id}", get(status_api))
}

// ---------- worker ----------

/// Vòng quét worker: nhận job đang chờ, xử lý tới hết rồi quét tiếp.
/// V2-79: dọn tệp import mồ côi — tệp trên đĩa không còn job pending/running
/// nào tham chiếu (job hỏng/hoàn tất đã bị dọn đường chính, hoặc crash giữa
/// ghi tệp và INSERT job). Chạy trong import_loop mỗi 10 phút.
async fn cleanup_orphan_import_files(state: &AppState) -> anyhow::Result<()> {
    let dir = import_dir(state);
    let live: Vec<String> = sqlx::query_scalar(
        "select file_path from import_jobs
         where file_path is not null and status in ('pending', 'running')",
    )
    .fetch_all(&state.pool)
    .await?;
    let live: std::collections::HashSet<String> = live.into_iter().collect();
    let entries = tokio::task::spawn_blocking(move || std::fs::read_dir(&dir))
        .await?
        .map_err(|e| anyhow::anyhow!("đọc thư mục import lỗi: {e}"))?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) == Some("part") {
            continue;
        }
        let ps = p.to_string_lossy().to_string();
        if !live.contains(&ps) {
            let _ = tokio::task::spawn_blocking(move || std::fs::remove_file(&p)).await;
        }
    }
    Ok(())
}

pub async fn import_loop(state: AppState) {
    // Tiến trình khởi động lại: job còn 'running' là của lần chạy cũ bỏ dở,
    // không ai xử lý nữa — đánh dấu hỏng thay vì để kẹt mãi.
    let _ = sqlx::query(
        "update import_jobs set status = 'failed',
             error = 'tiến trình khởi động lại giữa chừng khi nhập', finished_at = now()
         where status = 'running'",
    )
    .execute(&state.pool)
    .await;
    let mut since_sweep = std::time::Instant::now();
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        // V2-22: sweep định kỳ job running kẹt (panic giữa run_job trước đây
        // chỉ được dọn lúc boot): quá 30 phút chưa xong là bỏ dở.
        if since_sweep.elapsed() >= std::time::Duration::from_secs(600) {
            since_sweep = std::time::Instant::now();
            let _ = sqlx::query(
                "update import_jobs set status = 'failed',
                     error = 'job kẹt trạng thái running quá 30 phút — đánh dấu hỏng',
                     finished_at = now()
                 where status = 'running' and started_at < now() - interval '30 minutes'",
            )
            .execute(&state.pool)
            .await;
            // V2-79: tệp mồ côi (job fail/crash trước khi dọn) trong imports/
            // xoá định kỳ — không để đầy đĩa.
            let _ = cleanup_orphan_import_files(&state).await;
        }
        let claimed: Option<Uuid> = sqlx::query_scalar(
            "update import_jobs set status = 'running', started_at = now()
             where id = (
                 select id from import_jobs where status = 'pending'
                 order by created_at limit 1 for update skip locked
             )
             returning id",
        )
        .fetch_optional(&state.pool)
        .await
        .ok()
        .flatten();
        match claimed {
            Some(id) => {
                if let Err(e) = run_job(&state, id).await {
                    tracing::error!(%e, "import job lỗi");
                    let _ = sqlx::query(
                        "update import_jobs set status = 'failed', error = $1,
                             finished_at = now() where id = $2",
                    )
                    .bind(format!("{e:#}"))
                    .bind(id)
                    .execute(&state.pool)
                    .await;
                }
            }
            None => tokio::time::sleep(std::time::Duration::from_secs(1)).await,
        }
    }
}

/// Kết quả đọc tệp: header + các dòng (ô rỗng giữ None).
type ParsedRows = (Vec<String>, Vec<Vec<Option<String>>>);

/// 3.1: trần số dòng nạp vào RAM cho một lần import — parsing giữ toàn bộ
/// rows trong Vec; trần giữ bộ nhớ biên giới thay vì để file CSV "không có
/// cuối" kéo cả GB.
pub const MAX_IMPORT_ROWS: usize = 500_000;

fn rows_capped_error() -> String {
    format!(
        "tệp vượt {MAX_IMPORT_ROWS} dòng — tách nhỏ trước khi nhập (mỗi lần tối đa 500 nghìn dòng)"
    )
}

/// Đọc tệp theo kind → (header, các dòng); ô rỗng giữ None.
fn parse_file(kind: &str, bytes: Vec<u8>) -> Result<ParsedRows, String> {
    match kind {
        "csv" => parse_csv(bytes),
        "xlsx" => parse_xlsx(bytes),
        "json" => parse_json(bytes),
        other => Err(format!("định dạng không hỗ trợ: {other}")),
    }
}

/// Ngửi dấu phân tách từ vài dòng đầu: ứng viên nào cho số cột ổn định (≥2)
/// qua các dòng thì thắng; mặc định dấu phẩy.
fn sniff_delimiter(sample: &str) -> u8 {
    let lines: Vec<&str> = sample
        .lines()
        .filter(|l| !l.trim().is_empty())
        .take(5)
        .collect();
    for d in *b";\t|," {
        let counts: Vec<usize> = lines.iter().map(|l| l.split(d as char).count()).collect();
        if counts.len() >= 2
            && counts.iter().all(|c| *c >= 2)
            && counts.windows(2).all(|w| w[0] == w[1])
        {
            return d;
        }
    }
    b','
}

fn parse_csv(bytes: Vec<u8>) -> Result<ParsedRows, String> {
    let sample = String::from_utf8_lossy(&bytes);
    let delim = sniff_delimiter(&sample);
    // has_headers(false): tách dòng tiêu đề thủ công để giữ cùng cách xử lý
    // với XLSX / JSON (records() mặc định lại nuốt dòng đầu).
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(delim)
        .flexible(true)
        .has_headers(false)
        .trim(csv::Trim::All)
        .from_reader(Cursor::new(&bytes));
    let mut headers: Vec<String> = vec![];
    let mut rows: Vec<Vec<Option<String>>> = vec![];
    let mut first = true;
    for rec in reader.records() {
        let rec = rec.map_err(|e| format!("đọc CSV dòng lỗi: {e}"))?;
        if first {
            headers = rec.iter().map(|h| h.trim().to_owned()).collect();
            first = false;
            continue;
        }
        rows.push(rec.iter().map(|c| Some(c.to_owned())).collect());
        // 3.1: không để Vec phình vô hạn.
        if rows.len() >= MAX_IMPORT_ROWS {
            return Err(rows_capped_error());
        }
    }
    Ok((headers, rows))
}

fn parse_xlsx(bytes: Vec<u8>) -> Result<ParsedRows, String> {
    use calamine::{Data, Reader, Xlsx};
    let mut book: Xlsx<_> =
        Xlsx::new(Cursor::new(bytes)).map_err(|e| format!("mở XLSX lỗi: {e}"))?;
    let Some(name) = book.sheet_names().first().cloned() else {
        return Err("tệp XLSX không có sheet nào".into());
    };
    let range = book
        .worksheet_range(&name)
        .map_err(|e| format!("đọc sheet lỗi: {e}"))?;
    let mut rows = range.rows();
    let header_row = rows
        .next()
        .ok_or("sheet rỗng — thiếu dòng tiêu đề")?
        .to_vec();
    let headers: Vec<String> = header_row
        .iter()
        .map(|c| c.to_string().trim().to_owned())
        .collect();
    // 3.1: calamine worksheet_range đã nạp cả sheet — chặn trước khi copy thêm
    // bản String đầy đủ vào Vec thứ hai.
    if range.height() > MAX_IMPORT_ROWS {
        return Err(rows_capped_error());
    }
    let data: Vec<Vec<Option<String>>> = rows
        .map(|r| {
            r.iter()
                .map(|c| match c {
                    Data::Empty => None,
                    other => Some(other.to_string()),
                })
                .collect()
        })
        .collect();
    Ok((headers, data))
}

fn parse_json(bytes: Vec<u8>) -> Result<ParsedRows, String> {
    let parsed: Value = serde_json::from_slice(&bytes).map_err(|e| format!("JSON lỗi: {e}"))?;
    // Chấp nhận mảng trực tiếp hoặc bọc trong { "records": [...] }.
    let list = match parsed {
        Value::Array(a) => a,
        Value::Object(ref o) => o
            .get("records")
            .and_then(Value::as_array)
            .cloned()
            .ok_or("JSON cần là mảng đối tượng, hoặc {\"records\": [...] }")?,
        _ => return Err("JSON cần là mảng đối tượng".into()),
    };
    // 3.1: mảng JSON không giới hạn dòng sẽ phình Vec rows.
    if list.len() > MAX_IMPORT_ROWS {
        return Err(rows_capped_error());
    }
    // Header = hợp nhất các khoá theo thứ tự xuất hiện đầu tiên.
    let mut headers: Vec<String> = vec![];
    for item in &list {
        if let Value::Object(o) = item {
            for k in o.keys() {
                if !headers.iter().any(|h| h == k) {
                    headers.push(k.clone());
                }
            }
        }
    }
    let rows: Vec<Vec<Option<String>>> = list
        .into_iter()
        .map(|item| {
            let o = item.as_object().cloned().unwrap_or_default();
            headers
                .iter()
                .map(|h| match o.get(h) {
                    Some(Value::Null) | None => None,
                    Some(Value::String(s)) => Some(s.clone()),
                    Some(other) => Some(other.to_string()),
                })
                .collect()
        })
        .collect();
    Ok((headers, rows))
}

/// Key thân thiện từ tên cột: bỏ dấu, chữ thường, ký tự lạ thành gạch dưới.
fn slug_key(header: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let flat: String = header
        .nfd()
        .filter(|c| !unicode_normalization::char::is_combining_mark(*c))
        .flat_map(|c| c.to_lowercase())
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut out = String::new();
    let mut prev_us = true; // bỏ gạch dưới đứng đầu / kề nhau
    for c in flat.chars() {
        if c == '_' {
            if !prev_us && !out.is_empty() {
                out.push('_');
            }
            prev_us = true;
        } else {
            out.push(c);
            prev_us = false;
        }
    }
    let out = out.trim_matches('_').to_owned();
    if out.is_empty() {
        "cot".into()
    } else if out.chars().next().unwrap().is_ascii_digit() {
        format!("c_{out}")
    } else {
        out
    }
    .chars()
    .take(40)
    .collect()
}

/// Nhận dạng kiểu từ mẫu giá trị, dùng khi tự tạo cột.
fn infer_type(samples: &[String]) -> &'static str {
    let vals: Vec<&String> = samples
        .iter()
        .filter(|s| !s.is_empty())
        .take(TYPE_SAMPLE)
        .collect();
    if vals.is_empty() {
        return "single_line";
    }
    if vals.iter().all(|v| v.parse::<i64>().is_ok()) {
        return "number";
    }
    if vals.iter().all(|v| v.parse::<f64>().is_ok()) {
        return "decimal";
    }
    if vals.iter().all(|v| {
        matches!(
            v.to_lowercase().as_str(),
            "true" | "false" | "yes" | "no" | "có" | "không"
        )
    }) {
        return "checkbox";
    }
    if vals
        .iter()
        .all(|v| v.len() == 10 && chrono::NaiveDate::parse_from_str(v, "%Y-%m-%d").is_ok())
    {
        return "date";
    }
    "single_line"
}

/// Một cột đã khớp: vị trí trong tệp + field key tương ứng.
struct ColumnMatch {
    header: String,
    key: String,
}

/// So khớp header với trường: theo key chính xác → key không hoa thường →
/// tên không hoa thường. Cột hệ thống / attachment không nhập qua import.
/// Header trùng tên: chỉ cột ĐẦU được khớp — cột sau bị bỏ và nêu rõ lý do
/// (trước đây cột cuối âm thầm thắng, dữ liệu cột đầu bị bỏ).
fn match_columns(
    schema: &TableSchema,
    headers: &[String],
) -> (Vec<ColumnMatch>, Vec<Value>, Vec<(String, String)>) {
    let mut matches = vec![];
    let mut matched = vec![];
    let mut skipped: Vec<(String, String)> = vec![];
    let mut seen_headers: Vec<String> = vec![];
    for h in headers {
        if h.trim().is_empty() {
            continue;
        }
        let lower = h.trim().to_lowercase();
        if seen_headers.iter().any(|s| s == &lower) {
            skipped.push((
                h.clone(),
                "trùng tên cột trước — chỉ cột đầu được dùng".into(),
            ));
            continue;
        }
        seen_headers.push(lower.clone());
        let field = schema
            .fields
            .iter()
            .find(|f| f.key == h.trim())
            .or_else(|| {
                schema
                    .fields
                    .iter()
                    .find(|f| f.key.to_lowercase() == lower || f.name.to_lowercase() == lower)
            });
        match field {
            Some(f) => {
                if crate::fields::AUTO_TYPES.contains(&f.field_type.as_str())
                    || crate::fields::COMPUTED_TYPES.contains(&f.field_type.as_str())
                    || f.field_type == "attachment"
                {
                    skipped.push((h.clone(), format!("trường {} không nhập qua import", f.key)));
                } else {
                    matches.push(ColumnMatch {
                        header: h.clone(),
                        key: f.key.clone(),
                    });
                    matched.push(json!({ "header": h, "field": f.key }));
                }
            }
            None => skipped.push((h.clone(), "chưa khớp trường nào".into())),
        }
    }
    (matches, matched, skipped)
}

/// Chuyển chuỗi thô thành giá trị JSON theo kiểu trường; ô rỗng là Null.
/// Trường user nhận thêm username thay vì bắt buõ uuid.
async fn cell_value(pool: &PgPool, field_type: &str, raw: &str) -> Result<Value, String> {
    let raw_trimmed = raw.trim();
    if raw_trimmed.is_empty() {
        return Ok(Value::Null);
    }
    if field_type == "user" {
        if Uuid::parse_str(raw_trimmed).is_ok() {
            return Ok(Value::String(raw_trimmed.to_owned()));
        }
        // Nhận dạng theo tên người dùng.
        let id: Option<String> = sqlx::query_scalar(
            "select id::text from users where lower(username) = lower($1) and is_active",
        )
        .bind(raw_trimmed)
        .fetch_optional(pool)
        .await
        .map_err(|e| format!("tra cứu người dùng lỗi: {e}"))?;
        return id
            .map(Value::String)
            .ok_or_else(|| format!("không có người dùng tên {raw_trimmed}"));
    }
    parse_form_value(field_type, raw_trimmed)
}

async fn run_job(state: &AppState, id: Uuid) -> anyhow::Result<()> {
    // Chi tiết job kể cả file_path (chỉ dùng nội bộ worker).
    #[derive(sqlx::FromRow)]
    struct JobRow {
        user_id: Uuid,
        table_id: Uuid,
        kind: String,
        file_path: String,
        auto_fields: bool,
    }
    let job = sqlx::query_as::<_, JobRow>(
        "select user_id, table_id, kind, file_path, auto_fields
         from import_jobs where id = $1",
    )
    .bind(id)
    .fetch_one(&state.pool)
    .await?;

    // PH4-7: đọc/xoá tệp import qua spawn_blocking (đĩa chậm không treo
    // worker-thread của request khác).
    let fp = job.file_path.clone();
    let bytes = tokio::task::spawn_blocking(move || {
        let bytes =
            std::fs::read(&fp).map_err(|e| anyhow::anyhow!("không đọc được tệp import: {e}"))?;
        // Đọc xong là xoá tệp chờ: dữ liệu nằm trong bộ nhớ của job này.
        let _ = std::fs::remove_file(&fp);
        Ok::<_, anyhow::Error>(bytes)
    })
    .await
    .map_err(|e| anyhow::anyhow!("task đọc import lỗi: {e}"))??;

    let (headers, rows) = match parse_file(&job.kind, bytes) {
        Ok(v) => v,
        Err(e) => {
            finish_job(state, id, "failed", 0, 0, 0, &[], &[], &[], Some(&e)).await;
            return Ok(());
        }
    };
    // Số dòng báo lỗi phải cùng quy ước mọi định dạng: "dòng 1" là dòng tiêu
    // đề, dòng dữ liệu đầu là dòng 2 (như người dùng thấy khi mở tệp). JSON
    // không có dòng tiêu đề nhưng giữ quy ước bản ghi đầu = "dòng 2" cho
    // thống nhất với CSV / XLSX.
    let row_label_offset: i64 = 1;

    let mut schema = data::load_schema(&state.pool, job.table_id)
        .await
        .map_err(|e| anyhow::anyhow!("{e:#}"))?
        .ok_or_else(|| anyhow::anyhow!("bảng của job không tồn tại"))?;

    let (mut matches, mut matched, mut skipped) = match_columns(&schema, &headers);

    // Tự tạo cột cho header chưa khớp khi được yêu cầu.
    if job.auto_fields {
        let mut new_matches = vec![];
        let mut new_matched = vec![];
        let mut still_skipped = vec![];
        for (h, why) in &skipped {
            if why != "chưa khớp trường nào" {
                still_skipped.push((h.clone(), why.clone()));
                continue;
            }
            let key = slug_key(h);
            if !crate::fields::valid_key(&key) || schema.fields.iter().any(|f| f.key == key) {
                still_skipped.push((h.clone(), format!("không dựng được key hợp lệ ({key})")));
                continue;
            }
            let pos = key_position(&headers, h);
            let samples: Vec<String> = rows
                .iter()
                .filter_map(|r| pos.and_then(|i| r.get(i)).cloned().flatten())
                .take(TYPE_SAMPLE)
                .collect();
            let field_type = infer_type(&samples);
            let def = FieldDef {
                key: key.clone(),
                name: h.clone(),
                field_type: field_type.to_owned(),
                config: Value::Object(Map::new()),
                is_primary: false,
                required: false,
            };
            match data::add_field(&state.pool, job.table_id, &def).await {
                Ok(_) => {
                    // Cột mới phải thấy ngay ở mọi truy vấn sau đó: huỷ cache schema (G10).
                    state.meta.invalidate_schema(job.table_id);
                    new_matches.push(ColumnMatch {
                        header: h.clone(),
                        key: key.clone(),
                    });
                    new_matched.push(
                        json!({ "header": h, "field": key, "type": field_type, "created": true }),
                    );
                }
                Err(e) => still_skipped.push((h.clone(), format!("tạo cột lỗi: {e:#}"))),
            }
        }
        matches.extend(new_matches);
        matched.extend(new_matched);
        skipped = still_skipped;
        // Nạp lại schema sau khi thêm cột.
        if let Some(s) = data::load_schema(&state.pool, job.table_id)
            .await
            .map_err(|e| anyhow::anyhow!("{e:#}"))?
        {
            schema = s;
        }
    }

    let header_pos: HashMap<&str, usize> = headers
        .iter()
        .enumerate()
        .map(|(i, h)| (h.as_str(), i))
        .collect();
    let type_of: HashMap<&str, &str> = schema
        .fields
        .iter()
        .map(|f| (f.key.as_str(), f.field_type.as_str()))
        .collect();

    let total = rows.len() as i32;
    let mut ok_rows: i32 = 0;
    let mut error_rows: i32 = 0;
    let mut errors: Vec<Value> = vec![];
    for (idx, row) in rows.iter().enumerate() {
        let mut obj = Map::new();
        let mut row_error: Option<String> = None;
        for m in &matches {
            let Some(raw) = header_pos
                .get(m.header.as_str())
                .and_then(|i| row.get(*i))
                .and_then(|c| c.as_deref())
            else {
                obj.insert(m.key.clone(), Value::Null);
                continue;
            };
            let ftype = type_of
                .get(m.key.as_str())
                .copied()
                .unwrap_or("single_line");
            match cell_value(&state.pool, ftype, raw).await {
                Ok(v) => {
                    obj.insert(m.key.clone(), v);
                }
                Err(e) => {
                    row_error = Some(format!("cột {}: {e}", m.header));
                    break;
                }
            }
        }
        match row_error {
            Some(e) => {
                error_rows += 1;
                if errors.len() < MAX_ROW_ERRORS {
                    errors.push(json!({ "row": idx as i64 + 1 + row_label_offset, "error": e }));
                }
            }
            None => {
                match data::insert_record(&state.pool, &schema, job.user_id, &Value::Object(obj))
                    .await
                {
                    Ok(_) => ok_rows += 1,
                    Err(err) => {
                        error_rows += 1;
                        if errors.len() < MAX_ROW_ERRORS {
                            errors.push(json!({ "row": idx as i64 + 1 + row_label_offset, "error": format!("{:#}", err.0) }));
                        }
                    }
                }
            }
        }
        // Tiến độ theo mảnh để trang web theo dõi được job lớn.
        if (idx + 1) % PROGRESS_EVERY == 0 {
            let _ = sqlx::query(
                "update import_jobs set total_rows = $2, ok_rows = $3, error_rows = $4
                 where id = $1",
            )
            .bind(id)
            .bind(total)
            .bind(ok_rows)
            .bind(error_rows)
            .execute(&state.pool)
            .await;
            tokio::task::yield_now().await;
        }
    }
    finish_job(
        state, id, "done", total, ok_rows, error_rows, &matched, &skipped, &errors, None,
    )
    .await;
    Ok(())
}

/// Ghi kết quả cuối của job: trạng thái, bộ đếm, cột khớp / bỏ, lỗi từng dòng.
#[allow(clippy::too_many_arguments)]
async fn finish_job(
    state: &AppState,
    id: Uuid,
    status: &str,
    total: i32,
    ok: i32,
    err: i32,
    matched: &[Value],
    skipped: &[(String, String)],
    errors: &[Value],
    error: Option<&str>,
) {
    let skipped_json: Vec<Value> = skipped
        .iter()
        .map(|(h, why)| json!({ "header": h, "reason": why }))
        .collect();
    // Báo cáo lỗi từng dòng cắt ở ngưỡng giữ lại; tổng số vẫn ở error_rows.
    let errors_json: Vec<Value> = errors.iter().take(MAX_ROW_ERRORS).cloned().collect();
    if let Err(e) = sqlx::query(
        "update import_jobs
         set status = $2, total_rows = $3, ok_rows = $4, error_rows = $5,
             columns_matched = $6::jsonb, columns_skipped = $7::jsonb,
             errors = $8::jsonb, error = $9, finished_at = now()
         where id = $1",
    )
    .bind(id)
    .bind(status)
    .bind(total)
    .bind(ok)
    .bind(err)
    .bind(serde_json::to_value(matched).unwrap_or_default())
    .bind(serde_json::to_value(skipped_json).unwrap_or_default())
    .bind(serde_json::to_value(errors_json).unwrap_or_default())
    .bind(error)
    .execute(&state.pool)
    .await
    {
        // Không nuốt lỗi: job kẹt 'running' ma thì khó chẩn đoán hơn nhiều.
        tracing::error!(%e, job = %id, "không ghi được kết quả job import");
    }
}

fn key_position(headers: &[String], h: &str) -> Option<usize> {
    headers.iter().position(|x| x == h)
}

// ---------- web ----------

/// Trang import của một bảng: form upload + danh sách job gần đây.
pub async fn import_page(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(table_id): Path<Uuid>,
) -> Result<Response, AppError> {
    let Some(schema) = data::load_schema(&state.pool, table_id).await? else {
        return Ok((StatusCode::NOT_FOUND, "không có bảng").into_response());
    };
    // Trang import của bảng private chỉ dành cho người thuộc base; danh sách
    // job cũ cũng lọc theo người gửi — job của người khác (kèm số dòng, lỗi)
    // không phải dữ liệu của người xem (audit V2-37).
    if !authz::can_access_table(&state.pool, &current, table_id).await? {
        return Ok((StatusCode::NOT_FOUND, "không có bảng").into_response());
    }
    let jobs: Vec<ImportJob> = sqlx::query_as::<_, ImportJob>(
        "select id, user_id, table_id, kind, status, total_rows, ok_rows, error_rows,
                auto_fields, columns_matched, columns_skipped, errors, error, created_at, finished_at
         from import_jobs where table_id = $1 and user_id = $2
         order by created_at desc limit 10",
    )
    .bind(table_id)
    .bind(current.user.id)
    .fetch_all(&state.pool)
    .await?;
    let views = jobs
        .iter()
        .map(|j| ImportJobView {
            id: j.id.to_string(),
            kind: j.kind.clone(),
            status: j.status.clone(),
            total: j.total_rows,
            ok: j.ok_rows,
            error_count: j.error_rows,
            created: j.created_at.format("%Y-%m-%d %H:%M UTC").to_string(),
            running: j.status == "pending" || j.status == "running",
        })
        .collect();
    Ok(HtmlTemplate(ImportPageTemplate {
        user: user_view(&current),
        table_id: table_id.to_string(),
        table_name: schema.table.name.clone(),
        base_id: schema.table.base_id.to_string(),
        jobs: views,
    })
    .into_response())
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
        can_manage_members: current.can(authz::MEMBER_MANAGE),
        can_read_audit: current.can(authz::AUDIT_READ),
        csrf: current.user.csrf_secret.clone(),
        locale: current.user.locale.clone().unwrap_or_else(|| "vi".into()),
    }
}

/// Fragment trạng thái một job, dùng cho HTMX poll khi đang chạy.
pub async fn job_status_fragment(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    let Some(j) = fetch_job(&state.pool, id).await? else {
        return Ok((StatusCode::NOT_FOUND, "không có job").into_response());
    };
    if j.user_id != current.user.id && !current.can(authz::BASE_ADMIN) {
        return Ok((StatusCode::FORBIDDEN, "không phải job của bạn").into_response());
    }
    Ok(axum::response::Html(render_status_html(&j)).into_response())
}

fn render_status_html(j: &ImportJob) -> String {
    let errors: Vec<Value> = j.errors.as_array().cloned().unwrap_or_default();
    let mut rows_html = String::new();
    for e in errors.iter().take(10) {
        let row = e.get("row").and_then(Value::as_i64).unwrap_or(0);
        let msg = e.get("error").and_then(Value::as_str).unwrap_or_default();
        rows_html.push_str(&format!(
            "<tr><td>dòng {row}</td><td>{}</td></tr>",
            html_escape(msg)
        ));
    }
    let done = j.status == "done" || j.status == "failed";
    let head = format!(
        "<p class=\"note\">{} — {}/{}/{} dòng (đúng / lỗi / tổng){}</p>",
        match j.status.as_str() {
            "pending" => "Đang chờ",
            "running" => "Đang import",
            "failed" => "Lỗi",
            _ => "Hoàn tất",
        },
        j.ok_rows,
        j.error_rows,
        j.total_rows,
        if done { "" } else { "…" }
    );
    let poll = if done {
        String::new()
    } else {
        format!(
            "<span hx-get=\"/app/imports/{id}/status\" hx-trigger=\"every 2s\" hx-target=\"closest div\" hx-swap=\"outerHTML\"></span>",
            id = j.id
        )
    };
    let err_table = if rows_html.is_empty() {
        String::new()
    } else {
        format!(
            "<div class=\"table-wrap\"><table class=\"table\"><thead><tr><th>Dòng</th><th>Lỗi</th></tr></thead><tbody>{rows_html}</tbody></table></div>"
        )
    };
    format!(
        "<div id=\"import-status\" data-job=\"{id}\">{head}{err_table}{poll}</div>",
        id = j.id
    )
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\"', "&quot;")
}

/// Form upload từ trang web (không cần JS); công việc thật do worker nhận.
pub async fn import_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(table_id): Path<Uuid>,
    multipart: Multipart,
) -> Result<Response, AppError> {
    match create_job(&state, &current, table_id, multipart).await? {
        CreateOutcome::Job(_) => {
            Ok(Redirect::to(&format!("/app/tables/{table_id}/import")).into_response())
        }
        CreateOutcome::Error(code, msg) => Ok((code, msg).into_response()),
    }
}
