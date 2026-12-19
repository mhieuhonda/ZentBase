//! Trang web của G5: kho tệp — cây thư mục, upload, preview, chia sẻ, thùng rác.
//!
//! Theo đúng tầng `files` mà REST API dùng. Trang chia sẻ `/f/{token}` công khai
//! (không cần đăng nhập), có cổng mật khẩu cho link được đặt mật khẩu.

use std::collections::HashMap;

use axum::extract::{Multipart, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;
use uuid::Uuid;

use crate::auth::audit;
use crate::authz::{self, CurrentUser};
use crate::comments;
use crate::error::AppError;
use crate::files::{self, FileRow, FolderRow, ShareRow};
use crate::state::AppState;
use crate::templates::{
    ActivityView, CommentView, FilePreviewTemplate, FilesPageTemplate, HtmlTemplate,
    NotFoundTemplate, SharePublicTemplate, UserView,
};

// ---------- trợ giúp ----------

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

fn not_found_page() -> Response {
    (StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response()
}

/// Loại hiển thị của tệp: ảnh / pdf / văn bản / khác — quyết định cách preview.
fn content_kind(f: &FileRow) -> &'static str {
    let ct = f.content_type.as_str();
    let lower = f.name.to_ascii_lowercase();
    if ct.starts_with("image/") {
        "image"
    } else if ct == "application/pdf" || lower.ends_with(".pdf") {
        "pdf"
    } else if ct.starts_with("text/")
        || ct == "application/json"
        || matches!(
            lower.rsplit('.').next(),
            Some("txt" | "md" | "csv" | "log" | "json" | "xml" | "yaml" | "yml" | "sql")
        )
    {
        "text"
    } else {
        "other"
    }
}

/// G15: tệp .md xem trước dạng Markdown đã render (tên hoặc content-type).
fn is_markdown(f: &FileRow) -> bool {
    let lower = f.name.to_ascii_lowercase();
    lower.ends_with(".md") || lower.ends_with(".markdown") || f.content_type == "text/markdown"
}

use crate::templates::{BreadCrumb, FileItem, FolderItem, ShareItem, VersionItem};

fn file_item(f: &FileRow) -> FileItem {
    FileItem {
        id: f.id.to_string(),
        name: f.name.clone(),
        size: files::human_bytes(f.size),
        kind: content_kind(f),
        updated: f.updated_at.format("%d/%m/%Y %H:%M").to_string(),
        is_trashed: f.deleted_at.is_some(),
    }
}

/// Đường dẫn tổ tiên của một thư mục (đường dẫn điều hướng).
async fn folder_path(
    pool: &sqlx::PgPool,
    folder_id: Option<Uuid>,
) -> Result<Vec<BreadCrumb>, AppError> {
    let mut out = vec![];
    let mut cur = folder_id;
    while let Some(id) = cur {
        let Some(f) = files::folder_of(pool, id).await? else {
            break;
        };
        cur = f.parent_id;
        out.push(BreadCrumb {
            id: f.id.to_string(),
            name: f.name,
        });
    }
    out.reverse();
    Ok(out)
}

/// Toàn bộ thư mục sống của người dùng kèm nhãn "Cha / Con" cho ô chọn di chuyển.
async fn folder_options(
    pool: &sqlx::PgPool,
    owner: Uuid,
) -> Result<Vec<(String, String)>, AppError> {
    let rows: Vec<FolderRow> = sqlx::query_as(
        "select id, parent_id, name, owner_id, deleted_at, deleted_by, created_at, updated_at
         from folders where owner_id = $1 and deleted_at is null order by name",
    )
    .bind(owner)
    .fetch_all(pool)
    .await?;
    let by_id: HashMap<Uuid, &FolderRow> = rows.iter().map(|f| (f.id, f)).collect();
    let label = |mut id: Uuid, out: &mut String| {
        let mut parts = vec![];
        while let Some(f) = by_id.get(&id) {
            parts.push(f.name.clone());
            id = match f.parent_id {
                Some(p) => p,
                None => break,
            };
        }
        parts.reverse();
        out.push_str(&parts.join(" / "));
    };
    let mut out = vec![(String::new(), "— Kho gốc —".to_owned())];
    for f in &rows {
        let mut l = String::new();
        label(f.id, &mut l);
        out.push((f.id.to_string(), l));
    }
    Ok(out)
}

// ---------- trang kho tệp ----------

#[derive(Deserialize, Default)]
pub struct FilesPageQuery {
    pub folder: Option<Uuid>,
    pub trash: Option<String>,
    pub q: Option<String>,
    pub err: Option<String>,
    pub ok: Option<String>,
    /// Số tệp vừa tải lên thành công (kèm `ok=uploaded`).
    pub count: Option<usize>,
    /// Link chia sẻ vừa tạo (hiện đúng một lần).
    pub shared: Option<String>,
}

pub async fn files_page(
    State(state): State<AppState>,
    current: CurrentUser,
    Query(q): Query<FilesPageQuery>,
) -> Result<Response, AppError> {
    render_files_page(&state, &current, &q, None).await
}

async fn render_files_page(
    state: &AppState,
    current: &CurrentUser,
    q: &FilesPageQuery,
    share_link: Option<String>,
) -> Result<Response, AppError> {
    let owner = current.user.id;
    let (folders, file_rows, mode) =
        if let Some(query) = q.q.as_deref().filter(|s| !s.trim().is_empty()) {
            (
                vec![],
                files::search_files(&state.pool, owner, query.trim()).await?,
                "search",
            )
        } else if q.trash.as_deref() == Some("1") {
            (
                files::trashed_folders(&state.pool, owner).await?,
                // V2-18: tệp bị xoá cùng thư mục (thư mục bị xoá cả cây) cũng
                // phải hiện — dùng đúng hàm của API thay vì liệt kê tệp kho gốc.
                files::directly_trashed_files(&state.pool, owner).await?,
                "trash",
            )
        } else {
            (
                files::child_folders(&state.pool, q.folder, owner).await?,
                files::files_in(&state.pool, q.folder, owner, false).await?,
                "browse",
            )
        };
    let breadcrumbs = folder_path(&state.pool, q.folder).await?;
    let usage = files::user_usage(&state.pool, owner).await?;
    let quota = files::effective_quota(&state.pool, owner, state.config.file_quota_mb).await?;
    let file_items: Vec<FileItem> = file_rows.iter().map(file_item).collect();
    let folder_items: Vec<FolderItem> = folders
        .iter()
        .map(|f| FolderItem {
            id: f.id.to_string(),
            name: f.name.clone(),
            updated: f.updated_at.format("%d/%m/%Y").to_string(),
        })
        .collect();
    Ok(HtmlTemplate(FilesPageTemplate {
        user: user_view(current),
        mode: mode.to_owned(),
        folder: q.folder.map(|id| id.to_string()).unwrap_or_default(),
        breadcrumbs,
        folders: folder_items,
        files: file_items,
        folder_options: folder_options(&state.pool, owner).await?,
        usage: files::human_bytes(usage),
        quota: files::human_bytes(quota),
        can_upload: current.can(authz::FILE_UPLOAD),
        error: q.err.clone().unwrap_or_default(),
        ok: q.ok.clone().unwrap_or_default(),
        count: q.count.unwrap_or(1),
        query: q.q.clone().unwrap_or_default(),
        share_link: share_link.or_else(|| q.shared.clone()),
    })
    .into_response())
}

// ---------- upload (form web) ----------

pub async fn upload_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    mut multipart: Multipart,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_UPLOAD) {
        return Ok((StatusCode::FORBIDDEN, "Không có quyền tải tệp lên").into_response());
    }
    let mut folder_id = None;
    // 3.8: cờ folder_id sai định dạng — trả 422 thay vì lọt kho gốc.
    let mut folder_invalid = false;
    // Form cho chọn nhiều tệp: mỗi tệp xử lý độc lập, một tệp lỗi (quá hạn
    // mức, tên không hợp lệ…) không làm các tệp còn lại bị bỏ qua.
    let mut uploaded = 0usize;
    let mut failed = 0usize;
    let mut first_error: Option<(String, String)> = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| AppError(anyhow::anyhow!("{e}")))?
    {
        match field.name().unwrap_or("") {
            "folder_id" => {
                let raw = field
                    .text()
                    .await
                    .map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
                // 3.8: UUID sai định dạng báo 422 — không nuốt `.ok()` để tệp
                // rơi lặng lẽ vào kho gốc, "mất" khỏi thư mục đang đứng.
                match Uuid::parse_str(raw.trim()) {
                    Ok(v) => folder_id = Some(v),
                    Err(_) => folder_invalid = true,
                }
            }
            "file" => {
                let name = field.file_name().unwrap_or("tai-len").to_owned();
                let content_type = field
                    .content_type()
                    .unwrap_or("application/octet-stream")
                    .to_owned();
                let stream = field_stream(field);
                match upload_via_stream(
                    &state,
                    current.user.id,
                    folder_id,
                    &name,
                    &content_type,
                    stream,
                )
                .await
                {
                    Ok(f) => {
                        uploaded += 1;
                        tokio::spawn(files::process_new_file(
                            state.pool.clone(),
                            state.files.clone(),
                            f.id,
                        ));
                        let _ = audit(
                            &state.pool,
                            Some(current.user.id),
                            "file.uploaded",
                            &f.name,
                            serde_json::json!({ "file_id": f.id, "size": f.size, "via": "ui" }),
                            None,
                        )
                        .await;
                        // G8: sự kiện file.uploaded tới webhook của chủ tệp.
                        crate::notify::file_uploaded(
                            &state,
                            current.user.id,
                            f.id,
                            &f.name,
                            f.size,
                        )
                        .await;
                    }
                    Err(e) => {
                        failed += 1;
                        if first_error.is_none() {
                            first_error = Some((name.clone(), e));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    // 3.8: folder_id sai định dạng — không tải gì cả, báo lỗi rõ ràng.
    if folder_invalid {
        return Ok(files_error(
            &state,
            &current,
            None,
            false,
            "thư mục không hợp lệ — tải lại trang và thử lại".to_owned(),
        )
        .await);
    }
    let Some((bad_name, bad_err)) = first_error else {
        if uploaded == 0 {
            let q = FilesPageQuery {
                err: Some("thiếu tệp".into()),
                ..Default::default()
            };
            return render_files_page(&state, &current, &q, None).await;
        }
        // Về đúng thư mục đang đứng; ở gốc không gắn ?folder=<uuid-nil>
        // (trang sẽ lọc theo nil-uuid và danh sách trống).
        let back = match folder_id {
            Some(f) => format!("/app/files?folder={f}&ok=uploaded&count={uploaded}"),
            None => format!("/app/files?ok=uploaded&count={uploaded}"),
        };
        return Ok(Redirect::to(&back).into_response());
    };
    if uploaded == 0 {
        return Ok(files_error(&state, &current, folder_id, false, bad_err).await);
    }
    // Một số tệp đã lên, một số không: báo cả hai, giữ nguyên thư mục đang mở.
    let q = FilesPageQuery {
        folder: folder_id,
        err: Some(format!(
            "{failed} tệp không tải lên được, tệp đầu tiên là “{bad_name}”: {bad_err}"
        )),
        ok: Some("uploaded".into()),
        count: Some(uploaded),
        ..Default::default()
    };
    let mut res = render_files_page(&state, &current, &q, None).await?;
    *res.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    Ok(res)
}

/// Stream từ field multipart (web) — giống tầng API nhưng để tại đây cho gọn.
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

/// Ghi stream thành blob + tệp, trả về FileRow — dùng chung cho upload web.
async fn upload_via_stream<S>(
    state: &AppState,
    user: Uuid,
    folder_id: Option<Uuid>,
    name: &str,
    content_type: &str,
    stream: S,
) -> Result<FileRow, String>
where
    S: futures_util::Stream<Item = Result<bytes::Bytes, std::io::Error>> + Send,
{
    // V2-19: bỏ pre-check hằng cứng 256 MB — nó biến 256 MB cuối quota thành
    // "vùng chết" (không tải nổi cả tệp 1 KB). Kích thước thật chỉ biết sau khi
    // stream xong; check quota lúc đó là đủ (blob tạm bị dọn nếu vượt).
    let tmp_key = format!("blobs-tmp/{}", Uuid::new_v4());
    let (checksum, size) = state.files.write_streamed(&tmp_key, stream).await?;
    if let Err(e) =
        files::check_quota(&state.pool, user, size as i64, state.config.file_quota_mb).await
    {
        let _ = state.files.delete(&tmp_key).await;
        return Err(e);
    }
    files::finalize_blob(&state.files, &tmp_key, &checksum).await?;
    match files::store_content(
        &state.pool,
        user,
        folder_id,
        name,
        &checksum,
        size as i64,
        content_type,
        state.config.file_versions,
    )
    .await?
    {
        files::StoreOutcome::Created(f) => Ok(f),
        files::StoreOutcome::NewVersion(f) => {
            // G15: nội dung tệp vừa bị thay từ ngoài trình soạn thảo —
            // nhật ký CRDT của nó (nếu có) phải reset để không ai ghi đè.
            crate::web_docs::doc_reset(state, f.id, user).await;
            Ok(f)
        }
    }
}

// ---------- thao tác thư mục / tệp từ web ----------

#[derive(Deserialize)]
pub struct FolderForm {
    pub name: String,
    /// Cha của thư mục. Form HTML luôn gửi trường này, kể cả ở gốc
    /// (value="" khi root) — nhận chuỗi rồi parse thủ công, không để
    /// serde_urlencoded văng 422 vì "không phải UUID".
    #[serde(default, deserialize_with = "empty_uuid_as_none")]
    pub parent: Option<Uuid>,
}

/// "" (thư mục gốc) → None; chuỗi sai định dạng cũng → None thay vì 422:
/// người dùng chỉ thấy thông báo tên thư mục, không phải lỗi raw.
fn empty_uuid_as_none<'de, D>(de: D) -> Result<Option<Uuid>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(de)?;
    Ok(raw.and_then(|s| {
        if s.is_empty() {
            None
        } else {
            Uuid::parse_str(&s).ok()
        }
    }))
}

pub async fn create_folder_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    axum::Form(form): axum::Form<FolderForm>,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_UPLOAD) {
        return Ok((StatusCode::FORBIDDEN, "Không có quyền").into_response());
    }
    let parent = form.parent;
    match files::create_folder(&state.pool, current.user.id, parent, &form.name).await {
        Ok(_) => Ok(Redirect::to(&match parent {
            // Ở gốc: về /app/files không tham số — nếu gắn ?folder=<uuid-nil>
            // trang sẽ lọc theo nil-uuid, khác NULL trong DB, và thư mục
            // vừa tạo "biến mất" khỏi danh sách.
            Some(p) => format!("/app/files?folder={p}"),
            None => "/app/files".to_owned(),
        })
        .into_response()),
        Err(e) => {
            let q = FilesPageQuery {
                folder: parent,
                err: Some(e),
                ..Default::default()
            };
            let mut res = render_files_page(&state, &current, &q, None).await?;
            *res.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
            Ok(res)
        }
    }
}

/// Render lại trang kho tệp kèm thông báo lỗi.
async fn files_error(
    state: &AppState,
    current: &CurrentUser,
    folder: Option<Uuid>,
    trash: bool,
    e: String,
) -> Response {
    let q = FilesPageQuery {
        folder,
        err: Some(e),
        trash: trash.then(|| "1".into()),
        ..Default::default()
    };
    let mut res = match render_files_page(state, current, &q, None).await {
        Ok(r) => r,
        Err(_) => return Redirect::to("/app/files").into_response(),
    };
    *res.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    res
}

fn form_uuid(form: &HashMap<String, String>, key: &str) -> Option<Uuid> {
    form.get(key).and_then(|v| Uuid::parse_str(v).ok())
}

/// URL về đúng nơi người dùng đứng trước thao tác. Form HTML luôn gửi
/// back (rỗng khi ở gốc) — nếu ghép thẳng ?folder= sẽ tạo query rỗng,
/// trang hiện tại parse UUID trắng => 400. Ở gốc quay về /app/files.
fn back_target(form: &HashMap<String, String>, trash: bool) -> String {
    // `back` chỉ được là uuid của thư mục hiện tại; giá trị lạ thì quay về gốc.
    let back = form_uuid(form, "back")
        .map(|u| u.to_string())
        .unwrap_or_default();
    if back.is_empty() {
        if trash {
            "/app/files?trash=1".to_owned()
        } else {
            "/app/files".to_owned()
        }
    } else if trash {
        format!("/app/files?trash=1&folder={back}")
    } else {
        format!("/app/files?folder={back}")
    }
}

async fn audit_op(state: &AppState, actor: Uuid, action: &str, detail: serde_json::Value) {
    if let Err(e) = audit(&state.pool, Some(actor), action, "", detail, None).await {
        tracing::warn!(%e, "không ghi được audit");
    }
}

pub async fn rename_file_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_UPLOAD) {
        return Ok((StatusCode::FORBIDDEN, "Không có quyền").into_response());
    }
    let name = form.get("name").cloned().unwrap_or_default();
    match files::rename_file(
        &state.pool,
        current.user.id,
        id,
        &name,
        current.can(authz::FILE_MANAGE),
    )
    .await
    {
        Ok(()) => {
            audit_op(
                &state,
                current.user.id,
                "file.renamed",
                serde_json::json!({ "file_id": id }),
            )
            .await;
            Ok(Redirect::to(&format!("/app/files/{}", id)).into_response())
        }
        Err(e) => Ok(files_error(&state, &current, form_uuid(&form, "back"), false, e).await),
    }
}

