//! Định nghĩa kiểu trường của bảng dữ liệu: mỗi kiểu có validation riêng cho
//! giá trị và cách lưu trong bảng vật lý `rec_<hex32>`.
//!
//! Chiến lược lưu (ROADMAP G3): dữ liệu thường nằm ở cột riêng (`f_<key>`);
//! trường động (select, attachment, link) và trường tính toán (formula,
//! lookup, rollup) nằm trong cột JSONB `data`; trường tự sinh (auto-number,
//! created/modified time/by) đọc từ cột hệ thống của bảng.

use serde_json::Value;
use uuid::Uuid;

/// 23 kiểu trường của G3, theo đúng ROADMAP.
pub const FIELD_TYPES: &[&str] = &[
    "single_line",
    "long_text",
    "number",
    "decimal",
    "currency",
    "percent",
    "date",
    "datetime",
    "duration",
    "checkbox",
    "single_select",
    "multi_select",
    "user",
    "attachment",
    "link_to_record",
    "formula",
    "lookup",
    "rollup",
    "auto_number",
    "created_time",
    "modified_time",
    "created_by",
    "modified_by",
];

/// Trường hệ thống sinh giá trị tự động — không nhận giá trị từ người dùng.
pub const AUTO_TYPES: &[&str] = &[
    "auto_number",
    "created_time",
    "modified_time",
    "created_by",
    "modified_by",
];

/// Trường tính toán (formula / lookup / rollup) — giá trị được tính lại, không ghi trực tiếp.
pub const COMPUTED_TYPES: &[&str] = &["formula", "lookup", "rollup"];

/// Trường nằm trong cột JSONB `data` thay vì cột riêng.
pub const JSONB_TYPES: &[&str] = &[
    "single_select",
    "multi_select",
    "attachment",
    "link_to_record",
    "formula",
    "lookup",
    "rollup",
];

/// Kiểm tra một kiểu trường hợp lệ.
pub fn is_valid_type(t: &str) -> bool {
    FIELD_TYPES.contains(&t)
}

/// Tên cột vật lý trong bảng rec_<hex> ứng với một trường.
pub fn column_name(key: &str) -> String {
    format!("f_{}", key)
}

/// Định nghĩa cột vật lý cho kiểu trường; None nghĩa là không có cột riêng
/// (trường JSONB hoặc trường đọc từ cột hệ thống của bảng).
pub fn ddl_for(key: &str, field_type: &str) -> Option<String> {
    let column = column_name(key);
    match field_type {
        "single_line" | "long_text" => Some(format!("{column} text")),
        "number" => Some(format!("{column} bigint")),
        "decimal" | "currency" | "percent" | "duration" => {
            Some(format!("{column} double precision"))
        }
        "date" => Some(format!("{column} date")),
        "datetime" => Some(format!("{column} timestamptz")),
        "checkbox" => Some(format!("{column} boolean")),
        "user" => Some(format!("{column} uuid")),
        // Trường tự sinh đọc từ cột hệ thống: auto_number ← seq,
        // created_time ← created_at, modified_time ← modified_at...
        "auto_number" | "created_time" | "modified_time" | "created_by" | "modified_by" => None,
        // Trường động và trường tính toán nằm trong JSONB.
        "single_select" | "multi_select" | "attachment" | "link_to_record" | "formula"
        | "lookup" | "rollup" => None,
        // Định dạng lạ không được phép (is_valid_type chặn trước đó).
        _ => None,
    }
}

/// Kiểu dữ liệu Postgres của cột vật lý ứng với trường; dùng cho cast khi bind.
pub fn column_pg_type(field_type: &str) -> &'static str {
    match field_type {
        "number" => "bigint",
        "decimal" | "currency" | "percent" | "duration" => "float8",
        "date" => "date",
        "datetime" => "timestamptz",
        "checkbox" => "boolean",
        "user" => "uuid",
        _ => "text",
    }
}

