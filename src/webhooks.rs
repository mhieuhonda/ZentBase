//! G8 — webhook: đẩy sự kiện tới URL cấu hình, ký HMAC-SHA256, retry theo
//! lịch backoff, tự tắt tạm khi lỗi kéo dài.
//!
//! Giao hàng qua outbox `webhook_deliveries`: handler nghiệp vụ chỉ xếp hàng
//! (qua `notify.rs`); worker nền quét các giao hàng đến hạn, POST kèm chữ ký
//! `X-ZentBase-Signature: sha256=…`, thất bại thì hẹn lại theo bậc thang
//! 15s → 1m → 5m → 15m → 1h rồi bỏ cuộc. Webhook có 10 lần giao hàng chết
//! liền nhau bị tắt tạm (is_active = false) và chủ sở hữu nhận thông báo.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Redirect, Response};
use axum::routing::{delete, get, post};
use axum::Router;
use hmac::{Hmac, Mac};
use rand_core::{OsRng, RngCore};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::Sha256;
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::audit;
use crate::authz::CurrentUser;
use crate::error::AppError;
use crate::state::AppState;
use crate::templates::{HtmlTemplate, UserView, WebhookView, WebhooksTemplate};

/// Sự kiện hiện có, dùng cho kiểm tra đầu vào và trang cấu hình.
pub const EVENTS: &[&str] = &[
    "record.created",
    "record.updated",
    "record.trashed",
    "record.restored",
    "structure.field_added",
    "structure.field_removed",
    "structure.table_renamed",
    "file.uploaded",
];

/// Lịch retry sau mỗi lần thất bại; hết mảng thì coi như chết.
const RETRY_SCHEDULE_SECS: &[i64] = &[15, 60, 300, 900, 3600];
/// Số lần giao hàng chết liền nhau trước khi tự tắt webhook.
const DISABLE_AFTER_DEAD: i32 = 10;
/// Số giao hàng mỗi vòng quét của worker.
const DELIVERY_BATCH: i64 = 25;

// ---------- mô hình ----------

#[derive(sqlx::FromRow)]
pub struct WebhookRow {
    pub id: Uuid,
    pub user_id: Uuid,
    pub name: String,
    pub url: String,
    pub is_active: bool,
}

