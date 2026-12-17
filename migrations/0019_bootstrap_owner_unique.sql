-- Người đầu tiên đăng ký nhận vai owner; trước đây hai đăng ký đầu tiên
-- đến cùng lúc đều được đánh dấu is_bootstrap_admin và đều thành owner.
-- Một index duy nhất một phần để chỉ một hàng được đánh dấu.
-- Phòng khi hệ thống đã có nhiều hàng bị đánh dấu vì race cũ: giữ lại
-- người tạo sớm nhất (cùng thời điểm thì theo id), các hàng còn lại bỏ cờ.
update users u
set is_bootstrap_admin = false
where u.is_bootstrap_admin
  and u.id <> (
      select t.id from users t
      where t.is_bootstrap_admin
      order by t.created_at, t.id
      limit 1
  );

create unique index if not exists users_single_bootstrap_admin
    on users (is_bootstrap_admin)
    where is_bootstrap_admin;
