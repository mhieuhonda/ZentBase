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
    /// Múi giờ hiển thị/nhập của lịch (V2-33/V2-60) — IANA, vd Asia/Ho_Chi_Minh.
    pub timezone: String,
    /// Số phiên bản tệp giữ lại cho mỗi tệp.
    pub file_versions: i32,
    // ---- G11: bảo mật & vận hành ----
    /// Trần request API mỗi phút, trên một IP / một phiên (G11).
    pub rate_api_per_min: u32,
    /// Trần thao tác ghi mỗi phút trên trang web, trên một IP / một phiên.
    pub rate_web_per_min: u32,
    /// Bearer token bảo vệ /metrics; bỏ trống thì chỉ cho loopback.
    pub metrics_token: Option<String>,
    /// Dải IP (IP hoặc CIDR, cách nhau bằng dấu phẩy) của reverse proxy được
    /// tin khi đọc X-Forwarded-For. Bỏ trống = loopback + mạng riêng.
    pub trusted_proxies: Vec<String>,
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
    /// Khoá bọc seed Ed25519 của nút federation (ZB_FED_SEED_KEY, hex 32 byte)
    /// — federation::node_key đọc trực tiếp từ env; đặt tại đây chỉ để ghi chú.
    // ---- G19: hệ plugin ----
    /// Plugin giao diện: chủ đề màu, logo, tên hiển thị — khai báo qua `ZB_UI_*`.
    pub ui: UiTheme,
    /// Plugin backend: những gì chủ hệ thống khai báo trong tệp `ZB_PLUGINS_FILE`.
    pub plugins: Vec<PluginDecl>,
}

// ---------- G19: plugin giao diện ----------

/// Một màu hợp lệ đã chuẩn hoá về dạng `#rrggbb` viết thường.
fn norm_hex(raw: &str) -> Option<String> {
    let s = raw.trim().to_ascii_lowercase();
    let hex = s.strip_prefix('#')?;
    let (r, g, b) = match hex.len() {
        3 => {
            let b3 = hex.as_bytes();
            // Mở rộng #abc thành #aabbcc.
            ([b3[0], b3[0]], [b3[1], b3[1]], [b3[2], b3[2]])
        }
        6 => {
            let b6 = hex.as_bytes();
            ([b6[0], b6[1]], [b6[2], b6[3]], [b6[4], b6[5]])
        }
        _ => return None,
    };
    let bytes = [r, g, b].concat();
    if !bytes.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    Some(format!("#{}", String::from_utf8(bytes).ok()?))
}

/// Trộn hai màu theo tỉ lệ `t` của `b` (0–255; CSP chỉ nhận hex đã kiểm tra).
fn mix(a: &str, b: &str, t: u8) -> String {
    let pa = norm_hex(a).expect("màu đầu đã chuẩn hoá");
    let pb = norm_hex(b).expect("màu trộn đã chuẩn hoá");
    let mut out = String::from("#");
    for i in 0..3 {
        let va = u8::from_str_radix(&pa[1 + i * 2..3 + i * 2], 16).expect("hex hợp lệ");
        let vb = u8::from_str_radix(&pb[1 + i * 2..3 + i * 2], 16).expect("hex hợp lệ");
        let t = i32::from(t);
        let v = ((i32::from(va) * (255 - t) + i32::from(vb) * t) / 255) as u8;
        out.push_str(&format!("{v:02x}"));
    }
    out
}

/// Logo đọc sẵn vào bộ nhớ lúc khởi động: đường dẫn khai báo trỏ tệp có sẵn
/// trên máy chủ (svg / png / jpg / webp / gif), tối đa 1 MB.
#[derive(Debug, Clone)]
pub struct Logo {
    pub bytes: Vec<u8>,
    pub content_type: &'static str,
    /// ETag ngắn theo nội dung — dùng cho cả /brand/theme.css lẫn /brand/logo.
    pub etag: String,
}

