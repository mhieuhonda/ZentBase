//! G19 — plugin giao diện: chủ đề màu, logo, tên hiển thị khai báo qua cấu
//! hình `ZB_UI_*`, phục vụ tại `/brand/*` và các filter Askama.
//!
//! Nguyên tắc: CSP giữ nguyên như trước G19. Chủ đề là một tệp CSS **cùng
//! nguồn** (`style-src 'self'`), logo là ảnh **cùng nguồn** (`img-src 'self'`);
//! không nạp JS ngoài, không đổi một chữ nào trong hằng CSP.

use std::sync::OnceLock;

use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use sha2::{Digest, Sha256};

use crate::cache::{content_etag, respond_with_etag};
use crate::config::UiTheme;
use crate::state::AppState;

// ---------- nhãn hiệu hiệu lực ----------

/// Tên + logo cấu hình, đọc bởi filter template ở mọi trang.
/// Đặt một lần lúc khởi động — nhãn hiệu là cấu hình tĩnh của tiến trình.
pub struct Brand {
    pub name: Option<String>,
    pub has_logo: bool,
}

static BRAND: OnceLock<Brand> = OnceLock::new();

/// Ghi nhận nhãn hiệu từ cấu hình; gọi một lần trong main() trước khi phục vụ.
pub fn init(ui: &UiTheme) {
    let _ = BRAND.set(Brand {
        name: ui.brand_name.clone(),
        has_logo: ui.logo.is_some(),
    });
}

fn brand() -> Option<&'static Brand> {
    BRAND.get()
}

/// Filter Askama: `{{ "ZentBase"|brand_name }}` — tên cấu hình nếu có,
/// không thì giữ nguyên giá trị mặc định viết trong template.
#[allow(dead_code)]
#[askama::filter_fn]
pub fn brand_name<D: std::fmt::Display>(
    fallback: D,
    _: &dyn askama::Values,
) -> askama::Result<String> {
    Ok(brand()
        .and_then(|b| b.name.clone())
        .unwrap_or_else(|| fallback.to_string()))
}

/// Filter Askama: `{{ "/static/favicon.svg"|brand_logo }}` — `/brand/logo`
/// khi chủ hệ thống đã khai báo logo, không thì giữ nguyên mặc định.
#[allow(dead_code)]
#[askama::filter_fn]
pub fn brand_logo<D: std::fmt::Display>(
    fallback: D,
    _: &dyn askama::Values,
) -> askama::Result<String> {
    Ok(brand()
        .filter(|b| b.has_logo)
        .map(|_| "/brand/logo".to_string())
        .unwrap_or_else(|| fallback.to_string()))
}

// ---------- sinh theme.css ----------

/// Sinh `theme.css` từ cấu hình. Mọi giá trị là màu hex đã chuẩn hoá hoặc số
/// nguyên — không có đường chèn CSS từ ngoài vào trang.
pub fn theme_css(ui: &UiTheme) -> String {
    let mut css =
        String::from("/* Chủ đề giao diện ZentBase (G19) — sinh từ cấu hình, CSP giữ nguyên. */\n");
    let mut root: Vec<String> = Vec::new();
    if let Some(c) = &ui.accent {
        root.push(format!("--accent: {c};"));
    }
    if let Some(c) = ui.strong_light() {
        root.push(format!("--accent-strong: {c};"));
    }
    if let Some(c) = ui.soft_light() {
        root.push(format!("--accent-soft: {c};"));
    }
    for (key, c) in [
        ("--bg", &ui.bg),
        ("--surface", &ui.surface),
        ("--ink", &ui.ink),
        ("--muted", &ui.muted),
        ("--line", &ui.line),
        ("--danger", &ui.danger),
    ] {
        if let Some(c) = c {
            root.push(format!("{key}: {c};"));
        }
    }
    if let Some(r) = ui.radius {
        root.push(format!("--radius: {r}px;"));
    }
    if !root.is_empty() {
        css.push_str(":root {\n");
        for l in &root {
            css.push_str("    ");
            css.push_str(l);
            css.push('\n');
        }
        css.push_str("}\n");
    }
    // Chủ đề tối: giữ bảng màu nền sẵn của ZentBase, chỉ mang màu nhấn sang.
    let mut dark: Vec<String> = Vec::new();
    if let Some(c) = &ui.accent {
        dark.push(format!("--accent: {c};"));
    }
    if let Some(c) = ui.strong_dark() {
        dark.push(format!("--accent-strong: {c};"));
    }
    if let Some(c) = ui.soft_dark() {
        dark.push(format!("--accent-soft: {c};"));
    }
    if !dark.is_empty() {
        let body: String = dark.iter().map(|l| format!("    {l}\n")).collect();
        css.push_str(&format!(
            ":root[data-theme=\"dark\"] {{\n{body}}}\n@media (prefers-color-scheme: dark) {{\n    :root:not([data-theme=\"light\"]) {{\n{body}    }}\n}}\n"
        ));
    }
    css
}

