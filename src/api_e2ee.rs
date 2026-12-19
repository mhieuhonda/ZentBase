//! REST API `/api/v1/e2ee` của G13 — thiết bị, khoá và không gian riêng tư.
//!
//! API-first (nguyên tắc 3): mọi thao tác E2EE đều qua đây; trang web và
//! script smoke là client của chính API này. Server chỉ lưu trữ và phục vụ
//! ciphertext — không endpoint nào nhận khoá riêng của thiết bị.

use axum::extract::{Multipart, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use std::task::Poll;
use uuid::Uuid;

use crate::auth::audit;
use crate::authz::CurrentUser;
use crate::e2ee;
use crate::error::AppError;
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

// ---------- trạng thái & thiết bị ----------

/// GET /api/v1/e2ee — trạng thái E2EE của người dùng + danh sách thiết bị.
/// `public_jwk` kèm theo để thiết bị mới bọc DEK; fingerprint để đối chiếu.
pub async fn e2ee_state(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Response, AppError> {
    let (enabled, backup_acked) = e2ee::user_state(&state.pool, current.user.id)
        .await?
        .unwrap_or((false, false));
    let devices = e2ee::devices_of(&state.pool, current.user.id).await?;
    let out: Vec<_> = devices
        .iter()
        .map(|d| {
            json!({
                "id": d.id,
                "label": d.label,
                "fingerprint": d.fingerprint,
                "public_jwk": d.public_jwk,
                "verified": e2ee::is_verified(d),
                "revoked": d.revoked_at.is_some(),
                "created_at": d.created_at,
            })
        })
        .collect();
    Ok(ok_json(json!({
        "enabled": enabled,
        "backup_acknowledged": backup_acked,
        "devices": out,
    })))
}

#[derive(Deserialize)]
pub struct DeviceBody {
    pub label: String,
    /// Khoá công khai JWK (chuỗi JSON) — server chỉ lưu, không dùng giải.
    pub public_jwk: String,
    /// Bắt buộc khi bật lần đầu: client xác nhận đã lưu bản sao lưu khoá.
    #[serde(default)]
    pub backup_acknowledged: bool,
    /// Bản sao lưu khoá (khóa công khai + DEK bọc) do client ghép.
    #[serde(default)]
    pub backup_blob: String,
}

/// POST /api/v1/e2ee/devices — đăng ký thiết bị. Thiết bị đầu tiên tự
/// xác nhận; các thiết bị sau phải được một thiết bị đã xác nhận chữ ký
/// (client sẽ bọc DEK cho thiết bị mới rồi đẩy qua wrapped-deks).
pub async fn device_register(
    State(state): State<AppState>,
    current: CurrentUser,
    Json(body): Json<DeviceBody>,
) -> Result<Response, AppError> {
    let label = body.label.trim();
    if label.is_empty() || label.chars().count() > 60 {
        return Ok(bad("tên thiết bị cần 1–60 ký tự"));
    }
    if !body.public_jwk.trim().starts_with('{') {
        return Ok(bad("public_jwk cần là JSON của khoá công khai"));
    }
    // V2-14: chống race bootstrap bằng advisory lock theo user trong tx —
    // hai request đồng thời cùng user sẽ serialize ở đây, request sau thấy
    // đúng thiết bị đầu tiên đã tồn tại (không còn hai "thiết bị gốc" tự
    // xác nhận lẫn nhau, backup_blob ghi đè lẫn nhau).
    let mut tx = state
        .pool
        .begin()
        .await
        .map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
    let lock: i64 = i64::from_le_bytes(
        *current
            .user
            .id
            .as_bytes()
            .first_chunk::<8>()
            .unwrap_or(&[0; 8]),
    );
    sqlx::query("select pg_advisory_xact_lock($1)")
        .bind(lock)
        .execute(&mut *tx)
        .await?;
    let existing = e2ee::devices_of_tx(&mut tx, current.user.id).await?;
    let alive_verified = existing
        .iter()
        .any(|d| d.revoked_at.is_none() && e2ee::is_verified(d));
    let device = if alive_verified {
        // Đã có thiết bị sống: đăng ký ở trạng thái chờ xác nhận — bản DEK
        // bọc từ một thiết bị đã có (đẩy lên sau) sẽ hoàn tất xác nhận.
        drop(tx);
        e2ee::request_device(&state.pool, current.user.id, label, &body.public_jwk).await?
    } else {
        // Thiết bị đầu tiên: bootstrap, tự xác nhận. Bắt buộc xác nhận đã
        // lưu bản sao lưu khoá (tiêu chí G13) — client gửi kèm blob.
        if !body.backup_acknowledged || body.backup_blob.trim().is_empty() {
            return Ok(bad("bật E2EE cần tải bản sao lưu khoá và xác nhận đã lưu"));
        }
        let d = e2ee::register_first_device_tx(&mut tx, current.user.id, label, &body.public_jwk)
            .await?;
        e2ee::put_backup_tx(&mut tx, current.user.id, &body.backup_blob, true).await?;
        tx.commit().await?;
        d
    };
    audit(
        &state.pool,
        Some(current.user.id),
        "e2ee.device_registered",
        label,
        json!({ "device_id": device.id, "fingerprint": device.fingerprint }),
        None,
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": device.id,
            "fingerprint": device.fingerprint,
            "verified": e2ee::is_verified(&device),
        })),
    )
        .into_response())
}

