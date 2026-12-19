//! REST API của G9: Notes, Calendar, Photos.
//!
//! Cùng tầng nghiệp vụ với web UI; mọi handler khai báo quyền qua extractor
//! `Access<AppUse>` (hoặc `ShareCreate` khi tạo link chia sẻ). Link công khai
//! `/n/ /e/ /a/` và ảnh công khai `/f/photo/…` không cần đăng nhập.

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::apps;
use crate::authz::{Access, AppUse, ShareCreate};
use crate::error::AppError;
use crate::files;
use crate::state::AppState;

// ---------- trợ giúp ----------

fn bad(msg: impl Into<String>) -> Response {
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

fn note_json(n: &apps::NoteRow) -> serde_json::Value {
    json!({
        "id": n.id, "title": n.title, "tags": n.tags, "pinned": n.pinned,
        "body": n.body, "created_at": n.created_at, "updated_at": n.updated_at,
    })
}

fn event_json(e: &apps::EventRow) -> serde_json::Value {
    json!({
        "id": e.id, "title": e.title, "body": e.body, "location": e.location,
        "starts_at": e.starts_at, "ends_at": e.ends_at, "all_day": e.all_day,
        "rrule": e.rrule, "created_at": e.created_at, "updated_at": e.updated_at,
    })
}

fn file_json(f: &files::FileRow) -> serde_json::Value {
    json!({
        "id": f.id, "name": f.name, "size": f.size, "content_type": f.content_type,
        "created_at": f.created_at, "updated_at": f.updated_at,
    })
}

fn album_json(a: &apps::AlbumRow, count: i64) -> serde_json::Value {
    json!({
        "id": a.id, "name": a.name, "photo_count": count,
        "created_at": a.created_at, "updated_at": a.updated_at,
    })
}

// ---------- Notes ----------

#[derive(Deserialize)]
pub struct NoteListQuery {
    pub q: Option<String>,
    pub tag: Option<String>,
}

pub async fn list_notes_api(
    State(state): State<AppState>,
    access: Access<AppUse>,
    Query(q): Query<NoteListQuery>,
) -> Result<Response, AppError> {
    let rows = apps::list_notes(
        &state.pool,
        access.current.user.id,
        q.q.as_deref(),
        q.tag.as_deref(),
    )
    .await?;
    Ok(ok_json(json!(rows
        .iter()
        .map(note_json)
        .collect::<Vec<_>>())))
}

#[derive(Deserialize)]
pub struct NoteBody {
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub pinned: bool,
}

pub async fn create_note_api(
    State(state): State<AppState>,
    access: Access<AppUse>,
    Json(b): Json<NoteBody>,
) -> Result<Response, AppError> {
    let tags: Vec<String> = b
        .tags
        .iter()
        .filter_map(|t| apps::normalize_tag(t))
        .collect();
    match apps::create_note(
        &state.pool,
        access.current.user.id,
        &b.title,
        &b.body,
        tags,
        b.pinned,
        None,
    )
    .await
    {
        Ok(n) => Ok((StatusCode::CREATED, Json(note_json(&n))).into_response()),
        Err(e) => Ok(bad(e)),
    }
}

pub async fn get_note_api(
    State(state): State<AppState>,
    access: Access<AppUse>,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    // V2-57: query thẳng theo id — list_notes giới hạn 200 khiến ghi chú cũ
    // trả 404 dù sửa/xoá được (dấu hiệu mâu thuẫn).
    let n = apps::note_of(&state.pool, access.current.user.id, id)
        .await
        .map_err(|e| AppError(anyhow::anyhow!(e)))?;
    let Some(n) = n else {
        return Ok(not_found());
    };
    Ok(ok_json(note_json(&n)))
}

pub async fn update_note_api(
    State(state): State<AppState>,
    access: Access<AppUse>,
    Path(id): Path<Uuid>,
    Json(b): Json<NoteBody>,
) -> Result<Response, AppError> {
    let tags: Vec<String> = b
        .tags
        .iter()
        .filter_map(|t| apps::normalize_tag(t))
        .collect();
    match apps::update_note(
        &state.pool,
        access.current.user.id,
        id,
        &b.title,
        &b.body,
        tags,
        b.pinned,
        None,
    )
    .await
    {
        Ok(n) => Ok(ok_json(note_json(&n))),
        Err(e) => Ok(bad(e)),
    }
}

pub async fn trash_note_api(
    State(state): State<AppState>,
    access: Access<AppUse>,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    match apps::trash_note(&state.pool, access.current.user.id, id, None).await {
        Ok(()) => Ok(ok_json(json!({ "trashed": true }))),
        Err(e) => Ok(bad(e)),
    }
}

// ---------- Calendar ----------

#[derive(Deserialize)]
pub struct EventListQuery {
    /// ISO ngày bắt đầu khoảng: 2026-12-01.
    pub from: Option<String>,
    pub days: Option<i32>,
}

pub async fn list_events_api(
    State(state): State<AppState>,
    access: Access<AppUse>,
    Query(q): Query<EventListQuery>,
) -> Result<Response, AppError> {
    let now = chrono::Utc::now();
    let from = q
        .from
        .as_deref()
        .and_then(|s| chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
        .map(|d| d.and_hms_opt(0, 0, 0).unwrap().and_utc())
        .unwrap_or_else(|| now - chrono::Duration::days(30));
    let days = q.days.unwrap_or(60).clamp(1, 730);
    let to = from + chrono::Duration::days(days as i64);
    let events = apps::list_events_in(&state.pool, access.current.user.id, from, to).await?;
    // phẳng hoá: mỗi lần xuất hiện là một mục riêng cho client dễ render.
    let mut items = vec![];
    for (e, occ) in &events {
        for (s, t) in occ {
            items.push(json!({
                "event": event_json(e),
                "starts_at": s,
                "ends_at": t,
            }));
        }
    }
    Ok(ok_json(json!(items)))
}

#[derive(Deserialize)]
pub struct EventBody {
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub location: String,
    pub starts_at: chrono::DateTime<chrono::Utc>,
    pub ends_at: chrono::DateTime<chrono::Utc>,
    #[serde(default)]
    pub all_day: bool,
    #[serde(default)]
    pub rrule: Option<String>,
}

pub async fn create_event_api(
    State(state): State<AppState>,
    access: Access<AppUse>,
    Json(b): Json<EventBody>,
) -> Result<Response, AppError> {
    let rrule = b.rrule.clone().unwrap_or_else(|| "NONE".into());
    match apps::create_event(
        &state.pool,
        access.current.user.id,
        &b.title,
        &b.body,
        &b.location,
        b.starts_at,
        b.ends_at,
        b.all_day,
        &rrule,
        None,
    )
    .await
    {
        Ok(e) => Ok((StatusCode::CREATED, Json(event_json(&e))).into_response()),
        Err(e) => Ok(bad(e)),
    }
}

pub async fn get_event_api(
    State(state): State<AppState>,
    access: Access<AppUse>,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    // V2-57: query thẳng theo id — trước đây quét ±10 năm rồi mới dò id.
    let e = apps::event_of(&state.pool, access.current.user.id, id)
        .await
        .map_err(|e| AppError(anyhow::anyhow!(e)))?;
    let Some(e) = e else {
        return Ok(not_found());
    };
    Ok(ok_json(event_json(&e)))
}

pub async fn update_event_api(
    State(state): State<AppState>,
    access: Access<AppUse>,
    Path(id): Path<Uuid>,
    Json(b): Json<EventBody>,
) -> Result<Response, AppError> {
    let rrule = b.rrule.clone().unwrap_or_else(|| "NONE".into());
    match apps::update_event(
        &state.pool,
        access.current.user.id,
        id,
        &b.title,
        &b.body,
        &b.location,
        b.starts_at,
        b.ends_at,
        b.all_day,
        &rrule,
        None,
    )
    .await
    {
        Ok(e) => Ok(ok_json(event_json(&e))),
        Err(e) => Ok(bad(e)),
    }
}

pub async fn trash_event_api(
    State(state): State<AppState>,
    access: Access<AppUse>,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    match apps::trash_event(&state.pool, access.current.user.id, id, None).await {
        Ok(()) => Ok(ok_json(json!({ "trashed": true }))),
        Err(e) => Ok(bad(e)),
    }
}

#[derive(Deserialize)]
pub struct IcalBody {
    pub ics: String,
}

/// Nhập iCal dưới dạng JSON body (không phải multipart) cho API.
pub async fn import_ical_api(
    State(state): State<AppState>,
    access: Access<AppUse>,
    Json(b): Json<IcalBody>,
) -> Result<Response, AppError> {
    if b.ics.len() > 20 * 1024 * 1024 {
        return Ok(bad("tệp iCal giới hạn 20 MB"));
    }
    let parsed = apps::parse_ical(&b.ics);
    let report = apps::import_ical_parsed(&state.pool, access.current.user.id, parsed, None)
        .await
        .map_err(|e| AppError(anyhow::anyhow!(e)))?;
    Ok(ok_json(json!({
        "created": report.created,
        "skipped": report.skipped,
        "errors": report.errors,
    })))
}

// ---------- Photos ----------

pub async fn list_albums_api(
    State(state): State<AppState>,
    access: Access<AppUse>,
) -> Result<Response, AppError> {
    let owner = access.current.user.id;
    let albums = apps::list_albums(&state.pool, owner).await?;
    let mut out = vec![];
    for a in &albums {
        let n = sqlx::query_scalar::<_, i64>(
            "select count(*) from photo_album_files af
             join files f on f.id = af.file_id
             where af.album_id = $1 and f.deleted_at is null",
        )
        .bind(a.id)
        .fetch_one(&state.pool)
        .await
        .unwrap_or(0);
        out.push(album_json(a, n));
    }
    Ok(ok_json(json!(out)))
}

#[derive(Deserialize)]
pub struct AlbumBody {
    pub name: String,
}

pub async fn create_album_api(
    State(state): State<AppState>,
    access: Access<AppUse>,
    Json(b): Json<AlbumBody>,
) -> Result<Response, AppError> {
    match apps::create_album(&state.pool, access.current.user.id, &b.name, None).await {
        Ok(a) => Ok((StatusCode::CREATED, Json(album_json(&a, 0))).into_response()),
        Err(e) => Ok(bad(e)),
    }
}

pub async fn album_photos_api(
    State(state): State<AppState>,
    access: Access<AppUse>,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    let rows = apps::album_photos(&state.pool, access.current.user.id, id).await?;
    Ok(ok_json(json!(rows
        .iter()
        .map(file_json)
        .collect::<Vec<_>>())))
}

#[derive(Deserialize)]
pub struct AlbumPhotoBody {
    pub file_id: Uuid,
    #[serde(default)]
    pub remove: bool,
}

pub async fn album_photo_api(
    State(state): State<AppState>,
    access: Access<AppUse>,
    Path(id): Path<Uuid>,
    Json(b): Json<AlbumPhotoBody>,
) -> Result<Response, AppError> {
    match apps::album_toggle_photo(
        &state.pool,
        access.current.user.id,
        id,
        b.file_id,
        !b.remove,
        None,
    )
    .await
    {
        Ok(()) => Ok(ok_json(json!({ "ok": true }))),
        Err(e) => Ok(bad(e)),
    }
}

/// Thư viện "Tất cả ảnh" qua API.
pub async fn library_api(
    State(state): State<AppState>,
    access: Access<AppUse>,
) -> Result<Response, AppError> {
    let rows = apps::library_photos(&state.pool, access.current.user.id).await?;
    Ok(ok_json(json!(rows
        .iter()
        .map(file_json)
        .collect::<Vec<_>>())))
}

// ---------- chia sẻ (API) ----------

#[derive(Deserialize)]
pub struct ShareBody {
    #[serde(default)]
    pub days: Option<i64>,
}

pub async fn share_note_api(
    State(state): State<AppState>,
    access: Access<ShareCreate>,
    Path(id): Path<Uuid>,
    Json(b): Json<ShareBody>,
) -> Result<Response, AppError> {
    match apps::share_note(&state.pool, access.current.user.id, id, b.days, None).await {
        Ok(token) => Ok((
            StatusCode::CREATED,
            Json(json!({ "url": format!("/n/{token}") })),
        )
            .into_response()),
        Err(e) => Ok(bad(e)),
    }
}

pub async fn share_event_api(
    State(state): State<AppState>,
    access: Access<ShareCreate>,
    Path(id): Path<Uuid>,
    Json(b): Json<ShareBody>,
) -> Result<Response, AppError> {
    match apps::share_event(&state.pool, access.current.user.id, id, b.days, None).await {
        Ok(token) => Ok((
            StatusCode::CREATED,
            Json(json!({ "url": format!("/e/{token}") })),
        )
            .into_response()),
        Err(e) => Ok(bad(e)),
    }
}

pub async fn share_album_api(
    State(state): State<AppState>,
    access: Access<ShareCreate>,
    Path(id): Path<Uuid>,
    Json(b): Json<ShareBody>,
) -> Result<Response, AppError> {
    match apps::share_album(&state.pool, access.current.user.id, id, b.days, None).await {
        Ok(token) => Ok((
            StatusCode::CREATED,
            Json(json!({ "url": format!("/a/{token}") })),
        )
            .into_response()),
        Err(e) => Ok(bad(e)),
    }
}

// ---------- công khai: ảnh của album chia sẻ ----------

/// Kiểm tra file là ảnh trong một album có link chia sẻ còn sống.
async fn shared_album_photo(
    pool: &sqlx::PgPool,
    token: &str,
    file_id: Uuid,
) -> Option<files::FileRow> {
    let album_id: (Uuid,) = sqlx::query_as(
        "select a.id from album_shares s
         join photo_albums a on a.id = s.album_id
         where s.token_hash = $1 and s.revoked_at is null
           and (s.expires_at is null or s.expires_at > now())
           and a.deleted_at is null",
    )
    .bind(crate::auth::token_hash(token))
    .fetch_optional(pool)
    .await
    .ok()??;
    sqlx::query_as::<_, files::FileRow>(
        "select f.id, f.folder_id, f.name, f.owner_id, f.current_version, f.size, f.checksum,
                f.content_type, f.deleted_at, f.deleted_by, f.created_at, f.updated_at,
                f.e2ee_space, f.e2ee_name_enc
         from photo_album_files af
         join files f on f.id = af.file_id
         where af.album_id = $1 and af.file_id = $2 and f.deleted_at is null
           and f.e2ee_space is null",
    )
    .bind(album_id.0)
    .bind(file_id)
    .fetch_optional(pool)
    .await
    .ok()?
}

/// Ảnh công khai của album chia sẻ — không cần đăng nhập.
pub async fn shared_photo_thumb(
    State(state): State<AppState>,
    Path((token, id)): Path<(String, Uuid)>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let Some(f) = shared_album_photo(&state.pool, &token, id).await else {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplateNotFound).into_response());
    };
    // G10: thumbnail bất biến theo checksum — ETag + 304 tiết kiệm băng thông.
    const THUMB_CACHE: &str = "private, max-age=86400";
    if let Some(not_modified) = crate::cache::respond_with_etag(&headers, &f.checksum, THUMB_CACHE)
    {
        return Ok(not_modified);
    }
    Ok(photo_thumb_response(&state, &f).await)
}

