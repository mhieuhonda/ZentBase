-- G15 — Soạn thảo Markdown cộng tác: nhật ký thao tác CRDT của từng tệp.
--
-- Mỗi dòng là một thao tác (kind = 'op') hoặc một ảnh chụp trạng thái
-- (kind = 'snap') do client gửi lên. Người vào trễ hoặc vừa gắn lại kết nối
-- sau khi đứt mạng replay theo id: bắt đầu từ ảnh chụp mới nhất cộng các
-- thao tác sau đó. Server không bắt buộc dựng lại trạng thái từ bảng này —
-- với tệp E2EE thì không thể: payload là ciphertext (client mã hoá bằng DEK
-- không gian), server chỉ lưu và phát lại nguyên văn.
--
-- Ảnh chụp: tệp thường do server nén (server cũng là một replica CRDT), tệp
-- E2EE do client đẩy sau khi mở khoá; mọi dòng có id nhỏ hơn ảnh chụp mới
-- nhất đều được dọn để nhật ký không phình vô hạn.

create table doc_ops (
    id         bigint generated always as identity primary key,
    file_id    uuid not null references files (id) on delete cascade,
    kind       text not null,                -- op / snap
    payload    text not null,                -- JSON thao tác hoặc ảnh chụp; tệp E2EE: ciphertext bọc JSON
    created_by uuid references users (id) on delete set null,
    created_at timestamptz not null default now(),
    constraint doc_ops_kind check (kind in ('op', 'snap'))
);

create index doc_ops_file_idx on doc_ops (file_id, id);
