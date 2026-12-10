-- G2 — Hệ phân quyền đầy đủ: gắn bộ quyền cho các vai hệ thống và
-- bảng lời mời thành viên qua đường dẫn an toàn (một lần dùng, hết hạn).

insert into permissions (key, note) values
    ('member.invite', 'Tạo lời mời thành viên mới qua đường dẫn')
on conflict (key) do nothing;

-- Ma trận quyền chuẩn: owner ⊇ admin ⊇ member ⊇ viewer.
-- Sự khác biệt giữa owner và admin không nằm ở permission key mà ở quy tắc
-- nghiệp vụ: tài khoản owner không thể bị đổi vai hoặc vô hiệu hoá (xem authz.rs).
insert into role_permissions (role_id, permission_id)
select r.id, p.id
from (
    values
        ('owner',  array['member.manage', 'member.invite', 'audit.read', 'base.create', 'base.admin',
                         'record.edit', 'file.upload', 'file.manage', 'share.create', 'app.use']),
        ('admin',  array['member.manage', 'member.invite', 'audit.read', 'base.create', 'base.admin',
                         'record.edit', 'file.upload', 'file.manage', 'share.create', 'app.use']),
        ('member', array['base.create', 'record.edit', 'file.upload', 'file.manage', 'share.create', 'app.use']),
        ('viewer', array['app.use'])
) as seed(rkey, perms)
join roles r on r.key = seed.rkey
join permissions p on p.key = any(seed.perms)
on conflict do nothing;

create table invite_tokens (
    id         uuid primary key default gen_random_uuid(),
    token_hash text not null unique,              -- chỉ lưu SHA-256 của token trong link
    email      citext not null,
    role_id    uuid not null references roles (id),
    created_by uuid references users (id) on delete set null,
    expires_at timestamptz not null,
    used_at    timestamptz,
    used_by    uuid references users (id) on delete set null,
    created_at timestamptz not null default now()
);

create index invite_tokens_email_idx on invite_tokens (email);
