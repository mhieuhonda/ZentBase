//! G8 — API token cá nhân: đặt tên, phạm vi đọc / ghi, hết hạn, thu hồi.
//!
//! Token có dạng `zt_…` và chỉ hiển thị một lần khi tạo; server chỉ lưu
//! SHA-256. Token xác thực qua `Authorization: Bearer` ở middleware của
//! `/api/v1` và đi qua cùng tầng phân quyền như phiên đăng nhập thường.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Redirect, Response};
use rand_core::{OsRng, RngCore};
use serde::Deserialize;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::audit;
use crate::authz::CurrentUser;
use crate::error::AppError;
use crate::state::AppState;
use crate::templates::HtmlTemplate;

/// Độ dài tên token hợp lệ.
const NAME_MAX: usize = 60;

// ---------- mô hình ----------

#[derive(sqlx::FromRow)]
pub struct TokenRow {
    pub id: Uuid,
    pub name: String,
    pub prefix: String,
    pub scopes: serde_json::Value,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub last_used_at: Option<chrono::DateTime<chrono::Utc>>,
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Cột có trong select; công dụng lọc đã xảy ra trong SQL.
    #[allow(dead_code)]
    pub revoked_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// Sinh token mới: `zt_` + 64 ký tự hex (32 byte ngẫu nhiên).
fn new_token() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    let mut out = String::from("zt_");
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn sha256_hex(s: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut out = String::with_capacity(64);
    for b in Sha256::digest(s.as_bytes()) {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Tạo token cho một người dùng; trả về (hàng, token đầy đủ để hiển thị một lần).
/// Trần hạn token (V2-8): token là cửa sau chạy không cần phiên — không để
/// "không hết hạn" như trước đây, trần 1 năm cho tác vụ tích hợp dài hạn.
pub const TOKEN_MAX_DAYS: i64 = 365;
/// Hạn mặc định khi người dùng bỏ trống ô số ngày.
pub const TOKEN_DEFAULT_DAYS: i64 = 30;

/// Thu hồi toàn bộ token của một người dùng (V2-9): gọi khi vô hiệu hoá tài
/// khoản — activate lại sau đó không "hồi sinh" cửa sau đã bị đóng.
pub async fn revoke_all_for_user(pool: &PgPool, user: Uuid) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "update api_tokens set revoked_at = now()
         where user_id = $1 and revoked_at is null",
    )
    .bind(user)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn create_token(
    pool: &PgPool,
    user: Uuid,
    name: &str,
    write: bool,
    expires_in_days: Option<i64>,
) -> Result<(TokenRow, String), String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > NAME_MAX {
        return Err(format!("tên token cần 1–{NAME_MAX} ký tự"));
    }
    if let Some(d) = expires_in_days {
        if !(1..=TOKEN_MAX_DAYS).contains(&d) {
            return Err(format!("số ngày hết hạn cần từ 1 đến {TOKEN_MAX_DAYS}"));
        }
    }
    let token = new_token();
    let scopes = if write {
        json!(["read", "write"])
    } else {
        json!(["read"])
    };
    // V2-8: token bắt buộc có hạn — không còn "vĩnh viễn". Bỏ trống thì lấy
    // mặc định 30 ngày; trần 365 ngày, form gửi số lạ bị kẹp lại thay vì panic.
    let d = expires_in_days
        .unwrap_or(TOKEN_DEFAULT_DAYS)
        .clamp(1, TOKEN_MAX_DAYS);
    let expires = Some(chrono::Utc::now() + chrono::Duration::days(d));
    let row = sqlx::query_as::<_, TokenRow>(
        "insert into api_tokens (user_id, name, token_hash, prefix, scopes, expires_at)
         values ($1, $2, $3, $4, $5::jsonb, $6)
         returning id, name, prefix, scopes, created_at, last_used_at, expires_at, revoked_at",
    )
    .bind(user)
    .bind(name)
    .bind(sha256_hex(&token))
    .bind(&token[..12.min(token.len())])
    .bind(&scopes)
    .bind(expires)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("không tạo được token: {e}"))?;
    Ok((row, token))
}