pub async fn move_file_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_UPLOAD) {
        return Ok((StatusCode::FORBIDDEN, "Không có quyền").into_response());
    }
    let folder = form_uuid(&form, "folder");
    match files::move_file(
        &state.pool,
        current.user.id,
        id,
        folder,
        current.can(authz::FILE_MANAGE),
    )
    .await
    {
        Ok(()) => {
            audit_op(
                &state,
                current.user.id,
                "file.moved",
                serde_json::json!({ "file_id": id, "folder_id": folder }),
            )
            .await;
            Ok(Redirect::to(&format!("/app/files/{}", id)).into_response())
        }
        Err(e) => Ok(files_error(&state, &current, form_uuid(&form, "back"), false, e).await),
    }
}

pub async fn copy_file_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_UPLOAD) {
        return Ok((StatusCode::FORBIDDEN, "Không có quyền").into_response());
    }
    let folder = form_uuid(&form, "folder");
    match files::copy_file(
        &state.pool,
        current.user.id,
        id,
        folder,
        current.can(authz::FILE_MANAGE),
        state.config.file_quota_mb,
    )
    .await
    {
        Ok(_) => {
            audit_op(
                &state,
                current.user.id,
                "file.copied",
                serde_json::json!({ "file_id": id }),
            )
            .await;
            Ok(Redirect::to(&back_target(&form, false)).into_response())
        }
        Err(e) => Ok(files_error(&state, &current, form_uuid(&form, "back"), false, e).await),
    }
}

