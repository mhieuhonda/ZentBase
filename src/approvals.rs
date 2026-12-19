//! G17 — luồng phê duyệt: thao tác nhạy cảm (xoá nhiều bản ghi, đổi cấu trúc
//! bảng, thu hồi khoá thiết bị người khác) chờ người duyệt xác nhận trước khi
//! thực sự chạy.
//!
//! Chính sách theo loại thao tác (`approval_policies`): ai duyệt, ai dự phòng,
//! ngưỡng số bản ghi, thời hạn một lượt duyệt. Approver vắng mặt (khoảng thời
//! gian khai báo) thì yêu cầu mới chuyển thẳng cho người dự phòng; hết hạn mà
//! chưa ai duyệt thì tự chuyển người dự phòng đúng một lần, hết nữa thì huỷ.
//! Mọi lượt duyệt, ủy quyền và lần thực thi đều ghi audit log; kết quả báo về
//! người yêu cầu qua bảng thông báo hiện có.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::auth::audit;
use crate::authz::CurrentUser;
use crate::error::AppError;
use crate::state::AppState;
use crate::templates::{ApprovalItemView, ApprovalsTemplate, HtmlTemplate, PolicyView, UserView};

/// Ba loại thao tác nhạy cảm cần phê duyệt.
pub const KINDS: &[&str] = &["records.bulk_trash", "structure.change", "device.revoke"];

pub fn kind_label(k: &str) -> &'static str {
    match k {
        "records.bulk_trash" => "Xoá nhiều bản ghi",
        "structure.change" => "Đổi cấu trúc bảng",
        "device.revoke" => "Thu hồi khoá thiết bị",
        _ => "Thao tác",
    }
}

/// Thời hạn mặc định của một lượt duyệt (giờ) khi cấu hình lần đầu.
const DEFAULT_TTL_HOURS: i32 = 48;

// ---------- mô hình ----------

#[derive(sqlx::FromRow)]
pub struct PolicyRow {
    /// Dòng từ DB, id không đọc trực tiếp.
    #[allow(dead_code)]
    pub id: Uuid,
    pub kind: String,
    pub is_enabled: bool,
    pub threshold: i32,
    pub approver_id: Uuid,
    pub delegate_id: Option<Uuid>,
    pub away_until: Option<chrono::DateTime<chrono::Utc>>,
    pub ttl_hours: i32,
}