/// Sinh khoá bí mật ngẫu nhiên cho từng webhook (dùng để ký HMAC).
fn new_secret() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Ký HMAC-SHA256 của body bằng secret của webhook.
fn sign_payload(secret: &str, body: &str) -> String {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC nhận mọi độ dài khoá");
    mac.update(body.as_bytes());
    let digest = mac.finalize().into_bytes();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Xếp hàng giao hàng tới mọi webhook đang bật, đăng ký đúng sự kiện, có
/// lọc theo bảng (record events) hoặc thuộc đúng chủ sở hữu (file events).
/// Bảng có nằm trong base E2EE không (V2-45) — false khi bảng/base không còn.
async fn table_base_e2ee(pool: &sqlx::PgPool, table_id: Uuid) -> bool {
    let base: Option<Uuid> = sqlx::query_scalar("select base_id from db_tables where id = $1")
        .bind(table_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();
    let Some(bid) = base else { return false };
    matches!(crate::e2ee::space_of(pool, "base", bid).await, Ok(Some(_)))
}

pub async fn enqueue_for_table(state: &AppState, table_id: Uuid, event: &str, payload: Value) {
    // V2-45: base E2EE không bao giờ enqueue webhook — ciphertext + metadata
    // không rời máy chủ tới URL ngoài (automation đã chặn, webhook thiếu).
    if table_base_e2ee(&state.pool, table_id).await {
        return;
    }
    // 3.2: re-check quyền lúc GIAO hàng (giống can_access_base): webhook của
    // user đã mất quyền với base của bảng không còn nhận payload bản ghi.
    let res = sqlx::query(
        "insert into webhook_deliveries (webhook_id, event, payload)
         select w.id, $1, $2::jsonb
         from webhooks w
         join db_tables t on t.id = $4
         join bases b on b.id = t.base_id
         where w.is_active
           and w.events @> $3::jsonb
           and (w.table_id is null or w.table_id = $4)
           and exists (select 1 from users u where u.id = w.user_id and u.is_active)
           and (
               w.user_id = b.owner_id
               or exists (
                   select 1 from user_roles ur
                   where ur.user_id = w.user_id and ur.base_id = t.base_id)
           )",
    )
    .bind(event)
    .bind(&payload)
    .bind(json!([event]))
    .bind(table_id)
    .execute(&state.pool)
    .await;
    if let Err(e) = res {
        tracing::warn!(%e, event, "xếp hàng webhook lỗi");
    }
}

/// Sự kiện cấp người dùng (file.uploaded): chỉ webhook của chính chủ tệp.
pub async fn enqueue_for_owner(state: &AppState, owner: Uuid, event: &str, payload: Value) {
    let res = sqlx::query(
        "insert into webhook_deliveries (webhook_id, event, payload)
         select w.id, $1, $2::jsonb
         from webhooks w
         where w.is_active and w.user_id = $3 and w.events @> $4::jsonb",
    )
    .bind(event)
    .bind(&payload)
    .bind(owner)
    .bind(json!([event]))
    .execute(&state.pool)
    .await;
    if let Err(e) = res {
        tracing::warn!(%e, event, "xếp hàng webhook lỗi");
    }
}

// ---------- worker giao hàng ----------

/// Vòng quét worker: giao các giao hàng đến hạn, hẹn retry hoặc chôn, và
/// tắt tạm webhook lỗi kéo dài.
pub async fn delivery_loop(state: AppState) {
    // V2-48: hàng claimed mồ côi (worker chết giữa chừng) về pending lại sau
    // 5 phút — không kẹt vĩnh viễn ở trạng thái không ai xử lý.
    let _ = sqlx::query(
        "update webhook_deliveries set status = 'pending'
         where status = 'claimed' and updated_at < now() - interval '5 minutes'",
    )
    .execute(&state.pool)
    .await;
    let client = webhook_client();
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        // claimed lâu quá 5 phút mà chưa xong = mồ côi lần chạy cũ.
        let _ = sqlx::query(
            "update webhook_deliveries set status = 'pending'
             where status = 'claimed' and updated_at < now() - interval '5 minutes'",
        )
        .execute(&state.pool)
        .await;
        if let Err(e) = run_one_round(&state, &client).await {
            tracing::warn!(%e, "vòng giao webhook lỗi");
        }
    }
}

/// HTTP client gửi webhook: không theo redirect. Guard chỉ xét URL khai báo
/// lúc tạo; một redirect 302 từ domain công cộng về 169.254.169.254 có thể
/// kéo payload (dữ liệu bản ghi + chữ ký) vào mạng nội bộ — chặn ngang.
pub fn webhook_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("không dựng được HTTP client cho webhook")
}

#[derive(sqlx::FromRow)]
struct DueRow {
    id: Uuid,
    webhook_id: Uuid,
    event: String,
    payload: Value,
    attempts: i32,
}

