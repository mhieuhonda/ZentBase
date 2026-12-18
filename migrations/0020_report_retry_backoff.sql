-- Audit 2-C2 M11: báo cáo gửi lỗi bị vòng quét 20 giây nhặt lại liên tục
-- trong suốt giờ còn lại (due_reports chỉ điều kiện theo last_sent_at).
-- Thêm mốc lần thử gần nhất và chỉ thử lại sau ít nhất 1 giờ — hết đợt
-- 20 giây × N lần spam SMTP cùng một thư lỗi.
alter table dash_reports
    add column if not exists last_attempt_at timestamptz;

-- Báo cáo đã có sẵn thì coi mốc thử gần nhất = lần gửi gần nhất (hoặc lúc
-- tạo, nếu chưa từng gửi) để không dồn dập ngay sau khi nâng cấp.
update dash_reports
   set last_attempt_at = coalesce(last_sent_at, created_at)
 where last_attempt_at is null;