pub async fn policy_of(pool: &sqlx::PgPool, kind: &str) -> Result<Option<PolicyRow>, AppError> {
    let row = sqlx::query_as::<_, PolicyRow>(
        "select id, kind, is_enabled, threshold, approver_id, delegate_id, away_until, ttl_hours
         from approval_policies where kind = $1",
    )
    .bind(kind)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Lưu / cập nhật chính sách của một loại thao tác (chỉ quản trị viên).
#[allow(clippy::too_many_arguments)]
pub async fn save_policy(
    pool: &sqlx::PgPool,
    kind: &str,
    is_enabled: bool,
    threshold: i32,
    approver_id: Uuid,
    delegate_id: Option<Uuid>,
    away_until: Option<chrono::DateTime<chrono::Utc>>,
    ttl_hours: i32,
) -> Result<(), String> {
    if !KINDS.contains(&kind) {
        return Err(format!("loại thao tác {kind} không hỗ trợ"));
    }
    if !(1..=100000).contains(&threshold) {
        return Err("ngưỡng cần trong khoảng 1–100000 bản ghi".into());
    }
    if !(1..=720).contains(&ttl_hours) {
        return Err("thời hạn lượt duyệt cần 1–720 giờ".into());
    }
    if delegate_id == Some(approver_id) {
        return Err("người dự phòng phải khác người duyệt".into());
    }
    let res = sqlx::query(
        "insert into approval_policies
             (kind, is_enabled, threshold, approver_id, delegate_id, away_until, ttl_hours, updated_at)
         values ($1, $2, $3, $4, $5, $6, $7, now())
         on conflict (kind) do update set
             is_enabled = $2, threshold = $3, approver_id = $4,
             delegate_id = $5, away_until = $6, ttl_hours = $7, updated_at = now()",
    )
    .bind(kind)
    .bind(is_enabled)
    .bind(threshold)
    .bind(approver_id)
    .bind(delegate_id)
    .bind(away_until)
    .bind(ttl_hours)
    .execute(pool)
    .await;
    match res {
        Ok(_) => Ok(()),
        Err(e) => Err(format!("không lưu được chính sách: {e}")),
    }
}

// ---------- tạo yêu cầu ----------

/// Tạo một yêu cầu phê duyệt: phân công người duyệt (xét cả khoảng vắng mặt),
/// hẹn thời hạn, báo người giữ lượt và ghi audit.
pub async fn request(
    state: &AppState,
    kind: &str,
    table_id: Option<Uuid>,
    summary: &str,
    payload: Value,
    requested_by: Uuid,
) -> Result<Uuid, AppError> {
    let policy = policy_of(&state.pool, kind).await?.ok_or_else(|| {
        AppError(anyhow::anyhow!(
            "chưa cấu hình chính sách phê duyệt cho {kind}"
        ))
    })?;
    // Vắng mặt đúng lúc yêu cầu đến → người dự phòng nhận ngay.
    let away = policy
        .away_until
        .map(|t| t > chrono::Utc::now())
        .unwrap_or(false);
    let (assigned, transferred) = match (away, policy.delegate_id) {
        (true, Some(delegate)) => (delegate, true),
        _ => (policy.approver_id, false),
    };
    let id = sqlx::query_scalar(
        "insert into approval_requests
             (kind, table_id, summary, payload, requested_by, approver_id, delegate_id,
              assigned_to, transfer_count, expires_at)
         values ($1, $2, $3, $4::jsonb, $5, $6, $7, $8, $9, now() + make_interval(hours => $10))
         returning id",
    )
    .bind(kind)
    .bind(table_id)
    .bind(summary)
    .bind(&payload)
    .bind(requested_by)
    .bind(policy.approver_id)
    .bind(policy.delegate_id)
    .bind(assigned)
    .bind(if transferred { 1 } else { 0 })
    .bind(policy.ttl_hours)
    .fetch_one(&state.pool)
    .await?;
    notify_user(
        &state.pool,
        assigned,
        "approval",
        &format!("Việc chờ bạn duyệt: {summary}"),
        "/app/approvals",
    )
    .await;
    audit(
        &state.pool,
        Some(requested_by),
        "approval.requested",
        summary,
        json!({ "approval_id": id, "kind": kind, "assigned_to": assigned,
                "delegated_at_request": transferred }),
        None,
    )
    .await?;
    if transferred {
        audit(
            &state.pool,
            Some(requested_by),
            "approval.delegated",
            summary,
            json!({ "approval_id": id, "to": assigned, "reason": "approver_vang_mat" }),
            None,
        )
        .await?;
    }
    Ok(id)
}

async fn notify_user(pool: &sqlx::PgPool, user: Uuid, kind: &str, body: &str, link: &str) {
    // V2-77: bỏ notification cho tài khoản đã vô hiệu — người đó không bao
    // giờ đọc (read_at NULL), ngoài vòng dọn 30 ngày, cộng dồn vô hạn.
    let active: bool = sqlx::query_scalar("select is_active from users where id = $1")
        .bind(user)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .unwrap_or(false);
    if !active {
        return;
    }
    let _ = sqlx::query(
        "insert into notifications (user_id, kind, body, link) values ($1, $2, $3, $4)",
    )
    .bind(user)
    .bind(kind)
    .bind(body)
    .bind(link)
    .execute(pool)
    .await;
}

// ---------- xoá nhiều bản ghi (ngưỡng + phê duyệt) ----------

/// Kết quả gọi xoá nhiều bản ghi.
pub enum BulkOutcome {
    /// Xoá thẳng (dưới ngưỡng hoặc chưa bật chính sách).
    Executed(usize),
    /// Cần người duyệt: trả về id yêu cầu, chưa xoá bản ghi nào.
    AwaitingApproval(Uuid),
}

/// Xoá nhiều bản ghi: dưới ngưỡng (hoặc chưa bật chính sách) thì chạy thẳng
/// như xoá lẻ; đạt ngưỡng thì dựng yêu cầu phê duyệt và không đụng dữ liệu.
pub async fn bulk_trash(
    state: &AppState,
    actor: Uuid,
    table_id: Uuid,
    ids: &[Uuid],
) -> Result<BulkOutcome, AppError> {
    if ids.is_empty() {
        return Err(AppError(anyhow::anyhow!("danh sách bản ghi rỗng")));
    }
    let ids: Vec<Uuid> = {
        let mut v = ids.to_vec();
        v.sort();
        v.dedup();
        v
    };
    if let Some(p) = policy_of(&state.pool, "records.bulk_trash").await? {
        if p.is_enabled && ids.len() >= p.threshold as usize {
            let summary = format!(
                "{} xoá {} bản ghi",
                kind_label("records.bulk_trash"),
                ids.len()
            );
            let id = request(
                state,
                "records.bulk_trash",
                Some(table_id),
                &summary,
                json!({ "table_id": table_id, "ids": ids }),
                actor,
            )
            .await?;
            return Ok(BulkOutcome::AwaitingApproval(id));
        }
    }
    let n = execute_bulk_trash(state, actor, table_id, &ids).await?;
    Ok(BulkOutcome::Executed(n))
}

/// Thực thi xoá nhiều bản ghi — dùng cho cả đường chạy thẳng lẫn sau khi duyệt.
pub async fn execute_bulk_trash(
    state: &AppState,
    actor: Uuid,
    table_id: Uuid,
    ids: &[Uuid],
) -> Result<usize, AppError> {
    let schema = state
        .meta
        .schema(&state.pool, table_id)
        .await?
        .ok_or_else(|| AppError(anyhow::anyhow!("bảng không tồn tại")))?;
    let actor_name = user_display(&state.pool, actor).await;
    let mut n = 0;
    for id in ids {
        if crate::records_extra::trash_record(&state.pool, Some(actor), &schema, *id).await? {
            n += 1;
            crate::notify::record_changed(state, table_id, "trashed", *id, actor, &actor_name)
                .await;
        }
    }
    Ok(n)
}

// ---------- chặn cấu trúc bảng khi bật phê duyệt ----------

/// Handler cấu trúc (thêm / xoá trường, đổi tên / xoá bảng) gọi trước khi
/// thực thi: chính sách đang bật thì dựng yêu cầu và trả về response 202 để
/// handler trả luôn; None nghĩa là chạy thẳng.
pub async fn guard_structure(
    state: &AppState,
    current: &CurrentUser,
    op: &str,
    table_id: Uuid,
    payload: Value,
) -> Result<Option<Response>, AppError> {
    let Some(p) = policy_of(&state.pool, "structure.change").await? else {
        return Ok(None);
    };
    if !p.is_enabled {
        return Ok(None);
    }
    let summary = format!("{} — {}", kind_label("structure.change"), op_label(op));
    let id = request(
        state,
        "structure.change",
        Some(table_id),
        &summary,
        json!({ "op": op, "table_id": table_id, "params": payload }),
        current.user.id,
    )
    .await?;
    Ok(Some(
        (
            StatusCode::ACCEPTED,
            Json(json!({
                "approval_id": id,
                "status": "awaiting_approval",
                "message": "Thao tác cấu trúc đang chờ phê duyệt — chưa thay đổi gì.",
            })),
        )
            .into_response(),
    ))
}

pub fn op_label(op: &str) -> &'static str {
    match op {
        "field.add" => "thêm trường",
        "field.remove" => "xoá trường",
        "table.rename" => "đổi tên bảng",
        "table.drop" => "xoá bảng",
        _ => "đổi cấu trúc",
    }
}