async fn run_one_round(state: &AppState, client: &reqwest::Client) -> sqlx::Result<()> {
    // V2-48: claim nguyên tử theo hàng — FOR UPDATE SKIP LOCKED + đổi trạng
    // thái ngay khi nhận (chuẩn imports.rs làm); hai instance cùng chạy
    // không còn double-delivery.
    let claimed: Vec<Uuid> = sqlx::query_scalar(
        "update webhook_deliveries set status = 'claimed', updated_at = now()
         where id in (
             select id from webhook_deliveries
             where status = 'pending' and next_attempt_at <= now()
             order by created_at
             limit $1
             for update skip locked
         )
         returning id",
    )
    .bind(DELIVERY_BATCH)
    .fetch_all(&state.pool)
    .await?;
    let due: Vec<DueRow> = if claimed.is_empty() {
        vec![]
    } else {
        sqlx::query_as::<_, DueRow>(
            "select id, webhook_id, event, payload, attempts
             from webhook_deliveries
             where id = any($1) and status = 'claimed'",
        )
        .bind(&claimed)
        .fetch_all(&state.pool)
        .await?
    };
    if claimed.is_empty() {
        return Ok(());
    }

    for d in due {
        // Webhook đã bị xoá / tắt trong lúc chờ → chôn luôn giao hàng.
        let hook: Option<WebhookRow> = sqlx::query_as::<_, WebhookRow>(
            "select id, user_id, name, url, is_active from webhooks where id = $1",
        )
        .bind(d.webhook_id)
        .fetch_optional(&state.pool)
        .await?;
        let Some(hook) = hook.filter(|h| h.is_active) else {
            let _ = sqlx::query(
                "update webhook_deliveries set status = 'dead', last_error = 'webhook bị tắt hoặc xoá'
                 where id = $1 and status = 'claimed'",
            )
            .bind(d.id)
            .execute(&state.pool)
            .await;
            continue;
        };

        let body = d.payload.to_string();
        // Soát lại URL ngay trước khi gửi: hook tạo trước khi có kiểm tra vẫn bị chặn.
        // 3.3: chặn thì đánh dấu dead NGAY — `continue` không update khiến
        // hàng đó được lấy lại mỗi vòng 10 giây, log spam + bảng phình vô hạn.
        if let Err(e) = crate::api::guard_outbound_url(&hook.url) {
            tracing::warn!(%e, "webhook {} bị chặn", d.webhook_id);
            let _ = sqlx::query(
                "update webhook_deliveries
                 set status = 'dead', last_error = $2
                 where id = $1 and status = 'claimed'",
            )
            .bind(d.id)
            .bind(format!("URL bị guard SSRF chặn: {e}"))
            .execute(&state.pool)
            .await;
            continue;
        }
        // V2-74: không có secret (webhook bị xoá / DB lỗi) → đánh lỗi để
        // vòng sau retry, không ký HMAC bằng khoá rỗng.
        let Some(secret) = secret_of(state, d.webhook_id).await else {
            let _ = sqlx::query(
                "update webhook_deliveries
                 set status = 'pending', last_error = 'chưa đọc được secret, sẽ thử lại',
                     attempts = attempts + 1
                 where id = $1 and status = 'claimed'",
            )
            .bind(d.id)
            .execute(&state.pool)
            .await;
            continue;
        };
        let signature = sign_payload(&secret, &body);
        let result = client
            .post(&hook.url)
            .header("Content-Type", "application/json")
            .header("X-ZentBase-Event", &d.event)
            .header("X-ZentBase-Delivery", d.id.to_string())
            .header("X-ZentBase-Signature", format!("sha256={signature}"))
            .body(body)
            .send()
            .await;

        match result {
            Ok(resp) if resp.status().is_success() => {
                sqlx::query(
                    "update webhook_deliveries
                     set status = 'done', delivered_at = now(), attempts = attempts + 1
                     where id = $1",
                )
                .bind(d.id)
                .execute(&state.pool)
                .await?;
                sqlx::query(
                    "update webhooks
                     set consecutive_failures = 0, last_delivery_at = now()
                     where id = $1",
                )
                .bind(d.webhook_id)
                .execute(&state.pool)
                .await?;
            }
            outcome => {
                let error = match &outcome {
                    Ok(resp) => format!("HTTP {}", resp.status()),
                    Err(e) => format!("lỗi kết nối: {e}"),
                };
                let attempts = d.attempts + 1;
                // V2-44: `<` làm mức 1h là code chết (chết sau 5 lần thay vì
                // 6); dùng <= khớp header module + migration 0016.
                if (attempts as usize) <= RETRY_SCHEDULE_SECS.len() {
                    let wait = RETRY_SCHEDULE_SECS[(attempts - 1) as usize];
                    sqlx::query(
                        "update webhook_deliveries
                         set attempts = $1, last_error = $2, status = 'pending',
                             next_attempt_at = now() + make_interval(secs => $3)
                         where id = $4",
                    )
                    .bind(attempts)
                    .bind(&error)
                    .bind(wait)
                    .bind(d.id)
                    .execute(&state.pool)
                    .await?;
                } else {
                    // Hết lịch retry → chôn, và đếm toward việc tự tắt.
                    sqlx::query(
                        "update webhook_deliveries
                         set status = 'dead', attempts = $1, last_error = $2
                         where id = $3",
                    )
                    .bind(attempts)
                    .bind(&error)
                    .bind(d.id)
                    .execute(&state.pool)
                    .await?;
                    let dead: i32 = sqlx::query_scalar(
                        "update webhooks
                         set consecutive_failures = consecutive_failures + 1,
                             last_delivery_at = now()
                         where id = $1
                         returning consecutive_failures",
                    )
                    .bind(d.webhook_id)
                    .fetch_one(&state.pool)
                    .await?;
                    if dead >= DISABLE_AFTER_DEAD {
                        sqlx::query(
                            "update webhooks set is_active = false, disabled_at = now()
                             where id = $1",
                        )
                        .bind(d.webhook_id)
                        .execute(&state.pool)
                        .await?;
                        // Thông báo chủ sở hữu để biết webhook vừa bị tắt.
                        let _ = sqlx::query(
                            "insert into notifications (user_id, kind, body, link)
                             values ($1, 'webhook_disabled', $2, '/app/webhooks')",
                        )
                        .bind(hook.user_id)
                        .bind(format!(
                            "Webhook “{}” đã bị tắt tạm sau {dead} lần giao hàng thất bại liên tiếp.",
                            hook.name
                        ))
                        .execute(&state.pool)
                        .await;
                    }
                }
            }
        }
    }
    Ok(())
}