/// Xác thực một giá trị theo kiểu trường; giá trị tới ở dạng JSON.
/// Trả về Err(thông báo tiếng Việt) khi sai kiểu, rỗng khi bắt buộc, vượt giới hạn.
pub fn validate_value(
    key: &str,
    field_type: &str,
    config: &Value,
    value: &Value,
    required: bool,
) -> Result<(), String> {
    // Trường tự sinh và trường tính toán không nhận giá trị tay.
    if AUTO_TYPES.contains(&field_type) {
        return Err(format!(
            "Trường {key} ({field_type}) tự sinh giá trị, không nhận giá trị từ người dùng."
        ));
    }
    if COMPUTED_TYPES.contains(&field_type) {
        return Err(format!(
            "Trường {key} ({field_type}) là trường tính toán, không nhận giá trị từ người dùng."
        ));
    }

    let null = value.is_null();
    if null && required {
        return Err(format!("Trường {key} là bắt buộc, không được để trống."));
    }
    if null {
        return Ok(());
    }
    // Chuỗi chỉ toàn khoảng trắng hoặc mảng rỗng cũng là "trống" — trước đây
    // required chỉ chặn null nên "" lọt qua.
    if required {
        let blank = match &value {
            Value::String(s) => s.trim().is_empty(),
            Value::Array(a) => a.is_empty(),
            _ => false,
        };
        if blank {
            return Err(format!("Trường {key} là bắt buộc, không được để trống."));
        }
    }

    match field_type {
        "single_line" => {
            let s = value
                .as_str()
                .ok_or_else(|| format!("Trường {key} cần chuỗi một dòng."))?;
            if s.contains('\n') {
                return Err(format!("Trường {key} không được chứa xuống dòng."));
            }
            if s.chars().count() > 200 {
                return Err(format!("Trường {key} tối đa 200 ký tự."));
            }
            Ok(())
        }
        "long_text" => {
            let s = value
                .as_str()
                .ok_or_else(|| format!("Trường {key} cần chuỗi văn bản."))?;
            if s.chars().count() > 100_000 {
                return Err(format!("Trường {key} tối đa 100.000 ký tự."));
            }
            Ok(())
        }
        "number" => {
            let n = value
                .as_i64()
                .ok_or_else(|| format!("Trường {key} cần số nguyên."))?;
            let min = config.get("min").and_then(Value::as_i64);
            let max = config.get("max").and_then(Value::as_i64);
            if let Some(m) = min {
                if n < m {
                    return Err(format!("Trường {key} tối thiểu {m}."));
                }
            }
            if let Some(m) = max {
                if n > m {
                    return Err(format!("Trường {key} tối đa {m}."));
                }
            }
            Ok(())
        }
        "decimal" | "currency" | "percent" | "duration" => {
            let n = value
                .as_f64()
                .ok_or_else(|| format!("Trường {key} cần số thập phân."))?;
            let min = config.get("min").and_then(Value::as_f64);
            let max = config.get("max").and_then(Value::as_f64);
            if let Some(m) = min {
                if n < m {
                    return Err(format!("Trường {key} tối thiểu {m}."));
                }
            }
            if let Some(m) = max {
                if n > m {
                    return Err(format!("Trường {key} tối đa {m}."));
                }
            }
            if n.is_infinite() || n.is_nan() {
                return Err(format!("Trường {key} không chấp nhận số vô cực / NaN."));
            }
            Ok(())
        }
        "date" | "datetime" => {
            let s = value
                .as_str()
                .ok_or_else(|| format!("Trường {key} cần chuỗi thời gian."))?;
            if field_type == "date" {
                chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
                    .map_err(|_| format!("Trường {key} cần ngày dạng YYYY-MM-DD."))?;
            } else {
                chrono::DateTime::parse_from_rfc3339(s).map_err(|_| {
                    format!("Trường {key} cần thời gian ISO 8601 (vd: 2026-12-10T09:00:00Z).")
                })?;
            }
            Ok(())
        }
        "checkbox" => {
            if !value.is_boolean() {
                return Err(format!("Trường {key} cần đúng / sai."));
            }
            Ok(())
        }
        "single_select" => {
            let s = value
                .as_str()
                .ok_or_else(|| format!("Trường {key} cần một lựa chọn."))?;
            let options = select_options(config);
            if options.is_empty() {
                return Err(format!("Trường {key} chưa cấu hình lựa chọn nào."));
            }
            if !options.iter().any(|o| o == s) {
                return Err(format!(
                    "Trường {key} chỉ nhận một trong: {}.",
                    options.join(", ")
                ));
            }
            Ok(())
        }
        "multi_select" => {
            let arr = value
                .as_array()
                .ok_or_else(|| format!("Trường {key} cần mảng lựa chọn."))?;
            let options = select_options(config);
            if options.is_empty() {
                return Err(format!("Trường {key} chưa cấu hình lựa chọn nào."));
            }
            if arr.len() > 50 {
                return Err(format!("Trường {key} tối đa 50 lựa chọn cùng lúc."));
            }
            for v in arr {
                let s = v
                    .as_str()
                    .ok_or_else(|| format!("Trường {key} cần lựa chọn dạng chuỗi."))?;
                if !options.iter().any(|o| o == s) {
                    return Err(format!(
                        "Trường {key} chỉ nhận các lựa chọn: {}.",
                        options.join(", ")
                    ));
                }
            }
            Ok(())
        }
        "user" => {
            value
                .as_str()
                .and_then(|s| Uuid::parse_str(s).ok())
                .ok_or_else(|| format!("Trường {key} cần id người dùng hợp lệ."))?;
            Ok(())
        }
        "attachment" => {
            let arr = value
                .as_array()
                .ok_or_else(|| format!("Trường {key} cần mảng tệp đính kèm."))?;
            for v in arr {
                let obj = v
                    .as_object()
                    .ok_or_else(|| format!("Trường {key} cần tệp dạng đối tượng."))?;
                if obj.get("file_id").and_then(Value::as_str).is_none() {
                    return Err(format!("Trường {key} cần file_id cho từng tệp."));
                }
            }
            Ok(())
        }
        "link_to_record" => {
            let arr = value
                .as_array()
                .ok_or_else(|| format!("Trường {key} cần mảng id bản ghi."))?;
            for v in arr {
                if v.as_str().and_then(|s| Uuid::parse_str(s).ok()).is_none() {
                    return Err(format!("Trường {key} cần id bản ghi hợp lệ."));
                }
            }
            Ok(())
        }
        _ => Err(format!(
            "Trường {key} dùng kiểu không hỗ trợ: {field_type}."
        )),
    }
}