pub async fn shared_photo_raw(
    State(state): State<AppState>,
    Path((token, id)): Path<(String, Uuid)>,
) -> Result<Response, AppError> {
    let Some(f) = shared_album_photo(&state.pool, &token, id).await else {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplateNotFound).into_response());
    };
    let bytes = state
        .files
        .get(&files::blob_key(&f.checksum))
        .await
        .map_err(|e| AppError(anyhow::anyhow!(e)))?;
    let mut res = (
        [
            (header::CONTENT_TYPE, f.content_type.clone()),
            (header::CACHE_CONTROL, "private, max-age=3600".to_owned()),
        ],
        bytes,
    )
        .into_response();
    crate::cache::apply_etag(
        &mut res,
        &crate::cache::content_etag(&f.checksum),
        "private, max-age=3600",
    );
    Ok(res)
}

struct HtmlTemplateNotFound;
impl IntoResponse for HtmlTemplateNotFound {
    fn into_response(self) -> Response {
        (
            StatusCode::NOT_FOUND,
            axum::response::Html("<!doctype html><html lang=vi><head><meta charset=utf-8><title>404 · ZentBase</title></head><body style=\"font-family:system-ui;padding:2rem\"><h1>404</h1><p>Ảnh hoặc link chia sẻ không tồn tại.</p><p><a href=\"/login\">Đăng nhập</a></p></body></html>"),
        )
            .into_response()
    }
}

