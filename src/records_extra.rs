//! Thùng rác, khôi phục và siêu dữ liệu bảng theo người dùng (G3).
//!
//! Soft delete bản ghi = điền `deleted_at`; thùng rác liệt kê theo bảng,
//! khôi phục xoá `deleted_at`. `table_prefs` lưu thứ tự cột và độ rộng
//! riêng của từng người dùng cho từng bảng.

use serde_json::Value;
use sqlx::AssertSqlSafe;
use sqlx::PgPool;
use uuid::Uuid;

use crate::data::{load_schema, TableSchema};
use crate::error::AppError;

/// Đưa bản ghi vào thùng rác (soft delete). Trả về false nếu không tìm thấy
/// bản ghi sống tương ứng.
pub async fn trash_record(
    pool: &PgPool,
    actor: Option<Uuid>,
    schema: &TableSchema,
    id: Uuid,
) -> Result<bool, AppError> {
    // G18: bảng mirror federation chỉ đọc.
    crate::federation::ensure_table_writable(pool, schema.table.id).await?;
    let physical = &schema.table.physical_name;
    // modified_at đi kèm deleted_at: federation đồng bộ theo con trỏ
    // (modified_at, id) nên thùng rác / khôi phục phải thành một thay đổi.
    let result = sqlx::query(AssertSqlSafe(format!(
        "update {physical} set deleted_at = now(), modified_at = now()
         where id = $1::uuid and deleted_at is null"
    )))
    .bind(id)
    .execute(pool)
    .await?;
    let trashed = result.rows_affected() > 0;
    if trashed {
        crate::activity::log_record(
            pool,
            actor,
            schema.table.id,
            id,
            "record.trashed",
            serde_json::json!({}),
        )
        .await;
    }
    Ok(trashed)
}

/// Khôi phục bản ghi từ thùng rác. Trả về false nếu bản ghi không trong rác.
pub async fn restore_record(
    pool: &PgPool,
    actor: Option<Uuid>,
    schema: &TableSchema,
    id: Uuid,
) -> Result<bool, AppError> {
    // G18: bảng mirror federation chỉ đọc.
    crate::federation::ensure_table_writable(pool, schema.table.id).await?;
    let physical = &schema.table.physical_name;
    let result = sqlx::query(AssertSqlSafe(format!(
        "update {physical} set deleted_at = null, modified_at = now()
         where id = $1::uuid and deleted_at is not null"
    )))
    .bind(id)
    .execute(pool)
    .await?;
    let restored = result.rows_affected() > 0;
    if restored {
        crate::activity::log_record(
            pool,
            actor,
            schema.table.id,
            id,
            "record.restored",
            serde_json::json!({}),
        )
        .await;
    }
    Ok(restored)
}

/// Xoá vĩnh viễn một bản ghi đang nằm trong thùng rác; dọn luôn bình luận,
/// mốc đọc, link-to-record và dòng thời gian của bản ghi đó.
pub async fn purge_record(pool: &PgPool, schema: &TableSchema, id: Uuid) -> Result<bool, AppError> {
    // G18: bản ghi của bảng mirror federation chỉ đọc — không xoá vĩnh viễn.
    crate::federation::ensure_table_writable(pool, schema.table.id).await?;
    let physical = &schema.table.physical_name;
    // V2-10: xoá VẬT LÝ không bao giờ lan tới mirror (delta chỉ bắt dòng
    // tồn tại). Đổi thành xoá mềm hai tầng: purged_at + modified_at mới —
    // đồng bộ federation thấy bản ghi chuyển "purged" và gỡ khỏi mirror;
    // grid / thùng rác vẫn ẩn vì mọi truy vấn lọc deleted_at is null.
    // 3.12: bọc transaction — crash giữa chừng không còn để lại mồ côi
    // (purged nhưng record_links/comments còn sống, đếm unread lệch).
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
    let result = sqlx::query(AssertSqlSafe(format!(
        "update {physical}
         set purged_at = now(), modified_at = now()
         where id = $1::uuid and deleted_at is not null and purged_at is null"
    )))
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if result.rows_affected() > 0 {
        // Link nơi bản ghi là nguồn (source_id) lẫn đích (target_id) đều bỏ.
        sqlx::query("delete from record_links where source_id = $1 or target_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        crate::activity::cleanup_record_tx(&mut tx, schema.table.id, id).await?;
    }
    tx.commit()
        .await
        .map_err(|e| AppError(anyhow::anyhow!("{e}")))?;
    Ok(result.rows_affected() > 0)
}

// ---------- siêu dữ liệu bảng theo người dùng ----------

/// Đọc prefs của một người dùng cho một bảng; thiếu thì trả object rỗng.
pub async fn get_table_prefs(pool: &PgPool, user: Uuid, table_id: Uuid) -> Result<Value, AppError> {
    let prefs: Option<Value> =
        sqlx::query_scalar("select prefs from table_prefs where user_id = $1 and table_id = $2")
            .bind(user)
            .bind(table_id)
            .fetch_optional(pool)
            .await?;
    Ok(prefs.unwrap_or_else(|| serde_json::json!({})))
}

/// Ghi prefs (đè toàn bộ) của một người dùng cho một bảng.
pub async fn set_table_prefs(
    pool: &PgPool,
    user: Uuid,
    table_id: Uuid,
    prefs: &Value,
) -> Result<(), AppError> {
    sqlx::query(
        "insert into table_prefs (user_id, table_id, prefs, updated_at)
         values ($1, $2, $3, now())
         on conflict (user_id, table_id) do update set prefs = $3, updated_at = now()",
    )
    .bind(user)
    .bind(table_id)
    .bind(prefs)
    .execute(pool)
    .await?;
    Ok(())
}

/// Nạp schema rồi thực hiện trash / restore / purge theo id bản ghi.
pub async fn trash_record_by_id(
    pool: &PgPool,
    actor: Option<Uuid>,
    table_id: Uuid,
    record_id: Uuid,
) -> Result<Result<bool, String>, AppError> {
    match load_schema(pool, table_id).await? {
        Some(schema) => Ok(Ok(trash_record(pool, actor, &schema, record_id).await?)),
        None => Ok(Err("bảng không tồn tại".into())),
    }
}

/// Wrapper tiện cho route: khôi phục bản ghi.
pub async fn restore_record_by_id(
    pool: &PgPool,
    actor: Option<Uuid>,
    table_id: Uuid,
    record_id: Uuid,
) -> Result<Result<bool, String>, AppError> {
    match load_schema(pool, table_id).await? {
        Some(schema) => Ok(Ok(restore_record(pool, actor, &schema, record_id).await?)),
        None => Ok(Err("bảng không tồn tại".into())),
    }
}
