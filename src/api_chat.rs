//! REST API `/api/v1/chat` của G14 — phần JSON phục vụ bắt tay E2EE cho
//! phòng chat riêng tư: danh sách thiết bị công khai của thành viên để
//! client manager bọc DEK. Luồng soạn tin / lịch sử đi qua trang web và
//! fragment HTMX; API-first vẫn giữ nguyên qua JSON cho PWA và thông báo
//! đẩy sau này (G16) tái dùng.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::json;
use uuid::Uuid;

use crate::authz::{self, CurrentUser};
use crate::chat;
use crate::error::AppError;
use crate::state::AppState;

fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "error": "không tìm thấy" })),
    )
        .into_response()
}

/// GET /api/v1/chat/rooms/{room_id}/devices — thiết bị còn sống và đã xác
/// minh của mọi thành viên phòng, kèm khoá công khai. Khoá công khai không
/// phải bí mật; manager dùng để bọc DEK không gian chat cho từng thiết bị.
pub async fn room_devices(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(room_id): Path<Uuid>,
) -> Result<Response, AppError> {
    if !current.can(authz::APP_USE) {
        return Ok(not_found());
    }
    let Some(room) = chat::get_room(&state.pool, room_id).await? else {
        return Ok(not_found());
    };
    let member = chat::is_member(&state.pool, room_id, current.user.id).await?;
    if !member && room.kind != "channel" {
        return Ok(not_found());
    }
    let devices = chat::member_devices(&state.pool, room_id).await?;
    let items: Vec<serde_json::Value> = devices
        .iter()
        .map(|d| {
            json!({
                "device_id": d.device_id,
                "user_id": d.user_id,
                "public_jwk": d.public_jwk,
            })
        })
        .collect();
    Ok(Json(json!({
        "room_id": room_id,
        "e2ee_space": room.e2ee_space,
        "devices": items,
    }))
    .into_response())
}

/// Router API chat — ghép vào /api/v1 của routes.rs.
pub fn router() -> Router<AppState> {
    Router::new().route("/api/v1/chat/rooms/{room_id}/devices", get(room_devices))
}
