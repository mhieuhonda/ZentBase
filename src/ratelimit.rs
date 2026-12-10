//! Giới hạn tỷ lệ theo IP với cửa sổ trượt trong bộ nhớ.
//! Đủ dùng cho luồng xác thực; các tầng limit mạnh hơn sẽ chốt ở G11.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct RateLimiter {
    attempts: Mutex<HashMap<String, VecDeque<Instant>>>,
}

impl RateLimiter {
    /// Cho phép tối đa `max` lần gọi trong `window` cho một khoá (ip + hành động).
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
}

/// Khoá rate limit cho một hành động từ một địa chỉ IP.
pub fn action_key(ip: IpAddr, action: &str) -> String {
    format!("{ip}:{action}")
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
}
