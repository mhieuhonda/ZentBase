//! G8 — điểm phát sự kiện tập trung: một thay đổi dữ liệu đẩy cả kênh realtime
//! (SSE của G7), hàng đợi webhook lẫn hàng đợi rule G17, để handler nghiệp
//! vụ chỉ gọi một chỗ.
//!
//! Sự kiện webhook đi qua bảng outbox `webhook_deliveries`; việc giao hàng
//! thật (HTTP + HMAC + retry) thuộc về worker của `webhooks.rs`. Rule G17 đi
//! qua `automation_runs` và worker của `automation.rs`.

use serde_json::{json, Value};
use uuid::Uuid;

use crate::data;
use crate::state::AppState;

/// Một bản ghi vừa thay đổi: đẩy realtime và xếp hàng webhook + rule cho mọi
/// đăng ký sự kiện `record.<kind>` của bảng này.
pub async fn record_changed(
    state: &AppState,
    table_id: Uuid,
    kind: &str,
    record_id: Uuid,
    actor_id: Uuid,
    actor: &str,
) {
    state
        .hub
        .publish_record(table_id, kind, Some(record_id), actor_id, actor);

    let payload = record_payload(state, table_id, record_id, kind, actor).await;
    let event = format!("record.{kind}");
    crate::webhooks::enqueue_for_table(state, table_id, &event, payload.clone()).await;
    crate::automation::enqueue_record(state, table_id, &event, record_id, payload).await;
}

/// Cấu trúc bảng đổi: đẩy realtime + webhook `structure.<kind>`.
pub async fn structure_changed(
    state: &AppState,
    table_id: Uuid,
    kind: &str,
    actor_id: Uuid,
    actor: &str,
) {
    state.hub.publish_structure(table_id, kind, actor_id, actor);

    let payload = json!({
        "event": format!("structure.{kind}"),
        "table_id": table_id,
        "actor_id": actor_id,
        "actor": actor,
        "at": chrono::Utc::now().to_rfc3339(),
    });
    crate::webhooks::enqueue_for_table(state, table_id, &format!("structure.{kind}"), payload)
        .await;
}

/// Tệp vừa tải lên: chỉ xếp hàng cho webhook của chính chủ tệp.
pub async fn file_uploaded(state: &AppState, owner: Uuid, file_id: Uuid, name: &str, size: i64) {
    let payload = json!({
        "event": "file.uploaded",
        "file_id": file_id,
        "name": name,
        "size": size,
        "owner_id": owner,
        "at": chrono::Utc::now().to_rfc3339(),
    });
    crate::webhooks::enqueue_for_owner(state, owner, "file.uploaded", payload.clone()).await;
    crate::automation::enqueue_for_owner(state, owner, payload).await;
}

/// Payload đầy đủ của sự kiện bản ghi: kèm dữ liệu mới nhất để người nhận
/// webhook không phải gọi lại API.
async fn record_payload(
    state: &AppState,
    table_id: Uuid,
    record_id: Uuid,
    kind: &str,
    actor: &str,
) -> Value {
    let mut payload = json!({
        "event": format!("record.{kind}"),
        "table_id": table_id,
        "record_id": record_id,
        "actor": actor,
        "at": chrono::Utc::now().to_rfc3339(),
    });
    if let Ok(Some(schema)) = data::load_schema(&state.pool, table_id).await {
        if let Ok(Some(r)) = data::get_record(&state.pool, &schema, record_id).await {
            payload["data"] = serde_json::Value::Object(r.data);
            payload["label"] = r.label;
        }
    }
    payload
}
