-- G16 — dashboard & báo cáo.
--
-- Một dashboard gắn với base; bố cục widget của từng người lưu riêng như
-- prefs dạng xem của G4 (bảng đash_prefs). Widget định nghĩa một lần, mỗi
-- người tự sắp trên lưới; số liệu tính từ bộ lọc của dạng xem (G4) đè thêm
-- bộ lọc riêng của widget.
--
-- Bảng lớn không quét lúc mở trang: kết quả tổng hợp tính trước lưu trong
-- dash_aggregates (worker chạy theo lịch / theo ngưỡng số bản ghi đổi),
-- widget lúc render chỉ đọc hàng sẵn có. Kết quả kèm mốc thời gian để
-- hiển thị "cập nhật lúc …" và để xuất PNG/PDF kèm số liệu tại thời điểm đó.
--
-- Báo cáo định kỳ: hàng trong dash_reports do worker quét theo phút,
-- gửi email kèm ảnh PNG của dashboard tại thời điểm gửi.

create table dashboards (
    id          uuid primary key default gen_random_uuid(),
    base_id     uuid not null references bases (id) on delete cascade,
    name        text not null,
    created_by  uuid references users (id) on delete set null,
    created_at  timestamptz not null default now(),
    updated_at  timestamptz not null default now(),
    unique (base_id, name)
);
create index dashboards_base_idx on dashboards (base_id);

-- Một widget: loại + cấu hình JSON. config giữ: table_id (bảng lấy số liệu),
-- view_id (dạng xem cho bộ lọc gốc), filters riêng (cùng cú pháp G4),
-- trường gom nhóm / trường giá trị / hàm tổng hợp / khoảng thời gian…
create table dash_widgets (
    id            uuid primary key default gen_random_uuid(),
    dashboard_id  uuid not null references dashboards (id) on delete cascade,
    kind          text not null,
    config        jsonb not null default '{}'::jsonb,
    position      int not null default 0,
    span          int not null default 1,
    created_at    timestamptz not null default now(),
    updated_at    timestamptz not null default now(),
    constraint dash_widgets_kind check (kind in (
        'stat', 'bar', 'hbar', 'time', 'pie', 'table'
    )),
    constraint dash_widgets_span check (span between 1 and 4)
);
create index dash_widgets_dash_idx on dash_widgets (dashboard_id);

-- Bố cục riêng của từng người trên một dashboard: lưới cột 4, mỗi widget
-- một ô; prefs JSON giữ mảng [{id, x, y, w, h}] như DisplayPrefs của G4.
create table dash_prefs (
    user_id       uuid not null references users (id) on delete cascade,
    dashboard_id  uuid not null references dashboards (id) on delete cascade,
    prefs         jsonb not null default '{}'::jsonb,
    updated_at    timestamptz not null default now(),
    primary key (user_id, dashboard_id)
);

-- Tổng hợp tính trước: một hàng cho mỗi (widget, khoá nhóm / bucket thời
-- gian). rows_count đếm số bản ghi đã quét để hiển thị và cho ngưỡng làm mới.
create table dash_aggregates (
    widget_id   uuid not null references dash_widgets (id) on delete cascade,
    bucket      text not null default '',
    value       double precision not null default 0,
    rows_count  bigint not null default 0,
    computed_at timestamptz not null default now(),
    primary key (widget_id, bucket)
);
create index dash_aggregates_widget_idx on dash_aggregates (widget_id);

-- Bảng đếm bản ghi sống của từng bảng vật lý: worker dựa vào đây để biết
-- bảng nào đã "lớn" (≥ 50 nghìn dòng) thì tổng hợp bắt buộc tính sẵn.
create table dash_table_stats (
    table_id    uuid primary key references db_tables (id) on delete cascade,
    live_count  bigint not null default 0,
    changed_at  timestamptz not null default now(),
    checked_at  timestamptz not null default now()
);

-- Báo cáo định kỳ qua email. schedule: 'daily' | 'weekly' | 'monthly';
-- gửi lúc `hour` giờ UTC; last_sent_at cho worker tính lần tới.
create table dash_reports (
    id           uuid primary key default gen_random_uuid(),
    dashboard_id uuid not null references dashboards (id) on delete cascade,
    created_by   uuid not null references users (id) on delete cascade,
    recipients   text not null,
    schedule     text not null default 'weekly',
    hour         int not null default 8,
    last_sent_at timestamptz,
    last_error   text not null default '',
    is_active    boolean not null default true,
    created_at   timestamptz not null default now(),
    constraint dash_reports_schedule check (schedule in ('daily', 'weekly', 'monthly')),
    constraint dash_reports_hour check (hour between 0 and 23)
);
create index dash_reports_due_idx on dash_reports (is_active, last_sent_at);

-- Ảnh chụp dashboard khi xuất / gửi báo cáo: PNG sinh từ SVG render server,
-- lưu trong storage (không phải DB) — hàng này chỉ giữ mốc thời gian và
-- checksum để link tải về dùng cơ chế chia sẻ của G4 sau này.
create table dash_snapshots (
    id           uuid primary key default gen_random_uuid(),
    dashboard_id uuid not null references dashboards (id) on delete cascade,
    format       text not null default 'png',
    checksum     text not null,
    size         bigint not null default 0,
    created_by   uuid references users (id) on delete set null,
    created_at   timestamptz not null default now(),
    constraint dash_snapshots_format check (format in ('png', 'pdf'))
);
create index dash_snapshots_dash_idx on dash_snapshots (dashboard_id);