/// Danh sách token còn hiệu lực của một người dùng.
pub async fn list_tokens(pool: &PgPool, user: Uuid) -> Result<Vec<TokenRow>, AppError> {
    let rows = sqlx::query_as::<_, TokenRow>(
        "select id, name, prefix, scopes, created_at, last_used_at, expires_at, revoked_at
         from api_tokens where user_id = $1 and revoked_at is null
         order by created_at desc",
    )
    .bind(user)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Thu hồi token; chỉ token của chính người dùng mới.
pub async fn revoke_token(pool: &PgPool, user: Uuid, id: Uuid) -> Result<bool, AppError> {
    let rows = sqlx::query(
        "update api_tokens set revoked_at = now()
         where id = $1 and user_id = $2 and revoked_at is null",
    )
    .bind(id)
    .bind(user)
    .execute(pool)
    .await?;
    Ok(rows.rows_affected() > 0)
}

fn token_json(t: &TokenRow) -> serde_json::Value {
    json!({
        "id": t.id,
        "name": t.name,
        "prefix": t.prefix,
        "scopes": t.scopes,
        "created_at": t.created_at.to_rfc3339(),
        "last_used_at": t.last_used_at.map(|v| v.to_rfc3339()),
        "expires_at": t.expires_at.map(|v| v.to_rfc3339()),
    })
}

// ---------- REST ----------

#[derive(Deserialize)]
pub struct CreateTokenBody {
    pub name: String,
    #[serde(default)]
    pub write: bool,
    /// Số ngày tới hạn; bỏ trống = không hết hạn.
    #[serde(default)]
    pub expires_in_days: Option<i64>,
}

pub async fn list_api(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Response, AppError> {
    let tokens = list_tokens(&state.pool, current.user.id).await?;
    Ok(
        Json(json!({ "tokens": tokens.iter().map(token_json).collect::<Vec<_>>() }))
            .into_response(),
    )
}

pub async fn create_api(
    State(state): State<AppState>,
    current: CurrentUser,
    axum::Json(body): axum::Json<CreateTokenBody>,
) -> Result<Response, AppError> {
    let (row, token) = match create_token(
        &state.pool,
        current.user.id,
        &body.name,
        body.write,
        body.expires_in_days,
    )
    .await
    {
        Ok(v) => v,
        Err(e) => {
            return Ok((
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({ "error": e })),
            )
                .into_response())
        }
    };
    audit(
        &state.pool,
        Some(current.user.id),
        "api_token.created",
        &row.name,
        json!({ "token_id": row.id, "write": body.write, "via": "api" }),
        None,
    )
    .await?;
    // Token đầy đủ hiển thị đúng một lần ở đây.
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": row.id,
            "token": token,
            "scopes": row.scopes,
            "expires_at": row.expires_at.map(|v| v.to_rfc3339()),
        })),
    )
        .into_response())
}

pub async fn revoke_api(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !revoke_token(&state.pool, current.user.id, id).await? {
        return Ok((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "token không tồn tại hoặc đã thu hồi" })),
        )
            .into_response());
    }
    audit(
        &state.pool,
        Some(current.user.id),
        "api_token.revoked",
        "",
        json!({ "token_id": id, "via": "api" }),
        None,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

// ---------- web (trang tài khoản) ----------

#[derive(Deserialize)]
pub struct TokenForm {
    pub name: String,
    /// on = đọc + ghi; bỏ trống = chỉ đọc.
    #[serde(default)]
    pub write: Option<String>,
    #[serde(default)]
    pub expires_in_days: Option<String>,
}

/// Tạo token từ form tài khoản. Server chỉ lưu SHA-256 nên token hiển thị
/// đúng một lần ngay trong phản hồi này — sau đó không bao giờ đọc lại được.
pub async fn token_create_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    axum::Form(form): axum::Form<TokenForm>,
) -> Result<Response, AppError> {
    // Ô ngày hết hạn: trống = không hết hạn; giá trị parse không được thì
    // báo ngay thay vì âm thầm hiểu là "không hết hạn".
    let expires = match form.expires_in_days.as_deref() {
        None => None,
        Some(s) if s.trim().is_empty() => None,
        Some(s) => Some(
            s.trim()
                .parse::<i64>()
                .map_err(|_| AppError(anyhow::anyhow!("số ngày hết hạn cần là số nguyên")))?,
        ),
    };
    match create_token(
        &state.pool,
        current.user.id,
        &form.name,
        form.write.as_deref() == Some("on"),
        expires,
    )
    .await
    {
        Ok((_row, token)) => {
            audit(
                &state.pool,
                Some(current.user.id),
                "api_token.created",
                form.name.trim(),
                json!({ "via": "account" }),
                None,
            )
            .await?;
            // Render lại trang tài khoản kèm token một lần (không redirect:
            // kẻo mất plaintext vì DB chỉ có băm).
            Ok(
                crate::routes::account_page_with_token(&state, &current, token)
                    .await
                    .map(HtmlTemplate)
                    .into_response(),
            )
        }
        Err(_) => Ok(Redirect::to("/app/account?err=token_invalid").into_response()),
    }
}

pub async fn token_revoke_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !revoke_token(&state.pool, current.user.id, id).await? {
        return Ok(Redirect::to("/app/account?err=token_missing").into_response());
    }
    audit(
        &state.pool,
        Some(current.user.id),
        "api_token.revoked",
        "",
        json!({ "token_id": id, "via": "account" }),
        None,
    )
    .await?;
    Ok(Redirect::to("/app/account?ok=token_revoked").into_response())
}
