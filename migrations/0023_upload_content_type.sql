-- Audit V2-20: upload chia khối từng lưu content_type = "" (hằng cứng khi
-- complete) — mất preview, thumbnail, photos và share công khai ép
-- octet-stream. Thêm cột để phiên upload giữ content_type client khai báo
-- (hoặc đoán theo đuôi tên ở server).
alter table file_uploads
    add column if not exists content_type text not null default '';


-- V2-10: xoá vĩnh viễn bản ghi chuyển thành soft-delete hai tầng (purged_at)
-- để delta sync federation truyền trạng thái "purged" tới mirror — xoá vật
-- lý trước đây làm mirror giữ vĩnh viễn bản ghi đã xoá hẳn phía gốc.
-- Bảng vật lý rec_* sinh động nên migration này bổ cột cho từng bảng bằng DO.
do $$
declare r record;
begin
    for r in select physical_name from db_tables loop
        execute format('alter table %s add column if not exists purged_at timestamptz', r.physical_name);
    end loop;
end $$;

-- V2-48: trạng thái 'claimed' cho webhook worker nhận hàng nguyên tử
-- (FOR UPDATE SKIP LOCKED) — chạy nhiều instance không double-delivery.
comment on column webhook_deliveries.status is 'pending | claimed | done | dead';

-- V2-48: mốc nhận hàng của worker webhook (claim FOR UPDATE SKIP LOCKED),
-- dùng để dọn hàng claimed mồ côi khi worker chết giữa chừng.
alter table webhook_deliveries
    add column if not exists updated_at timestamptz not null default now();

-- 3.15: unique (owner, ical_uid) — import iCal đồng thời không còn nhân đôi
-- khi hai request cùng thấy exists=0 rồi cùng INSERT.
create unique index if not exists calendar_events_owner_uid_idx
    on calendar_events (owner_id, ical_uid)
    where ical_uid is not null;

-- V2-41: xoá peer kéo theo fed_inbound_shares (cascade) làm mất evidence
-- lịch sử share revoked/closed — đổi sang set null để hàng lịch sử ở lại.
alter table fed_inbound_shares
    drop constraint if exists fed_inbound_shares_origin_peer_id_fkey;
alter table fed_inbound_shares
    alter column origin_peer_id drop not null;
alter table fed_inbound_shares
    add constraint fed_inbound_shares_origin_peer_id_fkey
    foreign key (origin_peer_id) references fed_peers (id) on delete set null;

-- V2-42: mốc lần cuối share nhận gặp lỗi — federation đứt có dấu trên UI
-- và notification không lặp mỗi vòng.
alter table fed_inbound_shares
    add column if not exists last_error_at timestamptz;

-- V2-53: absolute timeout cho phiên — sliding không kéo dài quá trần này.
alter table sessions
    add column if not exists absolute_expires_at timestamptz
    not null default now() + interval '30 days';