#[derive(Deserialize)]
pub struct RevokeBody {
    /// Thời điểm sau đó thiết bị không còn đọc được nội dung mới.
    #[serde(default)]
    #[allow(dead_code)] // nhận để API không bỏ qua body, chưa lưu
    pub note: String,
}

/// POST /api/v1/e2ee/devices/{id}/revoke — thu hồi thiết bị: xoá thiết bị
/// và mọi bản DEK bọc cho nó, quay khoá các không gian liên quan. Client
/// của các thiết bị còn sống nhận danh sách space + generation mới để bọc
/// lại DEK và đẩy lên.
pub async fn device_revoke(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    body: Option<Json<RevokeBody>>,
) -> Result<Response, AppError> {
    let _ = body; // note chỉ để khớp hình thức các API khác; không log nội dung.
                  // Soát sự tồn tại TRƯỚC khi thu hồi: sau khi đặt revoked_at, thiết bị vừa
                  // thu hồi không còn "đang sống" và lần kiểm sau đó trả 404 dù đã thành công.
    let alive = sqlx::query_scalar::<_, bool>(
        "select exists (select 1 from e2ee_devices where id = $1 and user_id = $2 and revoked_at is null)",
    )
    .bind(id)
    .bind(current.user.id)
    .fetch_one(&state.pool)
    .await?;
    if !alive {
        return Ok(not_found());
    }
    let spaces = e2ee::revoke_device(&state.pool, current.user.id, id).await?;
    audit(
        &state.pool,
        Some(current.user.id),
        "e2ee.device_revoked",
        &current.user.username,
        json!({ "device_id": id, "rotated_spaces": spaces.len() }),
        None,
    )
    .await?;
    let detail: Vec<_> = spaces.iter().map(|s| json!({ "space_id": s })).collect();
    Ok(ok_json(json!({ "rotated_spaces": detail })))
}

/// POST /api/v1/e2ee/devices/{id}/verify — xác nhận một thiết bị đang chờ
/// (gọi từ một thiết bị đã xác nhận; server kiểm tra người gọi đã có thiết
/// bị sống đã xác nhận — quyền xác nhận thuộc về người đã có khoá).
pub async fn device_verify(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    let devices = e2ee::devices_of(&state.pool, current.user.id).await?;
    // Người gọi phải có thiết bị sống đã xác nhận.
    if !devices
        .iter()
        .any(|d| d.revoked_at.is_none() && e2ee::is_verified(d))
    {
        return Ok(bad(
            "chỉ thiết bị đã được xác nhận mới xác nhận được thiết bị khác",
        ));
    }
    let target = devices.iter().find(|d| d.id == id);
    let Some(t) = target else {
        return Ok(not_found());
    };
    if t.revoked_at.is_some() {
        return Ok(bad("thiết bị đã bị thu hồi"));
    }
    if e2ee::is_verified(t) {
        return Ok(ok_json(json!({ "already": true })));
    }
    sqlx::query("update e2ee_devices set verified_at = now() where id = $1")
        .bind(id)
        .execute(&state.pool)
        .await?;
    audit(
        &state.pool,
        Some(current.user.id),
        "e2ee.device_verified",
        &t.label,
        json!({ "device_id": id, "fingerprint": t.fingerprint }),
        None,
    )
    .await?;
    Ok(ok_json(json!({ "verified": true })))
}

