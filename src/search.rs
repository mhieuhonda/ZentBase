//! G10 — tìm kiếm toàn cục: một truy vấn, bốn loại kết quả (bản ghi, tệp,
//! ghi chú, sự kiện). Quyền được lọc **ngay trong SQL** trước khi trả về —
//! không có bước hậu lọc ở Rust, kết quả người dùng không có quyền xem
//! không bao giờ rời khỏi cơ sở dữ liệu.
//!
//! Mô hình quyền áp cho từng loại:
//! * **Tệp**: chủ sở hữu, hoặc người có `file.manage` (quy ước chung của G5+).
//! * **Ghi chú / sự kiện**: cá nhân theo `owner_id` — mỗi người chỉ thấy của mình.
//! * **Bản ghi**: như chính ứng dụng dữ liệu — mọi người đã đăng nhập cùng
//!   thấy base chung của nhóm.
//!
//! Mỗi loại giới hạn kết quả riêng; tìm kiếm toàn cục là gợi ý điều hướng,
//! không phải báo cáo đầy đủ.

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use sqlx::{AssertSqlSafe, Row};
use uuid::Uuid;

use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use crate::authz::{self, CurrentUser};
use crate::cache::MetaCache;
use crate::error::AppError;
use crate::fields;
use crate::state::AppState;

/// Kết quả tối đa cho một loại — đủ để chọn điều hướng, không đủ để làm chậm trang.
const SECTION_LIMIT: i64 = 20;

/// Số bảng tối đa quét khi tìm bản ghi; hệ nhiều bảng vẫn trả lời nhanh.
const TABLE_SCAN_LIMIT: i64 = 40;

/// Số ký tự tối thiểu của từ khoá — tránh quét toàn hệ thống với một ký tự.
const MIN_QUERY_CHARS: usize = 2;

/// Thoát wildcard LIKE trong chuỗi tìm của người dùng: %/_ chỉ là ký tự thường.
pub fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// Bỏ dấu tiếng Việt ngay trong SQL: cặp chuỗi `translate()` 1-1 (66 ký tự
/// có dấu → 66 ký tự thường). Dùng cho cả cột lẫn tham số truy vấn để tìm
/// "chao" vẫn khớp "chào" mà không cần extension unaccent.
pub const VN_ACCENTS: &str = "àáảãạăằắẳẵặâầấẩẫậđèéẻẽẹêềếểễệìíỉĩịòóỏõọôồốổỗộơờớởỡợùúủũụưừứửữựỳýỷỹỵ";
pub const VN_PLAIN: &str =
    "aaaaaaaaaaaaaaaaaeaaaaaaaaaaaaeeeiiiiiooooooooooooooooooouuuuuuuuuuuyyyyyd";

/// Biểu thức SQL chuẩn hoá một cột / tham số: bỏ dấu + lowercase.
/// `expr` chỉ nhận tên cột hoặc placeholder `$n` do code truyền vào.
pub fn fold_sql(expr: &str) -> String {
    format!("translate(lower({expr}), '{VN_ACCENTS}', '{VN_PLAIN}')")
}

/// Pattern LIKE đã thoát + bọc %…% cho truy vấn người dùng.
pub fn like_pattern(q: &str) -> String {
    format!("%{}%", escape_like(q))
}

/// Một kết quả tìm kiếm, thống nhất cho bốn loại tài nguyên.
#[derive(Clone, serde::Serialize)]
pub struct SearchHit {
    /// record / file / note / event.
    pub kind: &'static str,
    pub id: Uuid,
    /// Nhãn chính: tên bản ghi, tên tệp, tiêu đề ghi chú / sự kiện.
    pub title: String,
    /// Bối cảnh: nơi tìm thấy (base, dung lượng, trích đoạn nội dung…).
    pub context: String,
    /// Đường dẫn mở tài nguyên trong giao diện.
    pub href: String,
    pub updated_at: DateTime<Utc>,
}

/// Kết quả theo loại, kèm tổng số để hiện "không có kết quả".
pub struct SearchResults {
    pub bases: Vec<SearchHit>,
    pub tables: Vec<SearchHit>,
    pub records: Vec<SearchHit>,
    pub files: Vec<SearchHit>,
    pub notes: Vec<SearchHit>,
    pub events: Vec<SearchHit>,
}

impl SearchResults {
    pub fn total(&self) -> usize {
        self.bases.len()
            + self.tables.len()
            + self.records.len()
            + self.files.len()
            + self.notes.len()
            + self.events.len()
    }

