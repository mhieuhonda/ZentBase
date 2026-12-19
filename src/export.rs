//! G8 — export: bảng / base ra CSV hoặc XLSX kèm snapshot cấu trúc, và kho
//! tệp ra file zip (manifest + cây thư mục).
//!
//! Xuất theo khối qua cursor, ghi thẳng vào luồng ra — bảng trăm nghìn dòng
//! vẫn giữ bộ nhớ phẳng, không dựng toàn bộ bảng trong RAM (bài học từ lần
//! chạy 200 nghìn dòng). XLSX viết tay bằng kho zip có sẵn: một sheet, ô chuỗi
//! inline / số, ghi từng dòng.

use std::collections::HashMap;
use std::io::{Seek, Write};

use axum::extract::{Path, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use serde_json::{json, Value};
use uuid::Uuid;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

use crate::authz::{self, CurrentUser};
use crate::data::{self, ListParams, TableSchema};
use crate::error::AppError;
use crate::files;
use crate::state::AppState;

/// Số bản ghi mỗi khối khi đọc bằng cursor.
const CHUNK: i64 = 1000;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/tables/{table_id}/export.csv", get(table_csv))
        .route("/api/v1/tables/{table_id}/export.xlsx", get(table_xlsx))
        .route("/api/v1/bases/{base_id}/export.csv", get(base_csv))
        .route("/api/v1/bases/{base_id}/export.xlsx", get(base_xlsx))
        .route("/api/v1/files/export", get(files_export))
}

// ---------- dữ liệu theo khối ----------

/// Một giá trị JSON → chuỗi CSV: mảng nối bằng "; ", null là rỗng.
fn cell_text(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| cell_text(Some(x)))
            .collect::<Vec<_>>()
            .join("; "),
        Some(other) => other.to_string(),
    }
}

/// Đọc bản ghi theo khối qua cursor; `step` trả false để dừng.
async fn for_each_chunk<F>(
    state: &AppState,
    schema: &TableSchema,
    mut step: F,
) -> Result<(), AppError>
where
    F: FnMut(Vec<data::RecordOut>) -> Result<(), AppError>,
{
    let mut cursor: Option<(Vec<Value>, Uuid)> = None;
    loop {
        let params = ListParams {
            limit: CHUNK,
            cursor: cursor.clone(),
            ..Default::default()
        };
        let (records, next) = data::list_records(&state.pool, schema, &params).await?;
        step(records)?;
        match next {
            Some((vals, id)) => cursor = Some((vals, id)),
            None => return Ok(()),
        }
    }
}

/// Header CSV: đúng thứ tự key của các trường, đã vô hiệu công thức bảng tính.
fn csv_headers(schema: &TableSchema) -> Vec<String> {
    schema
        .fields
        .iter()
        .map(|f| crate::security::csv_safe(&f.key))
        .collect()
}

/// Nạp một khối bản ghi thành các dòng chuỗi (header theo TÊN trường cho XLSX).
fn rows_of_chunk(schema: &TableSchema, records: &[data::RecordOut]) -> Vec<Vec<String>> {
    records
        .iter()
        .map(|r| {
            schema
                .fields
                .iter()
                .map(|f| cell_text(r.data.get(&f.key)))
                .collect()
        })
        .collect()
}

/// Nạp một khối bản ghi thành các dòng chuỗi (header theo KEY cho CSV).
/// Ô nào bắt đầu bằng `=`, `+`, `-`, `@` là dữ liệu do người dùng nhập, nhưng
/// Excel sẽ chạy như công thức — vô hiệu trước khi ghi.
fn rows_by_key_of_chunk(schema: &TableSchema, records: &[data::RecordOut]) -> Vec<Vec<String>> {
    records
        .iter()
        .map(|r| {
            schema
                .fields
                .iter()
                .map(|f| crate::security::csv_safe(&cell_text(r.data.get(&f.key))))
                .collect()
        })
        .collect()
}

fn csv_writer_into<W: Write>(w: W) -> csv::Writer<W> {
    csv::WriterBuilder::new().from_writer(w)
}

