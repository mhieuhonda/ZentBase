-- Audit 4-H8: xoá một user xoá sập phòng chat nhiều người vì FK
-- chat_rooms.created_by on delete cascade. Đổi thành set null: phòng sống
-- qua người tạo rời đi; created_by chỉ còn ý nghĩa thống kê.
alter table chat_rooms
    drop constraint if exists chat_rooms_created_by_fkey;
alter table chat_rooms
    alter column created_by drop not null;
alter table chat_rooms
    add constraint chat_rooms_created_by_fkey
    foreign key (created_by) references users (id) on delete set null;
