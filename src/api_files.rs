//! API REST của G5: tệp, thư mục, upload chia khối, chia sẻ link, quota.
//!
//! Mọi thao tác ghi đi qua tầng `files` (cùng logic mà UI dùng) và ghi audit.
//! Tải lên một lần giới hạn 256 MB qua multipart; tệp lớn hơn dùng API
//! chia khối — từng mảnh riêng biệt nên tắt mạng giữa chừng mở lại tiếp tục được.

use axum::extract::{DefaultBodyLimit, Multipart, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use sha2::Digest as _;
use uuid::Uuid;

use crate::auth::audit;
use crate::authz::{self, Access, CurrentUser, ManageMembers, ShareCreate};
use crate::error::AppError;
use crate::files::{self, FileRow, FolderRow};
use crate::state::AppState;

const MAX_SINGLE_UPLOAD: usize = 256 * 1024 * 1024;
const MAX_CHUNK: usize = 64 * 1024 * 1024;

// ---------- trợ giúp ----------

fn bad(msg: impl Into<String>) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({ "error": msg.into() })),
    )
        .into_response()
}

fn forbidden(msg: &str) -> Response {
    (StatusCode::FORBIDDEN, Json(json!({ "error": msg }))).into_response()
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

async fn audit_file(
    state: &AppState,
    actor: Uuid,
    action: &str,
    target: &str,
    detail: serde_json::Value,
) {
    if let Err(e) = audit(&state.pool, Some(actor), action, target, detail, None).await {
        tracing::warn!(%e, "không ghi được audit");
    }
}

/// Bật worker nền xử lý tệp mới (trích xuất văn bản + thumbnail).
fn spawn_process(state: &AppState, file_id: Uuid) {
    let pool = state.pool.clone();
    let store = state.files.clone();
    tokio::spawn(files::process_new_file(pool, store, file_id));
}

fn file_json(f: &FileRow) -> serde_json::Value {
    json!({
        "id": f.id, "name": f.name, "folder_id": f.folder_id,
        "size": f.size, "checksum": f.checksum, "content_type": f.content_type,
        "current_version": f.current_version, "deleted": f.deleted_at.is_some(),
        "created_at": f.created_at, "updated_at": f.updated_at,
    })
}

fn folder_json(f: &FolderRow) -> serde_json::Value {
    json!({
        "id": f.id, "name": f.name, "parent_id": f.parent_id,
        "deleted": f.deleted_at.is_some(), "created_at": f.created_at,
    })
}

/// Stream từ một field multipart: đọc theo chunk, không dồn cả tệp vào RAM.
fn field_stream(
    field: axum::extract::multipart::Field<'_>,
) -> impl futures_util::Stream<Item = Result<bytes::Bytes, std::io::Error>> + Send + '_ {
    futures_util::stream::unfold(Some(field), |state| async move {
        let mut field = state?;
        match field.chunk().await {
            Ok(Some(bytes)) => Some((Ok(bytes), Some(field))),
            Ok(None) => None,
            Err(e) => Some((Err(std::io::Error::other(e.to_string())), None)),
        }
    })
}

/// Ghi nội dung field multipart thành blob (tính checksum khi ghi) rồi tạo tệp.
#[allow(clippy::too_many_arguments)]
async fn ingest_multipart_field(
    state: &AppState,
    user: Uuid,
    folder_id: Option<Uuid>,
    field: axum::extract::multipart::Field<'_>,
) -> Result<FileRow, String> {
    let name = field.file_name().unwrap_or("tai-len").to_owned();
    let content_type = field
        .content_type()
        .unwrap_or("application/octet-stream")
        .to_owned();
    let stream = field_stream(field);
    // V2-19: pre-check theo MAX_SINGLE_UPLOAD cũng là vùng chết nhân tạo —
    // check quota thật sau khi stream xong (kích thước đã biết chính xác).
    let tmp_key = format!("blobs-tmp/{}", Uuid::new_v4());
    let (checksum, size) = state.files.write_streamed(&tmp_key, stream).await?;
    if let Err(e) =
        files::check_quota(&state.pool, user, size as i64, state.config.file_quota_mb).await
    {
        let _ = state.files.delete(&tmp_key).await;
        return Err(e);
    }
    if size as usize > MAX_SINGLE_UPLOAD {
        let _ = state.files.delete(&tmp_key).await;
        return Err(format!(
            "tệp {} vượt giới hạn {} cho một lần tải — dùng API chia khối",
            files::human_bytes(size as i64),
            files::human_bytes(MAX_SINGLE_UPLOAD as i64)
        ));
    }
    files::check_quota(&state.pool, user, size as i64, state.config.file_quota_mb).await?;
    files::finalize_blob(&state.files, &tmp_key, &checksum).await?;
    let outcome = files::store_content(
        &state.pool,
        user,
        folder_id,
        &name,
        &checksum,
        size as i64,
        &content_type,
        state.config.file_versions,
    )
    .await?;
    match outcome {
        files::StoreOutcome::Created(f) => Ok(f),
        files::StoreOutcome::NewVersion(f) => Ok(f),
    }
}