// ---------- không gian riêng tư ----------

#[derive(Deserialize)]
pub struct SpaceBody {
    /// 'folder' (thư mục tệp riêng), 'base' (base dữ liệu riêng) hoặc
    /// 'chat' (phòng chat nhóm riêng tư, G14).
    pub kind: String,
    pub space_id: Uuid,
}

/// POST /api/v1/e2ee/spaces — bật E2EE cho một không gian. Tạo hàng space
/// rỗng; client sinh DEK, bọc bằng khoá từng thiết bị rồi đẩy qua
/// wrapped-deks. Yêu cầu người dùng đã bật E2EE (có thiết bị sống).
pub async fn space_enable(
    State(state): State<AppState>,
    current: CurrentUser,
    Json(body): Json<SpaceBody>,
) -> Result<Response, AppError> {
    if body.kind != "folder" && body.kind != "base" && body.kind != "chat" {
        return Ok(bad("kind cần là 'folder', 'base' hoặc 'chat'"));
    }
    let devices = e2ee::devices_of(&state.pool, current.user.id).await?;
    if !devices.iter().any(|d| d.revoked_at.is_none()) {
        return Ok(bad("bật E2EE cho không gian cần thiết bị đã đăng ký"));
    }
    // Không gian phải thuộc về người dùng — phòng chat chỉ cần caller là
    // manager (G14: enable_private đã kiểm tra, API tự kiểm lại).
    let owns = if body.kind == "folder" {
        sqlx::query_scalar::<_, Uuid>("select owner_id from folders where id = $1")
            .bind(body.space_id)
            .fetch_optional(&state.pool)
            .await?
            .is_some_and(|o| o == current.user.id)
    } else if body.kind == "chat" {
        let room: Option<crate::chat::RoomRow> = sqlx::query_as(
            "select id, kind, name, base_id, e2ee_space, created_by, last_message_at
             from chat_rooms where id = $1",
        )
        .bind(body.space_id)
        .fetch_optional(&state.pool)
        .await?;
        room.is_some_and(|r| r.e2ee_space.is_none())
            && crate::chat::is_manager(&state.pool, body.space_id, current.user.id).await?
    } else {
        sqlx::query_scalar::<_, Uuid>("select owner_id from bases where id = $1")
            .bind(body.space_id)
            .fetch_optional(&state.pool)
            .await?
            .is_some_and(|o| o == current.user.id)
    };
    if !owns {
        return Ok(bad("không gian không tồn tại hoặc không thuộc về bạn"));
    }
    let space = e2ee::create_space(&state.pool, current.user.id, &body.kind, body.space_id).await?;
    if body.kind == "base" {
        sqlx::query("update db_tables set e2ee_base = true where base_id = $1")
            .bind(body.space_id)
            .execute(&state.pool)
            .await?;
    }
    if body.kind == "chat" {
        sqlx::query("update chat_rooms set e2ee_space = $2 where id = $1")
            .bind(body.space_id)
            .bind(space.id)
            .execute(&state.pool)
            .await?;
    }
    audit(
        &state.pool,
        Some(current.user.id),
        "e2ee.space_enabled",
        &format!("{} {}", body.kind, body.space_id),
        json!({ "space_id": space.id, "generation": space.generation }),
        None,
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "space_id": space.id,
            "generation": space.generation,
        })),
    )
        .into_response())
}

#[derive(Deserialize)]
pub struct WrappedDekBody {
    pub space_id: Uuid,
    pub device_id: Uuid,
    /// DEK đã bọc bằng khoá công khai thiết bị — client tạo, server chỉ lưu.
    pub ciphertext: String,
    #[serde(default = "default_generation")]
    pub generation: i32,
}

fn default_generation() -> i32 {
    1
}

