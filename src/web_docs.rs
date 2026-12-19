//! G15 — soạn thảo Markdown cộng tác: trang soạn hai ô, nhật ký thao tác
//! CRDT trong `doc_ops`, presence con trỏ qua hub G7, tự lưu 2 giây thành
//! phiên bản G5.
//!
//! Vai trò của server trong mô hình CRDT:
//! - **Tệp thường**: server là một replica Rust thật (`crdt.rs`) — xác thực
//!   mọi thao tác trước khi vào nhật ký (op hỏng không có cơ hội phá mọi
//!   client), tự gieo hạt khi lần đầu mở tệp có sẵn nội dung (mọi client
//!   dùng chung một id-đất), và nén nhật ký thành ảnh chụp khi thao tác dồn
//!   lên — người vào trễ chỉ đọc ảnh chụp mới nhất trở đi.
//! - **Tệp E2EE (G13)**: server không đọc được payload, chỉ lưu và phát
//!   lại ciphertext nguyên văn. Client đã mở khoá tự gieo hạt và tự đẩy
//!   ảnh chụp; lần đẩy được kiểm tra "không có dòng mới hơn mốc mình đã
//!   đọc" dưới khoá tư vấn của file nên hai hạt không bao giờ đè nhau.
//!
//! Quyền theo đúng mô hình G5: xem = chủ tệp hoặc `file.manage`; soạn =
//! thêm `file.upload`. Nội dung đổi ngoài trình soạn thảo (upload đè, khôi
//! phục phiên bản) gọi `doc_reset` để dọn nhật ký và báo mọi client đang
//! mở tải lại hạt — không ai giữ mã trạng thái cũ ghi đè lên nội dung mới.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;
use serde_json::json;
use sha2::Digest;
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::authz::{self, CurrentUser};
use crate::crdt::{self, Rga};
use crate::error::AppError;
use crate::files::{self, FileRow};
use crate::state::AppState;
use crate::templates::{EditDocTemplate, HtmlTemplate, NotFoundTemplate};

/// Giới hạn bảo vệ: tệp soạn được, mỗi payload, số payload một lần gửi, và
/// số thao tác dồn lên kể từ ảnh chụp gần nhất thì server nén lại.
const DOC_MAX_BYTES: usize = 2 * 1024 * 1024;
const MAX_PAYLOAD: usize = 2 * 1024 * 1024;
const MAX_BATCH: usize = 100;
/// V2-70: trần riêng cho `enc` của op E2EE — đủ lớn cho khối văn bản CRDT
/// (một vài KB plaintext sau khi mã hoá) nhưng chặn lấp nhật ký 2 MB/op.
const E2EE_ENC_MAX: usize = 256 * 1024;
const COMPACT_AFTER: i64 = 500;

/// Site của server khi gieo hạt tệp thường: 1 (client sinh site 48-bit
/// ngẫu nhiên — trùng 1 xác suất 2⁻⁴⁸, bỏ qua).
const SERVER_SITE: u64 = 1;

/// Site của MỖI NGƯỜI cho một tệp — trước đây client tự sinh và tự khai,
/// kẻ ác ý POST op với id `<site_người_khác>:counter_lớn` nuốt chữ của người
/// thật (Dup) hoặc làm cả batch Malformed (audit V2-3). Giờ server tính
/// deterministic từ (user, file) bằng SHA-256 rồi cắt 48 bit — người thật
/// luôn cùng site, người khác không thể mạo danh.
fn site_of_user(user: Uuid, file_id: Uuid) -> u64 {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(user.as_bytes());
    h.update(file_id.as_bytes());
    let d = h.finalize();
    // 48 bit từ 6 byte đầu (dịch phải 16 bit); cấm 0 và trùng SERVER_SITE (1).
    let site = u64::from_be_bytes([d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]]) >> 16;
    if site == 0 || site == SERVER_SITE {
        return 0xabcdef;
    }
    site
}

/// Trích site từ id dạng dây "site:counter".
fn site_of_wire(id: &str) -> Option<u64> {
    let (site, _) = id.split_once(':')?;
    u64::from_str_radix(site, 16).ok()
}

// ---------- truy cập ----------

/// Tệp người dùng được mở: chủ tệp hoặc quyền `file.manage`. None = 404
/// (không tiết lộ tệp của người khác tồn tại).
async fn doc_access(
    state: &AppState,
    current: &CurrentUser,
    file_id: Uuid,
) -> Result<Option<FileRow>, AppError> {
    let Some(f) = files::file_of(&state.pool, file_id).await? else {
        return Ok(None);
    };
    if f.owner_id != current.user.id && !current.can(authz::FILE_MANAGE) {
        return Ok(None);
    }
    Ok(Some(f))
}

/// Được soạn: chủ tệp (hoặc `file.manage`) + `file.upload`, tệp còn sống.
fn can_edit(f: &FileRow, current: &CurrentUser) -> bool {
    f.deleted_at.is_none() && current.can(authz::FILE_UPLOAD)
}

