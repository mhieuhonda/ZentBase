-- G5 — kho tệp: cây thư mục, tệp nhiều phiên bản trỏ tới blob kiểm tra checksum,
-- upload chia khối có thể tiếp tục, chia sẻ link có hết hạn / mật khẩu, quota theo người dùng.

-- Thư mục: cây theo parent_id; gốc là NULL. Thùng rác dùng deleted_at.
create table folders (
    id         uuid primary key default gen_random_uuid(),
    parent_id  uuid references folders (id) on delete cascade,
    name       text not null,
    owner_id   uuid not null references users (id) on delete cascade,
    deleted_at timestamptz,
    deleted_by uuid references users (id) on delete set null,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now()
);

create index folders_parent_idx on folders (parent_id);
create index folders_owner_idx on folders (owner_id);
-- Không trùng tên trong cùng thư mục cha (giữa các thư mục còn sống);
-- gốc NULL cần coalesce để unique tính cả thư mục gốc.
create unique index folders_unique_name
    on folders (coalesce(parent_id, '00000000-0000-0000-0000-000000000000'::uuid), name)
    where deleted_at is null;

-- Blob nội dung: checksum sha256 làm khóa; refcount đếm số phiên bản đang trỏ tới
-- để dọn kho khi bản cuối cùng bị xoá hẳn. Nội dung giống nhau dùng chung một blob.
create table file_blobs (
    checksum     text primary key,
    size         bigint not null,
    content_type text not null default '',
    refcount     int not null default 0,
    created_at   timestamptz not null default now()
);

-- Tệp: bản ghi logic trỏ phiên bản hiện tại; content_text là văn bản trích xuất được
-- để đánh chỉ mục tìm kiếm full-text (tìm cả nội dung, không chỉ tên).
create table files (
    id              uuid primary key default gen_random_uuid(),
    folder_id       uuid references folders (id) on delete cascade,
    name            text not null,
    owner_id        uuid not null references users (id) on delete cascade,
    current_version int not null default 1,
    size            bigint not null default 0,
    checksum        text not null default '',
    content_type    text not null default 'application/octet-stream',
    content_text    text,
    content_tsv     tsvector generated always as
                    (to_tsvector('simple', coalesce(content_text, ''))) stored,
    deleted_at      timestamptz,
    deleted_by      uuid references users (id) on delete set null,
    created_at      timestamptz not null default now(),
    updated_at      timestamptz not null default now()
);

create index files_folder_idx on files (folder_id);
create index files_owner_idx on files (owner_id);
create index files_deleted_idx on files (deleted_at);
create unique index files_unique_name
    on files (coalesce(folder_id, '00000000-0000-0000-0000-000000000000'::uuid), name)
    where deleted_at is null;
create index files_fts_idx on files using gin (content_tsv);
create index files_name_idx on files (name);

-- Phiên bản tệp: mỗi lần ghi lại nội dung tạo thêm một phiên bản mới.
create table file_versions (
    id           uuid primary key default gen_random_uuid(),
    file_id      uuid not null references files (id) on delete cascade,
    version      int not null,
    checksum     text not null references file_blobs (checksum),
    size         bigint not null,
    content_type text not null default '',
    created_by   uuid references users (id) on delete set null,
    created_at   timestamptz not null default now(),
    unique (file_id, version)
);

create index file_versions_file_idx on file_versions (file_id);

-- Upload chia khối: phiên làm việc, theo dõi tổng đã nhận để tiếp tục được.
create table file_uploads (
    id         uuid primary key default gen_random_uuid(),
    user_id    uuid not null references users (id) on delete cascade,
    folder_id  uuid references folders (id) on delete cascade,
    name       text not null,
    size       bigint not null,
    checksum   text not null,          -- sha256 mong đợi của toàn tệp
    chunk_size bigint not null,
    received   bigint not null default 0,
    state      text not null default 'active',   -- active / completed / aborted
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now()
);

create index file_uploads_user_idx on file_uploads (user_id, state);

-- Mảnh đã nhận của phiên upload: cho hỏi "đã nhận tới đâu" khi tiếp tục.
create table file_upload_chunks (
    upload_id uuid not null references file_uploads (id) on delete cascade,
    idx       int not null,
    size      bigint not null,
    checksum  text not null,
    primary key (upload_id, idx)
);

-- Link chia sẻ: chỉ lưu hash của token trong URL; mật khẩu băm argon2.
-- access_key là mã cookie cấp sau khi nhập đúng mật khẩu (chỉ lưu hash).
create table file_shares (
    id              uuid primary key default gen_random_uuid(),
    token_hash      text not null unique,
    file_id         uuid references files (id) on delete cascade,
    folder_id       uuid references folders (id) on delete cascade,
    created_by      uuid not null references users (id) on delete cascade,
    expires_at      timestamptz,
    password_hash   text,
    access_key_hash text,
    download_only   boolean not null default false,
    revoked_at      timestamptz,
    created_at      timestamptz not null default now(),
    constraint exactly_one_target check ((file_id is null) <> (folder_id is null))
);

create index file_shares_file_idx on file_shares (file_id);
create index file_shares_folder_idx on file_shares (folder_id);

-- Quota người dùng: null = dùng mặc định của hệ thống (đọc từ cấu hình khi chạy).
alter table users add column quota_bytes bigint;