/// POST /api/v1/e2ee/wrapped-deks — client đẩy bản DEK bọc cho một thiết bị
/// (khi bật không gian, thêm thiết bị, hoặc bọc lại sau thu hồi). Với không
/// gian chat (G14), manager phòng bọc DEK cho thiết bị của **thành viên
/// khác** — thiết bị không còn phải của chính người đẩy.
pub async fn wrapped_dek_put(
    State(state): State<AppState>,
    current: CurrentUser,
    Json(body): Json<WrappedDekBody>,
) -> Result<Response, AppError> {
    if body.ciphertext.trim().is_empty() || body.ciphertext.len() > 4096 {
        return Ok(bad("ciphertext DEK rỗng hoặc quá dài"));
    }
    // Thiết bị và không gian phải hợp lệ; DEK chỉ bọc cho thiết bị còn sống.
    // Không gian thường: cả hai thuộc người dùng. Không gian chat: người đẩy
    // là manager của phòng gắn với space, thiết bị thuộc một thành viên phòng.
    let chat_ok: bool = sqlx::query_scalar(
        "select exists (
            select 1 from e2ee_spaces s
            join chat_rooms r on r.e2ee_space = s.id
            join chat_room_members mgr on mgr.room_id = r.id and mgr.role = 'manager'
                 and mgr.user_id = $1
            join chat_room_members mem on mem.room_id = r.id
            join e2ee_devices d on d.id = $2 and d.user_id = mem.user_id
                 and d.revoked_at is null
            where s.id = $3 and s.kind = 'chat'
        )",
    )
    .bind(current.user.id)
    .bind(body.device_id)
    .bind(body.space_id)
    .fetch_one(&state.pool)
    .await?;
    let owned: bool = if chat_ok {
        true
    } else {
        sqlx::query_scalar(
            "select exists (
                select 1 from e2ee_devices d, e2ee_spaces s
                where d.id = $1 and d.user_id = $2 and d.revoked_at is null
                  and s.id = $3 and s.owner_id = $2
            )",
        )
        .bind(body.device_id)
        .bind(current.user.id)
        .bind(body.space_id)
        .fetch_one(&state.pool)
        .await?
    };
    if !owned {
        return Ok(bad("thiết bị hoặc không gian không hợp lệ"));
    }
    e2ee::put_wrapped_dek(
        &state.pool,
        body.space_id,
        body.device_id,
        &body.ciphertext,
        body.generation,
    )
    .await?;
    Ok(ok_json(
        json!({ "stored": true, "generation": body.generation }),
    ))
}

/// GET /api/v1/e2ee/wrapped-deks?space_id=… — mọi bản DEK bọc của một
/// không gian cho các thiết bị còn sống; thiết bị tự tìm bản của mình.
/// Không gian chat (G14): thành viên phòng cũng đọc được — mỗi client chỉ
/// giải được bản bọc cho thiết bị của chính nó, bản của người khác vô nghĩa.
pub async fn wrapped_deks_list(
    State(state): State<AppState>,
    current: CurrentUser,
    axum::extract::Query(q): axum::extract::Query<SpaceQuery>,
) -> Result<Response, AppError> {
    let Some(space_id) = q.space_id else {
        return Ok(bad("thiếu space_id"));
    };
    let owned: Option<Uuid> =
        sqlx::query_scalar("select id from e2ee_spaces where id = $1 and owner_id = $2")
            .bind(space_id)
            .bind(current.user.id)
            .fetch_optional(&state.pool)
            .await?;
    if owned.is_none() {
        // Không phải chủ space: vẫn cho đọc nếu là thành viên phòng chat
        // gắn với không gian này (G14 — cần DEK để giải mã tin nhắn).
        let member: bool = sqlx::query_scalar(
            "select exists (
                select 1 from e2ee_spaces s
                join chat_rooms r on r.e2ee_space = s.id
                join chat_room_members m on m.room_id = r.id
                where s.id = $1 and s.kind = 'chat' and m.user_id = $2
            )",
        )
        .bind(space_id)
        .bind(current.user.id)
        .fetch_one(&state.pool)
        .await?;
        if !member {
            return Ok(not_found());
        }
    }
    let rows: Vec<(Uuid, String, i32)> = sqlx::query_as(
        "select w.device_id, w.ciphertext, w.generation
         from e2ee_wrapped_deks w
         join e2ee_devices d on d.id = w.device_id and d.revoked_at is null
         where w.space_id = $1",
    )
    .bind(space_id)
    .fetch_all(&state.pool)
    .await?;
    let out: Vec<_> = rows
        .into_iter()
        .map(|(device, ciphertext, generation)| {
            json!({ "device_id": device, "ciphertext": ciphertext, "generation": generation })
        })
        .collect();
    Ok(ok_json(json!({ "wrapped_deks": out })))
}