// ---------- handler ----------

/// GET /brand/theme.css — chủ đề màu khai báo qua cấu hình.
pub async fn theme_css_route(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let body = theme_css(&state.config.ui);
    let checksum = Sha256::digest(body.as_bytes())
        .iter()
        .take(12)
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    const CACHE: &str = "public, max-age=300";
    if let Some(nm) = respond_with_etag(&headers, &checksum, CACHE) {
        return nm;
    }
    (
        [(header::CACHE_CONTROL, CACHE)],
        [(header::ETAG, content_etag(&checksum))],
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        body,
    )
        .into_response()
}

/// GET /brand/logo — tệp logo đã đọc sẵn vào bộ nhớ lúc khởi động.
pub async fn logo_route(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(logo) = &state.config.ui.logo else {
        return StatusCode::NOT_FOUND.into_response();
    };
    const CACHE: &str = "public, max-age=3600";
    if let Some(nm) = respond_with_etag(&headers, &logo.etag, CACHE) {
        return nm;
    }
    (
        [(header::CACHE_CONTROL, CACHE)],
        [(header::ETAG, content_etag(&logo.etag))],
        [(header::CONTENT_TYPE, logo.content_type)],
        logo.bytes.clone(),
    )
        .into_response()
}

/// Router của tầng plugin giao diện — công khai, không cần phiên.
pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/brand/theme.css", axum::routing::get(theme_css_route))
        .route("/brand/logo", axum::routing::get(logo_route))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ui(accent: Option<&str>) -> UiTheme {
        UiTheme {
            accent: accent.map(str::to_owned),
            ..UiTheme::default()
        }
    }

    #[test]
    fn theme_rong_khi_khong_cau_hinh() {
        let css = theme_css(&UiTheme::default());
        assert!(!css.contains("--accent:"));
        assert!(!css.contains("data-theme"));
    }

    #[test]
    fn theme_chi_accent_sinh_ca_bon_khoi() {
        let css = theme_css(&ui(Some("#b3402f")));
        assert!(
            css.contains("--accent: #b3402f;"),
            "chủ đề sáng nhận màu gốc"
        );
        assert!(
            css.matches("--accent: ").count() == 3,
            "màu nhấn xuất hiện ở :root, dark tường minh và dark theo hệ thống"
        );
        assert!(css.contains(":root[data-theme=\"dark\"]"));
        assert!(css.contains("@media (prefers-color-scheme: dark)"));
        assert!(css.contains(":root:not([data-theme=\"light\"])"));
    }

    #[test]
    fn theme_day_du_giu_dung_bien() {
        let css = theme_css(&UiTheme {
            bg: Some("#101010".into()),
            surface: Some("#202020".into()),
            ink: Some("#eeeeee".into()),
            muted: Some("#999999".into()),
            line: Some("#333333".into()),
            danger: Some("#ff0000".into()),
            radius: Some(8),
            ..ui(Some("#123456"))
        });
        assert!(css.contains("--bg: #101010;"));
        assert!(css.contains("--danger: #ff0000;"));
        assert!(css.contains("--radius: 8px;"));
        // Màu nền khai báo chỉ áp chủ đề sáng — chủ đề tối giữ bảng sẵn.
        assert_eq!(css.matches("--bg:").count(), 1);
    }

    #[test]
    fn theme_khong_chua_ky_tu_doc_hai() {
        // Mọi giá trị qua norm_hex nên CSS không bao giờ chứa ngoặc hay thẻ.
        let css = theme_css(&ui(Some("#0d7a5c")));
        assert!(!css.contains('<'));
        assert!(!css.contains('\''));
    }
}
