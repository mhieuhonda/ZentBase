//! Dòng thời gian hoạt động (G6): ai sửa gì, khi nào — cho cả bản ghi và tệp.
//!
//! Ghi tại các điểm nghẽn duy nhất của mỗi thao tác (data.rs cho bản ghi,
//! files.rs cho tệp) nên mọi đường vào — API, web, biểu mẫu công khai — đều
//! được ghi như nhau. Chi tiết thay đổi giữ dạng JSON gọn (diff từ → đến).

use serde_json::{json, Map, Value};
use sqlx::PgPool;
use uuid::Uuid;

use crate::data::TableSchema;
use crate::error::AppError;

/// Nhãn tiếng Việt của từng hành động trong dòng thời gian; hành động lạ
/// giữ nguyên key để không che giấu thông tin.
pub fn activity_label(action: &str) -> &str {
    match action {
        "record.created" => "Tạo bản ghi",
        "record.updated" => "Sửa bản ghi",
        "record.trashed" => "Bỏ vào thùng rác",
        "record.restored" => "Khôi phục bản ghi",
        "file.uploaded" => "Tải tệp lên",
        "file.version_added" => "Thêm phiên bản mới",
        "file.version_restored" => "Khôi phục phiên bản cũ",
        "file.renamed" => "Đổi tên tệp",
        "file.moved" => "Di chuyển tệp",
        "file.copied" => "Sao chép tệp",
        "file.trashed" => "Bỏ tệp vào thùng rác",
        "file.restored" => "Khôi phục tệp",
        "file.shared" => "Bật link chia sẻ",
        "file.unshared" => "Thu hồi link chia sẻ",
        other => other,
    }
}

// ---------- ghi ----------

/// Ghi một dòng thời gian cho bản ghi. Lỗi ghi không chặn thao tác chính.
pub async fn log_record(
    pool: &PgPool,
    actor: Option<Uuid>,
    table_id: Uuid,
    record_id: Uuid,
    action: &str,
    detail: Value,
) {
    if let Err(e) = try_log_record(pool, actor, table_id, record_id, action, detail).await {
        tracing::warn!(%e, action, "không ghi được dòng thời gian bản ghi");
    }
}

async fn try_log_record(
    pool: &PgPool,
    actor: Option<Uuid>,
    table_id: Uuid,
    record_id: Uuid,
    action: &str,
    detail: Value,
) -> Result<(), AppError> {
    sqlx::query(
        "insert into activities (actor_id, table_id, record_id, action, detail)
         values ($1, $2, $3, $4, $5)",
    )
    .bind(actor)
    .bind(table_id)
    .bind(record_id)
    .bind(action)
    .bind(&detail)
    .execute(pool)
    .await?;
    Ok(())
}

/// Ghi một dòng thời gian cho tệp.
pub async fn log_file(
    pool: &PgPool,
    actor: Option<Uuid>,
    file_id: Uuid,
    action: &str,
    detail: Value,
) {
    if let Err(e) = try_log_file(pool, actor, file_id, action, detail).await {
        tracing::warn!(%e, action, "không ghi được dòng thời gian tệp");
    }
}

async fn try_log_file(
    pool: &PgPool,
    actor: Option<Uuid>,
    file_id: Uuid,
    action: &str,
    detail: Value,
) -> Result<(), AppError> {
    sqlx::query(
        "insert into activities (actor_id, file_id, action, detail)
         values ($1, $2, $3, $4)",
    )
    .bind(actor)
    .bind(file_id)
    .bind(action)
    .bind(&detail)
    .execute(pool)
    .await?;
    Ok(())
}

/// Dọn dòng thời gian, bình luận và mốc đọc khi một bản ghi bị xoá vĩnh viễn.
/// Bản transaction của cleanup_record (3.12) — chạy trong tx purge_record.
pub async fn cleanup_record_tx(
    tx: &mut sqlx::PgConnection,
    table_id: Uuid,
    record_id: Uuid,
) -> Result<(), AppError> {
    for sql in [
        "delete from activities where table_id = $1 and record_id = $2",
        "delete from comments where table_id = $1 and record_id = $2",
        "delete from comment_reads where table_id = $1 and record_id = $2",
    ] {
        sqlx::query(sql)
            .bind(table_id)
            .bind(record_id)
            .execute(&mut *tx)
            .await?;
    }
    Ok(())
}

pub async fn cleanup_record(
    pool: &PgPool,
    table_id: Uuid,
    record_id: Uuid,
) -> Result<(), AppError> {
    sqlx::query("delete from activities where table_id = $1 and record_id = $2")
        .bind(table_id)
        .bind(record_id)
        .execute(pool)
        .await?;
    sqlx::query("delete from comments where table_id = $1 and record_id = $2")
        .bind(table_id)
        .bind(record_id)
        .execute(pool)
        .await?;
    sqlx::query("delete from comment_reads where table_id = $1 and record_id = $2")
        .bind(table_id)
        .bind(record_id)
        .execute(pool)
        .await?;
    Ok(())
}

// ---------- đọc ----------