/// Lấy danh sách lựa chọn từ config của trường select.
pub fn select_options(config: &Value) -> Vec<String> {
    config
        .get("options")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Bắt buộc có cấu hình gì khi tạo trường theo kiểu (ví dụ select cần options).
pub fn validate_config(key: &str, field_type: &str, config: &Value) -> Result<(), String> {
    match field_type {
        "single_select" | "multi_select" => {
            let options = select_options(config);
            if options.is_empty() {
                return Err(format!(
                    "Trường {key} cần ít nhất một lựa chọn trong config.options."
                ));
            }
            if options.len() > 200 {
                return Err(format!("Trường {key} tối đa 200 lựa chọn."));
            }
            Ok(())
        }
        "link_to_record" => {
            let target = config.get("target_table_id").and_then(Value::as_str);
            if target.is_none() {
                return Err(format!("Trường {key} cần config.target_table_id."));
            }
            Ok(())
        }
        "formula" => {
            let expr = config.get("expression").and_then(Value::as_str);
            if expr.is_none() {
                return Err(format!("Trường {key} cần config.expression."));
            }
            Ok(())
        }
        "lookup" => {
            if config
                .get("link_field_id")
                .and_then(Value::as_str)
                .is_none()
            {
                return Err(format!("Trường {key} cần config.link_field_id."));
            }
            if config
                .get("target_field_id")
                .and_then(Value::as_str)
                .is_none()
            {
                return Err(format!("Trường {key} cần config.target_field_id."));
            }
            Ok(())
        }
        "rollup" => {
            if config
                .get("link_field_id")
                .and_then(Value::as_str)
                .is_none()
            {
                return Err(format!("Trường {key} cần config.link_field_id."));
            }
            if config
                .get("target_field_id")
                .and_then(Value::as_str)
                .is_none()
            {
                return Err(format!("Trường {key} cần config.target_field_id."));
            }
            let agg = config
                .get("aggregate")
                .and_then(Value::as_str)
                .unwrap_or("sum");
            if !["sum", "avg", "min", "max", "count"].contains(&agg) {
                return Err(format!(
                    "Trường {key} chỉ nhận aggregate: sum, avg, min, max, count."
                ));
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Kiểm tra key trường: chữ thường / số / gạch dưới, 1–40 ký tự.
pub fn valid_key(key: &str) -> bool {
    let len = key.chars().count();
    (1..=40).contains(&len)
        && key
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !key.chars().next().unwrap().is_ascii_digit()
        // V2-35: key đụng cột hệ thống (id/seq/data/created_at/...) khiến sort
        // trỏ nhầm cột thật, cursor phân trang sai; từ khoá SQL cũng chặn.
        && !RESERVED_KEYS.contains(&key)
}

/// Tên cột hệ thống của bảng rec_* + từ khoá hay dùng — không dùng làm field
/// key mới (V2-35).
pub const RESERVED_KEYS: &[&str] = &[
    "id",
    "seq",
    "data",
    "created_at",
    "modified_at",
    "created_by",
    "modified_by",
    "deleted_at",
    "purged_at",
    "select",
    "from",
    "where",
    "group",
    "order",
    "limit",
    "table",
    "check",
    "primary",
    "foreign",
    "unique",
    "default",
    "index",
    // các key hệ thống logic mà pack_record ghi vào data
    "created_time",
    "modified_time",
];

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn field_type_list_covers_roadmap() {
        assert_eq!(FIELD_TYPES.len(), 23);
        for t in FIELD_TYPES {
            assert!(is_valid_type(t));
        }
        assert!(!is_valid_type("avatar"));
    }

    #[test]
    fn column_name_is_prefixed() {
        assert_eq!(column_name("gia_ban"), "f_gia_ban");
    }

    #[test]
    fn validate_number_rejects_float_and_bounds() {
        let cfg = json!({"min": 0, "max": 100});
        assert!(validate_value("sl", "number", &cfg, &json!(5), false).is_ok());
        assert!(validate_value("sl", "number", &cfg, &json!(5.5), false).is_err());
        assert!(validate_value("sl", "number", &cfg, &json!(101), false).is_err());
        assert!(validate_value("sl", "number", &cfg, &json!(-1), false).is_err());
    }

    #[test]
    fn validate_select_only_allows_known_options() {
        let cfg = json!({"options": ["moi", "dang_giao", "hoan_tat"]});
        assert!(validate_value("tt", "single_select", &cfg, &json!("moi"), false).is_ok());
        assert!(validate_value("tt", "single_select", &cfg, &json!("huy"), false).is_err());
        assert!(validate_value(
            "tt",
            "multi_select",
            &cfg,
            &json!(["moi", "dang_giao"]),
            false
        )
        .is_ok());
        assert!(validate_value("tt", "multi_select", &cfg, &json!(["khong_co"]), false).is_err());
    }

    #[test]
    fn validate_datetime_needs_iso_format() {
        assert!(validate_value(
            "ng",
            "datetime",
            &json!({}),
            &json!("2026-12-10T09:00:00Z"),
            false
        )
        .is_ok());
        assert!(validate_value("ng", "datetime", &json!({}), &json!("10/12/2026"), false).is_err());
        assert!(validate_value("ng", "date", &json!({}), &json!("2026-12-10"), false).is_ok());
    }

    #[test]
    fn auto_and_computed_fields_reject_manual_values() {
        for t in ["auto_number", "created_time", "formula", "lookup", "rollup"] {
            assert!(validate_value("x", t, &json!({}), &json!(1), false).is_err());
        }
    }

    #[test]
    fn required_field_rejects_null() {
        assert!(validate_value("ten", "single_line", &json!({}), &json!(null), true).is_err());
        assert!(validate_value("ten", "single_line", &json!({}), &json!("ok"), true).is_ok());
    }

    #[test]
    fn config_rules_for_special_field_types() {
        assert!(validate_config("tt", "single_select", &json!({"options": ["a"]})).is_ok());
        assert!(validate_config("tt", "single_select", &json!({})).is_err());
        assert!(validate_config(
            "lk",
            "link_to_record",
            &json!({"target_table_id": "00000000-0000-0000-0000-000000000001"})
        )
        .is_ok());
        assert!(validate_config("f", "formula", &json!({"expression": "1 + 1"})).is_ok());
        assert!(validate_config("f", "formula", &json!({})).is_err());
        assert!(validate_config(
            "r",
            "rollup",
            &json!({"link_field_id": "a", "target_field_id": "b", "aggregate": "avg"})
        )
        .is_ok());
        assert!(validate_config(
            "r",
            "rollup",
            &json!({"link_field_id": "a", "target_field_id": "b", "aggregate": "median"})
        )
        .is_err());
    }

    #[test]
    fn valid_key_rules() {
        assert!(valid_key("gia_ban"));
        assert!(!valid_key("1gia"));
        assert!(!valid_key("Gia-Ban"));
        assert!(!valid_key(""));
        assert!(!valid_key(&"a".repeat(41)));
    }

    #[test]
    fn attachment_values_need_file_id() {
        assert!(validate_value(
            "ep",
            "attachment",
            &json!({}),
            &json!([{"file_id": "abc"}]),
            false
        )
        .is_ok());
        assert!(validate_value(
            "ep",
            "attachment",
            &json!({}),
            &json!([{"name": "x"}]),
            false
        )
        .is_err());
    }
}