/// Tệp .md (hoặc E2EE dạng text — tên đã mã hoá nên dựa vào content-type)
/// mở được bằng trình soạn thảo.
pub fn is_doc_file(f: &FileRow) -> bool {
    let lower = f.name.to_ascii_lowercase();
    let md =
        lower.ends_with(".md") || lower.ends_with(".markdown") || f.content_type == "text/markdown";
    // Tệp chữ thuần (.txt) cũng soạn được: nội dung UTF-8 lossy + xem trước.
    let txt = lower.ends_with(".txt") || f.content_type == "text/plain";
    let e2ee_text = f.e2ee_space.is_some()
        && (f.content_type.starts_with("text/") || f.content_type == "application/json");
    md || txt || e2ee_text
}

// ---------- replica server của tệp thường ----------

/// Trạng thái tệp thường server đang theo dõi: cây RGA cùng mốc dòng nhật
/// ký đã áp và đã nén. Chỉ tồn tại trong tiến trình; mất là dựng lại từ
/// ảnh chụp + thao tác trong DB, không mất mát gì.
#[derive(Clone)]
struct DocState {
    rga: Rga,
    /// id dòng nhật ký mới nhất đã áp vào cây.
    last_row: i64,
    /// id dòng ảnh chụp mới nhất đã áp (0 nếu chưa có).
    snap_row: i64,
    /// số dòng thao tác kể từ ảnh chụp đó — vượt `COMPACT_AFTER` thì nén.
    since_snap: i64,
}

/// Cache replica theo tệp. Khoá tokio vì bên trong có truy vấn DB (không
/// giữ được std::sync::Mutex xuyên qua await). 3.7: khoá DÀI (xuyên DB)
/// nay là khoá riêng TỪNG TỆP — một tệp lớn đang dựng replica/xuyên
/// compaction không còn serialize mọi thao tác CRDT của mọi tệp khác.
#[derive(Default)]
pub struct DocCache {
    inner: Mutex<HashMap<Uuid, std::sync::Arc<Mutex<DocState>>>>,
}

impl DocCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Lấy replica (dựng nếu chưa có) — trả handle khoá per-tệp.
    /// Map lock chỉ giữ ngắn khi entry đã có; lần build đầu (hiếm) vẫn
    /// xuyên DB dưới map lock để hai client cùng mở không dựng đua nhau.
    async fn get_or_build(
        &self,
        state: &AppState,
        f: &FileRow,
    ) -> Result<std::sync::Arc<Mutex<DocState>>, AppError> {
        let mut guard = self.inner.lock().await;
        if let Some(s) = guard.get(&f.id) {
            return Ok(s.clone());
        }
        let st = build_state(state, f).await?;
        let entry = std::sync::Arc::new(Mutex::new(st));
        guard.insert(f.id, entry.clone());
        Ok(entry)
    }

    /// Bỏ replica (nội dung đổi ngoài trình soạn thảo hoặc thao tác lỗi).
    async fn remove(&self, file_id: Uuid) {
        self.inner.lock().await.remove(&file_id);
    }
}

/// Dựng replica từ nhật ký: ảnh chụp mới nhất + các thao tác sau nó. Nhật
/// ký rỗng và tệp có nội dung → server gieo hạt từ chính blob tệp (một run
/// dài từ site SERVER_SITE) rồi ghi ảnh chụp — mọi client mở cùng lúc dùng
/// chung một hạt, không chạy đua ai gieo trước. Tệp rỗng thì không cần
/// hạt: mọi người đều chèn sau gốc.
async fn build_state(state: &AppState, f: &FileRow) -> Result<DocState, AppError> {
    let snap: Option<(i64, String)> = sqlx::query_as(
        "select id, payload from doc_ops where file_id = $1 and kind = 'snap'
         order by id desc limit 1",
    )
    .bind(f.id)
    .fetch_optional(&state.pool)
    .await?;
    let (mut rga, snap_row) = match &snap {
        Some((id, payload)) => (
            Rga::from_snapshot_json(payload)
                .map_err(|_| AppError(anyhow::anyhow!("ảnh chụp hỏng cho tệp {}", f.id)))?,
            *id,
        ),
        None => (Rga::new(), 0),
    };
    let mut since_snap = 0i64;
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "select id, payload from doc_ops where file_id = $1 and kind = 'op' and id > $2
         order by id",
    )
    .bind(f.id)
    .bind(snap_row)
    .fetch_all(&state.pool)
    .await?;
    let mut last_row = snap_row;
    for (id, payload) in rows {
        // Dòng hỏng không bao giờ vào được nhật ký (chặn lúc nhận); nếu vẫn
        // gặp — do bản cũ — bỏ qua, client tự replay phần của mình.
        let _ = rga.apply_payload(&payload);
        last_row = id;
        since_snap += 1;
    }
    // Nhật ký rỗng: gieo hạt từ nội dung tệp hiện tại.
    if last_row == 0 {
        if f.size as usize > DOC_MAX_BYTES {
            return Err(AppError(anyhow::anyhow!("tệp quá lớn để soạn thảo")));
        }
        let bytes = state
            .files
            .get(&files::blob_key(&f.checksum))
            .await
            .map_err(|e| AppError(anyhow::anyhow!(e)))?;
        let text = String::from_utf8_lossy(&bytes);
        if !text.is_empty() {
            rga.apply_ins(crdt::ROOT, crdt::OpId::new(SERVER_SITE, 1), &text)
                .map_err(|e| AppError(anyhow::anyhow!("gieo hạt: {e:?}")))?;
            let snap_payload = rga.snapshot_json();
            let id: i64 = sqlx::query_scalar(
                "insert into doc_ops (file_id, kind, payload, created_by)
                 values ($1, 'snap', $2, $3) returning id",
            )
            .bind(f.id)
            .bind(&snap_payload)
            .bind(f.owner_id)
            .fetch_one(&state.pool)
            .await?;
            return Ok(DocState {
                rga,
                last_row: id,
                snap_row: id,
                since_snap: 0,
            });
        }
        return Ok(DocState {
            rga,
            last_row: 0,
            snap_row: 0,
            since_snap: 0,
        });
    }
    Ok(DocState {
        rga,
        last_row,
        snap_row,
        since_snap,
    })
}

