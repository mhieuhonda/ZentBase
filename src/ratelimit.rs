//! Giới hạn tỷ lệ phân tầng (G11): cửa sổ trượt trong bộ nhớ, khoá theo IP
//! hoặc theo người dùng (id phiên / giá trị token), kèm dọn định kỳ.
//!
//! Tầng hiện tại:
//!
//! * **Xác thực** (G2): login 10/5 phút, register / invite 5/5 phút, đổi mật
//!   khẩu 10/5 phút — theo IP.
//! * **API** `/api/v1/*` (G11): mỗi IP `ZB_RATE_API_PER_MIN` (mặc định 240)
//!   mỗi phút, mỗi phiên / token như nhau — client script lỗi hoặc tài khoản
//!   bị lộ không dập được server.
//! * **Ghi trên web** `/app/*` (G11): thao tác POST/PUT/PATCH/DELETE mỗi
//!   IP / mỗi phiên `ZB_RATE_WEB_PER_MIN` (mặc định 200) mỗi phút.
//!
//! Giới hạn theo phiên dùng hash cookie / token: không tốn truy vấn DB và
//! tự tách đúng từng người đăng nhập.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct RateLimiter {
    attempts: Mutex<HashMap<String, VecDeque<Instant>>>,
}

impl RateLimiter {
    /// Cho phép tối đa `max` lần gọi trong `window` cho một khoá.
    /// Trả về `true` nếu lượt gọi được chấp nhận (lượt này đã được ghi nhận).
    pub fn check(&self, key: &str, max: usize, window: Duration) -> bool {
        let mut map = self.attempts.lock().expect("khóa rate limit bị poison");
        let now = Instant::now();
        let queue = map.entry(key.to_owned()).or_default();
        while let Some(front) = queue.front().copied() {
            if now.duration_since(front) > window {
                queue.pop_front();
            } else {
                break;
            }
        }
        if queue.len() >= max {
            return false;
        }
        queue.push_back(now);
        true
    }

    /// Dọn toàn bộ khoá đã hết cửa sổ — worker nền gọi định kỳ để bảng hash
    /// không giữ mãi các IP / phiên cũ.
    pub fn prune(&self, window: Duration) {
        let mut map = self.attempts.lock().expect("khóa rate limit bị poison");
        let now = Instant::now();
        map.retain(|_, queue| {
            while let Some(front) = queue.front().copied() {
                if now.duration_since(front) > window {
                    queue.pop_front();
                } else {
                    break;
                }
            }
            !queue.is_empty()
        });
    }
}

/// Khoá rate limit cho một hành động từ một địa chỉ IP.
pub fn action_key(ip: IpAddr, action: &str) -> String {
    format!("{ip}:{action}")
}

/// Khoá theo người dùng (phiên / token): hash để không lưu giá trị bí mật
/// làm khoá trong bộ nhớ.
pub fn user_key(secret: &str, action: &str) -> String {
    use sha2::{Digest, Sha256};
    let hash = hex(&Sha256::digest(secret.as_bytes()));
    format!("u:{}:{}", action, &hash[..16])
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_after_limit_within_window() {
        let limiter = RateLimiter::default();
        for _ in 0..3 {
            assert!(limiter.check("a:login", 3, Duration::from_secs(60)));
        }
        assert!(!limiter.check("a:login", 3, Duration::from_secs(60)));
        // IP khác không bị ảnh hưởng.
        assert!(limiter.check("b:login", 3, Duration::from_secs(60)));
    }

    #[test]
    fn user_key_is_stable_and_hashed() {
        let a = user_key("cookie-secret-1", "api");
        let b = user_key("cookie-secret-1", "api");
        let c = user_key("cookie-secret-2", "api");
        assert_eq!(a, b, "cùng bí mật — cùng khoá");
        assert_ne!(a, c, "khác bí mật — khác khoá");
        assert!(
            !a.contains("cookie-secret"),
            "không lộ giá trị bí mật trong khoá"
        );
    }

    #[test]
    fn prune_drops_stale_keys() {
        let limiter = RateLimiter::default();
        limiter.check("a:x", 3, Duration::from_millis(20));
        assert!(limiter.check("b:y", 3, Duration::from_millis(20)));
        std::thread::sleep(Duration::from_millis(40));
        limiter.prune(Duration::from_millis(20));
        // Sau prune mọi khoá cũ đã bay — khoá mới vẫn hoạt động.
        assert!(limiter.check("a:x", 3, Duration::from_millis(20)));
    }
}