/// Chủ đề giao diện khai báo qua biến `ZB_UI_*` (G19). Mọi giá trị đã qua kiểm
/// tra (hex chuẩn hoá, số nguyên) trước khi vào cấu hình — tệp theme.css sinh
/// ra từ đây không có đường chèn CSS từ ngoài.
#[derive(Debug, Clone, Default)]
pub struct UiTheme {
    /// Tên hiển thị thay cho wordmark "ZentBase".
    pub brand_name: Option<String>,
    /// Logo thay ô vuông chữ Z.
    pub logo: Option<Logo>,
    pub accent: Option<String>,
    /// Đối trọng tối của màu nhấn (chủ đề sáng); tự suy ra nếu chỉ khai báo accent.
    pub accent_strong: Option<String>,
    /// Nền nhạt của màu nhấn (chủ đề sáng); tự suy ra nếu chỉ khai báo accent.
    pub accent_soft: Option<String>,
    /// Các màu nền / chữ của chủ đề sáng — chủ đề tối giữ bảng màu sẵn.
    pub bg: Option<String>,
    pub surface: Option<String>,
    pub ink: Option<String>,
    pub muted: Option<String>,
    pub line: Option<String>,
    pub danger: Option<String>,
    /// Bo góc (px), 0–24 — nút điều chỉnh bố cục không cần đụng JS.
    pub radius: Option<u8>,
}

impl UiTheme {
    /// Có gì đó để ghi đè lên giao diện mặc định không?
    pub fn is_custom(&self) -> bool {
        self.brand_name.is_some()
            || self.logo.is_some()
            || self.accent.is_some()
            || self.accent_strong.is_some()
            || self.accent_soft.is_some()
            || self.bg.is_some()
            || self.surface.is_some()
            || self.ink.is_some()
            || self.muted.is_some()
            || self.line.is_some()
            || self.danger.is_some()
            || self.radius.is_some()
    }

    /// Đối trọng tối của màu nhấn theo chủ đề sáng: tối hơn màu gốc một nấc.
    pub fn strong_light(&self) -> Option<String> {
        self.accent_strong
            .clone()
            .or_else(|| self.accent.as_ref().map(|c| mix(c, "#000000", 46)))
    }

    /// Nền nhạt của màu nhấn theo chủ đề sáng: trộn trắng.
    pub fn soft_light(&self) -> Option<String> {
        self.accent_soft
            .clone()
            .or_else(|| self.accent.as_ref().map(|c| mix(c, "#ffffff", 224)))
    }

    /// Đối trọng của màu nhấn theo chủ đề tối: sáng hơn màu gốc một nấc.
    pub fn strong_dark(&self) -> Option<String> {
        self.accent_strong
            .clone()
            .or_else(|| self.accent.as_ref().map(|c| mix(c, "#ffffff", 30)))
    }

    /// Nền nhạt của màu nhấn theo chủ đề tối: trộn về đen.
    pub fn soft_dark(&self) -> Option<String> {
        self.accent_soft
            .clone()
            .or_else(|| self.accent.as_ref().map(|c| mix(c, "#000000", 148)))
    }

    fn color(get: &impl Fn(&str) -> Option<String>, key: &str) -> Result<Option<String>> {
        match get(key).map(|v| norm_hex(&v)) {
            None => Ok(None),
            Some(None) => anyhow::bail!("{key} không đúng dạng màu #rgb hoặc #rrggbb"),
            Some(Some(c)) => Ok(Some(c)),
        }
    }
}

fn load_ui(get: &impl Fn(&str) -> Option<String>) -> Result<UiTheme> {
    let mut ui = UiTheme {
        brand_name: get("ZB_UI_NAME")
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty() && v.chars().count() <= 40),
        logo: None,
        accent: UiTheme::color(get, "ZB_UI_ACCENT")?,
        accent_strong: UiTheme::color(get, "ZB_UI_ACCENT_STRONG")?,
        accent_soft: UiTheme::color(get, "ZB_UI_ACCENT_SOFT")?,
        bg: UiTheme::color(get, "ZB_UI_BG")?,
        surface: UiTheme::color(get, "ZB_UI_SURFACE")?,
        ink: UiTheme::color(get, "ZB_UI_INK")?,
        muted: UiTheme::color(get, "ZB_UI_MUTED")?,
        line: UiTheme::color(get, "ZB_UI_LINE")?,
        danger: UiTheme::color(get, "ZB_UI_DANGER")?,
        radius: get("ZB_UI_RADIUS")
            .and_then(|v| v.trim().parse().ok())
            .filter(|v| *v <= 24),
    };
    if let Some(path) = get("ZB_UI_LOGO")
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
    {
        ui.logo = Some(load_logo(&path).with_context(|| format!("ZB_UI_LOGO={path}"))?);
    }
    Ok(ui)
}