// ---------- phê duyệt / từ chối ----------

/// Người được phân công duyệt hoặc từ chối kèm lý do. Chỉ đúng người đang
/// giữ lượt (hoặc người dự phòng sau khi chuyển) mới quyết được.
pub async fn decide(
    state: &AppState,
    approval_id: Uuid,
    user: Uuid,
    approve: bool,
    note: &str,
) -> Result<(), String> {
    let row: Option<(Uuid, String, String, Uuid, Value, String)> = sqlx::query_as(
        "select id, kind, summary, assigned_to, payload, status
         from approval_requests where id = $1",
    )
    .bind(approval_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| format!("không đọc được yêu cầu: {e}"))?;
    let Some((id, kind, summary, assigned_to, payload, status)) = row else {
        return Err("yêu cầu phê duyệt không tồn tại".into());
    };
    if status != "pending" {
        return Err(format!("yêu cầu đã được xử lý ({status})"));
    }
    // Người tạo yêu cầu không được tự duyệt yêu cầu của mình.
    let self_requested = sqlx::query_scalar::<_, bool>(
        "select exists (select 1 from approval_requests where id = $1 and requested_by = $2)",
    )
    .bind(approval_id)
    .bind(user)
    .fetch_one(&state.pool)
    .await
    .map_err(|e| format!("không đọc được yêu cầu: {e}"))?;
    if self_requested {
        return Err("không thể tự duyệt yêu cầu do mình tạo".into());
    }
    if assigned_to != user {
        return Err("chỉ người đang giữ lượt duyệt được xác nhận".into());
    }
    let note = note.trim().chars().take(500).collect::<String>();
    if !approve {
        let rows = sqlx::query(
            "update approval_requests
             set status = 'rejected', decision_note = $2, decided_by = $3, decided_at = now()
             where id = $1 and status = 'pending'",
        )
        .bind(id)
        .bind(&note)
        .bind(user)
        .execute(&state.pool)
        .await
        .map_err(|e| format!("không ghi được quyết định: {e}"))?;
        if rows.rows_affected() == 0 {
            return Err("yêu cầu vừa bị người khác xử lý".into());
        }
        audit(
            &state.pool,
            Some(user),
            "approval.rejected",
            &summary,
            json!({ "approval_id": id, "kind": kind, "note": note }),
            None,
        )
        .await
        .ok();
        let requester: Option<Uuid> =
            sqlx::query_scalar("select requested_by from approval_requests where id = $1")
                .bind(id)
                .fetch_optional(&state.pool)
                .await
                .ok()
                .flatten();
        if let Some(req) = requester {
            let reason = if note.is_empty() {
                String::new()
            } else {
                format!(" (lý do: {note})")
            };
            notify_user(
                &state.pool,
                req,
                "approval",
                &format!("Yêu cầu “{summary}” bị từ chối{reason}"),
                "/app/approvals",
            )
            .await;
        }
        return Ok(());
    }

    // 3.14 + V2-49: chốt ATOMIC "approving" TRƯỚC khi chạy payload —
    // hai decide đồng thời: bên thắng UPDATE, bên thua trả lỗi ngay, payload
    // chạy đúng một lần; expiry_loop cũng cạnh tranh cùng cột này nên "expired
    // sau khi đã thực thi" không còn xảy ra (audit phản ánh đúng sự thật).
    let claimed = sqlx::query(
        "update approval_requests
         set status = 'approving', decided_by = $2, decided_at = now()
         where id = $1 and status = 'pending'",
    )
    .bind(id)
    .bind(user)
    .execute(&state.pool)
    .await
    .map_err(|e| format!("không ghi được quyết định: {e}"))?;
    if claimed.rows_affected() == 0 {
        return Err("yêu cầu vừa bị người khác xử lý".into());
    }
    // Duyệt → thực thi payload; lỗi thực thi không hoàn nguyên quyết định.
    let requester: Uuid =
        sqlx::query_scalar("select requested_by from approval_requests where id = $1")
            .bind(id)
            .fetch_one(&state.pool)
            .await
            .map_err(|e| format!("không đọc được người yêu cầu: {e}"))?;
    let result = execute_payload(state, &kind, &payload, requester).await;
    let (new_status, error) = match &result {
        Ok(()) => ("executed", String::new()),
        Err(e) => ("failed", e.clone()),
    };
    let rows = sqlx::query(
        "update approval_requests
         set status = $2, decision_note = $3, decided_by = $4, decided_at = now(), error = $5
         where id = $1 and status = 'approving'",
    )
    .bind(id)
    .bind(new_status)
    .bind(&note)
    .bind(user)
    .bind(&error)
    .execute(&state.pool)
    .await
    .map_err(|e| format!("không ghi được quyết định: {e}"))?;
    if rows.rows_affected() == 0 {
        return Err("yêu cầu vừa bị người khác xử lý".into());
    }
    audit(
        &state.pool,
        Some(user),
        "approval.approved",
        &summary,
        json!({ "approval_id": id, "kind": kind, "note": note }),
        None,
    )
    .await
    .ok();
    audit(
        &state.pool,
        Some(user),
        if new_status == "executed" {
            "approval.executed"
        } else {
            "approval.failed"
        },
        &summary,
        json!({ "approval_id": id, "kind": kind, "error": error }),
        None,
    )
    .await
    .ok();
    let requester: Option<Uuid> =
        sqlx::query_scalar("select requested_by from approval_requests where id = $1")
            .bind(id)
            .fetch_optional(&state.pool)
            .await
            .ok()
            .flatten();
    if let Some(req) = requester {
        let body = if new_status == "executed" {
            format!("Yêu cầu “{summary}” đã được duyệt và thực thi.")
        } else {
            format!("Yêu cầu “{summary}” được duyệt nhưng thực thi lỗi: {error}")
        };
        notify_user(&state.pool, req, "approval", &body, "/app/approvals").await;
    }
    result
}

