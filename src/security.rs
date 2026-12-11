//! G11 — header bảo mật + CSP chặt cho mọi phản hồi.
//!
//! CSP không có `unsafe-inline` cho script: mọi script của ứng dụng là tệp
//! tĩnh `/static/…`, confirm trước khi xoá đi qua listener ủy quyền
//! (`static/js/app.js`) theo thuộc tính `data-confirm` — không còn
//! `onsubmit` inline. `style-src` để `'unsafe-inline'` cho thuộc tính
//! `style="width:…"` động của cột grid (criterion chỉ cấm inline cho script).

use axum::http::header::{
    HeaderValue, CONTENT_SECURITY_POLICY, REFERRER_POLICY, STRICT_TRANSPORT_SECURITY,
    X_CONTENT_TYPE_OPTIONS, X_FRAME_OPTIONS,
};
use axum::response::Response;

/// CSP chặt: script chỉ từ nguồn mình, không inline, không eval.
pub const CSP: &str = "default-src 'self'; \
script-src 'self'; \
style-src 'self' 'unsafe-inline'; \
img-src 'self' data:; \
font-src 'self'; \
connect-src 'self'; \
object-src 'none'; \
frame-src 'self'; \
base-uri 'self'; \
form-action 'self'; \
frame-ancestors 'self'";

/// Áp bộ header bảo mật lên một response — kể cả tệp tĩnh và trang lỗi;
/// được gọi bởi middleware gộp `security_headers_with_metrics` trong routes.
pub fn security_headers_response(mut res: Response) -> Response {
    let headers = res.headers_mut();
    headers.insert(CONTENT_SECURITY_POLICY, HeaderValue::from_static(CSP));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    // SAMEORIGIN (không DENY) để iframe xem trước PDF nội bộ vẫn hoạt động.
    headers.insert(X_FRAME_OPTIONS, HeaderValue::from_static("SAMEORIGIN"));
    headers.insert(
        REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    // Không cho trang khác nhúng ảnh / tệp của người dùng.
    headers.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        "cross-origin-opener-policy",
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        "permissions-policy",
        HeaderValue::from_static("camera=(), microphone=(), geolocation=(), payment=(), usb=()"),
    );
    // HSTS chỉ có hiệu lực trên HTTPS; phản hồi HTTP thuần bị trình duyệt bỏ qua.
    headers.insert(
        STRICT_TRANSPORT_SECURITY,
        HeaderValue::from_static("max-age=31536000"),
    );
    res
}

#[cfg(test)]
mod tests {
    use super::CSP;

    #[test]
    fn csp_khong_cho_phep_script_inline() {
        // Criterion G11: script-src tuyệt đối không có 'unsafe-inline'.
        let script_src = CSP
            .split(';')
            .map(str::trim)
            .find(|d| d.starts_with("script-src"))
            .expect("phải có script-src");
        assert!(
            script_src.contains("'self'"),
            "script chỉ từ 'self': {script_src}"
        );
        assert!(
            !script_src.contains("unsafe-inline") && !script_src.contains("unsafe-eval"),
            "script-src không được chứa unsafe-*: {script_src}"
        );
        // Không có default-src mở rộng cho script.
        let default_src = CSP
            .split(';')
            .map(str::trim)
            .find(|d| d.starts_with("default-src"))
            .unwrap();
        assert_eq!(default_src, "default-src 'self'");
    }
}
