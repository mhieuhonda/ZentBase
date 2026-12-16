-- G19 — hệ plugin hai tầng.
-- Plugin giao diện chỉ khai báo qua biến môi trường, không cần bảng.
-- Plugin backend: tài khoản service riêng cho mỗi plugin (ẩn khỏi trang
-- quản trị, không bao giờ đăng nhập được — hash là giá trị ngẫu nhiên không
-- ai giữ), một hàng mirror cấu hình, và nhật ký mỗi lần chạy.

alter table users add column is_service boolean not null default false;

-- Truy vấn "danh sách người" lọc is_service thường xuyên: index một phần cho gọn.
create index users_service_idx on users (is_service) where is_service;

create table plugins (
    id            uuid primary key default gen_random_uuid(),
    name          text not null unique,
    command       text not null,
    args          jsonb not null default '[]'::jsonb,
    interval_secs int not null default 300,
    timeout_secs  int not null default 120,
    write         boolean not null default false,
    is_active     boolean not null default true,
    user_id       uuid references users (id) on delete set null,
    token_id      uuid references api_tokens (id) on delete set null,
    next_run_at   timestamptz not null default now(),
    created_at    timestamptz not null default now()
);

create table plugin_runs (
    id          uuid primary key default gen_random_uuid(),
    plugin_id   uuid not null references plugins (id) on delete cascade,
    status      text not null default 'running', -- running | done | failed | timeout
    exit_code   int,
    stdout      text,
    stderr      text,
    started_at  timestamptz not null default now(),
    finished_at timestamptz
);

create index plugin_runs_recent_idx on plugin_runs (plugin_id, started_at desc);

insert into permissions (key, note) values
    ('plugin.manage', 'Khai báo và vận hành hệ plugin')
on conflict (key) do nothing;

-- Trang quản trị plugin là việc của chủ hệ thống: owner và admin.
insert into role_permissions (role_id, permission_id)
select r.id, p.id
from roles r
join permissions p on p.key = 'plugin.manage'
where r.key in ('owner', 'admin')
on conflict do nothing;