/// Thực thi payload của một yêu cầu đã duyệt; `requester` là người đề xuất
/// (actor cho thao tác dữ liệu khi thực thi).
async fn execute_payload(
    state: &AppState,
    kind: &str,
    payload: &Value,
    requester: Uuid,
) -> Result<(), String> {
    match kind {
        "records.bulk_trash" => {
            let table_id = payload
                .get("table_id")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok())
                .ok_or("thiếu bảng")?;
            let ids: Vec<Uuid> = payload
                .get("ids")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().and_then(|s| Uuid::parse_str(s).ok()))
                        .collect()
                })
                .ok_or("thiếu danh sách bản ghi")?;
            execute_bulk_trash(state, requester, table_id, &ids)
                .await
                .map(|_| ())
                .map_err(|e| format!("{e:#}"))
        }
        "structure.change" => {
            let op = payload.get("op").and_then(Value::as_str).unwrap_or("");
            let table_id = payload
                .get("table_id")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok())
                .ok_or("thiếu bảng")?;
            let params = payload.get("params").cloned().unwrap_or(json!({}));
            match op {
                "field.add" => {
                    crate::data::add_field(&state.pool, table_id, &field_def_of(&params)?)
                        .await
                        .map_err(|e| format!("{e:#}"))?;
                }
                "field.remove" => {
                    let fid = params
                        .get("field_id")
                        .and_then(Value::as_str)
                        .and_then(|s| Uuid::parse_str(s).ok())
                        .ok_or("thiếu trường")?;
                    crate::data::remove_field(&state.pool, table_id, fid)
                        .await
                        .map_err(|e| format!("{e:#}"))?;
                }
                "table.rename" => {
                    let name = params
                        .get("name")
                        .and_then(Value::as_str)
                        .ok_or("thiếu tên")?;
                    crate::data::rename_table(&state.pool, table_id, name)
                        .await
                        .map_err(|e| format!("{e:#}"))?;
                }
                "table.drop" => {
                    crate::data::drop_table(&state.pool, table_id)
                        .await
                        .map_err(|e| format!("{e:#}"))?;
                }
                other => return Err(format!("thao tác cấu trúc lạ: {other}")),
            }
            // Cấu trúc đổi xong: huỷ cache schema (G10) và báo realtime.
            state.meta.invalidate_schema(table_id);
            let actor_name = user_display(&state.pool, requester).await;
            let kind_ev = match op {
                "field.add" => "field_added",
                "field.remove" => "field_removed",
                "table.rename" => "table_renamed",
                "table.drop" => "table_dropped",
                _ => "structure_changed",
            };
            crate::notify::structure_changed(state, table_id, kind_ev, requester, &actor_name)
                .await;
            Ok(())
        }
        "device.revoke" => {
            let target = payload
                .get("user_id")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok())
                .ok_or("thiếu người dùng")?;
            let device = payload
                .get("device_id")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok())
                .ok_or("thiếu thiết bị")?;
            let spaces = crate::e2ee::revoke_device(&state.pool, target, device)
                .await
                .map_err(|e| format!("{e:#}"))?;
            if spaces.is_empty() {
                return Err("thiết bị không tồn tại hoặc đã bị thu hồi".into());
            }
            Ok(())
        }
        other => Err(format!("loại yêu cầu lạ: {other}")),
    }
}

