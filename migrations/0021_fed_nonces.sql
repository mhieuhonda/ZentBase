-- Audit 4-H2: chống replay federation chỉ dựa vào cửa sổ ±5 phút — cùng một
-- request ký đúng có thể bắn lại nhiều lần trong cửa sổ. Lưu chữ ký đã thấy
-- theo peer; trùng là từ chối. Dọn định kỳ sau 30 phút (trên cửa sổ chữ ký).
create table if not exists fed_nonces (
    instance_id uuid not null,
    signature   text not null,
    seen_at     timestamptz not null default now(),
    primary key (instance_id, signature)
);
create index if not exists fed_nonces_seen_idx on fed_nonces (seen_at);