// ---------- reset khi nội dung đổi ngoài trình soạn thảo ----------

/// Dọn nhật ký + bỏ replica + báo mọi client đang mở tải lại hạt. Gọi từ
/// các đường đổi nội dung tệp ngoài trình soạn thảo: upload đè (web + API),
/// khôi phục phiên bản. Tệp chưa từng mở soạn thảo → no-op nhanh.
pub async fn doc_reset(state: &AppState, file_id: Uuid, actor_id: Uuid) {
    let has_rows: bool =
        sqlx::query_scalar("select exists(select 1 from doc_ops where file_id = $1)")
            .bind(file_id)
            .fetch_one(&state.pool)
            .await
            .unwrap_or(false);
    if has_rows {
        // Cùng khoá tư vấn với đẩy ảnh chụp của E2EE: dọn sạch và đẩy ảnh
        // chụp không đan xen nhau.
        if let Err(e) = clear_doc_ops(state, file_id).await {
            tracing::warn!(%e, "dọn doc_ops khi reset lỗi");
        }
    }
    state.docs.remove(file_id).await;
    // Tên người đổi chỉ cần khi thật sự có ai đó đang nghe / đã từng soạn.
    let actor: String = sqlx::query_scalar("select username from users where id = $1")
        .bind(actor_id)
        .fetch_optional(&state.pool)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    state.hub.publish_doc(
        file_id,
        json!({
            "event": "doc.reset",
            "file_id": file_id,
            "actor_id": actor_id,
            "actor": actor,
            "at": chrono::Utc::now().to_rfc3339(),
        }),
    );
}

/// Xoá toàn bộ dòng nhật ký của một tệp dưới khoá tư vấn.
async fn clear_doc_ops(state: &AppState, file_id: Uuid) -> Result<(), sqlx::Error> {
    let mut tx = state.pool.begin().await?;
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1::text, 15015))")
        .bind(file_id.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query("delete from doc_ops where file_id = $1")
        .bind(file_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

// ---------- JSON phản hồi ----------

fn ok_json(v: serde_json::Value) -> Response {
    ([(header::CONTENT_TYPE, "application/json")], v.to_string()).into_response()
}

fn err_json(status: StatusCode, msg: &str) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        json!({ "error": msg }).to_string(),
    )
        .into_response()
}

// ---------- trang soạn thảo ----------

fn user_view(current: &CurrentUser) -> crate::templates::UserView {
    let u = &current.user;
    crate::templates::UserView {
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

#[derive(Deserialize)]
pub struct EditQuery {
    pub err: Option<String>,
}

/// Trang soạn thảo hai ô: trái ô gõ (CRDT), phải ô xem (Markdown render
/// server sẵn). Tệp E2EE không nhúng nội dung — client mở khoá rồi tự tải
/// và giải mã; JS tắt thì tệp vẫn đọc được ở trang xem trước tệp.
pub async fn edit_page(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    Query(q): Query<EditQuery>,
) -> Result<Response, AppError> {
    let Some(f) = doc_access(&state, &current, id).await? else {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    };
    if !is_doc_file(&f) {
        return Ok(Redirect::to(&format!("/app/files/{id}")).into_response());
    }
    let too_large = f.size as usize > DOC_MAX_BYTES;
    let e2ee = f.e2ee_space.is_some();
    // Tệp thường: nhúng sẵn nội dung + bản xem render — trang mở là đã đọc
    // được nội dung đúng.
    let (initial, md_html) = if e2ee || too_large || f.deleted_at.is_some() {
        (String::new(), String::new())
    } else {
        match state.files.get(&files::blob_key(&f.checksum)).await {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes).into_owned();
                let html = crate::markdown::render(&text);
                (text, html)
            }
            Err(_) => (String::new(), String::new()),
        }
    };
    let can_edit = !too_large && can_edit(&f, &current);
    Ok(HtmlTemplate(EditDocTemplate {
        user: user_view(&current),
        id: f.id.to_string(),
        name: f.name.clone(),
        e2ee,
        space_id: f.e2ee_space.map(|s| s.to_string()).unwrap_or_default(),
        can_edit,
        too_large,
        is_trashed: f.deleted_at.is_some(),
        updated: f.updated_at.format("%d/%m/%Y %H:%M").to_string(),
        version: f.current_version,
        initial,
        md_html,
        err: q.err.unwrap_or_default(),
    })
    .into_response())
}