pub async fn trash_file_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_UPLOAD) {
        return Ok((StatusCode::FORBIDDEN, "Không có quyền").into_response());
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
            audit_op(
                &state,
                current.user.id,
                "file.trashed",
                serde_json::json!({ "file_id": id }),
            )
            .await;
            Ok(Redirect::to(&back_target(&form, false)).into_response())
        }
        Err(e) => Ok(files_error(&state, &current, form_uuid(&form, "back"), false, e).await),
    }
}

pub async fn restore_file_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_UPLOAD) {
        return Ok((StatusCode::FORBIDDEN, "Không có quyền").into_response());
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
            audit_op(
                &state,
                current.user.id,
                "file.restored",
                serde_json::json!({ "file_id": id }),
            )
            .await;
            Ok(Redirect::to(&back_target(&form, true)).into_response())
        }
        Err(e) => Ok(files_error(&state, &current, None, true, e).await),
    }
}

pub async fn purge_file_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_UPLOAD) {
        return Ok((StatusCode::FORBIDDEN, "Không có quyền").into_response());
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
            audit_op(
                &state,
                current.user.id,
                "file.purged",
                serde_json::json!({ "file_id": id }),
            )
            .await;
            Ok(Redirect::to(&back_target(&form, true)).into_response())
        }
        Err(e) => Ok(files_error(&state, &current, None, true, e).await),
    }
}

