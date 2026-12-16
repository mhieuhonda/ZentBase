-- G18 — chia sẻ liên máy chủ (federation): hai ZentBase chia sẻ tệp / bảng
-- cho nhau không qua dịch vụ trung gian nào.
--
-- Mô hình tin cậy: mỗi máy chủ có một cặp khoá Ed25519 sinh lần đầu dùng.
-- Khoá công khai công bố tại /.well-known/zentbase; bên khai báo peer ghim
-- (pin) khoá đó ngay khi thêm, nên chữ ký của mọi yêu cầu liên máy chủ đều
-- kiểm tra được suốt đời kết nối. Peer chưa khai báo thì từ chối ngay —
-- không máy chủ nào tự kết nối ra địa chỉ lạ.
--
-- Luồng chia sẻ: bên phát sinh tạo share cho một peer đã khai báo, sinh mã
-- mời có chữ ký (JSON + chữ ký Ed25519) chuyển tay cho quản trị bên nhận;
-- bên nhận kiểm tra chữ ký, kiểm tra phiên bản lớn khớp, nội dung không thuộc
-- không gian E2EE rồi mới tạo bản sao lưu (mirror) chỉ đọc. Trạng thái hai
-- đầu đồng bộ qua worker: thu hồi bên phát sinh lan tới bên nhận trong một
-- vòng quét (~1 phút); bên nhận tự gỡ thì báo ngược lại cho bên phát sinh.
-- Mọi giao dịch ghi audit_log ở cả hai đầu.

-- Cặp khoá định danh máy chủ này — đúng một hàng, id luôn là 1.
create table fed_node_key (
    id          int primary key default 1 check (id = 1),
    instance_id uuid not null,                    -- định danh nút, sinh một lần cùng khoá
    public_key  text not null,                    -- khoá công khai Ed25519, base64 chuẩn
    seed        text not null,                    -- seed 32 byte dạng hex; server tự giữ, như secret webhook
    created_at  timestamptz not null default now()
);

-- Whitelist máy chủ đã khai báo (cả chiều phát sinh lẫn chiều nhận).
-- public_key ghim tại thời điểm khai báo: khoá bên kia đổi mà chưa khai báo
-- lại thì chữ ký không khớp — mọi yêu cầu bị từ chối an toàn.
create table fed_peers (
    id            uuid primary key default gen_random_uuid(),
    instance_id   uuid not null unique,            -- từ /.well-known của bên kia
    name          text not null,                  -- tên hiển thị lấy từ well-known
    base_url      text not null,                  -- URL gốc phía bên kia (không có dấu / cuối)
    public_key    text not null,                  -- base64 khoá công khai đã ghim
    their_version text not null default '',       -- phiên bản ZentBase bên kia lúc khai báo
    last_ok_at    timestamptz,                    -- lần cuối bắt tay hai chiều thành công
    last_error    text not null default '',        -- lỗi gần nhất khi bắt tay (trống = tốt)
    created_by    uuid references users (id) on delete set null,
    created_at    timestamptz not null default now()
);

-- Chia sẻ phát sinh (outbound): một bảng hoặc một tệp cho đúng một peer.
-- mode luôn 'read' trong G18 — federation là chia sẻ chỉ đọc.
create table fed_shares (
    id          uuid primary key default gen_random_uuid(),
    peer_id     uuid not null references fed_peers (id) on delete cascade,
    kind        text not null check (kind in ('table', 'file')),
    table_id    uuid references db_tables (id) on delete cascade,   -- set khi kind = 'table'
    file_id     uuid references files (id) on delete cascade,        -- set khi kind = 'file'
    mode        text not null default 'read' check (mode = 'read'),
    status      text not null default 'pending'
                check (status in ('pending', 'accepted', 'revoked', 'closed')),
    -- pending: đã sinh mã mời, chờ bên nhận chấp nhận; accepted: bên nhận đã
    -- nhận; revoked: bên phát sinh thu hồi; closed: bên nhận tự gỡ.
    created_by  uuid references users (id) on delete set null,
    accepted_at timestamptz,
    revoked_at  timestamptz,
    closed_at   timestamptz,
    created_at  timestamptz not null default now(),
    constraint fed_shares_target check (
        (kind = 'table' and table_id is not null and file_id is null)
        or (kind = 'file' and file_id is not null and table_id is null)
    )
);

create index fed_shares_peer_idx on fed_shares (peer_id, status);
create index fed_shares_table_idx on fed_shares (table_id);
create index fed_shares_file_idx on fed_shares (file_id);

-- Chia sẻ nhận về (inbound): bản sao lưu chỉ đọc trỏ về share bên phát sinh.
-- Bảng / tệp mirror là bảng / tệp cục bộ bình thường, chỉ bị khoá ghi; tồn
-- tại của hàng này chính là dấu "chỉ đọc" — mọi đường ghi dữ liệu đều tra.
create table fed_inbound_shares (
    id              uuid primary key default gen_random_uuid(),
    origin_peer_id  uuid not null references fed_peers (id) on delete cascade,
    origin_share_id uuid not null,                 -- id share phía máy chủ phát sinh
    kind            text not null check (kind in ('table', 'file')),
    -- set null: gỡ mirror (drop bảng / xoá tệp) không làm mất hàng lịch sử
    -- share đã nhận — trạng thái revoked / closed vẫn hiển thị trên UI.
    local_table_id  uuid references db_tables (id) on delete set null,
    local_file_id   uuid references files (id) on delete set null,
    origin_name     text not null default '',      -- tên máy chủ gốc (hiển thị)
    item_name       text not null default '',      -- tên bảng / tệp gốc phía phát sinh
    schema_hash     text not null default '',      -- vân cấu trúc bảng gốc, đổi thì áp lại schema
    status          text not null default 'active'
                    check (status in ('active', 'suspended', 'revoked', 'closed')),
    -- active: đang đồng bộ; suspended: phiên bản lớn lệch, chờ quản trị xử lý;
    -- revoked: bên phát sinh thu hồi (mirror đã gỡ); closed: bên nhận tự gỡ.
    last_sync_at    timestamptz,
    last_error      text not null default '',
    sync_cursor     timestamptz not null default '1970-01-01 00:00:00+00'::timestamptz,  -- watermark modified_at gốc
    accepted_by     uuid references users (id) on delete set null,
    created_at      timestamptz not null default now(),
    unique (origin_peer_id, origin_share_id)
);

create index fed_inbound_table_idx on fed_inbound_shares (local_table_id);
create index fed_inbound_file_idx on fed_inbound_shares (local_file_id);