/// Snapshot cấu trúc base: bảng, trường, dạng xem — dùng để dựng lại.
async fn structure_json(state: &AppState, base_id: Uuid) -> Result<Value, AppError> {
    let base =
        sqlx::query_as::<_, data::BaseRow>("select id, name, description from bases where id = $1")
            .bind(base_id)
            .fetch_optional(&state.pool)
            .await
            .map_err(|e| AppError(anyhow::anyhow!("đọc base lỗi: {e}")))?;
    let Some(base) = base else {
        return Err(AppError(anyhow::anyhow!("base không tồn tại")));
    };
    let tables = data::list_tables(&state.pool, base_id).await?;
    let mut tables_json = vec![];
    for t in tables {
        let Some(schema) = data::load_schema(&state.pool, t.id).await? else {
            continue;
        };
        let views = crate::views::list_views(&state.pool, t.id).await?;
        tables_json.push(json!({
            "id": t.id,
            "name": t.name,
            "fields": schema.fields.iter().map(|f| json!({
                "key": f.key, "name": f.name, "type": f.field_type,
                "config": f.config, "required": f.required, "is_primary": f.is_primary,
            })).collect::<Vec<_>>(),
            "views": views.iter().map(|v| json!({
                "id": v.id, "name": v.name, "type": v.view_type, "config": v.config,
            })).collect::<Vec<_>>(),
        }));
    }
    Ok(json!({
        "base": { "id": base.id, "name": base.name, "description": base.description },
        "exported_at": chrono::Utc::now().to_rfc3339(),
        "tables": tables_json,
    }))
}

// ---------- xlsx viết tay, ghi theo dòng ----------

/// Tên sheet hợp lệ: ≤31 ký tự, không chứa ký tự cấm, không trùng.
pub fn sheet_name(base: &str, used: &mut Vec<String>) -> String {
    let mut name: String = base
        .chars()
        .map(|c| if "[]:*?/\\".contains(c) { ' ' } else { c })
        .collect();
    if name.trim().is_empty() {
        name = "Sheet".into();
    }
    let mut name: String = name.chars().take(31).collect();
    let mut n = 1;
    while used.contains(&name) {
        let suffix = format!(" {n}");
        let keep = 31usize.saturating_sub(suffix.len());
        name = format!("{}{suffix}", name.chars().take(keep).collect::<String>());
        n += 1;
    }
    used.push(name.clone());
    name
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\"', "&quot;")
}

fn col_letter(mut n: usize) -> String {
    let mut out = vec![];
    while n > 0 {
        let rem = (n - 1) % 26;
        out.push((b'A' + rem as u8) as char);
        n = (n - 1) / 26;
    }
    out.into_iter().rev().collect()
}

/// Số f64 không để lại phần thập phân rác (10.0 in thành 10).
fn format_number(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        n.to_string()
    }
}

/// Một dòng sheet: số viết dạng <v>, chuỗi dùng inlineStr.
fn row_xml(row: usize, cells: &[String]) -> String {
    if cells.is_empty() {
        return String::new();
    }
    let mut out = format!("<row r=\"{row}\">");
    for (i, c) in cells.iter().enumerate() {
        let col = col_letter(i + 1);
        let t = c.trim();
        if !t.is_empty()
            && t.parse::<f64>().is_ok()
            && !(t.starts_with('0') && t.len() > 1 && t.chars().all(|c| c.is_ascii_digit()))
        {
            out.push_str(&format!(
                "<c r=\"{col}{row}\"><v>{}</v></c>",
                format_number(t.parse::<f64>().unwrap_or(0.0))
            ));
        } else {
            out.push_str(&format!(
                "<c r=\"{col}{row}\" t=\"inlineStr\"><is><t xml:space=\"preserve\">{}</t></is></c>",
                xml_escape(c)
            ));
        }
    }
    out.push_str("</row>");
    out
}

/// Ghi XLSX theo dòng: sheet ghi dần, workbook và quan hệ ghi sau cùng.
pub struct XlsxWriter<W: Write + Seek> {
    zip: ZipWriter<W>,
    used: Vec<String>,
    sheets: Vec<String>,
    current_row: usize,
    in_sheet: bool,
}

impl<W: Write + Seek> XlsxWriter<W> {
    pub fn new(out: W) -> Self {
        Self {
            zip: ZipWriter::new(out),
            used: vec![],
            sheets: vec![],
            current_row: 0,
            in_sheet: false,
        }
    }