pub async fn restore_version_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((id, version)): Path<(Uuid, i32)>,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_UPLOAD) {
        return Ok((StatusCode::FORBIDDEN, "Không có quyền").into_response());
    }
    let _ = form;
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
        Ok(_) => {
            // G15: nội dung nhảy về phiên bản cũ — nhật ký CRDT phải reset.
            crate::web_docs::doc_reset(&state, id, current.user.id).await;
            audit_op(
                &state,
                current.user.id,
                "file.version_restored",
                serde_json::json!({ "file_id": id, "version": version }),
            )
            .await;
            Ok(Redirect::to(&format!("/app/files/{}", id)).into_response())
        }
        Err(e) => Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            HtmlTemplate(crate::templates::MessagePageTemplate {
                user: user_view(&current),
                title: crate::i18n::tr("Không khôi phục được phiên bản"),
                message: e,
                back_url: format!("/app/files/{}", id),
            }),
        )
            .into_response()),
    }
}

pub async fn rename_folder_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_UPLOAD) {
        return Ok((StatusCode::FORBIDDEN, "Không có quyền").into_response());
    }
    let name = form.get("name").cloned().unwrap_or_default();
    match files::rename_folder(
        &state.pool,
        current.user.id,
        id,
        &name,
        current.can(authz::FILE_MANAGE),
    )
    .await
    {
        Ok(()) => {
            audit_op(
                &state,
                current.user.id,
                "folder.renamed",
                serde_json::json!({ "folder_id": id }),
            )
            .await;
            Ok(Redirect::to(&back_target(&form, false)).into_response())
        }
        Err(e) => Ok(files_error(&state, &current, form_uuid(&form, "back"), false, e).await),
    }
}

pub async fn move_folder_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_UPLOAD) {
        return Ok((StatusCode::FORBIDDEN, "Không có quyền").into_response());
    }
    let parent = form_uuid(&form, "folder");
    match files::move_folder(
        &state.pool,
        current.user.id,
        id,
        parent,
        current.can(authz::FILE_MANAGE),
    )
    .await
    {
        Ok(()) => {
            audit_op(
                &state,
                current.user.id,
                "folder.moved",
                serde_json::json!({ "folder_id": id, "parent_id": parent }),
            )
            .await;
            Ok(Redirect::to(&back_target(&form, false)).into_response())
        }
        Err(e) => Ok(files_error(&state, &current, form_uuid(&form, "back"), false, e).await),
    }
}