/// Một dòng dòng thời gian kèm tên người thực hiện.
#[derive(sqlx::FromRow)]
pub struct ActivityRow {
    pub action: String,
    pub detail: Value,
    pub actor: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

pub async fn record_timeline(
    pool: &PgPool,
    table_id: Uuid,
    record_id: Uuid,
    limit: i64,
) -> Result<Vec<ActivityRow>, AppError> {
    let rows = sqlx::query_as::<_, ActivityRow>(
        "select a.action, a.detail, a.created_at, u.username as actor
         from activities a
         left join users u on u.id = a.actor_id
         where a.table_id = $1 and a.record_id = $2
         order by a.id desc limit $3",
    )
    .bind(table_id)
    .bind(record_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn file_timeline(
    pool: &PgPool,
    file_id: Uuid,
    limit: i64,
) -> Result<Vec<ActivityRow>, AppError> {
    let rows = sqlx::query_as::<_, ActivityRow>(
        "select a.action, a.detail, a.created_at, u.username as actor
         from activities a
         left join users u on u.id = a.actor_id
         where a.file_id = $1
         order by a.id desc limit $2",
    )
    .bind(file_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

// ---------- tóm tắt chi tiết ----------

/// Rút gọn giá trị để nhét vào diff: tối đa 80 ký tự, null giữ "∅".
fn short_value(v: &Value) -> Value {
    let s = match v {
        Value::Null => "∅".to_owned(),
        Value::String(s) => s.clone(),
        Value::Array(a) if a.is_empty() => "(rỗng)".to_owned(),
        other => other.to_string(),
    };
    if s.chars().count() > 80 {
        Value::String(format!("{}…", s.chars().take(79).collect::<String>()))
    } else {
        Value::String(s)
    }
}

/// So sánh giá trị cũ và mới của từng trường trong bản vá; trả về JSON
/// {"fields": [{"key","name","from","to"}]} cho dòng thời gian.
/// Trường không đổi giá trị bị loại — timeline chỉ ghi thay đổi thật.
pub fn change_diff(
    schema: &TableSchema,
    old: &Map<String, Value>,
    patch: &Map<String, Value>,
) -> Value {
    let mut fields = vec![];
    for (key, new) in patch {
        let Some(f) = schema.field(key) else { continue };
        if crate::fields::COMPUTED_TYPES.contains(&f.field_type.as_str()) {
            continue;
        }
        let old_value = old.get(key).unwrap_or(&Value::Null);
        if old_value == new {
            continue;
        }
        fields.push(json!({
            "key": f.key,
            "name": f.name,
            "from": short_value(old_value),
            "to": short_value(new),
        }));
    }
    json!({ "fields": fields })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{FieldRow, TableRow};
    use serde_json::json;

    fn schema() -> TableSchema {
        let field = |key: &str| FieldRow {
            id: Uuid::new_v4(),
            table_id: Uuid::nil(),
            key: key.into(),
            name: key.into(),
            field_type: "single_line".into(),
            config: json!({}),
            is_primary: false,
            required: false,
            position: 0,
        };
        TableSchema {
            table: TableRow {
                id: Uuid::nil(),
                base_id: Uuid::nil(),
                name: "T".into(),
                physical_name: "rec_x".into(),
                e2ee_base: false,
            },
            fields: vec![field("ten"), field("so_luong")],
        }
    }

    #[test]
    fn labels_cover_all_timeline_actions() {
        for action in [
            "record.created",
            "record.updated",
            "record.trashed",
            "record.restored",
            "file.uploaded",
            "file.version_added",
            "file.version_restored",
            "file.renamed",
            "file.moved",
            "file.copied",
            "file.trashed",
            "file.restored",
            "file.shared",
            "file.unshared",
        ] {
            assert!(activity_label(action).contains(' '), "{action} thiếu nhãn");
        }
        // Hành động lạ giữ nguyên key.
        assert_eq!(activity_label("khac.hoan-toan"), "khac.hoan-toan");
    }

    #[test]
    fn diff_lists_only_real_changes() {
        let s = schema();
        let mut old = Map::new();
        old.insert("ten".into(), json!("Gạo st25"));
        old.insert("so_luong".into(), json!(10));
        let mut patch = Map::new();
        patch.insert("ten".into(), json!("Gạo ST25"));
        patch.insert("so_luong".into(), json!(10));

        let diff = change_diff(&s, &old, &patch);
        let fields = diff["fields"].as_array().unwrap();
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0]["key"], "ten");
        assert_eq!(fields[0]["from"], "Gạo st25");
        assert_eq!(fields[0]["to"], "Gạo ST25");
    }

    #[test]
    fn diff_truncates_long_values_and_marks_null() {
        let s = schema();
        let mut patch = Map::new();
        patch.insert("ten".into(), json!("x".repeat(300)));

        let diff = change_diff(&s, &Map::new(), &patch);
        let to = diff["fields"][0]["to"].as_str().unwrap();
        assert!(to.chars().count() <= 80, "giá trị dài chưa cắt: {to}");
        assert!(to.ends_with('…'));
        // Giá trị cũ thiếu → hiển thị ∅ thay vì rỗng.
        assert_eq!(diff["fields"][0]["from"], "∅");
    }
}