// ---------- liệt kê / xem ----------

#[derive(Deserialize)]
pub struct ListQuery {
    #[serde(alias = "folder_id")]
    pub folder: Option<Uuid>,
    pub trash: Option<bool>,
    pub q: Option<String>,
}

pub async fn list_files(
    State(state): State<AppState>,
    current: CurrentUser,
    Query(q): Query<ListQuery>,
) -> Result<Response, AppError> {
    if let Some(query) = q.q.as_deref().filter(|s| !s.trim().is_empty()) {
        let results = files::search_files(&state.pool, current.user.id, query.trim()).await?;
        return Ok(ok_json(
            json!({ "files": results.iter().map(file_json).collect::<Vec<_>>() }),
        ));
    }
    let trash = q.trash.unwrap_or(false);
    let (folders, file_rows) = if trash {
        (
            files::trashed_folders(&state.pool, current.user.id).await?,
            files::directly_trashed_files(&state.pool, current.user.id).await?,
        )
    } else {
        (
            files::child_folders(&state.pool, q.folder, current.user.id).await?,
            files::files_in(&state.pool, q.folder, current.user.id, false).await?,
        )
    };
    Ok(ok_json(json!({
        "folders": folders.iter().map(folder_json).collect::<Vec<_>>(),
        "files": file_rows.iter().map(file_json).collect::<Vec<_>>(),
    })))
}

pub async fn trash_list(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Response, AppError> {
    // Tệp bị xoá trực tiếp; tệp trong thư mục đã xoá khôi phục theo cả thư mục.
    let all = files::directly_trashed_files(&state.pool, current.user.id).await?;
    Ok(ok_json(
        json!({ "files": all.iter().map(file_json).collect::<Vec<_>>() }),
    ))
}

pub async fn get_file(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    let Some(f) = files::file_of(&state.pool, id).await? else {
        return Ok(not_found());
    };
    if f.owner_id != current.user.id && !current.can(authz::FILE_MANAGE) {
        return Ok(forbidden("tệp không thuộc về bạn"));
    }
    let versions = files::versions_of(&state.pool, id).await?;
    Ok(ok_json(json!({
        "file": file_json(&f),
        "versions": versions.iter().map(|v| json!({
            "version": v.version, "size": v.size, "checksum": v.checksum,
            "content_type": v.content_type, "created_at": v.created_at,
        })).collect::<Vec<_>>(),
    })))
}

// ---------- tải lên ----------

pub async fn upload_single(
    State(state): State<AppState>,
    current: Access<crate::authz::FileUpload>,
    mut multipart: Multipart,
) -> Result<Response, AppError> {
    let mut folder_id = None;
    let mut uploaded: Option<FileRow> = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| AppError(anyhow::anyhow!("đọc multipart lỗi: {e}")))?
    {
        match field.name().unwrap_or("") {
            "folder_id" => {
                let raw = field
                    .text()
                    .await
                    .map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
                // folder_id sai không được lặng lẽ về gốc: tệp rơi nhầm thư mục.
                let raw = raw.trim().to_owned();
                folder_id = if raw.is_empty() {
                    None
                } else {
                    Some(
                        Uuid::parse_str(&raw)
                            .map_err(|_| AppError(anyhow::anyhow!("folder_id không hợp lệ")))?,
                    )
                };
            }
            "file" => {
                match ingest_multipart_field(&state, current.current.user.id, folder_id, field)
                    .await
                {
                    Ok(f) => {
                        spawn_process(&state, f.id);
                        uploaded = Some(f);
                        break;
                    }
                    Err(e) => return Ok(bad(e)),
                }
            }
            _ => {}
        }
    }
    match uploaded {
        Some(f) => {
            audit_file(
                &state,
                current.current.user.id,
                "file.uploaded",
                &f.name,
                json!({ "file_id": f.id, "size": f.size, "via": "single" }),
            )
            .await;
            // G8: sự kiện file.uploaded tới webhook của chủ tệp.
            crate::notify::file_uploaded(&state, current.current.user.id, f.id, &f.name, f.size)
                .await;
            Ok((StatusCode::CREATED, Json(json!({ "file": file_json(&f) }))).into_response())
        }
        None => Ok(bad("thiếu trường 'file' trong dữ liệu multipart")),
    }
}