// ---------- nhật ký thao tác ----------

#[derive(Deserialize)]
pub struct OpsQuery {
    /// id dòng cuối mình đã có; -1 / bỏ trống = mới mở.
    pub after: Option<i64>,
}

/// Một dòng nhật ký trả về: id (mốc hội tụ), kind, payload nguyên văn.
fn row_json(id: i64, kind: &str, payload: &str) -> serde_json::Value {
    json!({ "id": id, "kind": kind, "p": payload })
}

/// Đọc dòng nhật ký để bắt kịp: ảnh chụp mới nhất (nếu `after` cũ hơn nó)
/// cộng các thao tác sau đó. Tệp thường lần đầu (nhật ký rỗng) được server
/// gieo hạt ngay trong lúc dựng replica — client nhận về một ảnh chụp
/// thay vì tự gieo.
async fn read_rows(
    state: &AppState,
    file_id: Uuid,
    after: i64,
) -> Result<Vec<serde_json::Value>, AppError> {
    let mut out = vec![];
    let mut from = after;
    if after < 0 {
        from = 0;
    }
    let snap: Option<(i64, String)> = sqlx::query_as(
        "select id, payload from doc_ops where file_id = $1 and kind = 'snap'
         order by id desc limit 1",
    )
    .bind(file_id)
    .fetch_optional(&state.pool)
    .await?;
    if let Some((sid, payload)) = snap {
        if from < sid {
            out.push(row_json(sid, "snap", &payload));
            from = sid;
        }
    }
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "select id, payload from doc_ops where file_id = $1 and kind = 'op' and id > $2
         order by id",
    )
    .bind(file_id)
    .bind(from)
    .fetch_all(&state.pool)
    .await?;
    for (rid, payload) in rows {
        out.push(row_json(rid, "op", &payload));
    }
    Ok(out)
}

/// Đọc dòng nhật ký để bắt kịp (người mới mở hoặc vừa gắn lại sau khi đứt
/// mạng). Tệp thường lần đầu (nhật ký rỗng) được server gieo hạt ngay trong
/// lúc dựng replica — client nhận về một ảnh chụp thay vì tự gieo.
pub async fn ops_index(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    Query(q): Query<OpsQuery>,
) -> Result<Response, AppError> {
    let Some(f) = doc_access(&state, &current, id).await? else {
        return Ok(err_json(StatusCode::NOT_FOUND, "không tìm thấy"));
    };
    let after = q.after.unwrap_or(-1);
    if f.e2ee_space.is_none() {
        // Dựng replica (gieo hạt nếu lần đầu) để mọi client dùng chung một
        // id-đất và để server sẵn sàng xác thực thao tác.
        state.docs.get_or_build(&state, &f).await?;
    }
    let rows = read_rows(&state, f.id, after).await?;
    // Site server gán cho (người dùng, tệp) — client dùng site này để gõ,
    // không còn tự sinh 48-bit (chống mạo danh site, audit V2-3).
    let site = site_of_user(current.user.id, f.id);
    Ok(ok_json(json!({
        "rows": rows,
        "replayed": rows.len(),
        "site": format!("{site:x}"),
    })))
}

#[derive(Deserialize)]
pub struct OpsBody {
    pub ops: Vec<String>,
}

