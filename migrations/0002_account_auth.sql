-- Đổi xác thực sang tên người dùng / email + mật khẩu (bỏ lộ trình Google).

alter table users drop column if exists google_sub;
alter table users add column if not exists username citext not null unique;
alter table users add column if not exists password_hash text;

-- Từ G1 mọi tài khoản đều có mật khẩu (băm Argon2id ở tầng ứng dụng).
alter table users alter column password_hash set not null;