pub async fn upload_version(
    State(state): State<AppState>,
    current: Access<crate::authz::FileUpload>,
    Path(id): Path<Uuid>,
    mut multipart: Multipart,
) -> Result<Response, AppError> {
    let Some(f) = files::file_of(&state.pool, id).await? else {
        return Ok(not_found());
    };
    if f.owner_id != current.current.user.id && !current.current.can(authz::FILE_MANAGE) {
        return Ok(forbidden("tệp không thuộc về bạn"));
    }
    if f.deleted_at.is_some() {
        return Ok(bad("tệp đang ở trong thùng rác"));
    }
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| AppError(anyhow::anyhow!("{e}")))?
    {
        if field.name() == Some("file") {
            let updated = match ingest_multipart_field(&state, f.owner_id, f.folder_id, field).await
            {
                Ok(f) => f,
                Err(e) => return Ok(bad(e)),
            };
            // G15: upload đè là thay nội dung ngoài trình soạn thảo.
            crate::web_docs::doc_reset(&state, id, current.current.user.id).await;
            spawn_process(&state, updated.id);
            audit_file(
                &state,
                current.current.user.id,
                "file.version_added",
                &updated.name,
                json!({ "file_id": id, "version": updated.current_version }),
            )
            .await;
            return Ok(ok_json(json!({ "file": file_json(&updated) })));
        }
    }
    Ok(bad("thiếu trường 'file'"))
}

// ---------- upload chia khối ----------

#[derive(Deserialize)]
pub struct InitUploadBody {
    pub name: String,
    pub size: i64,
    pub checksum: String,
    pub folder_id: Option<Uuid>,
    pub chunk_size: i64,
    /// Content-type client khai báo (tuỳ chọn) — upload chia khối trước đây
    /// lưu chuỗi rỗng, giết preview / thumbnail / photos (V2-20).
    #[serde(default)]
    pub content_type: Option<String>,
}

/// Đoán content-type theo đuôi tên tệp khi client không khai báo — cùng bảng
/// mở rộng của web upload (không có magic-byte ở đây vì blob chưa ghép).
fn guess_content_type(name: &str) -> String {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "txt" | "md" | "log" => "text/plain",
        "csv" => "text/csv",
        "json" => "application/json",
        "xml" => "text/xml",
        "html" | "htm" => "text/html",
        "zip" => "application/zip",
        "mp3" => "audio/mpeg",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        _ => "application/octet-stream",
    }
    .to_owned()
}

pub async fn init_upload(
    State(state): State<AppState>,
    current: Access<crate::authz::FileUpload>,
    Json(body): Json<InitUploadBody>,
) -> Result<Response, AppError> {
    let ct = body
        .content_type
        .clone()
        .filter(|c| !c.trim().is_empty())
        .unwrap_or_else(|| guess_content_type(&body.name));
    match files::init_upload(
        &state.pool,
        &state.config,
        current.current.user.id,
        body.folder_id,
        &body.name,
        body.size,
        &body.checksum,
        body.chunk_size,
        &ct,
    )
    .await
    {
        Ok(u) => Ok((
            StatusCode::CREATED,
            Json(json!({ "id": u.id, "chunk_size": u.chunk_size, "received": 0 })),
        )
            .into_response()),
        Err(e) => Ok(bad(e)),
    }
}

pub async fn put_upload_chunk(
    State(state): State<AppState>,
    current: Access<crate::authz::FileUpload>,
    Path((upload_id, idx)): Path<(Uuid, i32)>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, AppError> {
    // 3.1: body Bytes nằm trọn trong RAM — giới hạn tổng: tối đa 4 mảnh
    // 64 MB đang xử lý đồng thời (axum đã nhận hết body trước handler, semaphore
    // giữ hàng đợi fifo chứ không đòi thêm RAM ngoài body đã có).
    static CHUNK_PERMITS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let _permit = CHUNK_PERMITS.acquire().await;
    // Mảnh client khai báo có thể sai — đối chiếu ngay khi có header.
    if let Some(declared) = headers.get("x-chunk-sha256").and_then(|v| v.to_str().ok()) {
        let computed = files::hex_digest(&sha2::Sha256::digest(&body));
        if !declared.eq_ignore_ascii_case(&computed) {
            return Ok(bad("checksum mảnh không khớp — truyền lại mảnh"));
        }
    }
    match files::put_chunk(
        &state.files,
        &state.pool,
        current.current.user.id,
        upload_id,
        idx,
        body,
    )
    .await
    {
        Ok(()) => Ok(ok_json(json!({ "ok": true }))),
        Err(e) => Ok(bad(e)),
    }
}

pub async fn upload_status(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(upload_id): Path<Uuid>,
) -> Result<Response, AppError> {
    match files::upload_status(&state.pool, current.user.id, upload_id).await {
        Ok((u, chunks)) => Ok(ok_json(json!({
            "id": u.id, "size": u.size, "received": u.received,
            "chunk_size": u.chunk_size, "state": u.state, "chunks": chunks,
        }))),
        Err(e) => Ok(bad(e)),
    }
}

pub async fn complete_upload(
    State(state): State<AppState>,
    current: Access<crate::authz::FileUpload>,
    Path(upload_id): Path<Uuid>,
) -> Result<Response, AppError> {
    match files::complete_upload(
        &state.files,
        &state.pool,
        &state.config,
        current.current.user.id,
        upload_id,
    )
    .await
    {
        Ok(outcome) => {
            let (f, action) = match outcome {
                files::StoreOutcome::Created(f) => (f, "file.uploaded"),
                files::StoreOutcome::NewVersion(f) => (f, "file.version_added"),
            };
            spawn_process(&state, f.id);
            audit_file(
                &state,
                current.current.user.id,
                action,
                &f.name,
                json!({ "file_id": f.id, "size": f.size, "via": "chunked" }),
            )
            .await;
            Ok(ok_json(json!({ "file": file_json(&f) })))
        }
        Err(e) => Ok(bad(e)),
    }
}

pub async fn abort_upload(
    State(state): State<AppState>,
    current: Access<crate::authz::FileUpload>,
    Path(upload_id): Path<Uuid>,
) -> Result<Response, AppError> {
    match files::abort_upload(
        &state.files,
        &state.pool,
        current.current.user.id,
        upload_id,
    )
    .await
    {
        Ok(()) => Ok(ok_json(json!({ "aborted": true }))),
        Err(e) => Ok(bad(e)),
    }
}

// ---------- sửa / xoá tệp ----------

#[derive(Deserialize)]
pub struct UpdateFileBody {
    pub name: Option<String>,
    pub folder_id: Option<Uuid>,
}

pub async fn patch_file(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    Json(body): Json<UpdateFileBody>,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_UPLOAD) {
        return Ok(forbidden("không có quyền sửa tệp"));
    }
    let is_admin = current.can(authz::FILE_MANAGE);
    if let Some(name) = &body.name {
        if let Err(e) = files::rename_file(&state.pool, current.user.id, id, name, is_admin).await {
            return Ok(bad(e));
        }
        audit_file(
            &state,
            current.user.id,
            "file.renamed",
            name,
            json!({ "file_id": id }),
        )
        .await;
    }
    if let Some(folder) = body.folder_id {
        if let Err(e) =
            files::move_file(&state.pool, current.user.id, id, Some(folder), is_admin).await
        {
            return Ok(bad(e));
        }
        audit_file(
            &state,
            current.user.id,
            "file.moved",
            "",
            json!({ "file_id": id, "folder_id": folder }),
        )
        .await;
    } else if body.name.is_none() {
        return Ok(bad("cần đổi tên hoặc chỉ định thư mục đích"));
    }
    let Some(f) = files::file_of(&state.pool, id).await? else {
        return Ok(not_found());
    };
    Ok(ok_json(json!({ "file": file_json(&f) })))
}