/// Đọc tệp logo từ đĩa: chỉ nhận vài đuôi ảnh an toàn, chặn tệp quá lớn.
fn load_logo(path: &str) -> Result<Logo> {
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    let content_type = match ext.as_str() {
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => anyhow::bail!("logo cần là tệp .svg / .png / .jpg / .webp / .gif"),
    };
    let bytes = std::fs::read(path).context("không đọc được tệp logo")?;
    if bytes.is_empty() {
        anyhow::bail!("tệp logo rỗng");
    }
    if bytes.len() > 1_048_576 {
        anyhow::bail!("logo tối đa 1 MB");
    }
    use sha2::{Digest, Sha256};
    let etag = Sha256::digest(&bytes)
        .iter()
        .take(12)
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    Ok(Logo {
        bytes,
        content_type,
        etag,
    })
}

// ---------- G19: plugin backend ----------

/// Một plugin backend trong `ZB_PLUGINS_FILE`: entry trỏ binary / script có
/// sẵn trên máy chủ, chạy trong worker, token API riêng theo phạm vi khai báo.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct PluginDecl {
    /// Tên ngắn `[a-z0-9-]`, dùng làm khoá mọi nơi (tài khoản, vai, nhật ký).
    pub name: String,
    /// Lệnh chạy — đường dẫn tuyệt đối tới binary/script có sẵn trên máy chủ.
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Chu kỳ chạy (giây), tối thiểu 30.
    #[serde(default = "default_plugin_interval")]
    pub interval_secs: i64,
    /// Trần thời gian một lần chạy (giây), 5–3600.
    #[serde(default = "default_plugin_timeout")]
    pub timeout_secs: i64,
    /// Token API của plugin có phạm vi ghi không, hay chỉ đọc.
    #[serde(default)]
    pub write: bool,
}

fn default_plugin_interval() -> i64 {
    300
}

fn default_plugin_timeout() -> i64 {
    120
}

fn load_plugins(get: &impl Fn(&str) -> Option<String>) -> Result<Vec<PluginDecl>> {
    let Some(path) = get("ZB_PLUGINS_FILE")
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
    else {
        return Ok(vec![]);
    };
    let raw = std::fs::read_to_string(&path)
        .with_context(|| format!("không đọc được ZB_PLUGINS_FILE={path}"))?;
    let decls: Vec<PluginDecl> =
        serde_json::from_str(&raw).context("ZB_PLUGINS_FILE không đúng dạng JSON")?;
    let mut seen = std::collections::HashSet::new();
    for d in &decls {
        let n = d.name.chars().count();
        let ok_shape = (2..=28).contains(&n)
            && d.name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !ok_shape {
            anyhow::bail!(
                "tên plugin \"{}\" cần 2–28 ký tự thường, số và gạch ngang",
                d.name
            );
        }
        if !seen.insert(d.name.clone()) {
            anyhow::bail!("tên plugin khai báo trùng nhau: {}", d.name);
        }
        if !d.command.starts_with('/') {
            anyhow::bail!("lệnh plugin {} cần đường dẫn tuyệt đối", d.name);
        }
        if !(30..=86_400).contains(&d.interval_secs) {
            anyhow::bail!("plugin {} cần chu kỳ 30–86400 giây", d.name);
        }
        if !(5..=3600).contains(&d.timeout_secs) {
            anyhow::bail!("plugin {} cần trần thời gian 5–3600 giây", d.name);
        }
    }
    Ok(decls)
}

/// Các vai hợp lệ cho `ZB_DEFAULT_ROLE`; khớp với seed trong migration 0003.
const VALID_DEFAULT_ROLES: &[&str] = &["owner", "admin", "member", "viewer"];

