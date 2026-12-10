-- G3 — lõi dữ liệu: base, bảng, trường, bảng nối link-to-record và siêu dữ liệu
-- bảng theo người dùng. Bản ghi nằm trong bảng vật lý rec_<hex> dựng động.

create table bases (
    id          uuid primary key default gen_random_uuid(),
    name        text not null,
    description text not null default '',
    owner_id    uuid not null references users (id) on delete cascade,
    created_at  timestamptz not null default now(),
    updated_at  timestamptz not null default now()
);

create index bases_owner_idx on bases (owner_id);

create table db_tables (
    id            uuid primary key default gen_random_uuid(),
    base_id       uuid not null references bases (id) on delete cascade,
    name          text not null,
    physical_name text not null unique,               -- rec_<hex32>, chốt ngay khi tạo bảng
    position      int not null default 0,
    created_at    timestamptz not null default now(),
    unique (base_id, name)
);

create index db_tables_base_idx on db_tables (base_id);

create table fields (
    id         uuid primary key default gen_random_uuid(),
    table_id   uuid not null references db_tables (id) on delete cascade,
    key        text not null,                          -- khoá thân thiện trong API bản ghi
    name       text not null,                          -- nhãn hiển thị
    field_type text not null,                          -- single_line, number, ...
    config     jsonb not null default '{}'::jsonb,     -- tuỳ chọn kiểu: options, precision, expression...
    is_primary boolean not null default false,
    required   boolean not null default false,
    position   int not null default 0,
    created_at timestamptz not null default now(),
    unique (table_id, key)
);

create index fields_table_idx on fields (table_id);

-- Link-to-record: bảng nối giữa bản ghi nguồn và bản ghi đích của trường link.
-- Không gắn FK tới hai bảng vật lý động; dọn bằng tay khi xoá hẳn bảng.
create table record_links (
    id              uuid primary key default gen_random_uuid(),
    field_id        uuid not null references fields (id) on delete cascade,
    source_id       uuid not null,
    target_table_id uuid not null references db_tables (id) on delete cascade,
    target_id       uuid not null,
    created_at      timestamptz not null default now(),
    unique (field_id, source_id, target_id)
);

create index record_links_source_idx on record_links (field_id, source_id);
create index record_links_target_idx on record_links (target_table_id, target_id);

-- Thứ tự cột, độ rộng cột... của một bảng, theo người dùng.
create table table_prefs (
    user_id    uuid not null references users (id) on delete cascade,
    table_id   uuid not null references db_tables (id) on delete cascade,
    prefs      jsonb not null default '{}'::jsonb,
    updated_at timestamptz not null default now(),
    primary key (user_id, table_id)
);