#[derive(Deserialize)]
pub struct CopyBody {
    #[serde(alias = "folder_id")]
    pub folder: Option<Uuid>,
}

pub async fn copy_file(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    Json(body): Json<CopyBody>,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_UPLOAD) {
        return Ok(forbidden("không có quyền sao chép"));
    }
    let is_admin = current.can(authz::FILE_MANAGE);
    match files::copy_file(
        &state.pool,
        current.user.id,
        id,
        body.folder,
        is_admin,
        state.config.file_quota_mb,
    )
    .await
    {
        Ok(f) => {
            audit_file(
                &state,
                current.user.id,
                "file.copied",
                &f.name,
                json!({ "file_id": id, "copy_id": f.id }),
            )
            .await;
            Ok((StatusCode::CREATED, Json(json!({ "file": file_json(&f) }))).into_response())
        }
        Err(e) => Ok(bad(e)),
    }
}

pub async fn trash_file(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_UPLOAD) {
        return Ok(forbidden("không có quyền xoá tệp"));
    }
    match files::trash_file(
        &state.pool,
        current.user.id,
        id,
        current.can(authz::FILE_MANAGE),
    )
    .await
    {
        Ok(()) => {
            audit_file(
                &state,
                current.user.id,
                "file.trashed",
                "",
                json!({ "file_id": id }),
            )
            .await;
            Ok(ok_json(json!({ "trashed": true })))
        }
        Err(e) => Ok(bad(e)),
    }
}

pub async fn restore_file(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_UPLOAD) {
        return Ok(forbidden("không có quyền khôi phục"));
    }
    match files::restore_file(
        &state.pool,
        current.user.id,
        id,
        current.can(authz::FILE_MANAGE),
    )
    .await
    {
        Ok(()) => {
            audit_file(
                &state,
                current.user.id,
                "file.restored",
                "",
                json!({ "file_id": id }),
            )
            .await;
            Ok(ok_json(json!({ "restored": true })))
        }
        Err(e) => Ok(bad(e)),
    }
}

pub async fn purge_file(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_UPLOAD) {
        return Ok(forbidden("không có quyền xoá vĩnh viễn"));
    }
    match files::purge_file(
        &state.files,
        &state.pool,
        current.user.id,
        id,
        current.can(authz::FILE_MANAGE),
    )
    .await
    {
        Ok(()) => {
            audit_file(
                &state,
                current.user.id,
                "file.purged",
                "",
                json!({ "file_id": id }),
            )
            .await;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        Err(e) => Ok(bad(e)),
    }
}