pub async fn copy_folder_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_UPLOAD) {
        return Ok((StatusCode::FORBIDDEN, "Không có quyền").into_response());
    }
    let parent = form_uuid(&form, "folder");
    match files::copy_folder(
        &state.pool,
        current.user.id,
        id,
        parent,
        current.can(authz::FILE_MANAGE),
        state.config.file_quota_mb,
    )
    .await
    {
        Ok(_) => {
            audit_op(
                &state,
                current.user.id,
                "folder.copied",
                serde_json::json!({ "folder_id": id }),
            )
            .await;
            Ok(Redirect::to(&back_target(&form, false)).into_response())
        }
        Err(e) => Ok(files_error(&state, &current, form_uuid(&form, "back"), false, e).await),
    }
}

pub async fn trash_folder_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_UPLOAD) {
        return Ok((StatusCode::FORBIDDEN, "Không có quyền").into_response());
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
            audit_op(
                &state,
                current.user.id,
                "folder.trashed",
                serde_json::json!({ "folder_id": id }),
            )
            .await;
            Ok(Redirect::to(&back_target(&form, false)).into_response())
        }
        Err(e) => Ok(files_error(&state, &current, form_uuid(&form, "back"), false, e).await),
    }
}

pub async fn restore_folder_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_UPLOAD) {
        return Ok((StatusCode::FORBIDDEN, "Không có quyền").into_response());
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
            audit_op(
                &state,
                current.user.id,
                "folder.restored",
                serde_json::json!({ "folder_id": id }),
            )
            .await;
            Ok(Redirect::to(&back_target(&form, true)).into_response())
        }
        Err(e) => Ok(files_error(&state, &current, None, true, e).await),
    }
}

pub async fn purge_folder_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    if !current.can(authz::FILE_UPLOAD) {
        return Ok((StatusCode::FORBIDDEN, "Không có quyền").into_response());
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
            audit_op(
                &state,
                current.user.id,
                "folder.purged",
                serde_json::json!({ "folder_id": id }),
            )
            .await;
            Ok(Redirect::to(&back_target(&form, true)).into_response())
        }
        Err(e) => Ok(files_error(&state, &current, None, true, e).await),
    }
}

#[derive(Deserialize)]
pub struct ShareForm {
    pub password: Option<String>,
    pub days: Option<String>,
    #[serde(default)]
    pub download_only: Option<String>,
}

pub async fn share_file_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Form(form): axum::Form<ShareForm>,
) -> Result<Response, AppError> {
    if !current.can(authz::SHARE_CREATE) {
        return Ok((StatusCode::FORBIDDEN, "Không có quyền chia sẻ").into_response());
    }
    // V2-84: "7ngày" parse lỗi → None → share vĩnh viễn không báo gì.
    // Giá trị rác bây giờ bị từ chối rõ ràng (chỉ chấp nhận số nguyên).
    let days = form
        .days
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty());
    let days: Option<i64> = match days {
        None => None,
        Some(d) => match d.parse::<i64>() {
            Ok(v) if (1..=3650).contains(&v) => Some(v),
            _ => {
                return Ok(
                    (StatusCode::UNPROCESSABLE_ENTITY, "số ngày không hợp lệ").into_response()
                );
            }
        },
    };
    let expires = files::share_expiry(days);
    let password = form.password.as_deref().filter(|p| !p.is_empty());
    let download_only = form.download_only.as_deref() == Some("1");
    match files::create_share(
        &state.pool,
        current.user.id,
        Some(id),
        None,
        expires,
        password,
        download_only,
    )
    .await
    {
        Ok((_, token)) => {
            audit(
                &state.pool,
                Some(current.user.id),
                "file.shared",
                "",
                serde_json::json!({ "file_id": id, "via": "ui" }),
                None,
            )
            .await?;
            let mut res = Redirect::to(&format!("/app/files/{id}?shared=/f/{token}"));
            let _ = &mut res;
            Ok(res.into_response())
        }
        Err(e) => Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            HtmlTemplate(crate::templates::MessagePageTemplate {
                user: user_view(&current),
                title: crate::i18n::tr("Không tạo được chia sẻ"),
                message: e,
                back_url: format!("/app/files/{id}"),
            }),
        )
            .into_response()),
    }
}

pub async fn revoke_share_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    if !current.can(authz::SHARE_CREATE) {
        return Ok((StatusCode::FORBIDDEN, "Không có quyền").into_response());
    }
    // `back` là input của người dùng: chỉ nhận đường dẫn nội bộ, chặn open redirect.
    let back = crate::security::safe_back(
        form.get("back").map(String::as_str).unwrap_or_default(),
        "/app/files",
    );
    match files::revoke_share(
        &state.pool,
        current.user.id,
        id,
        current.can(authz::FILE_MANAGE),
    )
    .await
    {
        Ok(()) => {
            audit(
                &state.pool,
                Some(current.user.id),
                "file.unshared",
                "",
                serde_json::json!({ "share_id": id }),
                None,
            )
            .await?;
            Ok(Redirect::to(&back).into_response())
        }
        Err(e) => Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            HtmlTemplate(crate::templates::MessagePageTemplate {
                user: user_view(&current),
                title: crate::i18n::tr("Không thu hồi được"),
                message: e,
                back_url: back,
            }),
        )
            .into_response()),
    }
}

// ---------- trang chi tiết / preview ----------

#[derive(Deserialize)]
pub struct PreviewQuery {
    pub shared: Option<String>,
    pub err: Option<String>,
}