#[derive(Deserialize)]
pub struct SpaceQuery {
    pub space_id: Option<Uuid>,
}

// ---------- sao lưu khoá ----------

#[derive(Deserialize)]
pub struct BackupBody {
    pub blob: String,
    #[serde(default)]
    pub acknowledge: bool,
}

/// POST /api/v1/e2ee/backup — lưu / xác nhận bản sao lưu khoá. Bắt buộc
/// xác nhận đã lưu khi bật E2EE lần đầu (client gọi sau khi người dùng bấm
/// "tôi đã lưu").
pub async fn backup_put(
    State(state): State<AppState>,
    current: CurrentUser,
    Json(body): Json<BackupBody>,
) -> Result<Response, AppError> {
    if body.blob.trim().is_empty() || body.blob.len() > 1_000_000 {
        return Ok(bad("bản sao lưu rỗng hoặc quá lớn"));
    }
    // V2-43: blob rác dưới 1MB đè tự do backup thật là phá đường phục hồi
    // duy nhất. Chỉ ghi đè khi bản mới cùng được xác nhận; đã có backup
    // acknowledged thì yêu cầu ack mới ghi.
    let (existing, acked): (Option<String>, bool) = sqlx::query_as(
        "select backup_blob, backup_ack_at is not null from e2ee_user_state where user_id = $1",
    )
    .bind(current.user.id)
    .fetch_optional(&state.pool)
    .await?
    .unwrap_or((None, false));
    if existing.is_some() && acked && !body.acknowledge {
        return Ok(bad(
            "đã có bản sao lưu đã xác nhận — tải lại bản hiện tại hoặc xác nhận lại khi thay thế",
        ));
    }
    e2ee::put_backup(&state.pool, current.user.id, &body.blob, body.acknowledge).await?;
    audit(
        &state.pool,
        Some(current.user.id),
        "e2ee.backup_saved",
        &current.user.username,
        json!({ "acknowledged": body.acknowledge }),
        None,
    )
    .await?;
    Ok(ok_json(
        json!({ "stored": true, "acknowledged": body.acknowledge }),
    ))
}