pub async fn restore_file_version(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((id, version)): Path<(Uuid, i32)>,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_UPLOAD) {
        return Ok(forbidden("không có quyền khôi phục phiên bản"));
    }
    match files::restore_version(
        &state.pool,
        current.user.id,
        id,
        version,
        current.can(authz::FILE_MANAGE),
        state.config.file_versions,
    )
    .await
    {
        Ok(f) => {
            // G15: nội dung nhảy về phiên bản cũ — nhật ký CRDT phải reset.
            crate::web_docs::doc_reset(&state, id, current.user.id).await;
            audit_file(
                &state,
                current.user.id,
                "file.version_restored",
                &f.name,
                json!({ "file_id": id, "version": version }),
            )
            .await;
            Ok(ok_json(json!({ "file": file_json(&f) })))
        }
        Err(e) => Ok(bad(e)),
    }
}

// ---------- tải xuống / xem ----------

/// Phản hồi stream blob kèm header tải xuống / xem trước.
/// G10: gắn ETag từ checksum và trả 304 khi client còn bản hợp lệ.
async fn blob_response(
    state: &AppState,
    headers: &HeaderMap,
    f: &FileRow,
    version: Option<i32>,
    attachment: bool,
) -> Result<Response, AppError> {
    let checksum = match version {
        Some(_) => {
            // tải phiên bản cụ thể
            let versions = files::versions_of(&state.pool, f.id).await?;
            // Phiên bản không tồn tại là lỗi của client, không phải 500.
            match versions.iter().find(|v| Some(v.version) == version) {
                Some(v) => v.checksum.clone(),
                None => {
                    return Ok(axum::response::IntoResponse::into_response(
                        axum::http::StatusCode::NOT_FOUND,
                    ))
                }
            }
        }
        None => f.checksum.clone(),
    };
    let cache_control = "private, max-age=3600";
    if let Some(not_modified) = crate::cache::respond_with_etag(headers, &checksum, cache_control) {
        return Ok(not_modified);
    }
    let stream = state
        .files
        .get_stream(&files::blob_key(&checksum))
        .await
        .map_err(|e| AppError(anyhow::anyhow!(e)))?;
    let mut res = Response::new(axum::body::Body::from_stream(stream));
    let out_headers = res.headers_mut();
    // 2.5: content_type là lời khai của client lúc upload — inline cho nhóm
    // an toàn (ảnh trừ SVG, PDF, media, text thuần, JSON, CSV, font); nhóm
    // còn lại (kể cả text/html, image/svg+xml) ép attachment + octet-stream
    // để không chạy script same-origin chiếm phiên người xem link raw.
    let ct = f.content_type.trim().to_ascii_lowercase();
    let safe_inline = (ct.starts_with("image/") && ct != "image/svg+xml")
        || ct == "application/pdf"
        || ct.starts_with("video/")
        || ct.starts_with("audio/")
        || ct.starts_with("text/plain")
        || ct == "application/json"
        || ct == "text/csv"
        || ct.starts_with("font/");
    let effective_ct = if safe_inline && !attachment {
        f.content_type.trim()
    } else {
        "application/octet-stream"
    };
    out_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(effective_ct)
            .unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    // Nosniff cả hai đường: chặn browser đổi content-type khi sniff.
    out_headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    out_headers.insert(
        header::ETAG,
        HeaderValue::from_str(&crate::cache::content_etag(&checksum))
            .expect("etag từ checksum hex luôn hợp lệ"),
    );
    out_headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=3600"),
    );
    // Inline chỉ khi loại an toàn; mọi tệp "không rõ" tải xuống.
    let disposition = if attachment || !safe_inline {
        "attachment"
    } else {
        "inline"
    };
    let encoded: String = f
        .name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if let Ok(hv) = HeaderValue::from_str(&format!(
        "{disposition}; filename=\"{encoded}\"; filename*=UTF-8''{}",
        files::url_encode(&f.name)
    )) {
        out_headers.insert(header::CONTENT_DISPOSITION, hv);
    }
    Ok(res)
}