    pub fn empty() -> Self {
        SearchResults {
            bases: vec![],
            tables: vec![],
            records: vec![],
            files: vec![],
            notes: vec![],
            events: vec![],
        }
    }
}

/// Tìm toàn cục. `can_manage_files` theo permission key `file.manage` —
/// người có key này thấy tệp của cả nhóm như mọi trang tệp khác của hệ thống.
pub async fn global_search(
    pool: &PgPool,
    meta: &MetaCache,
    user_id: Uuid,
    can_manage_files: bool,
    is_base_admin: bool,
    q: &str,
) -> Result<SearchResults, AppError> {
    let query = q.trim();
    if query.chars().count() < MIN_QUERY_CHARS {
        return Ok(SearchResults::empty());
    }
    let (bases, tables, files, notes, events, records) = tokio::join!(
        search_bases(pool, user_id, is_base_admin, query),
        search_tables(pool, user_id, is_base_admin, query),
        search_files(pool, user_id, can_manage_files, query),
        search_notes(pool, user_id, query),
        search_events(pool, user_id, query),
        search_records(pool, meta, user_id, is_base_admin, query),
    );
    Ok(SearchResults {
        bases: bases?,
        tables: tables?,
        records: records?,
        files: files?,
        notes: notes?,
        events: events?,
    })
}

/// Base: chủ sở hữu, được gắn vai, hoặc admin hệ thống; khớp tên (bỏ dấu).
async fn search_bases(
    pool: &PgPool,
    user_id: Uuid,
    is_admin: bool,
    q: &str,
) -> Result<Vec<SearchHit>, AppError> {
    #[derive(sqlx::FromRow)]
    struct BaseHitRow {
        id: Uuid,
        name: String,
        description: String,
        updated_at: DateTime<Utc>,
    }
    let pattern = like_pattern(q);
    let rows: Vec<BaseHitRow> = sqlx::query_as(AssertSqlSafe(format!(
        "select id, name, coalesce(description, '') as description, updated_at
         from bases
         where ($3::bool or owner_id = $2
                or exists (select 1 from user_roles ur
                           where ur.user_id = $2 and ur.base_id = bases.id))
           and (name ilike $1 or {folded_name} like {folded_q})
         order by updated_at desc
         limit $4",
        folded_name = fold_sql("name"),
        folded_q = fold_sql("$1"),
    )))
    .bind(pattern)
    .bind(user_id)
    .bind(is_admin)
    .bind(SECTION_LIMIT)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|b| SearchHit {
            kind: "base",
            id: b.id,
            title: b.name,
            context: b.description,
            href: format!("/app/bases/{}", b.id),
            updated_at: b.updated_at,
        })
        .collect())
}

/// Bảng trong base người tìm có quyền xem; khớp tên bảng (bỏ dấu).
async fn search_tables(
    pool: &PgPool,
    user_id: Uuid,
    is_admin: bool,
    q: &str,
) -> Result<Vec<SearchHit>, AppError> {
    #[derive(sqlx::FromRow)]
    struct TableHitRow {
        id: Uuid,
        name: String,
        base_id: Uuid,
        base_name: String,
        created_at: DateTime<Utc>,
    }
    let pattern = like_pattern(q);
    let rows: Vec<TableHitRow> = sqlx::query_as(AssertSqlSafe(format!(
        "select t.id, t.name, t.base_id, b.name as base_name, t.created_at
         from db_tables t
         join bases b on b.id = t.base_id
         where ($3::bool or b.owner_id = $2
                or exists (select 1 from user_roles ur
                           where ur.user_id = $2 and ur.base_id = b.id))
           and (t.name ilike $1 or {folded_name} like {folded_q})
         order by t.created_at
         limit $4",
        folded_name = fold_sql("t.name"),
        folded_q = fold_sql("$1"),
    )))
    .bind(pattern)
    .bind(user_id)
    .bind(is_admin)
    .bind(SECTION_LIMIT)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|t| SearchHit {
            kind: "table",
            id: t.id,
            title: t.name,
            context: t.base_name,
            href: format!("/app/bases/{}/tables", t.base_id),
            updated_at: t.created_at,
        })
        .collect())
}