pub async fn file_preview_page(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    Query(q): Query<PreviewQuery>,
) -> Result<Response, AppError> {
    let Some(f) = files::file_of(&state.pool, id).await? else {
        return Ok(not_found_page());
    };
    if f.owner_id != current.user.id && !current.can(authz::FILE_MANAGE) {
        return Ok(not_found_page());
    }
    let kind = content_kind(&f);
    // văn bản hiển thị ngay trong trang (giới hạn 256 KB cho nhẹ)
    let text_content = if kind == "text" {
        match state.files.get(&files::blob_key(&f.checksum)).await {
            Ok(bytes) => {
                let s = String::from_utf8_lossy(&bytes);
                Some(s.chars().take(262_144).collect::<String>())
            }
            Err(_) => None,
        }
    } else {
        None
    };
    let versions = files::versions_of(&state.pool, id)
        .await?
        .into_iter()
        .map(|v| VersionItem {
            version: v.version,
            size: files::human_bytes(v.size),
            updated: v.created_at.format("%d/%m/%Y %H:%M").to_string(),
            is_current: v.version == f.current_version,
        })
        .collect();
    let shares = files::list_shares(&state.pool, current.user.id)
        .await?
        .into_iter()
        .filter(|(s, _)| s.file_id == Some(id))
        .map(|(s, name)| ShareItem {
            id: s.id.to_string(),
            name,
            expires: s
                .expires_at
                .map(|e| e.format("%d/%m/%Y").to_string())
                .unwrap_or_else(|| "không hết hạn".into()),
            has_password: s.password_hash.is_some(),
            download_only: s.download_only,
        })
        .collect();
    // G6: bình luận và dòng thời gian của tệp; mở trang coi như đã đọc.
    let target = comments::Target::File { file_id: id };
    let unread = comments::unread_count(&state.pool, current.user.id, target).await?;
    let cmt_rows = comments::list_comments(&state.pool, target).await?;
    let cmts: Vec<CommentView> = cmt_rows
        .into_iter()
        .map(|c| CommentView {
            can_delete: current.can(authz::FILE_MANAGE) || c.author_id == current.user.id,
            id: c.id.to_string(),
            author: c.author,
            time: c.created_at.format("%H:%M %d/%m/%Y").to_string(),
            body: c.body,
        })
        .collect();
    comments::mark_read(&state.pool, current.user.id, target).await?;
    // G15: tệp .md xem dạng Markdown đã render (tắt JS vẫn đọc được);
    // tệp E2EE server không đọc được — trình soạn thảo sẽ mở khoá ở client.
    let e2ee = f.e2ee_space.is_some();
    let md_html = if !e2ee && is_markdown(&f) {
        text_content
            .as_ref()
            .map(|t| crate::markdown::render(t))
            .unwrap_or_default()
    } else {
        String::new()
    };
    let is_doc = crate::web_docs::is_doc_file(&f);
    let timeline: Vec<ActivityView> = crate::activity::file_timeline(&state.pool, id, 30)
        .await?
        .into_iter()
        .map(|a| ActivityView {
            actor: a.actor.clone().unwrap_or_else(|| "—".into()),
            label: crate::activity::activity_label(&a.action).to_owned(),
            summary: activity_summary(&a),
            time: a.created_at.format("%H:%M %d/%m/%Y").to_string(),
        })
        .collect();
    Ok(HtmlTemplate(FilePreviewTemplate {
        user: user_view(&current),
        id: f.id.to_string(),
        name: f.name.clone(),
        size: files::human_bytes(f.size),
        kind,
        content_type: f.content_type.clone(),
        checksum: f.checksum.clone(),
        updated: f.updated_at.format("%d/%m/%Y %H:%M").to_string(),
        is_trashed: f.deleted_at.is_some(),
        text_content,
        versions,
        shares,
        can_upload: current.can(authz::FILE_UPLOAD),
        can_share: current.can(authz::SHARE_CREATE),
        error: q.err.clone().unwrap_or_default(),
        share_link: q.shared.clone(),
        folder_options: folder_options(&state.pool, current.user.id).await?,
        folder: f.folder_id.map(|i| i.to_string()).unwrap_or_default(),
        comments: cmts,
        comment_unread: unread,
        timeline,
        md_html,
        is_doc,
        e2ee,
    })
    .into_response())
}

/// Tóm tắt chi tiết dòng thời gian cho trang tệp: tên tệp hoặc phiên bản.
fn activity_summary(a: &crate::activity::ActivityRow) -> String {
    if let Some(name) = a.detail.get("name").and_then(serde_json::Value::as_str) {
        return name.to_owned();
    }
    if let Some(v) = a.detail.get("version").and_then(serde_json::Value::as_i64) {
        return format!("phiên bản {v}");
    }
    String::new()
}

/// Gửi bình luận cho một tệp từ trang preview (G6).
pub async fn file_comment_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    let Some(f) = files::file_of(&state.pool, id).await? else {
        return Ok(not_found_page());
    };
    if f.owner_id != current.user.id && !current.can(authz::FILE_MANAGE) {
        return Ok(not_found_page());
    }
    let target = comments::Target::File { file_id: id };
    let body = form.get("body").cloned().unwrap_or_default();
    match comments::create_comment(&state.pool, current.user.id, target, &body).await {
        Ok(_) => {
            comments::mark_read(&state.pool, current.user.id, target).await?;
            audit(
                &state.pool,
                Some(current.user.id),
                "comment.created",
                "",
                serde_json::json!({ "file_id": id }),
                None,
            )
            .await?;
        }
        Err(e) => {
            return Ok(Redirect::to(&format!(
                "/app/files/{id}?err={}",
                files::url_encode(&format!("{:#}", e.0))
            ))
            .into_response())
        }
    }
    Ok(Redirect::to(&format!("/app/files/{id}")).into_response())
}

// ---------- trang chia sẻ công khai /f/{token} ----------

