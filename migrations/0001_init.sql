-- Nền móng phân quyền: người dùng, phiên đăng nhập, vai, quyền và nhật ký kiểm tra.
-- Đăng nhập chỉ qua Google: không có cột mật khẩu ở bất kỳ bảng nào.

create extension if not exists citext;

create table users (
    id            uuid primary key default gen_random_uuid(),
    google_sub    text unique,                       -- subject id của Google, dùng từ G1
    email         citext not null unique,
    display_name  text not null default '',
    avatar_url    text,
    locale        text not null default 'vi',
    is_active     boolean not null default true,
    is_bootstrap_admin boolean not null default false, -- người dùng đầu tiên của hệ thống
    last_login_at timestamptz,
    created_at    timestamptz not null default now(),
    updated_at    timestamptz not null default now()
);

create table sessions (
    id         uuid primary key default gen_random_uuid(),
    user_id    uuid not null references users (id) on delete cascade,
    token_hash text not null unique,                 -- chỉ lưu hash của token phiên
    user_agent text not null default '',
    ip         inet,
    expires_at timestamptz not null,
    revoked_at timestamptz,
    created_at timestamptz not null default now()
);

create index sessions_user_idx on sessions (user_id);
create index sessions_expires_idx on sessions (expires_at) where revoked_at is null;

create table roles (
    id        uuid primary key default gen_random_uuid(),
    key       text not null unique,                  -- owner / admin / member / viewer / vai tuỳ chỉnh
    name      text not null,
    is_system boolean not null default false,
    created_at timestamptz not null default now()
);

create table permissions (
    id   uuid primary key default gen_random_uuid(),
    key  text not null unique,                       -- vd: base.create, record.edit, file.upload
    note text not null default ''
);

create table role_permissions (
    role_id       uuid not null references roles (id) on delete cascade,
    permission_id uuid not null references permissions (id) on delete cascade,
    primary key (role_id, permission_id)
);

-- Vai theo tài nguyên: base_id null nghĩa là quyền toàn cục.
create table user_roles (
    id         uuid primary key default gen_random_uuid(),
    user_id    uuid not null references users (id) on delete cascade,
    role_id    uuid not null references roles (id) on delete cascade,
    base_id    uuid,
    created_at timestamptz not null default now(),
    unique nulls not distinct (user_id, role_id, base_id)
);

create index user_roles_user_idx on user_roles (user_id);

create table audit_log (
    id         bigint generated always as identity primary key,
    actor_id   uuid references users (id) on delete set null,
    action     text not null,                        -- vd: auth.login, member.invite, access.denied
    target     text not null default '',
    detail     jsonb not null default '{}'::jsonb,
    ip         inet,
    created_at timestamptz not null default now()
);

create index audit_log_actor_idx on audit_log (actor_id, created_at desc);
create index audit_log_action_idx on audit_log (action, created_at desc);

-- Vai hệ thống và bộ quyền khởi đầu (chi tiết đầy đủ nằm ở G2 của lộ trình).
insert into roles (key, name, is_system) values
    ('owner',  'Chủ sở hữu',   true),
    ('admin',  'Quản trị viên', true),
    ('member', 'Thành viên',   true),
    ('viewer', 'Người xem',    true)
on conflict (key) do nothing;

insert into permissions (key, note) values
    ('member.manage',  'Quản trị thành viên và vai'),
    ('audit.read',     'Xem nhật ký kiểm tra'),
    ('base.create',    'Tạo base mới'),
    ('base.admin',     'Quản trị cấu hình base'),
    ('record.edit',    'Sửa bản ghi trong base được cấp quyền'),
    ('file.upload',    'Tải tệp lên'),
    ('file.manage',    'Tổ chức và chia sẻ tệp'),
    ('share.create',   'Tạo liên kết chia sẻ'),
    ('app.use',        'Sử dụng các ứng dụng kèm theo')
on conflict (key) do nothing;