/// Dựng lại FieldDef từ JSON payload (đã qua kiểm tra lúc handler gốc).
fn field_def_of(params: &Value) -> Result<crate::data::FieldDef, String> {
    serde_json::from_value(params.clone()).map_err(|e| format!("định nghĩa trường lỗi: {e}"))
}

/// Tên hiển thị của một người dùng (cho thông báo / actor).
async fn user_display(pool: &sqlx::PgPool, user: Uuid) -> String {
    let row: Option<(String, String)> =
        sqlx::query_as("select username, display_name from users where id = $1")
            .bind(user)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten();
    match row {
        Some((_u, d)) if !d.trim().is_empty() => d,
        Some((u, _)) => u,
        None => "người dùng".into(),
    }
}

// ---------- worker hết hạn ----------

/// Vòng quét: yêu cầu pending quá hạn → chuyển người dự phòng đúng một lần,
/// hết nửa đó thì huỷ; cả hai hướng đều báo và ghi audit.
pub async fn expiry_loop(state: AppState) {
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        if let Err(e) = expire_round(&state).await {
            tracing::warn!(%e, "vòng xử lý phê duyệt hết hạn lỗi");
        }
    }
}

async fn expire_round(state: &AppState) -> Result<(), AppError> {
    // Còn người dự phòng và chưa từng chuyển → chuyển cho họ, hẹn hạn mới.
    let transferred: Vec<Uuid> = sqlx::query_scalar(
        "update approval_requests r
         set assigned_to = r.delegate_id, transfer_count = 1,
             expires_at = now() + make_interval(hours => p.ttl_hours)
         from approval_policies p
         where p.kind = r.kind
           and r.status = 'pending'
           and r.expires_at < now()
           and r.transfer_count = 0
           and r.delegate_id is not null
         returning r.id",
    )
    .fetch_all(&state.pool)
    .await?;
    for id in &transferred {
        let (summary, assigned): (String, Uuid) =
            sqlx::query_as("select summary, assigned_to from approval_requests where id = $1")
                .bind(id)
                .fetch_one(&state.pool)
                .await?;
        notify_user(
            &state.pool,
            assigned,
            "approval",
            &format!("Việc chờ bạn duyệt (chuyển từ người duyệt chính): {summary}"),
            "/app/approvals",
        )
        .await;
        audit(
            &state.pool,
            None,
            "approval.delegated",
            &summary,
            json!({ "approval_id": id, "to": assigned, "reason": "het_han" }),
            None,
        )
        .await?;
    }

    // V2-49: hàng 'approving' kẹt (worker chết giữa khi payload chạy) quá
    // 15 phút không kết thúc → về 'failed' kèm lỗi, không treo lơ lửng.
    let stuck: Vec<Uuid> = sqlx::query_scalar(
        "update approval_requests
         set status = 'failed', error = 'approving kẹt — worker đứt giữa lúc thực thi',
             decided_at = now()
         where status = 'approving' and decided_at < now() - interval '15 minutes'
         returning id",
    )
    .fetch_all(&state.pool)
    .await?;
    let _ = stuck; // hàng kẹt hiếm; audit qua vòng expired bên dưới không áp dụng
                   // Không còn ai để chuyển → hết hạn, báo người yêu cầu.
    let expired: Vec<Uuid> = sqlx::query_scalar(
        "update approval_requests
         set status = 'expired', decided_at = now()
         where status = 'pending' and expires_at < now()
         returning id",
    )
    .fetch_all(&state.pool)
    .await?;
    for id in &expired {
        let (summary, req): (String, Uuid) =
            sqlx::query_as("select summary, requested_by from approval_requests where id = $1")
                .bind(id)
                .fetch_one(&state.pool)
                .await?;
        notify_user(
            &state.pool,
            req,
            "approval",
            &format!("Yêu cầu “{summary}” hết hạn phê duyệt và bị huỷ."),
            "/app/approvals",
        )
        .await;
        audit(
            &state.pool,
            None,
            "approval.expired",
            &summary,
            json!({ "approval_id": id }),
            None,
        )
        .await?;
    }
    Ok(())
}

// ---------- REST /api/v1 ----------

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/approvals", get(list_api))
        .route("/api/v1/approvals/{id}/decision", post(decide_api))
}

fn item_json(
    id: Uuid,
    kind: &str,
    summary: &str,
    assigned_to: Uuid,
    status: &str,
    expires_at: chrono::DateTime<chrono::Utc>,
) -> Value {
    json!({
        "id": id,
        "kind": kind,
        "summary": summary,
        "assigned_to": assigned_to,
        "status": status,
        "expires_at": expires_at.to_rfc3339(),
    })
}

