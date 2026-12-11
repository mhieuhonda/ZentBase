-- G11 — Bảo mật & vận hành.

-- ===== Phiên đăng nhập =====

-- Mỗi phiên có bí mật CSRF riêng: mọi biểu mẫu của phiên đó mang theo giá trị
-- này; token không đoán được, đổi phiên là đổi token. Hai uuid nối lại thành
-- 64 ký tự hex cho các phiên đã có từ trước.
alter table sessions
    add column if not exists csrf_secret text not null default
        replace(gen_random_uuid()::text || gen_random_uuid()::text, '-', ''),
    add column if not exists last_seen_at timestamptz not null default now();

-- Hết hạn không hoạt động: quét theo cột này.
create index if not exists sessions_seen_idx on sessions (last_seen_at)
    where revoked_at is null;