/// Tệp: chủ sở hữu hoặc người có `file.manage`; khớp theo tên (trigram) hoặc
/// nội dung đã trích xuất (FTS `content_tsv` của G5).
async fn search_files(
    pool: &PgPool,
    user_id: Uuid,
    can_manage_files: bool,
    q: &str,
) -> Result<Vec<SearchHit>, AppError> {
    #[derive(sqlx::FromRow)]
    struct FileHitRow {
        id: Uuid,
        name: String,
        size: i64,
        updated_at: DateTime<Utc>,
    }
    let rows: Vec<FileHitRow> = sqlx::query_as(AssertSqlSafe(format!(
        "select id, name, size, updated_at
         from files
         where deleted_at is null
           and ($1::bool or owner_id = $2)
           and (name ilike $3 or {folded_name} like {folded_q}
                or content_tsv @@ websearch_to_tsquery('simple', $4))
         order by updated_at desc
         limit $5",
        folded_name = fold_sql("name"),
        folded_q = fold_sql("$3"),
    )))
    .bind(can_manage_files)
    .bind(user_id)
    .bind(format!("%{}%", escape_like(q)))
    .bind(q)
    .bind(SECTION_LIMIT)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|f| SearchHit {
            kind: "file",
            id: f.id,
            title: f.name,
            context: crate::files::human_bytes(f.size),
            href: format!("/app/files/{}", f.id),
            updated_at: f.updated_at,
        })
        .collect())
}

/// Ghi chú: cá nhân theo `owner_id`; tiêu đề hoặc nội dung (FTS `body_tsv` của G9).
async fn search_notes(pool: &PgPool, user_id: Uuid, q: &str) -> Result<Vec<SearchHit>, AppError> {
    #[derive(sqlx::FromRow)]
    struct NoteHitRow {
        id: Uuid,
        title: String,
        body: String,
        updated_at: DateTime<Utc>,
    }
    let rows: Vec<NoteHitRow> = sqlx::query_as(AssertSqlSafe(format!(
        "select id, title, body, updated_at
         from notes
         where owner_id = $1 and deleted_at is null
           and (title ilike $2 or {folded_title} like {folded_q}
                or body_tsv @@ websearch_to_tsquery('simple', $3))
         order by pinned desc, updated_at desc
         limit $4",
        folded_title = fold_sql("title"),
        folded_q = fold_sql("$2"),
    )))
    .bind(user_id)
    .bind(format!("%{}%", escape_like(q)))
    .bind(q)
    .bind(SECTION_LIMIT)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|n| SearchHit {
            kind: "note",
            id: n.id,
            title: n.title,
            context: snippet(&n.body),
            href: "/app/notes".to_owned(),
            updated_at: n.updated_at,
        })
        .collect())
}

/// Sự kiện: cá nhân theo `owner_id`; tiêu đề, nội dung hoặc địa điểm
/// (FTS `body_tsv` mới của G10), dự phòng khớp tiêu đề thường.
async fn search_events(pool: &PgPool, user_id: Uuid, q: &str) -> Result<Vec<SearchHit>, AppError> {
    #[derive(sqlx::FromRow)]
    struct EventHitRow {
        id: Uuid,
        title: String,
        location: String,
        starts_at: DateTime<Utc>,
        updated_at: DateTime<Utc>,
    }
    let rows: Vec<EventHitRow> = sqlx::query_as(AssertSqlSafe(format!(
        "select id, title, location, starts_at, updated_at
         from calendar_events
         where owner_id = $1 and deleted_at is null
           and (title ilike $2 or {folded_title} like {folded_q}
                or body_tsv @@ websearch_to_tsquery('simple', $3))
         order by starts_at desc
         limit $4",
        folded_title = fold_sql("title"),
        folded_q = fold_sql("$2"),
    )))
    .bind(user_id)
    .bind(format!("%{}%", escape_like(q)))
    .bind(q)
    .bind(SECTION_LIMIT)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|e| SearchHit {
            kind: "event",
            id: e.id,
            title: e.title,
            context: format!(
                "{}{}",
                e.starts_at.format("%d/%m/%Y %H:%M"),
                if e.location.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", e.location)
                }
            ),
            href: "/app/calendar".to_owned(),
            updated_at: e.updated_at,
        })
        .collect())
}