/// Múi giờ fallback toàn cục (V2-59): dùng ở nơi không có AppState tay
/// (parser iCal trong apps.rs). Mặc định giờ Việt Nam.
pub static TZ_FALLBACK: std::sync::OnceLock<chrono_tz::Tz> = std::sync::OnceLock::new();

impl Config {
    /// Múi giờ đã parse; cache vì parse IANA đắt và gọi mỗi dòng lịch.
    pub fn tz(&self) -> chrono_tz::Tz {
        static CACHE: std::sync::OnceLock<chrono_tz::Tz> = std::sync::OnceLock::new();
        *CACHE.get_or_init(|| {
            let parsed = self
                .timezone
                .parse()
                .unwrap_or(chrono_tz::Asia::Ho_Chi_Minh);
            let _ = TZ_FALLBACK.set(parsed);
            parsed
        })
    }

    pub fn from_env() -> Result<Self> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// PH4-12/16: parse env số lỗi trước đây im lặng về default — operator
    /// không bao giờ biết ZB_SESSION_TTL_HOURS=abc bị bỏ. Giờ warn rõ ràng.
    fn warn_bad_env(key: &str, raw: &str) {
        tracing::warn!(
            key,
            raw,
            "biến môi trường số không đọc được — dùng mặc định"
        );
    }

    fn num_env(get: &impl Fn(&str) -> Option<String>, key: &str, default: u64) -> u64 {
        match get(key) {
            Some(v) => match v.trim().parse::<u64>() {
                Ok(n) => n,
                Err(_) => {
                    Self::warn_bad_env(key, &v);
                    default
                }
            },
            None => default,
        }
    }