/// Secret của một webhook (bảng riêng để không trả về trong API list).
/// V2-74: lỗi DB trả None — bên gọi SKIP + đánh dấu retry thay vì ký HMAC
/// bằng khoá rỗng rồi coi giao hàng "done" không log không retry.
async fn secret_of(state: &AppState, id: Uuid) -> Option<String> {
    let r = sqlx::query_scalar::<_, String>("select secret from webhooks where id = $1")
        .bind(id)
        .fetch_optional(&state.pool)
        .await;
    match r {
        Ok(Some(s)) => Some(s),
        Ok(None) => None,
        Err(e) => {
            tracing::warn!(%e, webhook = %id, "đọc secret webhook lỗi");
            None
        }
    }
}

// ---------- REST ----------

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/webhooks", get(list_api).post(create_api))
        .route("/api/v1/webhooks/{id}", delete(delete_api))
        .route("/api/v1/webhooks/{id}/toggle", post(toggle_api))
        .route("/api/v1/webhooks/{id}/test", post(test_api))
}

#[derive(sqlx::FromRow)]
pub struct WebhookApiRow {
    id: Uuid,
    name: String,
    url: String,
    events: Value,
    table_id: Option<Uuid>,
    is_active: bool,
    consecutive_failures: i32,
    disabled_at: Option<chrono::DateTime<chrono::Utc>>,
    created_at: chrono::DateTime<chrono::Utc>,
}

fn api_json(w: &WebhookApiRow) -> Value {
    json!({
        "id": w.id,
        "name": w.name,
        "url": w.url,
        "events": w.events,
        "table_id": w.table_id,
        "is_active": w.is_active,
        "consecutive_failures": w.consecutive_failures,
        "disabled_at": w.disabled_at.map(|v| v.to_rfc3339()),
        "created_at": w.created_at.to_rfc3339(),
    })
}