pub async fn download_file(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    resolved: Option<axum::extract::Extension<crate::auth::ResolvedAuth>>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Result<Response, AppError> {
    let Some(f) = files::file_of(&state.pool, id).await? else {
        return Ok(not_found());
    };
    if let Some(err) = e2ee_file_guard(&state, &current, &resolved, &f).await {
        return Ok(err);
    }
    if f.owner_id != current.user.id && !current.can(authz::FILE_MANAGE) {
        return Ok(forbidden("tệp không thuộc về bạn"));
    }
    let version = q.get("version").and_then(|v| v.parse().ok());
    blob_response(&state, &headers, &f, version, true).await
}

pub async fn raw_file(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    resolved: Option<axum::extract::Extension<crate::auth::ResolvedAuth>>,
) -> Result<Response, AppError> {
    let Some(f) = files::file_of(&state.pool, id).await? else {
        return Ok(not_found());
    };
    if let Some(err) = e2ee_file_guard(&state, &current, &resolved, &f).await {
        return Ok(err);
    }
    if f.owner_id != current.user.id && !current.can(authz::FILE_MANAGE) {
        return Ok(forbidden("tệp không thuộc về bạn"));
    }
    blob_response(&state, &headers, &f, None, false).await
}

/// G19: tệp trong không gian E2EE không qua tay token API — kể cả ciphertext,
/// vì mọi thứ truy cập được bằng token đều coi như phía máy chủ. Trả về
/// phản hồi 403 kèm audit khi chặn; None khi cho qua.
async fn e2ee_file_guard(
    state: &AppState,
    current: &CurrentUser,
    resolved: &Option<axum::extract::Extension<crate::auth::ResolvedAuth>>,
    f: &FileRow,
) -> Option<Response> {
    if f.e2ee_space.is_none() || resolved.is_none() {
        return None;
    }
    let _ = audit(
        &state.pool,
        Some(current.user.id),
        "e2ee.token_denied",
        &format!("/api/v1/files/{}", f.id),
        json!({ "reason": "tệp E2EE chỉ truy cập qua phiên trình duyệt" }),
        None,
    )
    .await;
    Some(forbidden(
        "tệp E2EE chỉ truy cập qua phiên trình duyệt, không qua API token",
    ))
}

pub async fn thumbnail(
    State(state): State<AppState>,
    current: CurrentUser,
    resolved: Option<axum::extract::Extension<crate::auth::ResolvedAuth>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let Some(f) = files::file_of(&state.pool, id).await? else {
        return Ok(not_found());
    };
    // PH4-8: E2EE guard giống download/raw — API token không lấy được
    // thumbnail (trước đây thiếu guard này ở endpoint thumbnail).
    if let Some(err) = e2ee_file_guard(&state, &current, &resolved, &f).await {
        return Ok(err);
    }
    if f.owner_id != current.user.id && !current.can(authz::FILE_MANAGE) {
        return Ok(forbidden("tệp không thuộc về bạn"));
    }
    // Thumbnail sinh từ blob checksum — cùng checksum là cùng ảnh: ETag theo
    // checksum và 304 khi client còn ảnh trong cache (G10).
    const THUMB_CACHE: &str = "private, max-age=86400";
    if let Some(not_modified) = crate::cache::respond_with_etag(&headers, &f.checksum, THUMB_CACHE)
    {
        return Ok(not_modified);
    }
    let key = files::thumb_key(&f.checksum);
    if !state.files.exists(&key).await {
        // lần đầu chưa có worker kịp chạy: sinh tại chỗ cho ảnh nhỏ.
        if !f.content_type.starts_with("image/") {
            return Ok(not_found());
        }
        let bytes = state
            .files
            .get(&files::blob_key(&f.checksum))
            .await
            .map_err(|e| AppError(anyhow::anyhow!(e)))?;
        let thumb = tokio::task::spawn_blocking(move || files::make_thumbnail(&bytes))
            .await
            .map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
        match thumb {
            Some(t) => {
                let _ = state.files.put(&key, t.clone()).await;
                return Ok(thumb_response(&f.checksum, t));
            }
            None => return Ok(not_found()),
        }
    }
    let bytes = state
        .files
        .get(&key)
        .await
        .map_err(|e| AppError(anyhow::anyhow!(e)))?;
    Ok(thumb_response(&f.checksum, bytes))
}

/// Phản hồi PNG của thumbnail kèm ETag + Cache-Control.
fn thumb_response(checksum: &str, bytes: bytes::Bytes) -> Response {
    let mut res = ([(header::CONTENT_TYPE, "image/png")], bytes).into_response();
    crate::cache::apply_etag(
        &mut res,
        &crate::cache::content_etag(checksum),
        "private, max-age=86400",
    );
    res
}

// ---------- thư mục ----------

#[derive(Deserialize)]
pub struct CreateFolderBody {
    pub name: String,
    pub parent_id: Option<Uuid>,
}

pub async fn create_folder(
    State(state): State<AppState>,
    current: Access<crate::authz::FileUpload>,
    Json(body): Json<CreateFolderBody>,
) -> Result<Response, AppError> {
    match files::create_folder(
        &state.pool,
        current.current.user.id,
        body.parent_id,
        &body.name,
    )
    .await
    {
        Ok(f) => {
            audit_file(
                &state,
                current.current.user.id,
                "folder.created",
                &f.name,
                json!({ "folder_id": f.id }),
            )
            .await;
            Ok((StatusCode::CREATED, Json(folder_json(&f))).into_response())
        }
        Err(e) => Ok(bad(e)),
    }
}

pub async fn list_folders(
    State(state): State<AppState>,
    current: CurrentUser,
    Query(q): Query<ListQuery>,
) -> Result<Response, AppError> {
    let folders = if q.trash.unwrap_or(false) {
        files::trashed_folders(&state.pool, current.user.id).await?
    } else {
        files::child_folders(&state.pool, q.folder, current.user.id).await?
    };
    Ok(ok_json(
        json!({ "folders": folders.iter().map(folder_json).collect::<Vec<_>>() }),
    ))
}

#[derive(Deserialize)]
pub struct UpdateFolderBody {
    pub name: Option<String>,
    pub parent_id: Option<Uuid>,
}

pub async fn patch_folder(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    Json(body): Json<UpdateFolderBody>,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_UPLOAD) {
        return Ok(forbidden("không có quyền sửa thư mục"));
    }
    let is_admin = current.can(authz::FILE_MANAGE);
    if let Some(name) = &body.name {
        if let Err(e) = files::rename_folder(&state.pool, current.user.id, id, name, is_admin).await
        {
            return Ok(bad(e));
        }
        audit_file(
            &state,
            current.user.id,
            "folder.renamed",
            name,
            json!({ "folder_id": id }),
        )
        .await;
    }
    if let Some(parent) = body.parent_id {
        if let Err(e) =
            files::move_folder(&state.pool, current.user.id, id, Some(parent), is_admin).await
        {
            return Ok(bad(e));
        }
        audit_file(
            &state,
            current.user.id,
            "folder.moved",
            "",
            json!({ "folder_id": id, "parent_id": parent }),
        )
        .await;
    } else if body.name.is_none() {
        return Ok(bad("cần đổi tên hoặc chỉ định thư mục cha"));
    }
    Ok(ok_json(json!({ "ok": true })))
}

