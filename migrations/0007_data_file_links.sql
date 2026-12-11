-- G6 — liên kết dữ liệu ↔ tệp: bình luận trên bản ghi và tệp với @mention,
-- đếm chưa đọc theo người dùng, thông báo cho người được nhắc, và dòng thời
-- gian hoạt động cho cả bản ghi lẫn tệp.

-- Sửa nút bị của G5: index tên-duy-nhất thiếu owner_id nên hai người dùng
-- không thể cùng có một tệp trùng tên ở thư mục gốc. Tên chỉ duy nhất trong
-- kho của TỪNG người dùng — khớp với logic kiểm tra trùng tên trong code.
drop index files_unique_name;
create unique index files_unique_name
    on files (owner_id, coalesce(folder_id, '00000000-0000-0000-0000-000000000000'::uuid), name)
    where deleted_at is null;

drop index folders_unique_name;
create unique index folders_unique_name
    on folders (owner_id, coalesce(parent_id, '00000000-0000-0000-0000-000000000000'::uuid), name)
    where deleted_at is null;

-- Bình luận: đích là một bản ghi (table_id + record_id — không gắn FK vì bản
-- ghi nằm trong bảng vật lý dựng động) hoặc một tệp (file_id).
create table comments (
    id         uuid primary key default gen_random_uuid(),
    table_id   uuid references db_tables (id) on delete cascade,
    record_id  uuid,
    file_id    uuid references files (id) on delete cascade,
    author_id  uuid not null references users (id) on delete cascade,
    body       text not null,
    mentions   uuid[] not null default '{}',
    created_at timestamptz not null default now(),
    constraint comments_one_target check ((record_id is null) <> (file_id is null))
);

create index comments_record_idx on comments (table_id, record_id, created_at);
create index comments_file_idx on comments (file_id, created_at);
create index comments_mentions_idx on comments using gin (mentions);

-- Mốc đã đọc của mỗi người dùng cho từng đích bình luận; chưa đọc = bình luận
-- của người khác mới hơn mốc này. Gốc NULL dùng uuid 0 như quy ước folders.
create table comment_reads (
    user_id   uuid not null references users (id) on delete cascade,
    table_id  uuid references db_tables (id) on delete cascade,
    record_id uuid,
    file_id   uuid references files (id) on delete cascade,
    read_at   timestamptz not null default now()
);

create unique index comment_reads_target on comment_reads
    (user_id,
     coalesce(table_id,   '00000000-0000-0000-0000-000000000000'::uuid),
     coalesce(record_id, '00000000-0000-0000-0000-000000000000'::uuid),
     coalesce(file_id,   '00000000-0000-0000-0000-000000000000'::uuid));

-- Thông báo đẩy tới người dùng; hiện tại chỉ có mention trong bình luận.
create table notifications (
    id         bigint generated always as identity primary key,
    user_id    uuid not null references users (id) on delete cascade,
    kind       text not null,                 -- comment_mention
    body       text not null,                 -- tóm tắt nội dung
    link       text not null,                 -- đường dẫn đến nơi bình luận
    created_at timestamptz not null default now(),
    read_at    timestamptz
);

create index notifications_user_idx on notifications (user_id, created_at desc);

-- Dòng thời gian hoạt động: ai sửa gì, khi nào — cho bản ghi và tệp.
-- Lược bỏ khi bảng / tệp bị xoá hẳn (cascade); bản ghi bị purge dọn tay.
create table activities (
    id         bigint generated always as identity primary key,
    actor_id   uuid references users (id) on delete set null,
    table_id   uuid references db_tables (id) on delete cascade,
    record_id  uuid,
    file_id    uuid references files (id) on delete cascade,
    action     text not null,                 -- record.updated, file.trashed…
    detail     jsonb not null default '{}'::jsonb,
    created_at timestamptz not null default now(),
    constraint activities_one_target check ((record_id is null) <> (file_id is null))
);

create index activities_record_idx on activities (table_id, record_id, id desc);
create index activities_file_idx on activities (file_id, id desc);
