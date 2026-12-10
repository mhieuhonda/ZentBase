//! Cấu hình ứng dụng: đọc từ biến môi trường, bắt buộc nhất là `DATABASE_URL`.

use anyhow::{Context, Result};

#[derive(Debug, Clone)]
pub struct Config {
    pub listen_addr: String,
    pub database_url: String,
    pub db_max_connections: u32,
    /// Google OAuth — dùng ở giai đoạn G1 của lộ trình, để trống khi chưa tích hợp.
    #[allow(dead_code)]
    pub google_client_id: Option<String>,
    #[allow(dead_code)]
    pub google_client_secret: Option<String>,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Tách hàm nạp cấu hình khỏi biến môi trường để dễ kiểm thử.
    fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let database_url = get("DATABASE_URL").context("thiếu biến môi trường DATABASE_URL")?;
        Ok(Self {
            listen_addr: get("ZB_LISTEN_ADDR").unwrap_or_else(|| "0.0.0.0:8080".into()),
            database_url,
            db_max_connections: get("ZB_DB_MAX_CONNECTIONS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(10),
            google_client_id: get("GOOGLE_CLIENT_ID").filter(|v| !v.is_empty()),
            google_client_secret: get("GOOGLE_CLIENT_SECRET").filter(|v| !v.is_empty()),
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
        assert!(cfg.google_client_id.is_none());
        assert!(cfg.google_client_secret.is_none());
    }
}
