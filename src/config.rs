//! Cấu hình ứng dụng: đọc từ biến môi trường, bắt buộc nhất là `DATABASE_URL`.

use anyhow::{Context, Result};

#[derive(Debug, Clone)]
pub struct Config {
    pub listen_addr: String,
    pub database_url: String,
    pub db_max_connections: u32,
    /// Tuổi thọ phiên đăng nhập, tính bằng giây; gia hạn trượt theo hoạt động.
    pub session_ttl_secs: u64,
    /// Hết hạn không hoạt động (G11): phiên lặng quá lâu bị coi như hết hạn.
    pub session_idle_secs: u64,
    /// Bật cờ `Secure` cho cookie phiên — chỉ khi chạy HTTPS.
    pub secure_cookies: bool,
    /// Tuổi thọ đường link mời thành viên, tính bằng giây (mặc định 72 giờ).
    pub invite_ttl_secs: u64,
    /// Vai toàn cục gắn cho tài khoản đăng ký mở (mặc định `member`).
    pub default_role: String,
    // ---- G5: kho tệp ----
    /// local | s3 — backend lưu trữ tệp.
    pub storage: String,
    /// Thư mục gốc của kho tệp khi chạy local (mặc định `data/storage`).
    pub storage_dir: String,
    pub s3_bucket: String,
    /// Endpoint tuỳ chọn cho S3 tương thích (MinIO…); bỏ trống dùng AWS thật.
    pub s3_endpoint: String,
    pub s3_region: String,
    pub s3_access_key: String,
    pub s3_secret_key: String,
    /// Quota mặc định mỗi người dùng (MB) khi users.quota_bytes null.
    pub file_quota_mb: i64,
    /// Số phiên bản tệp giữ lại cho mỗi tệp.
    pub file_versions: i32,
    // ---- G11: bảo mật & vận hành ----
    /// Trần request API mỗi phút, trên một IP / một phiên (G11).
    pub rate_api_per_min: u32,
    /// Trần thao tác ghi mỗi phút trên trang web, trên một IP / một phiên.
    pub rate_web_per_min: u32,
    /// Bearer token bảo vệ /metrics; bỏ trống thì chỉ cho loopback.
    pub metrics_token: Option<String>,
    // ---- G16: báo cáo dashboard qua email ----
    /// Host relay SMTP (plaintext). Bỏ trống = tắt gửi báo cáo định kỳ.
    pub smtp_host: String,
    /// Cổng relay SMTP (mặc định 25).
    pub smtp_port: u16,
    /// Tên đăng nhập relay; bỏ trống = không AUTH.
    pub smtp_user: String,
    pub smtp_pass: String,
    /// Địa chỉ người gửi trong thư.
    pub smtp_from: String,
    // ---- G18: federation ----
    /// Tên hiển thị máy chủ trong metadata well-known và lời mời federation.
    pub server_name: String,
    /// URL gốc máy chủ này (đứng sau proxy HTTPS) — ghi trong mã mời.
    pub public_url: String,
}

/// Các vai hợp lệ cho `ZB_DEFAULT_ROLE`; khớp với seed trong migration 0003.
const VALID_DEFAULT_ROLES: &[&str] = &["owner", "admin", "member", "viewer"];