pub async fn copy_folder(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    Json(body): Json<CopyBody>,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_UPLOAD) {
        return Ok(forbidden("không có quyền sao chép"));
    }
    match files::copy_folder(
        &state.pool,
        current.user.id,
        id,
        body.folder,
        current.can(authz::FILE_MANAGE),
        state.config.file_quota_mb,
    )
    .await
    {
        Ok(new_id) => {
            audit_file(
                &state,
                current.user.id,
                "folder.copied",
                "",
                json!({ "folder_id": id, "copy_id": new_id }),
            )
            .await;
            Ok((StatusCode::CREATED, Json(json!({ "id": new_id }))).into_response())
        }
        Err(e) => Ok(bad(e)),
    }
}

pub async fn trash_folder(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_UPLOAD) {
        return Ok(forbidden("không có quyền xoá thư mục"));
    }
    match files::trash_folder(
        &state.pool,
        current.user.id,
        id,
        current.can(authz::FILE_MANAGE),
    )
    .await
    {
        Ok(_) => {
            audit_file(
                &state,
                current.user.id,
                "folder.trashed",
                "",
                json!({ "folder_id": id }),
            )
            .await;
            Ok(ok_json(json!({ "trashed": true })))
        }
        Err(e) => Ok(bad(e)),
    }
}

pub async fn restore_folder(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_UPLOAD) {
        return Ok(forbidden("không có quyền khôi phục"));
    }
    match files::restore_folder(
        &state.pool,
        current.user.id,
        id,
        current.can(authz::FILE_MANAGE),
    )
    .await
    {
        Ok(()) => {
            audit_file(
                &state,
                current.user.id,
                "folder.restored",
                "",
                json!({ "folder_id": id }),
            )
            .await;
            Ok(ok_json(json!({ "restored": true })))
        }
        Err(e) => Ok(bad(e)),
    }
}

pub async fn purge_folder(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_UPLOAD) {
        return Ok(forbidden("không có quyền xoá vĩnh viễn"));
    }
    match files::purge_folder(
        &state.files,
        &state.pool,
        current.user.id,
        id,
        current.can(authz::FILE_MANAGE),
    )
    .await
    {
        Ok(_) => {
            audit_file(
                &state,
                current.user.id,
                "folder.purged",
                "",
                json!({ "folder_id": id }),
            )
            .await;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        Err(e) => Ok(bad(e)),
    }
}

// ---------- chia sẻ ----------

#[derive(Deserialize)]
pub struct ShareBody {
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
    pub password: Option<String>,
    #[serde(default)]
    pub download_only: bool,
}

pub async fn share_file(
    State(state): State<AppState>,
    current: Access<ShareCreate>,
    Path(id): Path<Uuid>,
    Json(body): Json<ShareBody>,
) -> Result<Response, AppError> {
    match files::create_share(
        &state.pool,
        current.current.user.id,
        Some(id),
        None,
        body.expires_at,
        body.password.as_deref(),
        body.download_only,
    )
    .await
    {
        Ok((_, token)) => {
            audit_file(
                &state,
                current.current.user.id,
                "file.shared",
                "",
                json!({ "file_id": id, "via": "api" }),
            )
            .await;
            Ok((
                StatusCode::CREATED,
                Json(json!({ "url": format!("/f/{token}") })),
            )
                .into_response())
        }
        Err(e) => Ok(bad(e)),
    }
}

pub async fn share_folder(
    State(state): State<AppState>,
    current: Access<ShareCreate>,
    Path(id): Path<Uuid>,
    Json(body): Json<ShareBody>,
) -> Result<Response, AppError> {
    match files::create_share(
        &state.pool,
        current.current.user.id,
        None,
        Some(id),
        body.expires_at,
        body.password.as_deref(),
        body.download_only,
    )
    .await
    {
        Ok((_, token)) => {
            audit_file(
                &state,
                current.current.user.id,
                "file.shared",
                "",
                json!({ "folder_id": id, "via": "api" }),
            )
            .await;
            Ok((
                StatusCode::CREATED,
                Json(json!({ "url": format!("/f/{token}") })),
            )
                .into_response())
        }
        Err(e) => Ok(bad(e)),
    }
}

