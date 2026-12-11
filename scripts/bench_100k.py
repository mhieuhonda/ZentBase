#!/usr/bin/env python3
"""Benchmark G3: 100k bản ghi, phân trang cursor phải trả lời < 150 ms (bản địa).

Chạy trực tiếp chống PostgreSQL local (port 5433) và HTTP API của server
đang chạy (127.0.0.1:8080) để đo cả hai tầng.
"""

import json
import time
import urllib.request
import urllib.parse

import psycopg2  # type: ignore
import psycopg2.extras  # type: ignore

BASE = "http://127.0.0.1:8080"
DB = dict(host="/tmp", port=5433, user="zentbase", dbname="zentbase")


def api(method, path, body=None, jar=None):
    req = urllib.request.Request(
        BASE + path,
        data=json.dumps(body).encode() if body is not None else None,
        headers={"Content-Type": "application/json"},
        method=method,
    )
    if jar:
        req.add_header("Cookie", f"zb_session={jar}")
    try:
        with urllib.request.urlopen(req) as res:
            raw = res.read()
            return res.status, (json.loads(raw) if raw else None), res.headers
    except urllib.error.HTTPError as e:
        raw = e.read()
        print(f"[api {method} {path}] HTTP {e.code}:", raw.decode(errors="replace")[:300])
        raise


def login_first_user():
    """Đăng nhập bằng user owner đầu tiên của hệ thống — token phiên đọc từ
    header Set-Cookie. Không hardcode tài khoản của máy ai: owner là user
    bootstrap đầu tiên; nếu DB trống (chạy bench một mình) thì đăng ký user
    mới — user đầu tiên tự nhận vai owner theo quy tắc bootstrap."""
    # Không follow redirect: cookie nằm ở phản hồi 303 gốc.
    class NoRedirect(urllib.request.HTTPRedirectHandler):
        def redirect_request(self, *args, **kwargs):
            return None

    conn = psycopg2.connect(**DB)
    cur = conn.cursor()
    cur.execute("select username from users order by created_at limit 1")
    row = cur.fetchone()
    conn.close()
    identifier = row[0] if row else None

    if not identifier:
        identifier = f"bench{int(time.time())}"
        urllib.request.urlopen(
            urllib.request.Request(
                BASE + "/register",
                data=f"username={identifier}&email={identifier}@zentbase.dev&password=du-doan-roi-2026".encode(),
                method="POST",
            )
        ).read()

    opener = urllib.request.build_opener(NoRedirect)
    req = urllib.request.Request(
        BASE + "/login",
        data=f"identifier={identifier}&password=du-doan-roi-2026".encode(),
        method="POST",
    )
    try:
        res = opener.open(req)
    except urllib.error.HTTPError as e:
        res = e
    cookie = res.headers.get("Set-Cookie", "")
    return cookie.split("zb_session=")[1].split(";")[0]


def main():
    conn = psycopg2.connect(**DB)
    cur = conn.cursor()

    # 0. Đăng nhập trước — mọi API ghi cần phiên.
    session = login_first_user()

    # 1. Tạo base + bảng chuẩn: ten (primary), sl (number), gia (decimal).
    status, base, _ = api("POST", "/api/v1/bases", {"name": "Bench 100k", "description": "đo phân trang cursor"}, jar=session)
    base_id = base["id"]
    status, table, _ = api(
        "POST",
        f"/api/v1/bases/{base_id}/tables",
        jar=session,
        body={
            "name": "Bench",
            "fields": [
                {"key": "ten", "name": "Tên", "field_type": "single_line", "is_primary": True},
                {"key": "sl", "name": "Số lượng", "field_type": "number"},
                {"key": "gia", "name": "Giá", "field_type": "decimal"},
            ],
        },
    )
    table_id = table["id"]
    print(f"base={base_id} table={table_id}")

    # Lấy tên bảng vật lý + người dùng hiện tại để chèn nhanh bằng COPY.
    cur.execute("select physical_name from db_tables where id = %s", (table_id,))
    physical = cur.fetchone()[0]
    # Người chèn = chính người đăng nhập ở trên (owner), không hardcode.
    cur.execute("select id from users order by created_at limit 1")
    uid = cur.fetchone()[0]

    # 2. Chèn 100 nghìn bản ghi bằng COPY (nhanh, mô phỏng import đã có).
    import io

    buf = io.StringIO()
    for i in range(100_000):
        buf.write(f"{uuid4_str()}\tBản ghi {i}\t{i}\t{i * 2.5}\t{uid}\t{uid}\t{{}}\n")
    buf.seek(0)
    cur.copy_expert(
        f"copy {physical} (id, f_ten, f_sl, f_gia, created_by, modified_by, data) from stdin",
        buf,
    )
    conn.commit()
    cur.execute(f"select count(*) from {physical}")
    print("đã nạp:", cur.fetchone()[0], "bản ghi")

    # 3. Đo danh sách qua HTTP: trang đầu và 5 trang cursor liên tiếp.
    t0 = time.perf_counter()
    status, page, _ = api("GET", f"/api/v1/tables/{table_id}/records?limit=100", jar=session)
    t_first = (time.perf_counter() - t0) * 1000
    print(f"trang đầu (100 dòng): {t_first:.1f} ms — status {status}")

    cursor, cursor_id = page["next"]["cursor"], page["next"]["cursor_id"]
    q = urllib.parse.quote(str(cursor))
    t0 = time.perf_counter()
    status, page, _ = api(
        "GET",
        f"/api/v1/tables/{table_id}/records?limit=100&cursor={q}&cursor_id={cursor_id}",
        jar=session,
    )
    t_cursor = (time.perf_counter() - t0) * 1000
    print(f"trang cursor đầu tiên: {t_cursor:.1f} ms — status {status}")

    worst = 0.0
    for k in range(5):
        nxt = page.get("next")
        if not nxt:
            break
        q = urllib.parse.quote(str(nxt["cursor"]))
        t0 = time.perf_counter()
        status, page, _ = api(
            "GET",
            f"/api/v1/tables/{table_id}/records?limit=100&cursor={q}&cursor_id={nxt['cursor_id']}",
            jar=session,
        )
        worst = max(worst, (time.perf_counter() - t0) * 1000)
    print(f"5 trang cursor tiếp theo — tệ nhất: {worst:.1f} ms")

    # 4. Đo thẳng ở DB (chuẩn bị so sánh chi phí tầng HTTP).
    t0 = time.perf_counter()
    cur.execute(
        f"select id, created_at, modified_at, created_by, modified_by, seq, data, f_ten, f_sl, f_gia "
        f"from {physical} where deleted_at is null order by created_at desc, id desc limit 100"
    )
    cur.fetchall()
    t_db = (time.perf_counter() - t0) * 1000
    print(f"DB trần (không qua app): {t_db:.1f} ms")

    ok = t_first < 150 and t_cursor < 150 and worst < 150
    print("KẾT LUẬN:", "ĐẠT (<150 ms mọi truy vấn danh sách)" if ok else "KHÔNG ĐẠT")
    return 0 if ok else 1


def uuid4_str():
    import uuid

    return str(uuid.uuid4())


if __name__ == "__main__":
    raise SystemExit(main())
