-- G13 — Mã hoá đầu-cuối (E2EE) cho không gian riêng tư.
--
-- Mô hình tin cậy: server chỉ giữ khoá CÔNG KHAI của thiết bị và các bản
-- DEK đã bọc (ciphertext). Khoá riêng nằm trong bộ nhớ trình duyệt của từng
-- thiết bị (WebCrypto, non-extractable) và không bao giờ gửi lên — không cột
-- nào ở đây chứa khoá riêng.
--
-- Thu hồi thiết bị: xoá thiết bị khỏi danh sách + xoá mọi bản DEK bọc cho
-- thiết bị đó rồi quay DEK cho không gian bị ảnh hưởng. Thiết bị bị thu hồi
-- giữ bản DEK cũ trong localStorage nhưng quay khoá ở server khiến nó không
-- còn đường đọc nội dung mới.

-- Thiết bị của người dùng: một trình duyệt trên một máy. Khoá công khai
-- dạng JWK (RSA-OAEP-4096 hoặc thay thế sau này), fingerprint SHA-256
-- 8 byte đầu hiển thị để người dùng đối chiếu.
create table e2ee_devices (
    id           uuid primary key default gen_random_uuid(),
    user_id      uuid not null references users (id) on delete cascade,
    label        text not null default '',
    public_jwk   jsonb not null,                 -- khoá công khai JWK (ktype/alg nằm trong)
    fingerprint  text not null,                  -- hex SHA-256 của public_jwk, 16 ký tự đầu
    verified_at  timestamptz,                           -- NULL = chờ thiết bị đã có xác nhận; có giá trị = đã xác nhận
    revoked_at   timestamptz,                    -- thu hồi: thiết bị không còn được bọc khoá mới
    created_at   timestamptz not null default now(),
    last_used_at timestamptz,
    unique (user_id, fingerprint)
);

create index e2ee_devices_user_idx on e2ee_devices (user_id) where revoked_at is null;

-- Không gian riêng tư: một hàng cho mỗi không gian được bật E2EE.
-- kind = 'folder' (thư mục tệp riêng) hoặc 'base' (base dữ liệu riêng).
-- space_id trỏ tới folders.id / bases.id; ciphertext DEK nằm ở bảng con.
create table e2ee_spaces (
    id            uuid primary key default gen_random_uuid(),
    kind          text not null check (kind in ('folder', 'base')),
    space_id      uuid not null,
    owner_id      uuid not null references users (id) on delete cascade,
    dek_ciphertext text not null default '',      -- không dùng: DEK luôn bọc theo thiết bị (bảng con)
    generation    int  not null default 1,        -- số lần quay khoá; tăng mỗi lần thu hồi thiết bị
    created_at    timestamptz not null default now(),
    unique (kind, space_id)
);

create index e2ee_spaces_owner_idx on e2ee_spaces (owner_id);

-- DEK của một không gian, bọc bằng khoá công khai của một thiết bị.
-- Sau quay khoá: hàng của thiết bị bị thu hồi bị xoá, các thiết bị còn lại
-- được bọc lại bằng DEK thế hệ mới.
create table e2ee_wrapped_deks (
    id           uuid primary key default gen_random_uuid(),
    space_id     uuid not null references e2ee_spaces (id) on delete cascade,
    device_id    uuid not null references e2ee_devices (id) on delete cascade,
    ciphertext   text not null,                  -- DEK bọc RSA-OAEP, base64
    generation   int  not null default 1,
    created_at   timestamptz not null default now(),
    unique (space_id, device_id)
);

-- Tệp trong không gian E2EE: tên hiển thị và metadata nằm ở bảng files
-- (server vẫn thấy kích thước / thời gian / số lượng — giới hạn ghi trong
-- tài liệu), còn bản mã của tên lưu tại đây để server không đọc được tên.
-- Blob trong kho cũng là ciphertext (upload đã mã hoá phía client).
alter table files
    add column if not exists e2ee_space uuid references e2ee_spaces (id) on delete set null,
    add column if not exists e2ee_name_enc text;      -- tên tệp đã mã hoá (AES-GCM base64)

create index if not exists files_e2ee_idx on files (e2ee_space) where e2ee_space is not null;

-- Bảng dữ liệu trong base E2EE: metadata bảng (tên bảng, tên trường) vẫn
-- cleartext vì server cần dựng bảng vật lý; riêng dữ liệu từng bản ghi gửi
-- lên dạng ciphertext qua cột jsonb mã hoá của bảng vật lý. Trường của base
-- E2EE đánh dấu để API biết trả về ciphertext thay vì parse.
alter table db_tables
    add column if not exists e2ee_base boolean not null default false;

-- Trạng thái E2EE của người dùng: bật ở thiết bị đầu tiên sau khi đã xuất
-- sao lưu khoá và xác nhận đã lưu. backup_blob là bản xuất khoá công khai +
-- các DEK đã bọc để khôi phục khoá riêng khi mất thiết bị — người dùng tải
-- về, tự bảo quản; server không giữ gìn thêm.
create table e2ee_user_state (
    user_id       uuid primary key references users (id) on delete cascade,
    enabled_at    timestamptz not null default now(),
    backup_ack_at timestamptz,                    -- người dùng xác nhận đã lưu bản sao lưu khoá
    backup_blob   text not null default ''       -- JSON: khoá công khai thiết bị + DEK bọc để tự khôi phục
);