/// Trả về PNG thumbnail; nếu chưa có thì sinh tại chỗ (như G5).
async fn photo_thumb_response(state: &AppState, f: &files::FileRow) -> Response {
    let key = files::thumb_key(&f.checksum);
    if let Ok(bytes) = state.files.get(&key).await {
        return (
            [
                (header::CONTENT_TYPE, "image/png".to_owned()),
                (header::CACHE_CONTROL, "private, max-age=86400".to_owned()),
            ],
            bytes,
        )
            .into_response();
    }
    if !f.content_type.starts_with("image/") {
        return (StatusCode::NOT_FOUND, HtmlTemplateNotFound).into_response();
    }
    match state.files.get(&files::blob_key(&f.checksum)).await {
        Ok(bytes) => {
            match tokio::task::spawn_blocking(move || files::make_thumbnail(&bytes)).await {
                Ok(Some(thumb)) => {
                    let _ = state.files.put(&key, thumb.clone()).await;
                    (
                        [
                            (header::CONTENT_TYPE, "image/png".to_owned()),
                            (header::CACHE_CONTROL, "private, max-age=86400".to_owned()),
                        ],
                        thumb,
                    )
                        .into_response()
                }
                _ => (StatusCode::NOT_FOUND, HtmlTemplateNotFound).into_response(),
            }
        }
        Err(_) => (StatusCode::NOT_FOUND, HtmlTemplateNotFound).into_response(),
    }
}