/// GET /api/v1/e2ee/backup — tải lại bản sao lưu khoá (nếu chưa kịp lưu).
pub async fn backup_get(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Response, AppError> {
    let blob = e2ee::backup_of(&state.pool, current.user.id).await?;
    if blob.is_empty() {
        return Ok(not_found());
    }
    Ok(ok_json(json!({ "blob": blob })))
}

// ---------- upload / download tệp E2EE ----------

/// POST /api/v1/e2ee/files — upload tệp đã mã hoá vào không gian riêng.
/// Multipart: space_id, name_enc (tên đã mã hoá), file (ciphertext).
/// Server không bao giờ thấy plaintext: nội dung là ciphertext, tên thật
/// nằm trong name_enc, DB chỉ giữ placeholder + e2ee_name_enc.
pub async fn upload_e2ee_file(
    State(state): State<AppState>,
    current: CurrentUser,
    mut multipart: Multipart,
) -> Result<Response, AppError> {
    let mut space_id: Option<Uuid> = None;
    let mut name_enc = String::new();
    let mut folder_id: Option<Uuid> = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| AppError(anyhow::anyhow!("{e}")))?
    {
        match field.name().unwrap_or("") {
            "space_id" => {
                let t = field
                    .text()
                    .await
                    .map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
                space_id = Uuid::parse_str(t.trim()).ok();
            }
            "folder_id" => {
                let t = field
                    .text()
                    .await
                    .map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
                folder_id = Uuid::parse_str(t.trim()).ok();
            }
            "name_enc" => {
                name_enc = field
                    .text()
                    .await
                    .map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
            }
            "file" => {
                let field = field;
                let Some(sid) = space_id else {
                    return Ok(bad("thiếu space_id trước trường file"));
                };
                // Không gian phải thuộc người dùng và là kind=folder.
                let space: Option<(String, Uuid)> = sqlx::query_as(
                    "select kind, space_id from e2ee_spaces where id = $1 and owner_id = $2",
                )
                .bind(sid)
                .bind(current.user.id)
                .fetch_optional(&state.pool)
                .await?;
                let Some((kind, target)) = space else {
                    return Ok(bad("không gian E2EE không tồn tại"));
                };
                if kind != "folder" {
                    return Ok(bad("upload tệp E2EE chỉ dùng cho không gian thư mục"));
                }
                // V2-72: folder_id phải nằm trong cây con của folder gốc
                // (space_id của space) — trước đây folder ngoài space được
                // chấp nhận thẳng, tệp riêng tư rơi vào cây thư mục thường.
                if let Some(fid) = folder_id {
                    let mut cur = Some(fid);
                    let mut hops = 0;
                    let mut in_space = cur == Some(target);
                    while let Some(c) = cur.filter(|_| !in_space) {
                        hops += 1;
                        if hops > 64 {
                            break;
                        }
                        let parent: Option<Uuid> =
                            sqlx::query_scalar("select parent_id from folders where id = $1")
                                .bind(c)
                                .fetch_optional(&state.pool)
                                .await
                                .map_err(|e| AppError(anyhow::anyhow!("{e}")))?
                                .flatten();
                        if parent == Some(target) {
                            in_space = true;
                            break;
                        }
                        cur = parent;
                    }
                    if !in_space {
                        return Ok(bad("thư mục không thuộc không gian E2EE này"));
                    }
                }
                if name_enc.trim().is_empty() || name_enc.len() > 4096 {
                    return Ok(bad("thiếu tên đã mã hoá"));
                }
                let content_type = field
                    .content_type()
                    .unwrap_or("application/octet-stream")
                    .to_owned();
                // Stream ciphertext thẳng vào kho theo mảnh — không dồn cả
                // tệp vào RAM. Quota kiểm trước bằng trần request (64 MB) và
                // kiểm lại theo đúng dung lượng sau khi ghi xong.
                let quota_cap: i64 = 64 * 1024 * 1024;
                files_quota_check(&state, current.user.id, quota_cap).await?;
                let tmp_key = format!("blobs-tmp/{}", Uuid::new_v4());
                let mut streamed = 0u64;
                let mut limited = futures_util::stream::poll_fn({
                    let mut field = field;
                    move |cx| {
                        let mut f = std::pin::pin!(&mut field);
                        let polled = futures_util::Stream::poll_next(f.as_mut(), cx);
                        match polled {
                            Poll::Ready(Some(Ok(chunk))) => {
                                streamed += chunk.len() as u64;
                                if streamed > quota_cap as u64 {
                                    return Poll::Ready(Some(Err(std::io::Error::other(
                                        "tệp vượt trần 64 MB",
                                    ))));
                                }
                                Poll::Ready(Some(Ok(chunk)))
                            }
                            other => other.map(|o| {
                                o.map(|r| r.map_err(|e| std::io::Error::other(e.to_string())))
                            }),
                        }
                    }
                });
                let (checksum, size_written) = state
                    .files
                    .write_streamed(&tmp_key, &mut limited)
                    .await
                    .map_err(|e| AppError(anyhow::anyhow!(e)))?;
                let size = size_written as i64;
                // Quota thật theo dung lượng đã ghi; vượt thì dọn tạm và từ chối.
                if let Err(e) = crate::files::check_quota(
                    &state.pool,
                    current.user.id,
                    size,
                    state.config.file_quota_mb,
                )
                .await
                {
                    let _ = state.files.delete(&tmp_key).await;
                    return Ok(bad(&e));
                }
                crate::files::finalize_blob(&state.files, &tmp_key, &checksum)
                    .await
                    .map_err(|e| AppError(anyhow::anyhow!(e)))?;
                let row = crate::files::store_e2ee_content(
                    &state.pool,
                    current.user.id,
                    folder_id,
                    sid,
                    &name_enc,
                    &checksum,
                    size,
                    &content_type,
                )
                .await
                .map_err(|e| AppError(anyhow::anyhow!(e)))?;
                // G15: tệp E2EE bị ghi đè từ ngoài trình soạn thảo —
                // dọn nhật ký CRDT (ciphertext) để client soạn lại từ đầu.
                crate::web_docs::doc_reset(&state, row.id, current.user.id).await;
                audit(
                    &state.pool,
                    Some(current.user.id),
                    "file.e2ee_uploaded",
                    "ciphertext",
                    json!({ "file_id": row.id, "size": row.size }),
                    None,
                )
                .await?;
                return Ok((
                    StatusCode::CREATED,
                    Json(json!({
                        "id": row.id,
                        "name": row.name,
                        "size": row.size,
                        "e2ee": true,
                    })),
                )
                    .into_response());
            }
            _ => {}
        }
    }
    Ok(bad("thiếu trường 'file'"))
}

