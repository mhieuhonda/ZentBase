-- G9 — ứng dụng kèm theo: Notes, Calendar, Photos.
-- Ba ứng dụng dùng chung hạ tầng sẵn có: users, files (kho tệp), worker thumbnail,
-- và pattern link chia sẻ theo hash token của G5.

-- ===== Notes =====

-- Ghi chú markdown: nội dung và tìm kiếm full-text như files.
create table notes (
    id         uuid primary key default gen_random_uuid(),
    owner_id   uuid not null references users (id) on delete cascade,
    title      text not null default '',
    body       text not null default '',
    tags       text[] not null default '{}',
    -- bản nháp tự động lưu khi gõ; bản thật lưu khi bấm công bố.
    pinned     boolean not null default false,
    -- đã từng sinh thumbnail đính kèm ảnh đầu tiên trong nội dung (mượn worker G5)
    deleted_at timestamptz,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now()
);

create index notes_owner_idx on notes (owner_id, updated_at desc);
create index notes_tags_idx on notes using gin (tags);
-- FTS trên nội dung + tiêu đề: tìm kiếm tức thì khi gõ.
alter table notes add column body_tsv tsvector generated always as
    (to_tsvector('simple', coalesce(title, '') || ' ' || coalesce(body, ''))) stored;
create index notes_fts_idx on notes using gin (body_tsv);

-- Link chia sẻ ghi chú: chỉ lưu hash token; hết hạn theo ngày, thu hồi tức thì.
create table note_shares (
    id         uuid primary key default gen_random_uuid(),
    note_id    uuid not null references notes (id) on delete cascade,
    token_hash text not null unique,
    created_by uuid not null references users (id) on delete cascade,
    expires_at timestamptz,
    revoked_at timestamptz,
    created_at timestamptz not null default now()
);

create index note_shares_note_idx on note_shares (note_id);

-- ===== Calendar =====

-- Sự kiện: múi giờ lưu chuỗi IANA để hiển thị đúng ở máy người dùng.
-- rrule lưu dạng rút gọn: DAILY | WEEKLY | MONTHLY | NONE (lặp lại cơ bản).
create table calendar_events (
    id          uuid primary key default gen_random_uuid(),
    owner_id    uuid not null references users (id) on delete cascade,
    title       text not null,
    body        text not null default '',
    location    text not null default '',
    -- thời gian lưu UTC; all_day thì bỏ giờ.
    starts_at   timestamptz not null,
    ends_at     timestamptz not null,
    all_day     boolean not null default false,
    rrule       text not null default 'NONE',
    -- uid bên ngoài khi nhập từ iCal để nhập lại không trùng lặp.
    ical_uid    text,
    deleted_at  timestamptz,
    created_at  timestamptz not null default now(),
    updated_at  timestamptz not null default now()
);

create index calendar_events_owner_idx on calendar_events (owner_id, starts_at);
create index calendar_events_uid_idx on calendar_events (ical_uid);
-- Nước ngoài: một sự kiện chỉ thuộc một người; khách mời qua link
-- (người nhận mở link, xem được thông tin sự kiện, không cần tài khoản).

create table event_shares (
    id         uuid primary key default gen_random_uuid(),
    event_id   uuid not null references calendar_events (id) on delete cascade,
    token_hash text not null unique,
    created_by uuid not null references users (id) on delete cascade,
    expires_at timestamptz,
    revoked_at timestamptz,
    created_at timestamptz not null default now()
);

create index event_shares_event_idx on event_shares (event_id);

-- ===== Photos =====

-- Album gom ảnh từ kho tệp: ảnh là file_id trỏ về files (đã có thumbnail pipeline).
-- Thư viện "Tất cả ảnh" do worker tự quét: ảnh mới upload được đưa vào trong
-- vòng một phút; album thật do người dùng tạo và gom ảnh bằng tay.

-- Đánh dấu file nào đã được worker quét vào thư viện ảnh của chủ sở hữu
-- (một file tối đa một dòng) — dùng cho trang "Tất cả ảnh".
create table photo_index (
    file_id    uuid primary key references files (id) on delete cascade,
    owner_id   uuid not null references users (id) on delete cascade,
    indexed_at timestamptz not null default now()
);

create index photo_index_owner_idx on photo_index (owner_id, indexed_at desc);

create table photo_albums (
    id         uuid primary key default gen_random_uuid(),
    owner_id   uuid not null references users (id) on delete cascade,
    name       text not null,
    -- ảnh mặc định khi album rỗng (lấy ảnh đầu tiên trong album).
    cover_file_id uuid references files (id) on delete set null,
    deleted_at timestamptz,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now()
);

create index photo_albums_owner_idx on photo_albums (owner_id, updated_at desc);
create unique index photo_albums_unique_name on photo_albums (owner_id, name)
    where deleted_at is null;

-- Ảnh thuộc album: một ảnh nằm nhiều album; album xoá thì ảnh vẫn ở kho tệp.
create table photo_album_files (
    album_id uuid not null references photo_albums (id) on delete cascade,
    file_id  uuid not null references files (id) on delete cascade,
    added_at timestamptz not null default now(),
    primary key (album_id, file_id)
);

-- Chia sẻ album chỉ đọc: người nhận mở link xem ảnh, không sửa được album.
create table album_shares (
    id         uuid primary key default gen_random_uuid(),
    album_id   uuid not null references photo_albums (id) on delete cascade,
    token_hash text not null unique,
    created_by uuid not null references users (id) on delete cascade,
    expires_at timestamptz,
    revoked_at timestamptz,
    created_at timestamptz not null default now()
);

create index album_shares_album_idx on album_shares (album_id);