/// Nhận một mẻ thao tác: tệp thường áp vào replica (xác thực + nén khi
/// dồn), tệp E2EE chỉ kiểm tra hình dạng ciphertext rồi lưu nguyên văn.
/// Phát SSE `doc.ops` kèm id dòng để mọi client dời mốc hội tụ. Phản hồi
/// trả id dòng cuối để chính người gửi dời mốc không đợi echo của mình.
pub async fn ops_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Json(body): axum::Json<OpsBody>,
) -> Result<Response, AppError> {
    let Some(f) = doc_access(&state, &current, id).await? else {
        return Ok(err_json(StatusCode::NOT_FOUND, "không tìm thấy"));
    };
    if !can_edit(&f, &current) {
        return Ok(err_json(
            StatusCode::FORBIDDEN,
            "không có quyền soạn tệp này",
        ));
    }
    if body.ops.is_empty() || body.ops.len() > MAX_BATCH {
        return Ok(err_json(
            StatusCode::UNPROCESSABLE_ENTITY,
            "mẻ thao tác rỗng hoặc quá lớn",
        ));
    }
    for p in &body.ops {
        if p.len() > MAX_PAYLOAD {
            return Ok(err_json(
                StatusCode::UNPROCESSABLE_ENTITY,
                "thao tác quá lớn",
            ));
        }
    }
    if f.e2ee_space.is_some() {
        // Chỉ kiểm hình dạng {enc, iv}; không giải gì.
        for p in &body.ops {
            if !is_ciphertext_shape(p) {
                return Ok(err_json(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "payload E2EE sai hình dạng",
                ));
            }
        }
        // Cùng khoá tư vấn với đẩy ảnh chụp: một op chen giữa lúc "kiểm tra
        // mốc → chèn ảnh chụp" sẽ có id nhỏ hơn ảnh chụp và bị dọn mất.
        let ids = insert_rows_locked(&state, f.id, current.user.id, "op", &body.ops).await?;
        broadcast_ops(&state, f.id, &current, &ids, &body.ops);
        return Ok(ok_json(json!({ "id": ids.last().copied().unwrap_or(0) })));
    }
    // Tệp thường: xác thực bằng chính replica server — op hỏng không vào
    // nhật ký. Thất bại → bỏ replica (dựng lại từ nhật ký lần sau), nhật
    // ký không đổi nên không có gì lệch.
    let parsed: Result<Vec<crdt::WireOp>, _> =
        body.ops.iter().map(|p| crdt::parse_wire(p)).collect();
    let parsed = match parsed {
        Ok(p) => p,
        Err(_) => {
            return Ok(err_json(
                StatusCode::UNPROCESSABLE_ENTITY,
                "thao tác không đọc được",
            ))
        }
    };
    // Chống mạo danh site (V2-3): mọi op phải mang đúng site server gán
    // cho (người gửi, tệp) — không chấp nhận site của người khác.
    let expected_site = site_of_user(current.user.id, f.id);
    for op in &parsed {
        let site_in_op = match op {
            crdt::WireOp::Ins { id, .. } => site_of_wire(id),
            crdt::WireOp::Del { id, .. } => site_of_wire(id),
        };
        match site_in_op {
            Some(site) if site == expected_site || site == SERVER_SITE => {}
            _ => {
                return Ok(err_json(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "thao tác không hợp lệ",
                ));
            }
        }
    }
    // 3.7: khoá per-tệp — tra entry trong map (ngắn), rồi giữ khoá riêng
    // của tệp này xuyên phần apply/ghi DB; tệp khác không bị chặn.
    let entry = state.docs.get_or_build(&state, &f).await?;
    let mut st = entry.lock().await;
    for op in &parsed {
        match st.rga.apply(op) {
            Ok(_) => {}
            Err(crdt::CrdtErr::Pending) => {
                drop(st);
                state.docs.remove(f.id).await;
                // Pending ở server = client đang giữ hạt cũ (nội dung đã
                // bị reset ngoài luồng) — bảo nó tải lại.
                return Ok((
                    StatusCode::CONFLICT,
                    [(header::CONTENT_TYPE, "application/json")],
                    json!({ "error": "tài liệu đã đổi, hãy đồng bộ lại", "reset": true })
                        .to_string(),
                )
                    .into_response());
            }
            Err(crdt::CrdtErr::Malformed) => {
                drop(st);
                state.docs.remove(f.id).await;
                return Ok(err_json(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "thao tác không hợp lệ",
                ));
            }
        }
    }
    let ids = insert_rows(&state, f.id, current.user.id, "op", &body.ops).await?;
    st.last_row = ids.last().copied().unwrap_or(st.last_row);
    st.since_snap += ids.len() as i64;
    // Dồn ải: ghi ảnh chụp mới, xoá mọi dòng cũ hơn nó trong cùng khoá.
    if st.since_snap >= COMPACT_AFTER {
        let snap_payload = st.rga.snapshot_json();
        let snap_id: i64 = sqlx::query_scalar(
            "insert into doc_ops (file_id, kind, payload, created_by)
             values ($1, 'snap', $2, $3) returning id",
        )
        .bind(f.id)
        .bind(&snap_payload)
        .bind(current.user.id)
        .fetch_one(&state.pool)
        .await?;
        sqlx::query("delete from doc_ops where file_id = $1 and id < $2")
            .bind(f.id)
            .bind(snap_id)
            .execute(&state.pool)
            .await?;
        st.snap_row = snap_id;
        st.last_row = snap_id;
        st.since_snap = 0;
        state.hub.publish_doc(
            f.id,
            json!({
                "event": "doc.snap",
                "file_id": f.id,
                "id": snap_id,
                "actor_id": current.user.id,
                "actor": current.user.username,
            }),
        );
    }
    drop(st);
    broadcast_ops(&state, f.id, &current, &ids, &body.ops);
    Ok(ok_json(json!({ "id": ids.last().copied().unwrap_or(0) })))
}

/// Chuỗi E2EE đúng hình dạng {"enc": …, "iv": …} với hai chuỗi base64.
fn is_ciphertext_shape(payload: &str) -> bool {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(payload) else {
        return false;
    };
    let enc = v.get("enc").and_then(|x| x.as_str()).unwrap_or("");
    let iv = v.get("iv").and_then(|x| x.as_str()).unwrap_or("");
    // V2-70: iv AES-GCM chuẩn 12-16 ký tự base64 (~96-128 bit) — trước đây
    // chấp nhận tới 64 ký tự, mẻ 100 op × 2 MB lấp doc_ops + SSE broadcast
    // làm client khác decode fail. enc cũng hạ trần riêng 256 KB.
    !enc.is_empty() && enc.len() <= E2EE_ENC_MAX && !iv.is_empty() && (12..=16).contains(&iv.len())
}

