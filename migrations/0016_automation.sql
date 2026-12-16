-- G17 — tự động hoá & luồng phê duyệt: rule theo sự kiện chạy trên worker,
-- nhật ký từng lần chạy, và yêu cầu phê duyệt cho thao tác nhạy cảm.

-- Rule tự động hoá: một người dùng cấu hình sự kiện → điều kiện → hành động.
-- Điều kiện là stack FilterCond đúng như dạng xem G4; hành động là mảng JSON
-- (notify / email / webhook / update_field / create_record).
create table automation_rules (
    id             uuid primary key default gen_random_uuid(),
    user_id        uuid not null references users (id) on delete cascade,
    name           text not null,
    -- null = áp dụng cho mọi bảng (chỉ có nghĩa với sự kiện bảng; sự kiện
    -- record luôn ràng buộc bảng cụ thể).
    table_id       uuid references db_tables (id) on delete cascade,
    trigger_event  text not null,
    conditions     jsonb not null default '[]'::jsonb,
    actions        jsonb not null default '[]'::jsonb,
    is_active      boolean not null default true,
    consecutive_failures int not null default 0,   -- số lần chạy chết liền nhau
    run_count      bigint not null default 0,       -- tổng số lần chạy xong
    last_run_at    timestamptz,
    disabled_at    timestamptz,                      -- lúc tự tắt vì lỗi kéo dài
    created_at     timestamptz not null default now(),
    constraint automation_rules_event check (trigger_event in
        ('record.created', 'record.updated', 'record.trashed', 'record.restored',
         'file.uploaded', 'chat.mention')),
    constraint automation_rules_user_name unique (user_id, name)
);

create index automation_rules_event_idx on automation_rules (is_active, trigger_event);
create index automation_rules_table_idx on automation_rules (table_id);

-- Nhật ký từng lần chạy (outbox): worker quét theo next_attempt_at, retry
-- theo lịch backoff như webhook G8; hết lịch thì chết và đếm toward tự tắt.
create table automation_runs (
    id              uuid primary key default gen_random_uuid(),
    rule_id         uuid not null references automation_rules (id) on delete cascade,
    event           text not null,
    table_id        uuid references db_tables (id) on delete cascade,
    record_id       uuid,
    payload         jsonb not null default '{}'::jsonb,
    -- Độ sâu chuỗi rule → rule: hành động ghi dữ liệu của một lần chạy sinh
    -- sự kiện mới; sự kiện đó chạy ở độ sâu +1. Chặn tại MAX_CHAIN_DEPTH.
    chain_depth     int not null default 0,
    status          text not null default 'pending', -- pending | done | skipped | dead
    attempts        int not null default 0,
    skip_reason     text,
    last_error      text,
    actions_done    jsonb not null default '[]'::jsonb,
    next_attempt_at timestamptz not null default now(),
    started_at      timestamptz,
    finished_at     timestamptz,
    created_at      timestamptz not null default now()
);

create index automation_runs_due_idx on automation_runs (status, next_attempt_at);
create index automation_runs_rule_idx on automation_runs (rule_id, created_at desc);

-- Chính sách phê duyệt theo loại thao tác nhạy cảm: một hàng cho mỗi loại.
-- Không có hàng / tắt = thao tác chạy thẳng như trước (tương thích G3–G16).
create table approval_policies (
    id           uuid primary key default gen_random_uuid(),
    kind         text not null,
    is_enabled   boolean not null default false,
    -- Chỉ dùng cho records.bulk_trash: dưới ngưỡng thì xoá thẳng.
    threshold    int not null default 3,
    approver_id  uuid not null references users (id) on delete cascade,
    -- Người dự phòng khi approver vắng mặt / hết hạn lượt duyệt.
    delegate_id  uuid references users (id) on delete cascade,
    -- Approver vắng mặt đến mốc này: yêu cầu mới chuyển thẳng cho delegate.
    away_until   timestamptz,
    ttl_hours    int not null default 48,
    updated_by   uuid references users (id) on delete set null,
    updated_at   timestamptz not null default now(),
    constraint approval_policies_kind unique (kind),
    constraint approval_policies_kind_check check (kind in
        ('records.bulk_trash', 'structure.change', 'device.revoke')),
    constraint approval_policies_threshold check (threshold between 1 and 100000),
    constraint approval_policies_ttl check (ttl_hours between 1 and 720),
    constraint approval_policies_delegate_diff check (delegate_id is null
        or delegate_id <> approver_id)
);

-- Một yêu cầu phê duyệt: payload mang đủ thông tin để thực thi lại khi duyệt.
create table approval_requests (
    id             uuid primary key default gen_random_uuid(),
    kind           text not null,
    table_id       uuid references db_tables (id) on delete cascade,
    summary        text not null,
    payload        jsonb not null default '{}'::jsonb,
    requested_by   uuid not null references users (id) on delete cascade,
    approver_id    uuid not null references users (id) on delete cascade,
    delegate_id    uuid references users (id) on delete cascade,
    assigned_to    uuid not null references users (id) on delete cascade,
    status         text not null default 'pending', -- pending | executed | rejected | failed | expired
    -- Hết hạn mà chưa duyệt và còn delegate → chuyển delegate một lần.
    transfer_count int not null default 0,
    decision_note  text,
    decided_by     uuid references users (id) on delete set null,
    decided_at     timestamptz,
    error          text,
    expires_at     timestamptz not null,
    created_at     timestamptz not null default now()
);

create index approval_requests_assigned_idx on approval_requests (assigned_to, status);
create index approval_requests_requester_idx on approval_requests (requested_by, created_at desc);
