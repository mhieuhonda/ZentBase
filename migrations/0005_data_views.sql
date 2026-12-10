-- G4 — dạng xem dữ liệu: mỗi bảng có nhiều view (grid / kanban / gallery /
-- calendar / form), cấu hình lọc – sắp xếp – nhóm lưu theo view, tùy chọn
-- hiển thị (cột ẩn, độ rộng, chiều cao hàng) lưu theo người dùng, và link
-- chia sẻ chỉ đọc bật / tắt được bất cứ lúc nào.

create table db_views (
    id              uuid primary key default gen_random_uuid(),
    table_id        uuid not null references db_tables (id) on delete cascade,
    name            text not null,
    view_type       text not null,               -- grid / kanban / gallery / calendar / form
    config          jsonb not null default '{}'::jsonb,
    position        int not null default 0,
    is_locked       boolean not null default false,  -- khóa cấu hình: chỉ admin (base.admin) sửa được
    share_token_hash text unique,                -- SHA-256 của token trong link /share/<token>; null = không chia sẻ
    shared_at       timestamptz,
    created_by      uuid references users (id) on delete set null,
    created_at      timestamptz not null default now(),
    updated_at      timestamptz not null default now(),
    unique (table_id, name)
);

create index db_views_table_idx on db_views (table_id);

-- Hiển thị theo người dùng cho từng view: cột ẩn, độ rộng cột, chiều cao hàng.
-- Riêng phần cá nhân — không bị khóa khi view bị khóa cấu hình.
create table view_prefs (
    user_id    uuid not null references users (id) on delete cascade,
    view_id    uuid not null references db_views (id) on delete cascade,
    prefs      jsonb not null default '{}'::jsonb,
    updated_at timestamptz not null default now(),
    primary key (user_id, view_id)
);

-- Bảng đã có từ G3 nhận một view lưới mặc định để mọi bảng đều có chỗ nhìn dữ liệu.
insert into db_views (table_id, name, view_type, config, position)
select t.id, 'Lưới chính', 'grid', '{}'::jsonb, 0
from db_tables t
on conflict (table_id, name) do nothing;
