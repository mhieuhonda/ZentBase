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

/// URL quay về an toàn cho redirect sau một form: chỉ nhận đường dẫn nội bộ
/// (bắt đầu bằng `/`, không phải `//host` hay `/\host`, không ký tự điều khiển),
/// ngoài ra dùng `fallback` — chặn open redirect qua trường `back` của form.
pub fn safe_back(raw: &str, fallback: &str) -> String {
    let internal = raw.starts_with('/')
        && !raw[1..].starts_with(['/', '\\'])
        && !raw.bytes().any(|b| b <= 0x20 || b == 0x7f);
    if internal {
        raw.to_owned()
    } else {
        fallback.to_owned()
    }
}

/// Ô dữ liệu ghi ra CSV / bảng tính mà máy khách có thể mở bằng Excel hoặc
/// LibreOffice Calc: ô bắt đầu bằng `=`, `+`, `-`, `@` bị bảng tính chạy
/// như công thức (gọi DDE, truy URL ngoài…). Chèn nháy đơn để Excel coi là
/// văn bản. Số âm, số dương có dấu vẫn giữ nguyên để còn tính toán được.
pub fn csv_safe(s: &str) -> String {
    let t = s.trim_start_matches([' ', '\t', '\r', '\n']);
    let dangerous = match t.as_bytes().first() {
        Some(b'=') | Some(b'@') => true,
        Some(b'+') | Some(b'-') => {
            t.trim_start_matches(['+', '-']).is_empty() || t.parse::<f64>().is_err()
        }
        _ => false,
    };
    if dangerous {
        format!("'{s}")
    } else {
        s.to_owned()
    }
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

    #[test]
    fn safe_back_chi_nhan_duong_dan_noi_bo() {
        use super::safe_back;
        assert_eq!(
            safe_back("/app/files?folder=1", "/app"),
            "/app/files?folder=1"
        );
        assert_eq!(safe_back("", "/app"), "/app");
        assert_eq!(safe_back("https://evil.example/", "/app"), "/app");
        assert_eq!(safe_back("//evil.example/", "/app"), "/app");
        assert_eq!(safe_back("/\\evil.example/", "/app"), "/app");
        assert_eq!(safe_back("/app\r\nLocation: x", "/app"), "/app");
        assert_eq!(safe_back("evil.example/", "/app"), "/app");
    }

    #[test]
    fn csv_safe_vo_hieu_cong_thuc() {
        use super::csv_safe;
        assert_eq!(
            csv_safe("=HYPERLINK(\"http://x\")"),
            "'=HYPERLINK(\"http://x\")"
        );
        assert_eq!(csv_safe("@SUM(1)"), "'@SUM(1)");
        assert_eq!(
            csv_safe("-2+3+cmd|' /C calc'!A0"),
            "'-2+3+cmd|' /C calc'!A0"
        );
        assert_eq!(csv_safe("  =1+1"), "'  =1+1");
        assert_eq!(csv_safe("-12.5"), "-12.5");
        assert_eq!(csv_safe("+5"), "+5");
        assert_eq!(csv_safe("Nguyễn Văn A"), "Nguyễn Văn A");
        assert_eq!(csv_safe(""), "");
    }
}
