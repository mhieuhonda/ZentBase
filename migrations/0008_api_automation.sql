-- G8 — API & tự động hoá: token cá nhân, webhook + outbox giao hàng, job import.

-- Token API cá nhân: hiển thị một lần khi tạo, server chỉ lưu SHA-256.
create table api_tokens (
    id           uuid primary key default gen_random_uuid(),
    user_id      uuid not null references users (id) on delete cascade,
    name         text not null,
    token_hash   text not null unique,               -- sha256 hex của token đầy đủ
    prefix       text not null,                     -- ~12 ký tự đầu để nhận diện khi liệt kê
    scopes       jsonb not null default '["read"]'::jsonb,  -- read | write
    created_at   timestamptz not null default now(),
    last_used_at timestamptz,
    expires_at   timestamptz,                       -- null = không hết hạn
    revoked_at   timestamptz
);

create index api_tokens_user_idx on api_tokens (user_id);

-- Webhook cá nhân: chủ sở hữu cấu hình URL + sự kiện; tự tắt khi lỗi kéo dài.
create table webhooks (
    id             uuid primary key default gen_random_uuid(),
    user_id        uuid not null references users (id) on delete cascade,
    name           text not null,
    url            text not null,
    secret         text not null,                   -- khoá ký HMAC của payload
    events         jsonb not null default '[]'::jsonb,  -- record.created, file.uploaded, ...
    table_id       uuid references db_tables (id) on delete cascade,  -- lọc tùy chọn
    is_active      boolean not null default true,
    consecutive_failures int not null default 0,    -- số lần giao hàng chết liền nhau
    last_delivery_at     timestamptz,
    disabled_at    timestamptz,                     -- lúc tự tắt vì lỗi kéo dài
    created_at     timestamptz not null default now()
);

create index webhooks_user_idx on webhooks (user_id);
create index webhooks_event_idx on webhooks (is_active);

-- Outbox giao hàng: worker quét theo next_attempt_at, retry theo lịch backoff.
create table webhook_deliveries (
    id             uuid primary key default gen_random_uuid(),
    webhook_id     uuid not null references webhooks (id) on delete cascade,
    event          text not null,
    payload        jsonb not null,
    status         text not null default 'pending', -- pending | done | dead
    attempts       int not null default 0,
    last_error     text,
    next_attempt_at timestamptz not null default now(),
    created_at     timestamptz not null default now(),
    delivered_at   timestamptz
);

create index webhook_deliveries_due_idx on webhook_deliveries (status, next_attempt_at);

-- Job import chạy trên worker: CSV / XLSX / JSON, báo cáo lỗi từng dòng.
create table import_jobs (
    id             uuid primary key default gen_random_uuid(),
    user_id        uuid not null references users (id) on delete cascade,
    table_id       uuid not null references db_tables (id) on delete cascade,
    kind           text not null,                   -- csv | xlsx | json
    status         text not null default 'pending', -- pending | running | done | failed
    file_path      text not null,                   -- tệp đã upload nằm dưới thư mục storage
    total_rows     int not null default 0,
    ok_rows        int not null default 0,
    error_rows     int not null default 0,
    auto_fields    boolean not null default false,   -- tự tạo cột cho header chưa khớp
    columns_matched jsonb not null default '[]'::jsonb,   -- header -> field key đã khớp
    columns_skipped jsonb not null default '[]'::jsonb,   -- header bỏ qua kèm lý do
    errors         jsonb not null default '[]'::jsonb,    -- lỗi từng dòng, tối đa 2000 mục
    error          text,                            -- lỗi chung của job (không đọc được tệp...)
    created_at     timestamptz not null default now(),
    started_at     timestamptz,
    finished_at    timestamptz
);

create index import_jobs_user_idx on import_jobs (user_id);
create index import_jobs_pending_idx on import_jobs (status, created_at);