async fn insert_rows(
    state: &AppState,
    file_id: Uuid,
    actor: Uuid,
    kind: &str,
    payloads: &[String],
) -> Result<Vec<i64>, AppError> {
    let mut ids = Vec::with_capacity(payloads.len());
    for p in payloads {
        let id: i64 = sqlx::query_scalar(
            "insert into doc_ops (file_id, kind, payload, created_by)
             values ($1, $2, $3, $4) returning id",
        )
        .bind(file_id)
        .bind(kind)
        .bind(p)
        .bind(actor)
        .fetch_one(&state.pool)
        .await?;
        ids.push(id);
    }
    Ok(ids)
}

/// Như `insert_rows` nhưng dưới khoá tư vấn của tệp — dùng cho tệp E2EE để
/// op không chen vào giữa "kiểm tra mốc → chèn ảnh chụp" của ai đó (op bị
/// dọn theo id nhỏ hơn ảnh chụp).
async fn insert_rows_locked(
    state: &AppState,
    file_id: Uuid,
    actor: Uuid,
    kind: &str,
    payloads: &[String],
) -> Result<Vec<i64>, AppError> {
    let mut tx = state
        .pool
        .begin()
        .await
        .map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1::text, 15015))")
        .bind(file_id.to_string())
        .execute(&mut *tx)
        .await
        .map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
    let mut ids = Vec::with_capacity(payloads.len());
    for p in payloads {
        let id: i64 = sqlx::query_scalar(
            "insert into doc_ops (file_id, kind, payload, created_by)
             values ($1, $2, $3, $4) returning id",
        )
        .bind(file_id)
        .bind(kind)
        .bind(p)
        .bind(actor)
        .fetch_one(&mut *tx)
        .await?;
        ids.push(id);
    }
    tx.commit()
        .await
        .map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
    Ok(ids)
}

fn broadcast_ops(
    state: &AppState,
    file_id: Uuid,
    current: &CurrentUser,
    ids: &[i64],
    payloads: &[String],
) {
    let rows: Vec<serde_json::Value> = ids
        .iter()
        .zip(payloads)
        .map(|(id, p)| row_json(*id, "op", p))
        .collect();
    state.hub.publish_doc(
        file_id,
        json!({
            "event": "doc.ops",
            "file_id": file_id,
            "rows": rows,
            "actor_id": current.user.id,
            "actor": current.user.username,
            "at": chrono::Utc::now().to_rfc3339(),
        }),
    );
}

#[derive(Deserialize)]
pub struct SnapBody {
    pub after: i64,
    pub snap: String,
}