/// Toàn bộ route API của G9, gắn vào /api/v1.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/notes", get(list_notes_api).post(create_note_api))
        .route(
            "/api/v1/notes/{id}",
            get(get_note_api)
                .put(update_note_api)
                .patch(update_note_api)
                .delete(trash_note_api),
        )
        .route("/api/v1/notes/{id}/share", post(share_note_api))
        .route(
            "/api/v1/calendar/events",
            get(list_events_api).post(create_event_api),
        )
        .route(
            "/api/v1/calendar/events/{id}",
            get(get_event_api)
                .patch(update_event_api)
                .delete(trash_event_api),
        )
        .route("/api/v1/calendar/events/{id}/share", post(share_event_api))
        .route("/api/v1/calendar/import", post(import_ical_api))
        .route(
            "/api/v1/photos/albums",
            get(list_albums_api).post(create_album_api),
        )
        .route(
            "/api/v1/photos/albums/{id}/photos",
            get(album_photos_api).post(album_photo_api),
        )
        .route("/api/v1/photos/albums/{id}/share", post(share_album_api))
        .route("/api/v1/photos/library", get(library_api))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_router_paths_are_unique() {
        // smoke: mọi path khai báo đúng nhóm /api/v1.
        // Router không cho trùng path — dựng thành công là đủ.
        let _ = router();
    }
}