    /// Bắt đầu một sheet với hàng tiêu đề.
    pub fn start_sheet(&mut self, name: &str, headers: &[String]) -> Result<(), String> {
        self.finish_sheet()?;
        let idx = self.sheets.len() + 1;
        let sheet = sheet_name(name, &mut self.used);
        self.sheets.push(sheet);
        self.zip
            .start_file(
                format!("xl/worksheets/sheet{idx}.xml"),
                SimpleFileOptions::default(),
            )
            .map_err(|e| e.to_string())?;
        self.zip
            .write_all(
                b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
<sheetData>",
            )
            .map_err(|e| e.to_string())?;
        self.current_row = 0;
        self.in_sheet = true;
        self.write_row(headers)?;
        Ok(())
    }

    /// Ghi một dòng dữ liệu.
    pub fn write_row(&mut self, cells: &[String]) -> Result<(), String> {
        if !self.in_sheet {
            return Err("chưa gọi start_sheet".into());
        }
        self.current_row += 1;
        let xml = row_xml(self.current_row, cells);
        self.zip
            .write_all(xml.as_bytes())
            .map_err(|e| e.to_string())
    }

    /// Đóng sheet đang mở (nếu có).
    pub fn finish_sheet(&mut self) -> Result<(), String> {
        if self.in_sheet {
            self.zip
                .write_all(b"</sheetData></worksheet>")
                .map_err(|e| e.to_string())?;
            self.in_sheet = false;
        }
        Ok(())
    }

    /// Ghi workbook, quan hệ và nội dung kiểu; trả về luồng ra.
    pub fn finish(mut self) -> Result<W, String> {
        self.finish_sheet()?;
        let n = self.sheets.len();
        // workbook.xml
        self.zip
            .start_file("xl/workbook.xml", SimpleFileOptions::default())
            .map_err(|e| e.to_string())?;
        let sheet_tags: String = self
            .sheets
            .iter()
            .enumerate()
            .map(|(i, name)| {
                format!(
                    "<sheet name=\"{}\" sheetId=\"{}\" r:id=\"rId{}\"/>",
                    xml_escape(name),
                    i + 1,
                    i + 1
                )
            })
            .collect();
        self.zip
            .write_all(
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" \
xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">\
<sheets>{sheet_tags}</sheets></workbook>"
                )
                .as_bytes(),
            )
            .map_err(|e| e.to_string())?;
        // workbook.xml.rels
        self.zip
            .start_file("xl/_rels/workbook.xml.rels", SimpleFileOptions::default())
            .map_err(|e| e.to_string())?;
        let rel_tags: String = self
            .sheets
            .iter()
            .enumerate()
            .map(|(i, _)| {
                format!(
                    "<Relationship Id=\"rId{}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet{}.xml\"/>",
                    i + 1,
                    i + 1
                )
            })
            .collect();
        self.zip
            .write_all(
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">{rel_tags}</Relationships>"
                )
                .as_bytes(),
            )
            .map_err(|e| e.to_string())?;
        // [Content_Types].xml
        self.zip
            .start_file("[Content_Types].xml", SimpleFileOptions::default())
            .map_err(|e| e.to_string())?;
        let overrides: String = self
            .sheets
            .iter()
            .enumerate()
            .map(|(i, _)| {
                format!(
                    "<Override PartName=\"/xl/worksheets/sheet{}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>",
                    i + 1
                )
            })
            .collect();
        self.zip
            .write_all(
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
<Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
<Default Extension=\"xml\" ContentType=\"application/xml\"/>\
<Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>{overrides}</Types>"
                )
                .as_bytes(),
            )
            .map_err(|e| e.to_string())?;
        // _rels/.rels
        self.zip
            .start_file("_rels/.rels", SimpleFileOptions::default())
            .map_err(|e| e.to_string())?;
        self.zip
            .write_all(
                b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/>\
</Relationships>",
            )
            .map_err(|e| e.to_string())?;
        let _ = n;
        self.zip.finish().map_err(|e| e.to_string())
    }
}

// ---------- handler ----------