#[derive(Deserialize)]
pub struct ShareQuery {
    pub folder: Option<Uuid>,
    pub err: Option<String>,
}

/// Cookie truy cập chia sẻ (cấp sau khi nhập đúng mật khẩu).
/// Cookie key chia sẻ tệp: Secure theo cấu hình cookie của hệ thống (V2-30),
/// Max-Age không vượt vòng đời còn lại của share.
fn share_cookie(
    share_id: Uuid,
    key: &str,
    expires_at: Option<chrono::DateTime<chrono::Utc>>,
) -> String {
    let secure = if std::env::var("ZB_SECURE_COOKIES")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
    {
        "; Secure"
    } else {
        ""
    };
    // Hạn cookie = min(24h, phần đời còn lại của share); share hết hạn thì
    // cookie cũng chết theo thay vì sống thêm 24 giờ vô nghĩa.
    let max_age = match expires_at {
        Some(exp) => {
            let remain = (exp - chrono::Utc::now()).num_seconds().clamp(0, 86400);
            remain
        }
        None => 86400,
    };
    format!("zb_fs_{share_id}={key}; Path=/f/; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}")
}

fn cookie_key(headers: &HeaderMap, share_id: Uuid) -> Option<String> {
    let raw = headers.get(axum::http::header::COOKIE)?.to_str().ok()?;
    raw.split(';').find_map(|pair| {
        let mut parts = pair.trim().splitn(2, '=');
        let name = parts.next()?;
        if name == format!("zb_fs_{share_id}") {
            parts.next().map(str::to_owned)
        } else {
            None
        }
    })
}

pub async fn share_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(token): Path<String>,
    Query(q): Query<ShareQuery>,
) -> Result<Response, AppError> {
    let Some(share) = files::resolve_share(&state.pool, &token).await else {
        return Ok(not_found_page());
    };
    // cổng mật khẩu: đã có cookie hợp lệ thì xem thẳng, chưa thì hiện form
    if share.password_hash.is_some() {
        let granted = cookie_key(&headers, share.id)
            .map(|key| files::share_access_ok(&share, &key))
            .unwrap_or(false);
        if !granted {
            return Ok(HtmlTemplate(SharePublicTemplate {
                token: token.clone(),
                mode: "password".into(),
                error: q.err.clone().unwrap_or_default(),
                v: empty_share_ctx(),
            })
            .into_response());
        }
    }
    render_share_content(&state, &share, &token, &q).await
}

fn empty_share_ctx() -> crate::templates::SharePublicCtx {
    crate::templates::SharePublicCtx {
        title: String::new(),
        name: String::new(),
        size: String::new(),
        kind: "other",
        text_content: None,
        download_url: String::new(),
        is_file: false,
        breadcrumbs: vec![],
        folders: vec![],
        files: vec![],
        expires: String::new(),
        download_only: false,
        has_password: false,
    }
}

async fn render_share_content(
    state: &AppState,
    share: &ShareRow,
    token: &str,
    q: &ShareQuery,
) -> Result<Response, AppError> {
    let expires = share
        .expires_at
        .map(|e| e.format("%d/%m/%Y").to_string())
        .unwrap_or_else(|| "không hết hạn".into());
    let base_ctx = crate::templates::SharePublicCtx {
        title: String::new(),
        name: String::new(),
        size: String::new(),
        kind: "other",
        text_content: None,
        download_url: format!("/f/{token}/download"),
        is_file: share.file_id.is_some(),
        breadcrumbs: vec![],
        folders: vec![],
        files: vec![],
        expires,
        download_only: share.download_only,
        has_password: share.password_hash.is_some(),
    };
    if let Some(file_id) = share.file_id {
        let Some(f) = files::file_of(&state.pool, file_id).await? else {
            return Ok(not_found_page());
        };
        if f.deleted_at.is_some() {
            return Ok(not_found_page());
        }
        let kind = content_kind(&f);
        let text_content = if kind == "text" && !share.download_only {
            match state.files.get(&files::blob_key(&f.checksum)).await {
                Ok(bytes) => {
                    let s = String::from_utf8_lossy(&bytes);
                    Some(s.chars().take(262_144).collect::<String>())
                }
                Err(_) => None,
            }
        } else {
            None
        };
        let ctx = crate::templates::SharePublicCtx {
            title: f.name.clone(),
            name: f.name.clone(),
            size: files::human_bytes(f.size),
            kind,
            text_content,
            ..base_ctx
        };
        return Ok(HtmlTemplate(SharePublicTemplate {
            token: token.to_owned(),
            mode: "content".into(),
            error: q.err.clone().unwrap_or_default(),
            v: ctx,
        })
        .into_response());
    }
    // chia sẻ thư mục: liệt kê con trong phạm vi chia sẻ
    let root = share.folder_id.unwrap();
    let current = match q.folder {
        Some(f) if files::folder_in_share(&state.pool, share, Some(f)).await? => f,
        _ => root,
    };
    let folder = files::folder_of(&state.pool, current)
        .await?
        .ok_or_else(|| AppError(anyhow::anyhow!("thư mục không tồn tại")))?;
    // breadcrumb trong phạm vi chia sẻ: đi ngược từ thư mục hiện tại về gốc chia sẻ
    let mut breadcrumbs: Vec<BreadCrumb> = vec![];
    {
        let mut cur = Some(current);
        while let Some(id) = cur {
            let Some(f) = files::folder_of(&state.pool, id).await? else {
                break;
            };
            breadcrumbs.push(BreadCrumb {
                id: f.id.to_string(),
                name: f.name.clone(),
            });
            if id == root {
                break;
            }
            cur = f.parent_id;
        }
        breadcrumbs.reverse();
    }
    let folders: Vec<FolderItem> =
        files::child_folders(&state.pool, Some(current), folder.owner_id)
            .await?
            .iter()
            .map(|f| FolderItem {
                id: f.id.to_string(),
                name: f.name.clone(),
                updated: String::new(),
            })
            .collect();
    let file_rows = files::files_in(&state.pool, Some(current), folder.owner_id, false).await?;
    let files_list: Vec<FileItem> = file_rows.iter().map(file_item).collect();
    let ctx = crate::templates::SharePublicCtx {
        title: folder.name.clone(),
        name: folder.name.clone(),
        breadcrumbs,
        folders,
        files: files_list,
        ..base_ctx
    };
    Ok(HtmlTemplate(SharePublicTemplate {
        token: token.to_owned(),
        mode: "content".into(),
        error: q.err.clone().unwrap_or_default(),
        v: ctx,
    })
    .into_response())
}

