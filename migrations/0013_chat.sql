-- G14 — Chat nội bộ: phòng 1-1 / nhóm / kênh gắn base, tin nhắn text +
-- đính tệp từ kho + @mention, trạng thái đã xem từng người, tìm kiếm FTS.
--
-- Quyền không dựng bảng mới: gửi tin cần quyền app.use như mọi ứng dụng,
-- quản trị phòng thuộc người tạo (manager trong bảng thành viên), kênh
-- gắn base nhìn thấy như chính base đó. Phòng riêng tư mã hoá đầu-cuối theo
-- G13: cột body để trống, nội dung nằm trong body_enc (AES-GCM của client),
-- server chỉ thấy ciphertext cùng metadata tối thiểu (ai gửi, khi nào,
-- dung lượng, mention, tệp đính kèm).

create table chat_rooms (
    id              uuid primary key default gen_random_uuid(),
    kind            text not null,                -- direct / group / channel
    name            text not null default '',     -- rỗng với direct: hiển thị tên đối phương
    base_id         uuid references bases (id) on delete cascade,   -- kênh gắn base
    -- Phòng riêng tư: trỏ sang không gian khoá của G13 (kind = 'chat').
    e2ee_space      uuid references e2ee_spaces (id) on delete set null,
    direct_key      text unique,                  -- "uuid-thấp|uuid-cao": dedupe phòng 1-1
    created_by      uuid not null references users (id) on delete cascade,
    created_at      timestamptz not null default now(),
    last_message_at timestamptz not null default now(),
    constraint chat_rooms_kind check (kind in ('direct', 'group', 'channel')),
    constraint chat_rooms_channel_base check (kind <> 'channel' or base_id is not null),
    constraint chat_rooms_direct_plain check (kind <> 'direct' or (name = '' and base_id is null))
);

create index chat_rooms_base_idx on chat_rooms (base_id) where base_id is not null;
create index chat_rooms_last_msg_idx on chat_rooms (last_message_at desc);

create table chat_room_members (
    room_id      uuid not null references chat_rooms (id) on delete cascade,
    user_id      uuid not null references users (id) on delete cascade,
    -- Từ vựng vai của phòng: manager (người tạo / được trao) và member.
    -- Không phải bảng quyền: chỉ quyết định ai quản trị phòng.
    role         text not null default 'member',
    joined_at    timestamptz not null default now(),
    last_read_at timestamptz not null default '2000-01-01',   -- mốc đã xem của từng người
    primary key (room_id, user_id),
    constraint chat_room_members_role check (role in ('manager', 'member'))
);

create index chat_room_members_user_idx on chat_room_members (user_id);

create table chat_messages (
    id         uuid primary key default gen_random_uuid(),
    room_id    uuid not null references chat_rooms (id) on delete cascade,
    author_id  uuid not null references users (id) on delete cascade,
    body       text not null default '',          -- plaintext; trống với phòng E2EE
    body_enc   text,                              -- ciphertext AES-GCM base64 (phòng E2EE)
    iv         text,                              -- nonce AES-GCM base64 (phòng E2EE)
    file_ids   uuid[] not null default '{}',      -- tệp đính kèm từ kho (chỉ tham chiếu)
    mentions   uuid[] not null default '{}',
    created_at timestamptz not null default now(),
    edited_at  timestamptz,                       -- sửa trong vòng 5 phút kể từ tạo
    deleted_at timestamptz,                       -- xoá mềm: hiển thị "đã xoá"
    constraint chat_messages_body check (body_enc is null or body = ''),
    constraint chat_messages_enc_pair check ((body_enc is null) = (iv is null))
);

create index chat_messages_room_idx on chat_messages (room_id, created_at desc);
create index chat_messages_mentions_idx on chat_messages using gin (mentions);

-- FTS trên nội dung tin nhắn, cùng mô hình G10: tsvector sinh từ cột, GIN
-- bên dưới. Phòng E2EE có body rỗng nên không vào chỉ mục — server không
-- có gì để đánh; tìm kiếm phòng riêng tư thực hiện ở client sau khi giải mã.
alter table chat_messages
    add column if not exists body_tsv tsvector generated always as (
        to_tsvector('simple', coalesce(body, ''))
    ) stored;

create index if not exists chat_messages_fts_idx on chat_messages using gin (body_tsv);

-- Mở rộng véc tơ kind của e2ee_spaces (G13) cho 'chat': phòng nhóm riêng tư
-- là một không gian khoá theo đúng mô hình folder / base.
alter table e2ee_spaces
    drop constraint if exists e2ee_spaces_kind_check;
alter table e2ee_spaces
    add constraint e2ee_spaces_kind_check check (kind in ('folder', 'base', 'chat'));