/// Danh sách phê duyệt: việc đang chờ tôi + yêu cầu tôi gửi (mới nhất trước).
async fn list_api(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Response, AppError> {
    let pending: Vec<(Uuid, String, String, Uuid, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "select id, kind, summary, assigned_to, expires_at
         from approval_requests
         where status = 'pending' and assigned_to = $1
         order by created_at",
    )
    .bind(current.user.id)
    .fetch_all(&state.pool)
    .await?;
    let mine: Vec<(Uuid, String, String, Uuid, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "select id, kind, summary, assigned_to, expires_at
         from approval_requests
         where requested_by = $1
         order by created_at desc limit 50",
    )
    .bind(current.user.id)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(json!({
        "pending_for_me": pending.iter().map(|(i, k, s, a, e)| item_json(*i, k, s, *a, "pending", *e)).collect::<Vec<_>>(),
        "mine": mine.iter().map(|(i, k, s, a, e)| item_json(*i, k, s, *a, "pending", *e)).collect::<Vec<_>>(),
    }))
    .into_response())
}

#[derive(serde::Deserialize)]
struct DecideBody {
    approve: bool,
    #[serde(default)]
    note: String,
}

async fn decide_api(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    axum::Json(body): axum::Json<DecideBody>,
) -> Result<Response, AppError> {
    match decide(&state, id, current.user.id, body.approve, &body.note).await {
        Ok(()) => Ok(Json(json!({ "id": id, "decided": true })).into_response()),
        Err(e) => Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": e })),
        )
            .into_response()),
    }
}

// ---------- trang web ----------

/// Trang "việc chờ tôi": mọi phê duyệt đang chờ ở một nơi, duyệt / từ chối
/// kèm lý do; quản trị viên cấu hình chính sách ở đây.
pub async fn page(
    State(state): State<AppState>,
    current: CurrentUser,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Result<Response, AppError> {
    render_page(
        &state,
        &current,
        q.get("err").cloned().unwrap_or_default(),
        q.get("ok").cloned().unwrap_or_default(),
    )
    .await
}

async fn render_page(
    state: &AppState,
    current: &CurrentUser,
    error: String,
    ok: String,
) -> Result<Response, AppError> {
    let pending = items(state, current.user.id).await?;
    let mine = items_mine(state, current.user.id).await?;
    let can_manage = current.can(crate::authz::MEMBER_MANAGE);

    let mut policies = Vec::new();
    let mut users: Vec<(String, String)> = Vec::new();
    let mut tables: Vec<(String, String)> = Vec::new();
    let mut devices: Vec<(String, String)> = Vec::new();
    if can_manage {
        for kind in KINDS {
            let p = policy_of(&state.pool, kind).await?;
            match p {
                Some(p) => {
                    policies.push(PolicyView {
                        kind: p.kind.clone(),
                        kind_label: kind_label(kind).to_owned(),
                        is_enabled: p.is_enabled,
                        threshold: p.threshold,
                        approver_id: p.approver_id.to_string(),
                        delegate_id: p.delegate_id.map(|d| d.to_string()).unwrap_or_default(),
                        away_until: p
                            .away_until
                            .map(|t| t.format("%Y-%m-%dT%H:%M").to_string())
                            .unwrap_or_default(),
                        ttl_hours: p.ttl_hours,
                        configured: true,
                    });
                }
                None => policies.push(PolicyView {
                    kind: (*kind).to_owned(),
                    kind_label: kind_label(kind).to_owned(),
                    is_enabled: false,
                    threshold: if *kind == "records.bulk_trash" { 3 } else { 1 },
                    approver_id: String::new(),
                    delegate_id: String::new(),
                    away_until: String::new(),
                    ttl_hours: DEFAULT_TTL_HOURS,
                    configured: false,
                }),
            }
        }
        users = sqlx::query_as(
            "select id::text, username || case when display_name <> '' then ' (' || display_name || ')' else '' end
             from users where is_active and not is_service order by username",
        )
        .fetch_all(&state.pool)
        .await?;
        tables = sqlx::query_as(
            "select t.id::text, b.name || ' / ' || t.name from db_tables t join bases b on b.id = t.base_id order by b.created_at, t.position",
        )
        .fetch_all(&state.pool)
        .await?;
        // Thiết bị còn sống kèm chủ: "chủ — nhãn (id)".
        devices = sqlx::query_as(
            "select d.id::text, u.username || ' — ' || coalesce(d.label, 'thiết bị') || ' (' || d.id::text || ')'
             from e2ee_devices d join users u on u.id = d.user_id
             where d.revoked_at is null
             order by u.username, d.created_at",
        )
        .fetch_all(&state.pool)
        .await?;
    }

    Ok(HtmlTemplate(ApprovalsTemplate {
        user: user_view(current),
        pending,
        mine,
        can_manage,
        policies,
        users,
        tables,
        devices,
        error,
        ok,
    })
    .into_response())
}

/// Danh sách yêu cầu đang chờ — của một người duyệt hoặc của mọi người khi
/// `assigned` là None (trang admin).
/// Hàng dữ liệu thô dùng chung cho hai danh sách của trang.
type ItemRow = (
    Uuid,
    String,
    String,
    Uuid,
    Uuid,
    i32,
    String,
    Option<String>,
    Option<Uuid>,
    Option<chrono::DateTime<chrono::Utc>>,
    Option<chrono::DateTime<chrono::Utc>>,
    chrono::DateTime<chrono::Utc>,
    Option<String>,
    Option<Uuid>,
);

const ITEM_COLS: &str = "a.id, a.kind, a.summary, a.requested_by, a.assigned_to, a.transfer_count,
        a.status, a.decision_note, a.decided_by, a.decided_at, a.expires_at, a.created_at,
        a.error, a.table_id";

/// Chuyển một hàng thô thành dữ liệu hiển thị; tên người dùng lấy theo lô
/// trước rồi tra trong bộ nhớ — tránh N+1 truy vấn.
async fn to_items(state: &AppState, rows: Vec<ItemRow>) -> Result<Vec<ApprovalItemView>, AppError> {
    let mut name_cache: std::collections::HashMap<Uuid, String> = std::collections::HashMap::new();
    let mut out = Vec::new();
    for (
        id,
        kind,
        summary,
        requester,
        assigned_to,
        transfers,
        st,
        note,
        decided_by,
        decided_at,
        expires,
        created,
        error,
        table_id,
    ) in rows
    {
        for u in [Some(requester), Some(assigned_to), decided_by]
            .into_iter()
            .flatten()
        {
            if let std::collections::hash_map::Entry::Vacant(e) = name_cache.entry(u) {
                e.insert(user_display(&state.pool, u).await);
            }
        }
        let link = match table_id {
            Some(t) if kind != "device.revoke" => format!("/app/tables/{t}"),
            _ => String::new(),
        };
        out.push(ApprovalItemView {
            id: id.to_string(),
            kind_label: kind_label(&kind).to_owned(),
            summary,
            requester: name_cache.get(&requester).cloned().unwrap_or_default(),
            assigned_name: name_cache.get(&assigned_to).cloned().unwrap_or_default(),
            transferred: transfers > 0,
            status: st,
            note: note.unwrap_or_default(),
            expires: expires
                .map(|e| e.format("%Y-%m-%d %H:%M UTC").to_string())
                .unwrap_or_default(),
            created: created.format("%Y-%m-%d %H:%M").to_string(),
            link,
            decided_by: decided_by
                .and_then(|d| name_cache.get(&d).cloned())
                .unwrap_or_default(),
            error: error.unwrap_or_default(),
        });
        let _ = decided_at;
    }
    Ok(out)
}

/// Việc đang chờ tôi duyệt.
async fn items(state: &AppState, me: Uuid) -> Result<Vec<ApprovalItemView>, AppError> {
    let rows: Vec<ItemRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "select {ITEM_COLS}
         from approval_requests a
         where a.status = 'pending' and a.assigned_to = $1
         order by a.created_at"
    )))
    .bind(me)
    .fetch_all(&state.pool)
    .await?;
    to_items(state, rows).await
}

