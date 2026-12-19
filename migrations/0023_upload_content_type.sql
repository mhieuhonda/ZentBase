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