/// Client E2EE đẩy ảnh chụp (ciphertext). Chỉ chấp nhận khi không có dòng
/// nào mới hơn mốc client đã đọc — hai hạt không bao giờ đè nhau. Dọn mọi
/// dòng cũ hơn ảnh chụp mới để nhật ký không phình.
pub async fn snap_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Json(body): axum::Json<SnapBody>,
) -> Result<Response, AppError> {
    let Some(f) = doc_access(&state, &current, id).await? else {
        return Ok(err_json(StatusCode::NOT_FOUND, "không tìm thấy"));
    };
    if f.e2ee_space.is_none() {
        return Ok(err_json(
            StatusCode::UNPROCESSABLE_ENTITY,
            "tệp thường tự nén phía server, không nhận ảnh chụp client",
        ));
    }
    if !can_edit(&f, &current) {
        return Ok(err_json(
            StatusCode::FORBIDDEN,
            "không có quyền soạn tệp này",
        ));
    }
    if body.snap.len() > MAX_PAYLOAD || !is_ciphertext_shape(&body.snap) {
        return Ok(err_json(
            StatusCode::UNPROCESSABLE_ENTITY,
            "ảnh chụp sai hình dạng",
        ));
    }
    let mut tx = state
        .pool
        .begin()
        .await
        .map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
    // Khoá tư vấn theo tệp: đẩy snap và insert op không đan xen nhau.
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1::text, 15015))")
        .bind(id.to_string())
        .execute(&mut *tx)
        .await
        .map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
    let max_id: i64 =
        sqlx::query_scalar("select coalesce(max(id), 0) from doc_ops where file_id = $1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
    // Cập nhật với nhật ký: không có dòng nào mới hơn mốc client đã đọc.
    // after = -1 là người gieo hạt đầu tiên — chỉ hợp khi nhật ký rỗng.
    let up_to_date = if max_id == 0 {
        body.after <= 0
    } else {
        body.after >= max_id
    };
    if !up_to_date {
        tx.rollback().await.ok();
        return Ok((
            StatusCode::CONFLICT,
            [(header::CONTENT_TYPE, "application/json")],
            json!({ "error": "có thao tác mới hơn mốc của bạn", "id": max_id }).to_string(),
        )
            .into_response());
    }
    let snap_id: i64 = sqlx::query_scalar(
        "insert into doc_ops (file_id, kind, payload, created_by)
         values ($1, 'snap', $2, $3) returning id",
    )
    .bind(id)
    .bind(&body.snap)
    .bind(current.user.id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
    sqlx::query("delete from doc_ops where file_id = $1 and id < $2")
        .bind(id)
        .bind(snap_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
    tx.commit()
        .await
        .map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
    state.hub.publish_doc(
        id,
        json!({
            "event": "doc.snap",
            "file_id": id,
            "id": snap_id,
            "actor_id": current.user.id,
            "actor": current.user.username,
        }),
    );
    Ok(ok_json(json!({ "id": snap_id })))
}

// ---------- lưu phiên bản ----------

#[derive(Deserialize)]
pub struct SaveBody {
    pub text: Option<String>,
    pub enc: Option<String>,
    pub iv: Option<String>,
}

/// Tự lưu của trình soạn thảo: toàn văn hiện tại thành phiên bản mới đúng
/// máy G5 (blob + file_versions + giữ N bản gần nhất). Tệp E2EE gửi
/// ciphertext — server không thấy plaintext. Không ghi activity cho từng
/// lần lưu 2 giây (tràn dòng thời gian); bản ghi phiên bản vẫn đầy đủ.
pub async fn save_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Json(body): axum::Json<SaveBody>,
) -> Result<Response, AppError> {
    let Some(f) = doc_access(&state, &current, id).await? else {
        return Ok(err_json(StatusCode::NOT_FOUND, "không tìm thấy"));
    };
    if !can_edit(&f, &current) {
        return Ok(err_json(
            StatusCode::FORBIDDEN,
            "không có quyền soạn tệp này",
        ));
    }
    let bytes: Vec<u8> = match (&body.text, &body.enc) {
        (Some(t), None) if f.e2ee_space.is_none() => {
            if t.len() > DOC_MAX_BYTES {
                return Ok(err_json(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "tài liệu quá dài",
                ));
            }
            t.as_bytes().to_vec()
        }
        (None, Some(enc)) if f.e2ee_space.is_some() => {
            // Blob tệp = IV(12 byte) + AES-GCM ciphertext — tự chứa để tải
            // về mở lại được mà không cần cột phụ.
            let iv = body.iv.clone().unwrap_or_default();
            // V2-70: iv base64 của 12 byte = 16 ký tự; chấp nhận 12-16 cho
            // chắc (client có thể đệm =). Trước đây tới 64 ký tự.
            if !(12..=16).contains(&iv.len()) {
                return Ok(err_json(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "iv không hợp lệ",
                ));
            }
            let mut blob =
                decode_b64(&iv).ok_or_else(|| AppError(anyhow::anyhow!("iv không phải base64")))?;
            blob.extend(
                decode_b64(enc)
                    .ok_or_else(|| AppError(anyhow::anyhow!("ciphertext không phải base64")))?,
            );
            blob
        }
        _ => {
            return Ok(err_json(
                StatusCode::UNPROCESSABLE_ENTITY,
                "gửi text (tệp thường) hoặc enc+iv (tệp E2EE), đúng một trong hai",
            ))
        }
    };
    if bytes.is_empty() || bytes.len() > DOC_MAX_BYTES + 1024 {
        return Ok(err_json(
            StatusCode::UNPROCESSABLE_ENTITY,
            "nội dung rỗng hoặc quá lớn",
        ));
    }
    files::check_quota(
        &state.pool,
        current.user.id,
        bytes.len() as i64,
        state.config.file_quota_mb,
    )
    .await
    .map_err(|e| AppError(anyhow::anyhow!(e)))?;
    // Ghi blob như mọi upload: staging → checksum → finalize → phiên bản.
    let checksum = crate::auth::hex32(&sha2::Sha256::digest(&bytes));
    let tmp_key = format!("blobs-tmp/{}", Uuid::new_v4());
    state
        .files
        .put(&tmp_key, axum::body::Bytes::from(bytes.clone()))
        .await
        .map_err(|e| AppError(anyhow::anyhow!(e)))?;
    files::finalize_blob(&state.files, &tmp_key, &checksum)
        .await
        .map_err(|e| AppError(anyhow::anyhow!(e)))?;
    let updated = files::add_version_quiet(
        &state.pool,
        f.id,
        current.user.id,
        &checksum,
        bytes.len() as i64,
        &f.content_type,
        state.config.file_versions,
    )
    .await
    .map_err(|e| AppError(anyhow::anyhow!(e)))?;
    state.hub.publish_doc(
        f.id,
        json!({
            "event": "doc.saved",
            "file_id": f.id,
            "version": updated.current_version,
            "actor_id": current.user.id,
            "actor": current.user.username,
            "at": chrono::Utc::now().to_rfc3339(),
        }),
    );
    Ok(ok_json(json!({ "version": updated.current_version })))
}

/// Giải base64 chuẩn — ciphertext client gửi; không thêm dependency.
fn decode_b64(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let s = s.trim_end_matches('=');
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    for chunk in s.as_bytes().chunks(4) {
        let mut n = 0u32;
        for (i, c) in chunk.iter().enumerate() {
            let v = val(*c)?;
            n |= v << (18 - 6 * i);
        }
        match chunk.len() {
            4 => {
                out.push((n >> 16) as u8);
                out.push((n >> 8) as u8);
                out.push(n as u8);
            }
            3 => {
                out.push((n >> 16) as u8);
                out.push((n >> 8) as u8);
            }
            2 => out.push((n >> 16) as u8),
            _ => return None,
        }
    }
    Some(out)
}

// ---------- presence con trỏ + SSE ----------

#[derive(Deserialize)]
pub struct CursorBody {
    pub conn: Option<u64>,
    pub a: Option<String>,
    pub h: Option<String>,
}

/// Vị trí con trỏ (neo theo id phần tử CRDT). Throttle ở client; server chỉ
/// phát lại presence qua hub.
pub async fn cursor_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Json(body): axum::Json<CursorBody>,
) -> Result<Response, AppError> {
    if doc_access(&state, &current, id).await?.is_none() {
        return Ok(err_json(StatusCode::NOT_FOUND, "không tìm thấy"));
    }
    if let Some(conn) = body.conn {
        state
            .hub
            .set_cursor(id, conn, current.user.id, body.a, body.h);
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Kênh SSE của tệp đang soạn — dùng lại hub G7: presence chung (màu, con
/// trỏ), sự kiện `doc` cho thao tác / lưu / ảnh chụp / reset.
pub async fn doc_events(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    if doc_access(&state, &current, id).await?.is_none() {
        return Ok((StatusCode::NOT_FOUND, HtmlTemplate(NotFoundTemplate)).into_response());
    }
    let Some((_conn, rx)) = state.hub.join_doc(
        id,
        current.user.id,
        &current.user.username,
        &current.user.display_name,
    ) else {
        return Ok((
            StatusCode::TOO_MANY_REQUESTS,
            "tệp đang có quá nhiều người mở, thử lại sau",
        )
            .into_response());
    };
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|ev| {
            let sse = Event::default().event(ev.name).data(ev.data);
            (Ok::<_, std::convert::Infallible>(sse), rx)
        })
    });
    let mut res = Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(std::time::Duration::from_secs(5))
                .text("ping"),
        )
        .into_response();
    res.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(res)
}

