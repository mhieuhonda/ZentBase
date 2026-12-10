//! Cấu hình ứng dụng: đọc từ biến môi trường, bắt buộc nhất là `DATABASE_URL`.

use anyhow::{Context, Result};

#[derive(Debug, Clone)]
pub struct Config {
    pub listen_addr: String,
    pub database_url: String,
    pub db_max_connections: u32,
    /// Tuổi thọ phiên đăng nhập, tính bằng giây; gia hạn trượt theo hoạt động.
    pub session_ttl_secs: u64,
    /// Bật cờ `Secure` cho cookie phiên — chỉ khi chạy HTTPS.
    pub secure_cookies: bool,
}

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
        Ok(Self {
            listen_addr: get("ZB_LISTEN_ADDR").unwrap_or_else(|| "0.0.0.0:8080".into()),
            database_url,
            db_max_connections: get("ZB_DB_MAX_CONNECTIONS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(10),
            session_ttl_secs: ttl_hours.max(1) * 3600,
            secure_cookies: get("ZB_SECURE_COOKIES")
                .map(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
                .unwrap_or(false),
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
}