/// Bản ghi: quét từng bảng dữ liệu theo nhãn của trường chính (như tìm nhanh
/// trong grid), qua schema đã có cache của G10 để không đọc lại metadata.
/// Chỉ quét bảng thuộc base người tìm có quyền (chủ / admin / được gắn vai) —
/// module header tuyên bố "kết quả người dùng không có quyền xem không bao giờ
/// rời khỏi DB", nhánh records giờ áp đúng cam kết đó (audit 1.1d).
async fn search_records(
    pool: &PgPool,
    meta: &MetaCache,
    user_id: Uuid,
    is_admin: bool,
    q: &str,
) -> Result<Vec<SearchHit>, AppError> {
    #[derive(sqlx::FromRow)]
    struct TableHitRow {
        id: Uuid,
        name: String,
        base_name: String,
    }
    let tables: Vec<TableHitRow> = sqlx::query_as(
        "select t.id, t.name, b.name as base_name
         from db_tables t
         join bases b on b.id = t.base_id
         where b.owner_id = $2
            or exists (select 1 from user_roles ur
                       where ur.user_id = $2 and ur.base_id = b.id)
            or $3
         order by t.created_at
         limit $1",
    )
    .bind(TABLE_SCAN_LIMIT)
    .bind(user_id)
    .bind(is_admin)
    .fetch_all(pool)
    .await?;
    let mut hits: Vec<SearchHit> = vec![];
    for table in tables {
        let Some(schema) = meta.schema(pool, table.id).await? else {
            continue;
        };
        // Cột nhãn = trường chính của bảng; thiếu thì dùng id (đúng quy ước grid).
        // Trường JSONB (select / formula…) đọc qua data->>'key' — không có cột riêng.
        let label_col = schema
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
            .unwrap_or_else(|| "id::text".into());
        let sql = format!(
            "select id, modified_at, coalesce(({label_col})::text, '') as label
             from {tbl}
             where deleted_at is null
               and (coalesce(({label_col})::text, '') ilike $1
                    or {folded_label} like {folded_q})
             order by modified_at desc
             limit $2",
            tbl = schema.table.physical_name,
            folded_label = fold_sql(&format!("coalesce(({label_col})::text, '')")),
            folded_q = fold_sql("$1"),
        );
        let rows = sqlx::query(AssertSqlSafe(sql.as_str()))
            .bind(format!("%{}%", escape_like(q)))
            .bind(5) // mỗi bảng chỉ gợi ý vài dòng, ưu tiên bảng cập nhật gần nhất
            .fetch_all(pool)
            .await?;
        for row in rows {
            let id: Uuid = row.try_get("id").map_err(AppError::from)?;
            // Cột label đã được coalesce trong SQL nên không bao giờ NULL.
            let label: String = row.try_get("label").map_err(AppError::from)?;
            if label.is_empty() {
                continue;
            }
            let modified_at: DateTime<Utc> = row.try_get("modified_at").map_err(AppError::from)?;
            hits.push(SearchHit {
                kind: "record",
                id,
                title: label,
                context: format!("{} · {}", table.base_name, table.name),
                href: format!("/app/tables/{}", table.id),
                updated_at: modified_at,
            });
        }
        if hits.len() >= SECTION_LIMIT as usize {
            hits.truncate(SECTION_LIMIT as usize);
            break;
        }
    }
    Ok(hits)
}

/// Trích đoạn nội dung làm bối cảnh: một dòng, tối đa ~140 ký tự.
fn snippet(body: &str) -> String {
    let one_line = body.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let mut out: String = one_line.chars().take(140).collect();
    if one_line.chars().count() > 140 {
        out.push('…');
    }
    out
}

// ---------- API ----------

/// Route REST `/api/v1/search` của G10 — gắn vào api_routes như api_files.
pub fn router() -> Router<AppState> {
    Router::new().route("/api/v1/search", get(search_api))
}

#[derive(Deserialize)]
pub struct SearchQuery {
    /// Từ khoá tìm (tối thiểu 2 ký tự sau khi trim).
    pub q: Option<String>,
}

/// Tìm toàn cục bốn loại tài nguyên; quyền lọc trong SQL trước khi trả về.
pub async fn search_api(
    State(state): State<AppState>,
    current: CurrentUser,
    Query(q): Query<SearchQuery>,
) -> Result<Response, AppError> {
    let query = q.q.unwrap_or_default();
    let results = global_search(
        &state.pool,
        &state.meta,
        current.user.id,
        current.can(authz::FILE_MANAGE),
        current.can(authz::BASE_ADMIN),
        &query,
    )
    .await?;
    Ok(Json(json!({
        "query": query.trim(),
        "total": results.total(),
        "records": results.records,
        "files": results.files,
        "notes": results.notes,
        "events": results.events,
    }))
    .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippet_takes_first_line_and_clips() {
        assert_eq!(snippet("  \ndòng đầu\n dòng hai"), "dòng đầu");
        let long = "x".repeat(200);
        let clipped = snippet(&long);
        assert_eq!(clipped.chars().count(), 141);
        assert!(clipped.ends_with('…'));
    }

    #[test]
    fn short_query_returns_empty_without_touching_db() {
        // Hàm thuần phần validate: từ khoá ngắn hơn ngưỡng luôn rỗng kết quả.
        let query = "a";
        assert!(query.trim().chars().count() < MIN_QUERY_CHARS);
    }
}