// ---------- ô xem khi đang gõ ----------

#[derive(Deserialize)]
pub struct PreviewBody {
    pub text: String,
}

/// Render Markdown của ô xem — chỉ dùng cho tệp thường; tệp E2EE client tự
/// render (không gửi plaintext lên server). Nội dung hoàn toàn escape nên
/// CSP không đổi: không script nào chạy được từ nội dung.
pub async fn preview_fragment(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Json(body): axum::Json<PreviewBody>,
) -> Result<Response, AppError> {
    let Some(f) = doc_access(&state, &current, id).await? else {
        return Ok(err_json(StatusCode::NOT_FOUND, "không tìm thấy"));
    };
    if f.e2ee_space.is_some() {
        return Ok(err_json(
            StatusCode::UNPROCESSABLE_ENTITY,
            "tệp E2EE xem trước ở client",
        ));
    }
    if body.text.len() > DOC_MAX_BYTES {
        return Ok(err_json(
            StatusCode::UNPROCESSABLE_ENTITY,
            "nội dung quá dài",
        ));
    }
    Ok((
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        crate::markdown::render(&body.text),
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_giải_đúng() {
        // "Hello" → SGVsbG8=
        assert_eq!(decode_b64("SGVsbG8=").unwrap(), b"Hello");
        // padding 1 và 2 ký tự.
        assert_eq!(decode_b64("SGVsbG8h").unwrap(), b"Hello!");
        assert_eq!(decode_b64("SGVs").unwrap(), b"Hel");
        // ký tự lạ: từ chối.
        assert!(decode_b64("!!!").is_none());
        let secret = "nội-dung-bí-mật-2026";
        let b64 = {
            // mã hoá tay để không cần dependency encode.
            let mut s = String::new();
            const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let bytes = secret.as_bytes();
            for chunk in bytes.chunks(3) {
                let b = [
                    chunk[0],
                    *chunk.get(1).unwrap_or(&0),
                    *chunk.get(2).unwrap_or(&0),
                ];
                let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
                s.push(T[(n >> 18) as usize & 63] as char);
                s.push(T[(n >> 12) as usize & 63] as char);
                s.push(if chunk.len() > 1 {
                    T[(n >> 6) as usize & 63] as char
                } else {
                    '='
                });
                s.push(if chunk.len() > 2 {
                    T[n as usize & 63] as char
                } else {
                    '='
                });
            }
            s
        };
        assert_eq!(decode_b64(&b64).unwrap(), secret.as_bytes());
    }

    #[test]
    fn hình_dạng_ciphertext() {
        assert!(is_ciphertext_shape(
            r#"{"enc":"YWJj","iv":"MTIzNDU2Nzg5MDEy"}"#
        ));
        assert!(!is_ciphertext_shape(r#"{"enc":""}"#));
        assert!(!is_ciphertext_shape("plain text"));
        // trường thừa không sao — chỉ cần enc + iv đúng.
        assert!(is_ciphertext_shape(
            r#"{"enc":"YWJj","iv":"MTIzNDU2Nzg5MDEy","x":1}"#
        ));
    }
}