async fn files_quota_check(state: &AppState, user: Uuid, size: i64) -> Result<(), AppError> {
    crate::files::check_quota(&state.pool, user, size, state.config.file_quota_mb)
        .await
        .map_err(|e| AppError(anyhow::anyhow!(e)))
}

/// GET /api/v1/e2ee/files/{id}/download — trả ciphertext; client mở khoá
/// bằng DEK đã có trong bộ nhớ. Quyền như tải tệp thường.
pub async fn download_e2ee_file(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    let Some(f) = crate::files::file_of(&state.pool, id).await? else {
        return Ok(not_found());
    };
    if f.e2ee_space.is_none() {
        return Ok(bad("tệp không thuộc không gian E2EE"));
    }
    if f.owner_id != current.user.id && !current.can(crate::authz::FILE_MANAGE) {
        return Ok((
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "tệp không thuộc về bạn" })),
        )
            .into_response());
    }
    let bytes = state
        .files
        .get(&crate::files::blob_key(&f.checksum))
        .await
        .map_err(|e| AppError(anyhow::anyhow!(e)))?;
    // Không khai báo content-type thật — đây là ciphertext.
    let mut res = Response::new(axum::body::Body::from(bytes));
    let h = res.headers_mut();
    h.insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/octet-stream"),
    );
    h.insert(
        axum::http::header::CONTENT_DISPOSITION,
        axum::http::HeaderValue::from_static("attachment; filename=\"ciphertext.bin\""),
    );
    Ok(res)
}

/// GET /api/v1/e2ee/files/{id} — metadata ciphertext cho client: tên mã
/// hoá, kích thước, id không gian.
pub async fn get_e2ee_file(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    let Some(f) = crate::files::file_of(&state.pool, id).await? else {
        return Ok(not_found());
    };
    if f.owner_id != current.user.id && !current.can(crate::authz::FILE_MANAGE) {
        return Ok((
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "tệp không thuộc về bạn" })),
        )
            .into_response());
    }
    Ok(ok_json(json!({
        "id": f.id,
        "name": f.name,
        "e2ee_name_enc": f.e2ee_name_enc,
        "e2ee_space": f.e2ee_space,
        "size": f.size,
        "updated_at": f.updated_at,
    })))
}

// ---------- router ----------

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/e2ee", get(e2ee_state))
        .route("/api/v1/e2ee/devices", post(device_register))
        .route("/api/v1/e2ee/devices/{id}/revoke", post(device_revoke))
        .route("/api/v1/e2ee/devices/{id}/verify", post(device_verify))
        .route("/api/v1/e2ee/spaces", post(space_enable))
        .route(
            "/api/v1/e2ee/wrapped-deks",
            post(wrapped_dek_put).get(wrapped_deks_list),
        )
        .route("/api/v1/e2ee/backup", post(backup_put).get(backup_get))
        // Ciphertext của tệp riêng tư lớn hơn trần 2MB mặc định của axum.
        .route(
            "/api/v1/e2ee/files",
            post(upload_e2ee_file).layer(axum::extract::DefaultBodyLimit::max(64 * 1024 * 1024)),
        )
        .route("/api/v1/e2ee/files/{id}", get(get_e2ee_file))
        .route("/api/v1/e2ee/files/{id}/download", get(download_e2ee_file))
}