    /// Tách hàm nạp cấu hình khỏi biến môi trường để dễ kiểm thử.
    fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let database_url = get("DATABASE_URL").context("thiếu biến môi trường DATABASE_URL")?;
        let ttl_hours: u64 = Self::num_env(&get, "ZB_SESSION_TTL_HOURS", 336);
        let invite_hours: u64 = Self::num_env(&get, "ZB_INVITE_TTL_HOURS", 72);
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
            // V2-78: 20 run song song + SMTP 20s cần pool ≥ 20; 10 trước đây
            // làm request người dùng xếp hàng mỗi automation burst.
            db_max_connections: Self::num_env(&get, "ZB_DB_MAX_CONNECTIONS", 20).clamp(1, 1000)
                as u32,
            session_ttl_secs: ttl_hours.max(1) * 3600,
            session_idle_secs: {
                let raw = get("ZB_SESSION_IDLE_MINUTES");
                let m: u64 = match raw {
                    Some(v) => match v.trim().parse::<u64>() {
                        Ok(n) => n,
                        Err(_) => {
                            Self::warn_bad_env("ZB_SESSION_IDLE_MINUTES", &v);
                            720
                        }
                    },
                    None => 720,
                };
                m.max(1) * 60
            },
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
            // V2-33/V2-60: lịch hiển thị và nhập theo múi giờ này (IANA);
            // mặc định giờ Việt Nam vì sản phẩm nền tiếng Việt.
            timezone: get("ZB_TIMEZONE").unwrap_or_else(|| "Asia/Ho_Chi_Minh".into()),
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
            trusted_proxies: get("ZB_TRUSTED_PROXIES")
                .map(|v| {
                    v.split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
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
            ui: load_ui(&get)?,
            plugins: load_plugins(&get)?,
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
        assert_eq!(cfg.db_max_connections, 20);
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

    #[test]
    fn g19_ui_mac_dinh_khi_khong_khai_bao() {
        let cfg = Config::from_lookup(|k| (k == "DATABASE_URL").then(|| "postgres://t".into()))
            .expect("cấu hình phải hợp lệ");
        assert!(!cfg.ui.is_custom());
        assert!(cfg.plugins.is_empty());
    }

    #[test]
    fn g19_ui_mau_duoc_chuan_hoa() {
        let cfg = Config::from_lookup(|k| match k {
            "DATABASE_URL" => Some("postgres://t".into()),
            "ZB_UI_ACCENT" => Some("#B3402F".into()),
            _ => None,
        })
        .expect("cấu hình phải hợp lệ");
        let ui = &cfg.ui;
        assert_eq!(ui.accent.as_deref(), Some("#b3402f"));
        assert_eq!(
            ui.strong_light().as_deref(),
            Some(mix("#b3402f", "#000000", 46)).as_deref()
        );
        assert_eq!(
            ui.strong_dark().as_deref(),
            Some(mix("#b3402f", "#ffffff", 30)).as_deref()
        );
        // Chỉ accent cũng đủ sinh toàn bộ ba biến màu của cả hai chủ đề.
        assert!(ui.soft_light().is_some() && ui.soft_dark().is_some());
    }

    #[test]
    fn g19_ui_mau_sai_dinh_dang_bi_chan() {
        let cfg = Config::from_lookup(|k| match k {
            "DATABASE_URL" => Some("postgres://t".into()),
            "ZB_UI_ACCENT" => Some("red".into()),
            _ => None,
        });
        assert!(cfg.is_err(), "màu lạ phải bị chặn ngay khi khởi động");
    }

    #[test]
    fn g19_hex_ba_chu_so_mo_rong() {
        assert_eq!(norm_hex("#abc").as_deref(), Some("#aabbcc"));
        assert_eq!(norm_hex(" #0D7A5C ").as_deref(), Some("#0d7a5c"));
        assert_eq!(norm_hex("#12345"), None);
        assert_eq!(norm_hex("blue"), None);
    }

    #[test]
    fn g19_tron_mau_dung_duong_thang() {
        // Trộn trắng hoàn toàn ra trắng, trộn đen hoàn toàn ra đen.
        assert_eq!(mix("#336699", "#ffffff", 255), "#ffffff");
        assert_eq!(mix("#336699", "#000000", 255), "#000000");
        // T = 0 giữ nguyên màu gốc.
        assert_eq!(mix("#336699", "#ffffff", 0), "#336699");
    }

    #[test]
    fn g19_plugins_file_trong_thu_muc_tmp_hop_le() {
        let dir = std::env::temp_dir().join(format!("zb-cfg-g19-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("plugins.json");
        std::fs::write(
            &path,
            r#"[{"name":"do-vs","command":"/usr/local/bin/do-vs.sh","args":["--dem"],"interval_secs":60,"timeout_secs":30,"write":true}]"#,
        )
        .unwrap();
        let p = path.to_str().unwrap().to_owned();
        let cfg = Config::from_lookup(move |k| match k {
            "DATABASE_URL" => Some("postgres://t".into()),
            "ZB_PLUGINS_FILE" => Some(p.clone()),
            _ => None,
        })
        .expect("khai báo plugin hợp lệ");
        assert_eq!(cfg.plugins.len(), 1);
        assert_eq!(cfg.plugins[0].name, "do-vs");
        assert!(cfg.plugins[0].write);
        assert_eq!(cfg.plugins[0].args, vec!["--dem"]);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn g19_plugins_ten_va_lenh_sai_bi_chan() {
        let dir = std::env::temp_dir().join(format!("zb-cfg-g19-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (body, why) in [
            (r#"[{"name":"Viết Hoa","command":"/bin/x"}]"#, "tên hoa"),
            (r#"[{"name":"ok","command":"rel/ative"}]"#, "lệnh tương đối"),
            (
                r#"[{"name":"ok","command":"/bin/x","interval_secs":5}]"#,
                "chu kỳ quá ngắn",
            ),
            (
                r#"[{"name":"ok","command":"/bin/x","timeout_secs":99999}]"#,
                "trần quá dài",
            ),
        ] {
            let path = dir.join(format!("bad-{}.json", why.len() + body.len()));
            std::fs::write(&path, body).unwrap();
            let p = path.to_str().unwrap().to_owned();
            let cfg = Config::from_lookup(move |k| match k {
                "DATABASE_URL" => Some("postgres://t".into()),
                "ZB_PLUGINS_FILE" => Some(p.clone()),
                _ => None,
            });
            assert!(cfg.is_err(), "khai báo sai ({why}) phải bị chặn");
            std::fs::remove_file(&path).ok();
        }
        std::fs::remove_dir(&dir).ok();
    }
}
