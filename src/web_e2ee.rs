//! Trang web G13 — quản lý khoá E2EE: danh sách thiết bị, thu hồi, sao
//! lưu khoá. Trang chỉ đọc DB và đưa form đơn giản; mọi thao tác crypto
//! (sinh khoá, bọc DEK, sao lưu) thực hiện ở static/js/e2ee.js qua API.

use axum::extract::{Query, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::Form;
use serde::Deserialize;

use crate::auth::audit;
use crate::authz::CurrentUser;
use crate::e2ee;
use crate::error::AppError;
use crate::state::AppState;
use crate::templates::{HtmlTemplate, KeyDeviceView, KeysTemplate, UserView};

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

#[derive(Deserialize, Default)]
pub struct KeysQuery {
    pub ok: Option<String>,
    pub err: Option<String>,
}

/// Trang quản lý khoá: trạng thái E2EE, thiết bị, bản sao lưu.
pub async fn keys_page(
    State(state): State<AppState>,
    current: CurrentUser,
    Query(q): Query<KeysQuery>,
) -> Result<Response, AppError> {
    let (enabled, backup_acked) = e2ee::user_state(&state.pool, current.user.id)
        .await?
        .unwrap_or((false, false));
    let devices = e2ee::devices_of(&state.pool, current.user.id).await?;
    let views: Vec<KeyDeviceView> = devices
        .into_iter()
        .map(|d| {
            let verified = e2ee::is_verified(&d);
            KeyDeviceView {
                id: d.id.to_string(),
                label: d.label,
                fingerprint: d.fingerprint,
                verified,
                revoked: d.revoked_at.is_some(),
                created: d.created_at.format("%d/%m/%Y %H:%M").to_string(),
            }
        })
        .collect();
    Ok(HtmlTemplate(KeysTemplate {
        user: user_view(&current),
        enabled,
        backup_acked,
        devices: views,
        ok: q.ok.unwrap_or_default(),
        err: q.err.unwrap_or_default(),
    })
    .into_response())
}

#[derive(Deserialize)]
pub struct DeviceRevokeForm {
    pub device_id: String,
}

/// Thu hồi thiết bị từ form web — gọi thẳng tầng e2ee (cùng tầng API dùng).
pub async fn device_revoke_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Form(form): Form<DeviceRevokeForm>,
) -> Result<Response, AppError> {
    let Ok(id) = uuid::Uuid::parse_str(form.device_id.trim()) else {
        return Ok(Redirect::to("/app/keys?err=invalid").into_response());
    };
    let spaces = e2ee::revoke_device(&state.pool, current.user.id, id).await?;
    if spaces.is_empty() {
        return Ok(Redirect::to("/app/keys?err=not_found").into_response());
    }
    audit(
        &state.pool,
        Some(current.user.id),
        "e2ee.device_revoked",
        &current.user.username,
        serde_json::json!({ "device_id": id, "rotated_spaces": spaces.len() }),
        None,
    )
    .await?;
    Ok(Redirect::to("/app/keys?ok=revoked").into_response())
}

#[derive(Deserialize)]
pub struct BackupAckForm {
    #[allow(dead_code)] // form gửi trường ack nhưng handler không cần đọc
    pub ack: String,
}

/// Xác nhận đã lưu bản sao lưu khoá (form web).
pub async fn backup_ack_submit(
    State(state): State<AppState>,
    current: CurrentUser,
    Form(_form): Form<BackupAckForm>,
) -> Result<Response, AppError> {
    e2ee::ack_backup(&state.pool, current.user.id).await?;
    Ok(Redirect::to("/app/keys?ok=backup_acked").into_response())
}

#[derive(Deserialize)]
#[allow(dead_code)] // giữ dạng path cho route download backup
pub struct BackupGetPath {
    pub _p: Option<String>,
}

/// Tải bản sao lưu khoá (tệp JSON do client ghép khi bật E2EE).
pub async fn backup_download(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Response, AppError> {
    let blob = e2ee::backup_of(&state.pool, current.user.id).await?;
    if blob.is_empty() {
        return Ok(Redirect::to("/app/keys?err=no_backup").into_response());
    }
    use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
    let mut res = Response::new(axum::body::Body::from(blob));
    let h = res.headers_mut();
    h.insert(
        CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/json"),
    );
    h.insert(
        CONTENT_DISPOSITION,
        axum::http::HeaderValue::from_static("attachment; filename=\"zentbase-e2ee-backup.json\""),
    );
    Ok(res)
}