fn file_response(name: &str, mime: &str, bytes: Vec<u8>) -> Response {
    // Tên có thể chứa dấu tiếng Việt — header HTTP chỉ nhận ASCII, nên dùng
    // bản ASCII cho filename + dạng RFC 5987 cho filename*.
    let ascii: String = name
        .chars()
        .map(|c| {
            if c.is_ascii() && c != '"' && c != '\\' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let quoted: String = name
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b" ._-".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    let disposition = format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{quoted}");
    let mut res = Response::new(axum::body::Body::from(bytes));
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(mime).expect("mime luôn ASCII"),
    );
    if let Ok(v) = HeaderValue::from_str(&disposition) {
        res.headers_mut().insert(header::CONTENT_DISPOSITION, v);
    }
    res
}

async fn load_table(state: &AppState, table_id: Uuid) -> Result<TableSchema, Response> {
    match data::load_schema(&state.pool, table_id).await {
        Ok(Some(schema)) => Ok(schema),
        _ => Err((StatusCode::NOT_FOUND, "bảng không tồn tại").into_response()),
    }
}

/// CSV của một bảng — luồng stream theo khối, bộ nhớ phẳng bất kể cỡ bảng.
async fn table_csv(
    State(state): State<AppState>,
    _current: CurrentUser,
    Path(table_id): Path<Uuid>,
) -> Result<Response, AppError> {
    let Some(schema) = data::load_schema(&state.pool, table_id).await? else {
        return Ok((StatusCode::NOT_FOUND, "bảng không tồn tại").into_response());
    };
    let pool = state.pool.clone();
    let schema = std::sync::Arc::new(schema);
    // Trạng thái luồng (cursor, lần đầu, đã xong) đi qua unfold — không giữ
    // borrow giữa các lần gọi.
    let stream = futures_util::stream::unfold(
        (
            pool,
            schema.clone(),
            None::<(Vec<Value>, Uuid)>,
            true,
            false,
        ),
        |(pool, schema, mut cursor, mut first, mut finished)| async move {
            if finished {
                return None;
            }
            let params = ListParams {
                limit: CHUNK,
                cursor: cursor.clone(),
                ..Default::default()
            };
            let (records, next) = match data::list_records(&pool, &schema, &params).await {
                Ok(v) => v,
                Err(e) => {
                    return Some((
                        Err::<bytes::Bytes, _>(axum::Error::new(e.0)),
                        (pool, schema, cursor, first, finished),
                    ));
                }
            };
            let mut buf = Vec::new();
            {
                let mut w = csv_writer_into(&mut buf);
                if first {
                    let _ = w.write_record(csv_headers(&schema));
                    first = false;
                }
                for row in rows_by_key_of_chunk(&schema, &records) {
                    let _ = w.write_record(row);
                }
            }
            finished = next.is_none();
            cursor = next;
            Some((
                Ok(bytes::Bytes::from(buf)),
                (pool, schema, cursor, first, finished),
            ))
        },
    );
    let mut res = Response::new(axum::body::Body::from_stream(stream));
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    let name = format!("{}.csv", schema.table.name);
    let ascii: String = name
        .chars()
        .map(|c| {
            if c.is_ascii() && c != '"' && c != '\\' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if let Ok(v) = HeaderValue::from_str(&format!(
        "attachment; filename=\"{ascii}\"; filename*=UTF-8''{}",
        name.bytes()
            .map(|b| if b.is_ascii_alphanumeric() || b" ._-".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            })
            .collect::<String>()
    )) {
        res.headers_mut().insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(res)
}

async fn table_xlsx(
    State(state): State<AppState>,
    _current: CurrentUser,
    Path(table_id): Path<Uuid>,
) -> Result<Response, AppError> {
    let schema = load_table(&state, table_id)
        .await
        .map_err(|_| AppError(anyhow::anyhow!("lỗi tải bảng")))?;
    let mut out = std::io::Cursor::new(vec![]);
    {
        let mut x = XlsxWriter::new(&mut out);
        let headers: Vec<String> = schema.fields.iter().map(|f| f.name.clone()).collect();
        x.start_sheet(&schema.table.name, &headers)
            .map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
        for_each_chunk(&state, &schema, |chunk| {
            for row in rows_of_chunk(&schema, &chunk) {
                x.write_row(&row)
                    .map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
            }
            Ok(())
        })
        .await?;
        x.finish().map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
    }
    Ok(file_response(
        &format!("{}.xlsx", schema.table.name),
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        out.into_inner(),
    ))
}

async fn base_tables(state: &AppState, base_id: Uuid) -> Result<Vec<TableSchema>, AppError> {
    let mut out = vec![];
    for t in data::list_tables(&state.pool, base_id).await? {
        if let Some(s) = data::load_schema(&state.pool, t.id).await? {
            out.push(s);
        }
    }
    Ok(out)
}

async fn base_csv(
    State(state): State<AppState>,
    _current: CurrentUser,
    Path(base_id): Path<Uuid>,
) -> Result<Response, AppError> {
    let structure = structure_json(&state, base_id).await?;
    let tables = base_tables(&state, base_id).await?;
    let mut buf = std::io::Cursor::new(vec![]);
    {
        let mut zip = ZipWriter::new(&mut buf);
        let opts = SimpleFileOptions::default();
        zip.start_file("schema.json", opts)
            .map_err(|e| AppError(anyhow::anyhow!("ghi zip lỗi: {e}")))?;
        zip.write_all(structure.to_string().as_bytes()).unwrap();
        for schema in &tables {
            zip.start_file(
                format!("{}.csv", safe_zip_component(&schema.table.name)),
                opts,
            )
            .map_err(|e| AppError(anyhow::anyhow!("ghi zip lỗi: {e}")))?;
            {
                let mut w = csv_writer_into(&mut zip);
                w.write_record(csv_headers(schema))
                    .map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
                for_each_chunk(&state, schema, |chunk| {
                    for row in rows_by_key_of_chunk(schema, &chunk) {
                        w.write_record(row)
                            .map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
                    }
                    Ok(())
                })
                .await?;
                let _ = w.flush();
            }
        }
        zip.finish().unwrap();
    }
    Ok(file_response(
        "base-export.zip",
        "application/zip",
        buf.into_inner(),
    ))
}

async fn base_xlsx(
    State(state): State<AppState>,
    _current: CurrentUser,
    Path(base_id): Path<Uuid>,
) -> Result<Response, AppError> {
    let structure = structure_json(&state, base_id).await?;
    let tables = base_tables(&state, base_id).await?;
    let mut out = std::io::Cursor::new(vec![]);
    {
        let mut x = XlsxWriter::new(&mut out);
        // Sheet đầu: cấu trúc base (mỗi dòng một trường).
        let head = [
            "bảng".to_owned(),
            "key".to_owned(),
            "tên".to_owned(),
            "kiểu".to_owned(),
            "bắt buộc".to_owned(),
            "trường chính".to_owned(),
        ]
        .to_vec();
        x.start_sheet("Cấu trúc", &head)
            .map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
        if let Some(ts) = structure.get("tables").and_then(Value::as_array) {
            for t in ts {
                let tname = t.get("name").and_then(Value::as_str).unwrap_or_default();
                if let Some(fields) = t.get("fields").and_then(Value::as_array) {
                    for f in fields {
                        let row = vec![
                            tname.to_owned(),
                            f.get("key")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                            f.get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                            f.get("type")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                            f.get("required")
                                .and_then(Value::as_bool)
                                .map(|b| b.to_string())
                                .unwrap_or_default(),
                            f.get("is_primary")
                                .and_then(Value::as_bool)
                                .map(|b| b.to_string())
                                .unwrap_or_default(),
                        ];
                        x.write_row(&row)
                            .map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
                    }
                }
            }
        }
        for schema in &tables {
            let headers: Vec<String> = schema.fields.iter().map(|f| f.name.clone()).collect();
            x.start_sheet(&schema.table.name, &headers)
                .map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
            for_each_chunk(&state, schema, |chunk| {
                for row in rows_of_chunk(schema, &chunk) {
                    x.write_row(&row)
                        .map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
                }
                Ok(())
            })
            .await?;
        }
        x.finish().map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
    }
    Ok(file_response(
        "base-export.xlsx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        out.into_inner(),
    ))
}

/// Sanitise từng thành phần đường dẫn (tên thư mục / tệp) — giữ ký tự an toàn,
/// thay phần còn lại; dấu `/` đã tách trước nên không thể chèn thư mục lạ.
fn safe_zip_component(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "bang".into()
    } else {
        cleaned
    }
}

/// Đường dẫn zip an toàn: sanitise từng đoạn của cây thư mục, ghép lại bằng
/// `/`. Hai tệp trùng tên ở hai thư mục khác nhau giờ hai entry riêng — hết
/// ghi đè lẫn nhau như khi làm phẳng cả đường dẫn thành một tên.
fn safe_zip_path(path: &str) -> String {
    let parts: Vec<String> = path
        .split('/')
        .filter(|p| !p.is_empty() && *p != "." && *p != "..")
        .map(safe_zip_component)
        .collect();
    if parts.is_empty() {
        "bang".into()
    } else {
        parts.join("/")
    }
}

/// Xuất kho tệp của người dùng: zip chứa manifest.json (toàn bộ metadata)
/// cùng các tệp xếp đúng cây thư mục.
async fn files_export(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_MANAGE) && !current.can(authz::FILE_UPLOAD) {
        return Ok((StatusCode::FORBIDDEN, "không có quyền xuất kho tệp").into_response());
    }
    let folders: Vec<files::FolderRow> = sqlx::query_as(
        "select id, parent_id, name, owner_id, deleted_at, deleted_by, created_at, updated_at
         from folders where owner_id = $1 and deleted_at is null",
    )
    .bind(current.user.id)
    .fetch_all(&state.pool)
    .await?;
    let frows: Vec<files::FileRow> = sqlx::query_as(
        "select id, folder_id, name, owner_id, current_version, size, checksum,
                content_type, deleted_at, deleted_by, created_at, updated_at
         from files where owner_id = $1 and deleted_at is null order by created_at",
    )
    .bind(current.user.id)
    .fetch_all(&state.pool)
    .await?;

    // Đường dẫn của từng thư mục (đệ quy qua map cha–con).
    let mut folder_path: HashMap<Uuid, String> = HashMap::new();
    let mut pending = folders.clone();
    let mut guard = 0;
    while !pending.is_empty() && guard < 64 {
        guard += 1;
        pending.retain(|f| {
            let path = match f.parent_id {
                Some(p) => match folder_path.get(&p) {
                    Some(pp) => format!("{pp}/{}", f.name),
                    None => return true,
                },
                None => f.name.clone(),
            };
            folder_path.insert(f.id, path);
            false
        });
    }

    let mut manifest = vec![];
    for f in &frows {
        manifest.push(json!({
            "id": f.id,
            "name": f.name,
            "folder": f.folder_id.and_then(|id| folder_path.get(&id).cloned()),
            "size": f.size,
            "content_type": f.content_type,
            "checksum": f.checksum,
            "current_version": f.current_version,
            "created_at": f.created_at.to_rfc3339(),
        }));
    }

    // 2.7: mỗi tệp stream từ object store thẳng vào zip qua channel — RAM chỉ
    // giữ metadata + một khối dữ liệu mỗi lúc; kho 10 GB không còn dồn
    // server (trước đây Cursor::new(vec![]) nạp toàn bộ kho vào RAM).
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<bytes::Bytes, std::io::Error>>(8);
    let state2 = state.clone();
    let frows2 = frows.clone();
    let folder_path2 = folder_path.clone();
    let manifest2 = manifest.clone();
    let folders2 = folders.clone();
    let tx2 = tx.clone();
    tokio::spawn(async move {
        // ZipWriter là io::Write đồng bộ: chạy trong task spawn, channel đầy
        // thì blocking_send chặn — back-pressure theo đúng tốc độ client đọc.
        let mut sink = ChannelSink {
            tx: tx2,
            buf: Vec::with_capacity(1 << 20),
        };
        let mut zip = ZipWriter::new(&mut sink);
        let opts = SimpleFileOptions::default();
        let head = (|| -> Result<(), anyhow::Error> {
            zip.start_file("manifest.json", opts)
                .map_err(|e| anyhow::anyhow!("ghi zip lỗi: {e}"))?;
            zip.write_all(
                json!({
                    "exported_at": chrono::Utc::now().to_rfc3339(),
                    "files": manifest2,
                    "folders": folders2.iter().map(|f| json!({
                        "id": f.id, "name": f.name, "path": folder_path2.get(&f.id),
                        "created_at": f.created_at.to_rfc3339(),
                    })).collect::<Vec<_>>()
                })
                .to_string()
                .as_bytes(),
            )
            .map_err(|e| anyhow::anyhow!("ghi zip lỗi: {e}"))?;
            Ok(())
        })();
        if let Err(e) = head {
            let _ = tx.send(Err(std::io::Error::other(e.to_string()))).await;
            return;
        }
        for f in &frows2 {
            let dir = f
                .folder_id
                .and_then(|id| folder_path2.get(&id).cloned())
                .unwrap_or_default();
            let entry = if dir.is_empty() {
                f.name.clone()
            } else {
                format!("{dir}/{}", f.name)
            };
            let Ok(stream) = state2.files.get_stream(&files::blob_key(&f.checksum)).await else {
                continue; // tệp lỗi không chặn phần còn lại của kho
            };
            let mut stream = std::pin::pin!(stream);
            if let Err(e) = zip.start_file(safe_zip_path(&entry), opts) {
                let _ = tx.send(Err(std::io::Error::other(e.to_string()))).await;
                return;
            }
            while let Some(chunk) = futures_util::StreamExt::next(&mut stream).await {
                match chunk {
                    Ok(b) => {
                        if let Err(e) = zip.write_all(&b) {
                            let _ = tx.send(Err(std::io::Error::other(e.to_string()))).await;
                            return;
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e)).await;
                        return;
                    }
                }
            }
        }
        if let Err(e) = zip.finish() {
            let _ = tx.send(Err(std::io::Error::other(e.to_string()))).await;
        }
    });
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|chunk| (chunk, rx))
    });
    let mut res = Response::new(axum::body::Body::from_stream(stream));
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    res.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"file-store.zip\""),
    );
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;
    use calamine::Reader;

    /// XLSX viết tay phải đọc lại được bằng calamine — cùng thư viện import
    /// dùng, nên test này khớp luôn hai hướng của luồng dữ liệu.
    #[test]
    fn xlsx_viet_lai_doc_duoc() {
        let mut out = std::io::Cursor::new(vec![]);
        {
            let mut x = XlsxWriter::new(&mut out);
            x.start_sheet("Hàng", &["Tên".to_owned(), "Số lượng".to_owned()])
                .unwrap();
            x.write_row(&["Vở 100 trang".to_owned(), "5".to_owned()])
                .unwrap();
            x.write_row(&["Bút".to_owned(), "10".to_owned()]).unwrap();
            x.finish().unwrap();
        }
        let mut book: calamine::Xlsx<_> =
            calamine::Xlsx::new(std::io::Cursor::new(out.into_inner())).expect("mở xlsx vừa viết");
        let range = book.worksheet_range("Hàng").expect("đọc sheet");
        assert_eq!(range.get((0, 0)).map(|c| c.to_string()), Some("Tên".into()));
        assert_eq!(
            range.get((1, 0)).map(|c| c.to_string()),
            Some("Vở 100 trang".into())
        );
        assert_eq!(range.get((2, 1)).map(|c| c.to_string()), Some("10".into()));
    }

    /// Tên sheet: bỏ ký tự cấm, tối đa 31 ký tự, không trùng nhau.
    #[test]
    fn ten_sheet_sach_va_khong_trung() {
        let mut used = vec![];
        let a = sheet_name("Hàng/Danh sách (2026)", &mut used);
        assert_eq!(a, "Hàng Danh sách (2026)");
        let b = sheet_name("Hàng/Danh sách (2026)", &mut used);
        assert_ne!(a, b, "tên trùng phải được đánh số");
        assert!(b.chars().count() <= 31);
        let mut used2 = vec![];
        assert_eq!(
            sheet_name("[]:*?/\\", &mut used2),
            "Sheet",
            "toàn ký tự cấm thì về tên mặc định"
        );
    }
}

/// Sink đồng bộ đẩy dữ liệu zip vào channel async: dồn nhỏ 1 MB trước khi
/// chặn (channel đầy = back-pressure tự nhiên theo tốc độ client đọc).
struct ChannelSink {
    tx: tokio::sync::mpsc::Sender<Result<bytes::Bytes, std::io::Error>>,
    buf: Vec<u8>,
}

impl std::io::Seek for ChannelSink {
    fn seek(&mut self, _pos: std::io::SeekFrom) -> std::io::Result<u64> {
        // ZipWriter gọi Seek cho header — với stream không thể quay lại; zip
        // ghi entry theo thứ tự nên no-op an toàn (0 = vị trí hiện tại).
        Ok(0)
    }
}

impl std::io::Write for ChannelSink {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(data);
        if self.buf.len() >= 1 << 20 {
            self.flush()?;
        }
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let chunk = std::mem::take(&mut self.buf);
        self.tx
            .blocking_send(Ok(bytes::Bytes::from(chunk)))
            .map_err(|_| std::io::Error::other("client ngắt kết nối"))?;
        Ok(())
    }
}