async fn list_of(pool: &PgPool, user: Uuid) -> Result<Vec<WebhookApiRow>, AppError> {
    let rows = sqlx::query_as::<_, WebhookApiRow>(
        "select id, name, url, events, table_id, is_active, consecutive_failures,
                disabled_at, created_at
         from webhooks where user_id = $1 order by created_at desc",
    )
    .bind(user)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

async fn list_api(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Response, AppError> {
    let hooks = list_of(&state.pool, current.user.id).await?;
    Ok(Json(json!({ "webhooks": hooks.iter().map(api_json).collect::<Vec<_>>() })).into_response())
}

#[derive(Deserialize)]
pub struct CreateWebhookBody {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub events: Vec<String>,
    /// Lọc tùy chọn theo bảng cho sự kiện record.
    #[serde(default)]
    pub table_id: Option<Uuid>,
}

/// Kiểm tra + tạo webhook cho một người dùng; trả về (hàng, secret hiển thị một lần).
pub async fn create_webhook(
    pool: &PgPool,
    user: Uuid,
    name: &str,
    url: &str,
    events: &[String],
    table_id: Option<Uuid>,
) -> Result<(WebhookApiRow, String), String> {
    let name = name.trim();
    let url = url.trim();
    if name.is_empty() || name.chars().count() > 60 {
        return Err("tên webhook cần 1–60 ký tự".into());
    }
    if !(url.starts_with("http://") || url.starts_with("https://")) || url.len() > 500 {
        return Err("URL cần bắt đầu bằng http:// hoặc https://, tối đa 500 ký tự".into());
    }
    // SSRF: webhook không được trỏ vào mạng nội bộ của chính máy chủ.
    crate::api::guard_outbound_url(url)?;
    let events: Vec<String> = events
        .iter()
        .map(|e| e.trim().to_owned())
        .filter(|e| !e.is_empty())
        .collect();
    if events.is_empty() {
        return Err("chọn ít nhất một sự kiện".into());
    }
    if let Some(bad) = events.iter().find(|e| !EVENTS.contains(&e.as_str())) {
        return Err(format!("sự kiện không hợp lệ: {bad}"));
    }
    if let Some(t) = table_id {
        // Bảng lọc phải là bảng người tạo có quyền ghi — nếu không, webhook
        // trở thành kênh đọc trộm dữ liệu bảng của người khác.
        let exists: Option<Uuid> = sqlx::query_scalar(
            "select t.id from db_tables t
             join bases b on b.id = t.base_id
             where t.id = $1 and (b.owner_id = $2 or exists (
                select 1 from user_roles ur
                join role_permissions rp on rp.role_id = ur.role_id
                where ur.user_id = $2 and ur.base_id is not distinct from b.id
                  and ur.base_id is not null))",
        )
        .bind(t)
        .bind(user)
        .fetch_optional(pool)
        .await
        .map_err(|e| format!("không kiểm tra được bảng: {e}"))?;
        if exists.is_none() {
            return Err("bảng lọc không tồn tại hoặc không thuộc quyền của bạn".into());
        }
    }
    let secret = new_secret();
    let row = sqlx::query_as::<_, WebhookApiRow>(
        "insert into webhooks (user_id, name, url, secret, events, table_id)
         values ($1, $2, $3, $4, $5::jsonb, $6)
         returning id, name, url, events, table_id, is_active, consecutive_failures,
                   disabled_at, created_at",
    )
    .bind(user)
    .bind(name)
    .bind(url)
    .bind(&secret)
    .bind(json!(events))
    .bind(table_id)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("không tạo được webhook: {e}"))?;
    Ok((row, secret))
}

async fn create_api(
    State(state): State<AppState>,
    current: CurrentUser,
    axum::Json(body): axum::Json<CreateWebhookBody>,
) -> Result<Response, AppError> {
    let (row, secret) = match create_webhook(
        &state.pool,
        current.user.id,
        &body.name,
        &body.url,
        &body.events,
        body.table_id,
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
        "webhook.created",
        &row.name,
        json!({ "webhook_id": row.id, "events": row.events, "via": "api" }),
        None,
    )
    .await?;
    // Secret hiển thị đúng một lần — người nhận dùng nó verify HMAC.
    Ok((
        StatusCode::CREATED,
        Json(json!({ "id": row.id, "secret": secret, "url": row.url })),
    )
        .into_response())
}

async fn delete_api(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    let rows = sqlx::query("delete from webhooks where id = $1 and user_id = $2")
        .bind(id)
        .bind(current.user.id)
        .execute(&state.pool)
        .await?;
    if rows.rows_affected() == 0 {
        return Ok((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "không có webhook" })),
        )
            .into_response());
    }
    audit(
        &state.pool,
        Some(current.user.id),
        "webhook.deleted",
        "",
        json!({ "webhook_id": id, "via": "api" }),
        None,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn toggle_api(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    let rows = sqlx::query(
        "update webhooks
         set is_active = not is_active,
             consecutive_failures = 0,
             disabled_at = null
         where id = $1 and user_id = $2",
    )
    .bind(id)
    .bind(current.user.id)
    .execute(&state.pool)
    .await?;
    if rows.rows_affected() == 0 {
        return Ok((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "không có webhook" })),
        )
            .into_response());
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Gửi một sự kiện thử (webhook.test) để kiểm tra URL + chữ ký mà không cần
/// chờ sự kiện thật.
async fn test_api(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    let hook: Option<WebhookRow> = sqlx::query_as::<_, WebhookRow>(
        "select id, user_id, name, url, is_active from webhooks where id = $1 and user_id = $2",
    )
    .bind(id)
    .bind(current.user.id)
    .fetch_optional(&state.pool)
    .await?;
    let Some(hook) = hook else {
        return Ok((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "không có webhook" })),
        )
            .into_response());
    };
    let payload = json!({
        "event": "webhook.test",
        "webhook_id": hook.id,
        "message": "Sự kiện thử của ZentBase",
        "at": chrono::Utc::now().to_rfc3339(),
    });
    // V2-74: secret đọc không được → báo lỗi người dùng, không ký rỗng.
    let Some(secret) = secret_of(&state, hook.id).await else {
        return Ok((
            StatusCode::INTERNAL_SERVER_ERROR,
            axum::Json(serde_json::json!({ "error": "không đọc được secret webhook, thử lại" })),
        )
            .into_response());
    };
    let body = payload.to_string();
    let signature = sign_payload(&secret, &body);
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| AppError(anyhow::anyhow!("không dựng được HTTP client: {e}")))?;
    let outcome = client
        .post(&hook.url)
        .header("Content-Type", "application/json")
        .header("X-ZentBase-Event", "webhook.test")
        .header("X-ZentBase-Signature", format!("sha256={signature}"))
        .body(body)
        .send()
        .await;
    let ok = matches!(&outcome, Ok(r) if r.status().is_success());
    Ok(Json(json!({
        "delivered": ok,
        "status": match &outcome { Ok(r) => r.status().as_u16(), Err(_) => 0 },
    }))
    .into_response())
}