pub async fn list_shares(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Response, AppError> {
    let shares = files::list_shares(&state.pool, current.user.id).await?;
    Ok(ok_json(json!({
        "shares": shares.iter().map(|(s, name)| json!({
            "id": s.id, "target": name, "file_id": s.file_id, "folder_id": s.folder_id,
            "expires_at": s.expires_at, "has_password": s.password_hash.is_some(),
            "download_only": s.download_only, "created_at": s.created_at,
        })).collect::<Vec<_>>(),
    })))
}

pub async fn revoke_share(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !current.can(authz::SHARE_CREATE) {
        return Ok(forbidden("không có quyền thu hồi chia sẻ"));
    }
    match files::revoke_share(
        &state.pool,
        current.user.id,
        id,
        current.can(authz::FILE_MANAGE),
    )
    .await
    {
        Ok(()) => {
            audit_file(
                &state,
                current.user.id,
                "file.unshared",
                "",
                json!({ "share_id": id }),
            )
            .await;
            Ok(ok_json(json!({ "revoked": true })))
        }
        Err(e) => Ok(bad(e)),
    }
}

// ---------- quota (admin) ----------

#[derive(Deserialize)]
pub struct QuotaBody {
    /// null để quay về mặc định hệ thống.
    pub quota_bytes: Option<i64>,
}

pub async fn set_quota(
    State(state): State<AppState>,
    current: Access<ManageMembers>,
    Path(user_id): Path<Uuid>,
    Json(body): Json<QuotaBody>,
) -> Result<Response, AppError> {
    let n = sqlx::query("update users set quota_bytes = $2 where id = $1")
        .bind(user_id)
        .bind(body.quota_bytes)
        .execute(&state.pool)
        .await
        .map_err(|e| AppError(anyhow::anyhow!(e)))?
        .rows_affected();
    if n == 0 {
        return Ok(not_found());
    }
    audit_file(
        &state,
        current.current.user.id,
        "member.quota_set",
        "",
        json!({ "user_id": user_id, "quota_bytes": body.quota_bytes }),
    )
    .await;
    Ok(ok_json(json!({ "ok": true })))
}

// ---------- gắn router ----------

/// Toàn bộ route API của G5, tách riêng để áp giới hạn kích thước body phù hợp.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/files", get(list_files).post(upload_single))
        .route("/api/v1/files/search", get(list_files))
        .route("/api/v1/files/trash", get(trash_list))
        .route(
            "/api/v1/files/{id}",
            get(get_file).patch(patch_file).delete(trash_file),
        )
        .route("/api/v1/files/{id}/copy", post(copy_file))
        .route("/api/v1/files/{id}/restore", post(restore_file))
        .route("/api/v1/files/{id}/purge", delete(purge_file))
        .route("/api/v1/files/{id}/download", get(download_file))
        .route("/api/v1/files/{id}/raw", get(raw_file))
        .route("/api/v1/files/{id}/thumbnail", get(thumbnail))
        .route("/api/v1/files/{id}/versions", get(get_file))
        .route(
            "/api/v1/files/{id}/versions/{version}/restore",
            post(restore_file_version),
        )
        .route("/api/v1/files/{id}/upload", post(upload_version))
        .route("/api/v1/folders", get(list_folders).post(create_folder))
        .route(
            "/api/v1/folders/{id}",
            patch(patch_folder).delete(trash_folder),
        )
        .route("/api/v1/folders/{id}/copy", post(copy_folder))
        .route("/api/v1/folders/{id}/restore", post(restore_folder))
        .route("/api/v1/folders/{id}/purge", delete(purge_folder))
        .route("/api/v1/files/{id}/shares", post(share_file))
        .route("/api/v1/folders/{id}/shares", post(share_folder))
        .route("/api/v1/shares", get(list_shares))
        .route("/api/v1/shares/{id}", delete(revoke_share))
        .route("/api/v1/admin/members/{user_id}/quota", put(set_quota))
        .layer(DefaultBodyLimit::max(MAX_SINGLE_UPLOAD + 1024 * 1024))
        // mảnh upload có giới hạn riêng vừa khít
        .route("/api/v1/files/uploads", post(init_upload))
        .route("/api/v1/files/uploads/{id}", get(upload_status))
        .route("/api/v1/files/uploads/{id}/complete", post(complete_upload))
        .route("/api/v1/files/uploads/{id}/abort", post(abort_upload))
        .route(
            "/api/v1/files/uploads/{id}/chunks/{idx}",
            put(put_upload_chunk).layer(DefaultBodyLimit::max(MAX_CHUNK + 1024)),
        )
}