/// Yêu cầu do chính tôi gửi (kể cả đã xử lý).
async fn items_mine(state: &AppState, me: Uuid) -> Result<Vec<ApprovalItemView>, AppError> {
    let rows: Vec<ItemRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "select {ITEM_COLS}
         from approval_requests a
         where a.requested_by = $1
         order by a.created_at desc limit 50"
    )))
    .bind(me)
    .fetch_all(&state.pool)
    .await?;
    to_items(state, rows).await
}

/// Badge số việc đang chờ tôi (cho thanh ứng dụng, load qua HTMX).
pub async fn badge(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Response, AppError> {
    let n: i64 = sqlx::query_scalar(
        "select count(*) from approval_requests where status = 'pending' and assigned_to = $1",
    )
    .bind(current.user.id)
    .fetch_one(&state.pool)
    .await?;
    let html = if n > 0 {
        format!("<span class=\"badge badge-accent\" data-count=\"{n}\">{n}</span>")
    } else {
        String::new()
    };
    Ok(axum::response::Html(html).into_response())
}

/// Duyệt / từ chối một yêu cầu (form web, kèm lý do).
pub async fn decide_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    axum::extract::RawForm(raw): axum::extract::RawForm,
) -> Result<Response, AppError> {
    let form = crate::web_views::parse_multi_form(&raw);
    let get1 = |k: &str| {
        form.get(k)
            .and_then(|v| v.first().cloned())
            .unwrap_or_default()
    };
    let Ok(id) = Uuid::parse_str(&get1("id")) else {
        return Ok(Redirect::to("/app/approvals?err=invalid").into_response());
    };
    let approve = get1("decision") == "approve";
    let note = get1("note");
    match decide(&state, id, current.user.id, approve, &note).await {
        Ok(()) => Ok(Redirect::to(if approve {
            "/app/approvals?ok=approved"
        } else {
            "/app/approvals?ok=rejected"
        })
        .into_response()),
        Err(e) => {
            Ok(Redirect::to(&format!("/app/approvals?err={}", urlencode(&e))).into_response())
        }
    }
}