impl Config {
    pub fn from_env() -> Result<Self> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Tách hàm nạp cấu hình khỏi biến môi trường để dễ kiểm thử.
    fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let database_url = get("DATABASE_URL").context("thiếu biến môi trường DATABASE_URL")?;
        let ttl_hours: u64 = get("ZB_SESSION_TTL_HOURS")
            .and_then(|v| v.parse().ok())
            .unwrap_or(336);
        let invite_hours: u64 = get("ZB_INVITE_TTL_HOURS")
            .and_then(|v| v.parse().ok())
            .unwrap_or(72);
        let default_role = get("ZB_DEFAULT_ROLE").unwrap_or_else(|| "member".into());
        if !VALID_DEFAULT_ROLES.contains(&default_role.as_str()) {
            anyhow::bail!(
                "ZB_DEFAULT_ROLE không hợp lệ: {} (chọn một trong {})",
                default_role,
                VALID_DEFAULT_ROLES.join(", ")
            );
        }
        Ok(Self {
            listen_addr: get("ZB_LISTEN_ADDR").unwrap_or_else(|| "0.0.0.0:8080".into()),
            database_url,
            db_max_connections: get("ZB_DB_MAX_CONNECTIONS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(10),
            session_ttl_secs: ttl_hours.max(1) * 3600,
            session_idle_secs: get("ZB_SESSION_IDLE_MINUTES")
                .and_then(|v| v.parse().ok())
                .filter(|v| *v >= 1)
                .unwrap_or(720)
                * 60,
            secure_cookies: get("ZB_SECURE_COOKIES")
                .map(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
                .unwrap_or(false),
            invite_ttl_secs: invite_hours.max(1) * 3600,
            default_role,
            storage: get("ZB_STORAGE").unwrap_or_else(|| "local".into()),
            storage_dir: get("ZB_STORAGE_DIR").unwrap_or_else(|| "data/storage".into()),
            s3_bucket: get("ZB_S3_BUCKET").unwrap_or_default(),
            s3_endpoint: get("ZB_S3_ENDPOINT").unwrap_or_default(),
            s3_region: get("ZB_S3_REGION").unwrap_or_else(|| "us-east-1".into()),
            s3_access_key: get("ZB_S3_ACCESS_KEY").unwrap_or_default(),
            s3_secret_key: get("ZB_S3_SECRET_KEY").unwrap_or_default(),
            file_quota_mb: get("ZB_FILE_QUOTA_MB")
                .and_then(|v| v.parse().ok())
                .unwrap_or(10_240),
            file_versions: get("ZB_FILE_VERSIONS")
                .and_then(|v| v.parse().ok())
                .filter(|v| (1..=100).contains(v))
                .unwrap_or(5),
            rate_api_per_min: get("ZB_RATE_API_PER_MIN")
                .and_then(|v| v.parse().ok())
                .filter(|v| *v >= 10)
                .unwrap_or(240),
            rate_web_per_min: get("ZB_RATE_WEB_PER_MIN")
                .and_then(|v| v.parse().ok())
                .filter(|v| *v >= 10)
                .unwrap_or(200),
            metrics_token: get("ZB_METRICS_TOKEN").filter(|v| !v.trim().is_empty()),
            smtp_host: get("ZB_SMTP_HOST").unwrap_or_default(),
            smtp_port: get("ZB_SMTP_PORT")
                .and_then(|v| v.parse().ok())
                .filter(|p| *p > 0)
                .unwrap_or(25),
            smtp_user: get("ZB_SMTP_USER").unwrap_or_default(),
            smtp_pass: get("ZB_SMTP_PASS").unwrap_or_default(),
            smtp_from: get("ZB_SMTP_FROM").unwrap_or_else(|| "zentbase@localhost".into()),
            server_name: get("ZB_SERVER_NAME").unwrap_or_else(|| "ZentBase".into()),
            public_url: get("ZB_PUBLIC_URL")
                .unwrap_or_else(|| "http://127.0.0.1:8080".into())
                .trim_end_matches('/')
                .to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_database_url_is_rejected() {
        let cfg = Config::from_lookup(|_| None);
        assert!(cfg.is_err());
    }

    #[test]
    fn defaults_are_applied() {
        let cfg = Config::from_lookup(|k| (k == "DATABASE_URL").then(|| "postgres://t".into()))
            .expect("cấu hình phải hợp lệ khi có DATABASE_URL");
        assert_eq!(cfg.listen_addr, "0.0.0.0:8080");
        assert_eq!(cfg.db_max_connections, 10);
        assert_eq!(cfg.session_ttl_secs, 336 * 3600);
        assert!(!cfg.secure_cookies);
    }

    #[test]
    fn secure_cookie_flag_is_parsed() {
        let cfg = Config::from_lookup(|k| match k {
            "DATABASE_URL" => Some("postgres://t".into()),
            "ZB_SECURE_COOKIES" => Some("true".into()),
            _ => None,
        })
        .expect("cấu hình phải hợp lệ");
        assert!(cfg.secure_cookies);
    }

    #[test]
    fn invite_and_default_role_defaults() {
        let cfg = Config::from_lookup(|k| (k == "DATABASE_URL").then(|| "postgres://t".into()))
            .expect("cấu hình phải hợp lệ");
        assert_eq!(cfg.invite_ttl_secs, 72 * 3600);
        assert_eq!(cfg.default_role, "member");
    }

    #[test]
    fn invite_ttl_is_parsed_from_hours() {
        let cfg = Config::from_lookup(|k| match k {
            "DATABASE_URL" => Some("postgres://t".into()),
            "ZB_INVITE_TTL_HOURS" => Some("1".into()),
            _ => None,
        })
        .expect("cấu hình phải hợp lệ");
        assert_eq!(cfg.invite_ttl_secs, 3600);
    }

    #[test]
    fn unknown_default_role_is_rejected() {
        let cfg = Config::from_lookup(|k| match k {
            "DATABASE_URL" => Some("postgres://t".into()),
            "ZB_DEFAULT_ROLE" => Some("vua-hoa-dao".into()),
            _ => None,
        });
        assert!(cfg.is_err(), "vai lạ phải bị chặn ngay khi khởi động");
    }

    #[test]
    fn g11_defaults_are_applied() {
        let cfg = Config::from_lookup(|k| (k == "DATABASE_URL").then(|| "postgres://t".into()))
            .expect("cấu hình phải hợp lệ");
        assert_eq!(cfg.session_idle_secs, 720 * 60, "lặng 12 giờ mặc định");
        assert_eq!(cfg.rate_api_per_min, 240);
        assert_eq!(cfg.rate_web_per_min, 200);
        assert!(
            cfg.metrics_token.is_none(),
            "metrics chỉ cho loopback mặc định"
        );
    }

    #[test]
    fn g11_values_are_parsed_from_env() {
        let cfg = Config::from_lookup(|k| match k {
            "DATABASE_URL" => Some("postgres://t".into()),
            "ZB_SESSION_IDLE_MINUTES" => Some("30".into()),
            "ZB_RATE_API_PER_MIN" => Some("600".into()),
            "ZB_METRICS_TOKEN" => Some("op-secret".into()),
            _ => None,
        })
        .expect("cấu hình phải hợp lệ");
        assert_eq!(cfg.session_idle_secs, 1800);
        assert_eq!(cfg.rate_api_per_min, 600);
        assert_eq!(cfg.metrics_token.as_deref(), Some("op-secret"));
    }
}