/// POST mật khẩu: đúng thì cấp cookie truy cập rồi về trang chia sẻ.
pub async fn share_password_submit(
    State(state): State<AppState>,
    Path(token): Path<String>,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    let Some(share) = files::resolve_share(&state.pool, &token).await else {
        return Ok(not_found_page());
    };
    let Some(hash) = share.password_hash.clone() else {
        return Ok(Redirect::to(&format!("/f/{token}")).into_response());
    };
    let password = form.get("password").cloned().unwrap_or_default();
    if !crate::auth::verify_password(&password, &hash) {
        return Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            HtmlTemplate(SharePublicTemplate {
                token: token.clone(),
                mode: "password".into(),
                error: crate::i18n::tr("Mật khẩu không đúng."),
                v: empty_share_ctx(),
            }),
        )
            .into_response());
    }
    let key = files::grant_share_access(&state.pool, &share)
        .await
        .map_err(|e| AppError(anyhow::anyhow!(e)))?;
    let mut res = Redirect::to(&format!("/f/{token}")).into_response();
    if let Ok(hv) = HeaderValue::from_str(&share_cookie(share.id, &key, share.expires_at)) {
        res.headers_mut().append(header::SET_COOKIE, hv);
    }
    Ok(res)
}

/// Tải xuống qua link chia sẻ: tệp chia sẻ trực tiếp hoặc tệp trong thư mục chia sẻ.
pub async fn share_download(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(token): Path<String>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Result<Response, AppError> {
    let Some(share) = files::resolve_share(&state.pool, &token).await else {
        return Ok(not_found_page());
    };
    // cổng mật khẩu: phải có cookie đã cấp
    if share.password_hash.is_some() {
        let ok = cookie_key(&headers, share.id)
            .map(|key| files::share_access_ok(&share, &key))
            .unwrap_or(false);
        if !ok {
            return Ok(Redirect::to(&format!("/f/{token}")).into_response());
        }
    }
    // tệp đích: chia sẻ trực tiếp hoặc tệp trong cây thư mục được chia sẻ
    let f = if let Some(fid) = share.file_id {
        files::file_of(&state.pool, fid).await?
    } else if let Some(raw) = q.get("file").and_then(|v| Uuid::parse_str(v).ok()) {
        let Some(f) = files::file_of(&state.pool, raw).await? else {
            return Ok(not_found_page());
        };
        let in_share = match f.folder_id {
            Some(_) => {
                // tệp phải nằm trong cây thư mục chia sẻ
                let Some(root) = share.folder_id else {
                    return Ok(not_found_page());
                };
                let mut cur = f.folder_id;
                let mut found = false;
                while let Some(id) = cur {
                    if id == root {
                        found = true;
                        break;
                    }
                    cur = files::folder_of(&state.pool, id)
                        .await?
                        .and_then(|x| x.parent_id);
                }
                found
            }
            None => false,
        };
        if !in_share {
            return Ok(not_found_page());
        }
        Some(f)
    } else {
        None
    };
    let Some(f) = f else {
        return Ok(not_found_page());
    };
    if f.deleted_at.is_some() {
        return Ok(not_found_page());
    }
    let stream = state
        .files
        .get_stream(&files::blob_key(&f.checksum))
        .await
        .map_err(|e| AppError(anyhow::anyhow!(e)))?;
    let mut res = axum::response::Response::new(axum::body::Body::from_stream(stream));
    let h = res.headers_mut();
    // Content-Type lưu khi upload là lời khai của client — không thể tin cho
    // share công khai (HTML/SVG trên origin server là XSS). Inline chỉ dành
    // cho nhóm loại an toàn; còn lại ép attachment + octet-stream.
    let ct = f.content_type.trim().to_ascii_lowercase();
    let safe_inline = ct.starts_with("image/") && !matches!(ct.as_str(), "image/svg+xml")
        || ct == "application/pdf"
        || ct.starts_with("video/")
        || ct.starts_with("audio/")
        || ct.starts_with("text/plain")
        || ct == "application/json"
        || ct == "text/csv"
        || ct.starts_with("font/");
    let effective_ct = if safe_inline {
        f.content_type.trim()
    } else {
        "application/octet-stream"
    };
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(effective_ct)
            .unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    // Thêm hàng rào XSS: ngay cả nhóm an toàn cũng không được sniff sang HTML.
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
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
    // Inline chỉ khi client chủ động yêu cầu, share cho phép, và loại tệp an toàn.
    let force_download = share.download_only
        || !safe_inline
        || q.get("disposition").map(|d| d != "inline").unwrap_or(true);
    let disposition = if force_download {
        "attachment"
    } else {
        "inline"
    };
    if let Ok(hv) = HeaderValue::from_str(&format!(
        "{disposition}; filename=\"{encoded}\"; filename*=UTF-8''{}",
        files::url_encode(&f.name)
    )) {
        h.insert(header::CONTENT_DISPOSITION, hv);
    }
    Ok(res)
}