/// Lưu chính sách phê duyệt của một loại thao tác (chỉ quản trị viên).
pub async fn policy_save_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    axum::extract::RawForm(raw): axum::extract::RawForm,
) -> Result<Response, AppError> {
    if !current.can(crate::authz::MEMBER_MANAGE) {
        return Ok(crate::authz::forbidden_page());
    }
    let form = crate::web_views::parse_multi_form(&raw);
    let get1 = |k: &str| {
        form.get(k)
            .and_then(|v| v.first().cloned())
            .unwrap_or_default()
    };
    let kind = get1("kind");
    let is_enabled = get1("is_enabled") == "1";
    let Ok(threshold) = get1("threshold").parse::<i32>() else {
        return Ok(Redirect::to("/app/approvals?err=threshold").into_response());
    };
    let Ok(approver_id) = Uuid::parse_str(&get1("approver_id")) else {
        return Ok(Redirect::to("/app/approvals?err=approver").into_response());
    };
    let delegate_id = Uuid::parse_str(&get1("delegate_id")).ok();
    let away_until = chrono::DateTime::parse_from_rfc3339(&format!("{}:00Z", get1("away_until")))
        .ok()
        .map(|t| t.with_timezone(&chrono::Utc));
    let Ok(ttl_hours) = get1("ttl_hours").parse::<i32>() else {
        return Ok(Redirect::to("/app/approvals?err=ttl").into_response());
    };
    match save_policy(
        &state.pool,
        &kind,
        is_enabled,
        threshold,
        approver_id,
        delegate_id,
        away_until,
        ttl_hours,
    )
    .await
    {
        Ok(()) => {
            audit(
                &state.pool,
                Some(current.user.id),
                "approval.policy_saved",
                kind_label(&kind),
                json!({ "kind": kind, "is_enabled": is_enabled, "approver": approver_id }),
                None,
            )
            .await?;
            Ok(Redirect::to("/app/approvals?ok=policy").into_response())
        }
        Err(e) => {
            Ok(Redirect::to(&format!("/app/approvals?err={}", urlencode(&e))).into_response())
        }
    }
}

/// Yêu cầu xoá nhiều bản ghi từ form web (bảng + danh sách id).
pub async fn bulk_trash_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    axum::extract::RawForm(raw): axum::extract::RawForm,
) -> Result<Response, AppError> {
    if !current.can(crate::authz::RECORD_EDIT) {
        return Ok(crate::authz::forbidden_page());
    }
    let form = crate::web_views::parse_multi_form(&raw);
    let get1 = |k: &str| {
        form.get(k)
            .and_then(|v| v.first().cloned())
            .unwrap_or_default()
    };
    let Ok(table_id) = Uuid::parse_str(&get1("table_id")) else {
        return Ok(Redirect::to("/app/approvals?err=table").into_response());
    };
    let ids: Vec<Uuid> = get1("ids")
        .split(&[',', '\n', ' '][..])
        .filter_map(|s| Uuid::parse_str(s.trim()).ok())
        .collect();
    if ids.is_empty() {
        return Ok(Redirect::to("/app/approvals?err=ids").into_response());
    }
    match bulk_trash(&state, current.user.id, table_id, &ids).await {
        Ok(crate::approvals::BulkOutcome::Executed(n)) => Ok(Redirect::to(&format!(
            "/app/approvals?ok={}",
            urlencode(&format!("Đã xoá {n} bản ghi vào thùng rác."))
        ))
        .into_response()),
        Ok(crate::approvals::BulkOutcome::AwaitingApproval(_)) => Ok(Redirect::to(&format!(
            "/app/approvals?ok={}",
            urlencode("Yêu cầu đã gửi — chờ người duyệt xác nhận, bản ghi chưa bị xoá.")
        ))
        .into_response()),
        Err(e) => Ok(Redirect::to(&format!(
            "/app/approvals?err={}",
            urlencode(&format!("{e:#}"))
        ))
        .into_response()),
    }
}

/// Yêu cầu thu hồi khoá thiết bị của người khác — luôn cần phê duyệt.
pub async fn device_revoke_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    axum::extract::RawForm(raw): axum::extract::RawForm,
) -> Result<Response, AppError> {
    if !current.can(crate::authz::MEMBER_MANAGE) {
        return Ok(crate::authz::forbidden_page());
    }
    let form = crate::web_views::parse_multi_form(&raw);
    let get1 = |k: &str| {
        form.get(k)
            .and_then(|v| v.first().cloned())
            .unwrap_or_default()
    };
    let Ok(device_id) = Uuid::parse_str(&get1("device_id")) else {
        return Ok(Redirect::to("/app/approvals?err=device").into_response());
    };
    let row: Option<(Uuid, String)> = sqlx::query_as(
        "select user_id, coalesce(label, 'thiết bị') from e2ee_devices where id = $1 and revoked_at is null",
    )
    .bind(device_id)
    .fetch_optional(&state.pool)
    .await?;
    let Some((target, label)) = row else {
        return Ok(Redirect::to("/app/approvals?err=not_found").into_response());
    };
    let target_name = user_display(&state.pool, target).await;
    let summary = format!(
        "{} của {} ({} — {})",
        kind_label("device.revoke"),
        target_name,
        label,
        device_id
    );
    // Thiết bị của chính mình thì dùng trang khoá như cũ — luồng phê duyệt
    // dành cho thiết bị của người khác.
    if target == current.user.id {
        return Ok(Redirect::to("/app/keys?err=self").into_response());
    }
    if policy_of(&state.pool, "device.revoke").await?.is_none() {
        return Ok(Redirect::to("/app/approvals?err=no_policy").into_response());
    }
    let id = request(
        &state,
        "device.revoke",
        None,
        &summary,
        json!({ "user_id": target, "device_id": device_id }),
        current.user.id,
    )
    .await?;
    let _ = id;
    Ok(Redirect::to("/app/approvals?ok=requested").into_response())
}

/// Mã hoá chuỗi cho query string (không kéo thêm dependency).
fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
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