// ---------- web ----------

pub async fn page(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Response, AppError> {
    render_page(&state, &current, String::new()).await
}

async fn render_page(
    state: &AppState,
    current: &CurrentUser,
    error: String,
) -> Result<Response, AppError> {
    let hooks = list_of(&state.pool, current.user.id).await?;
    let views = hooks
        .iter()
        .map(|h| WebhookView {
            id: h.id.to_string(),
            name: h.name.clone(),
            url: h.url.clone(),
            events: h
                .events
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
            table_id: h.table_id.map(|t| t.to_string()).unwrap_or_default(),
            is_active: h.is_active,
            disabled_note: h
                .disabled_at
                .map(|d| format!("tắt tạm từ {}", d.format("%Y-%m-%d %H:%M UTC")))
                .unwrap_or_default(),
        })
        .collect();
    Ok(HtmlTemplate(WebhooksTemplate {
        user: user_view(current),
        hooks: views,
        error,
    })
    .into_response())
}

/// Thông tin người dùng cho shell — giống các trang web khác.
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

pub async fn create_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    axum::extract::RawForm(raw): axum::extract::RawForm,
) -> Result<Response, AppError> {
    // Checkbox nhiều giá trị → gộp tay như panel (form lặp tên events[]).
    let mut form: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    for (k, v) in form_urlencoded::parse(raw.as_ref()) {
        form.entry(k.into_owned()).or_default().push(v.into_owned());
    }
    let name = form
        .get("name")
        .and_then(|v| v.first().cloned())
        .unwrap_or_default();
    let url = form
        .get("url")
        .and_then(|v| v.first().cloned())
        .unwrap_or_default();
    let events = form.get("events").cloned().unwrap_or_default();
    let table_id = form
        .get("table_id")
        .and_then(|v| v.first().cloned())
        .and_then(|s| Uuid::parse_str(&s).ok());
    match create_webhook(&state.pool, current.user.id, &name, &url, &events, table_id).await {
        Ok((row, _secret)) => {
            audit(
                &state.pool,
                Some(current.user.id),
                "webhook.created",
                &row.name,
                json!({ "webhook_id": row.id, "via": "account" }),
                None,
            )
            .await?;
            Ok(Redirect::to("/app/webhooks").into_response())
        }
        Err(e) => render_page(&state, &current, e).await,
    }
}

pub async fn toggle_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    sqlx::query(
        "update webhooks
         set is_active = not is_active, consecutive_failures = 0, disabled_at = null
         where id = $1 and user_id = $2",
    )
    .bind(id)
    .bind(current.user.id)
    .execute(&state.pool)
    .await?;
    Ok(Redirect::to("/app/webhooks").into_response())
}

pub async fn delete_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    sqlx::query("delete from webhooks where id = $1 and user_id = $2")
        .bind(id)
        .bind(current.user.id)
        .execute(&state.pool)
        .await?;
    Ok(Redirect::to("/app/webhooks").into_response())
}

pub async fn test_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    test_api(State(state), current, Path(id)).await
}
