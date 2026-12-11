-- G10 — Tìm kiếm & hiệu năng.

-- ===== Chỉ mục cho tìm kiếm toàn cục =====

-- Sự kiện lịch tìm được theo nội dung như ghi chú và tệp: cột tsvector
-- sinh từ tiêu đề + nội dung + địa điểm, cùng chỉ mục GIN.
alter table calendar_events
    add column if not exists body_tsv tsvector generated always as (
        to_tsvector('simple', coalesce(title, '') || ' ' || coalesce(body, '') || ' ' || coalesce(location, ''))
    ) stored;

create index if not exists events_fts_idx on calendar_events using gin (body_tsv);

-- Tìm "chứa chuỗi" theo tên (ILIKE '%q%') không dùng được chỉ mục btree;
-- pg_trgm cho chỉ mục GIN theo trigram, đủ nhanh cho kho tên lớn.
create extension if not exists pg_trgm;

create index if not exists files_name_trgm_idx on files using gin (name gin_trgm_ops);
create index if not exists notes_title_trgm_idx on notes using gin (title gin_trgm_ops);
create index if not exists events_title_trgm_idx on calendar_events using gin (title gin_trgm_ops);
