#!/usr/bin/env python3
"""bench_g10 — baseline hiệu năng p95 của các thao tác chính (G10).

Chuẩn bị dữ liệu như trong tài liệu docs/performance.md:
  * một base + bảng "Đơn hàng" (tên + số lượng), nạp 10.000 bản ghi qua COPY
    (bản ghi có "hội thảo zentrix" rải cách nhau 200 dòng để tìm kiếm có kết quả);
  * một tệp PNG (thumbnail), một ghi chú, một sự kiện cùng khớp từ khoá.

Sau đó đo mỗi thao tác N lần (bỏ qua 3 lần chạy làm nóng), in bảng
p50 / p95 / max theo mili-giây kèm ngưỡng tối đa của G10, và kết luận
ĐẠT / KHÔNG ĐẠT. Chạy: `python3 scripts/bench_g10.py` với server đã sẵn sàng.

Yêu cầu: psycopg2-binary, requests. DB và server cấu hình qua biến môi trường
ZB_DB_URL (mặc định postgres://zentbase:zentbase@127.0.0.1:5432/zentbase) và
ZB_BASE_URL (mặc định http://127.0.0.1:8080).
"""

import datetime
import io
import os
import re
import statistics
import struct
import time
import zlib

import psycopg2
import requests

BASE_URL = os.environ.get("ZB_BASE_URL", "http://127.0.0.1:8080")
DB_URL = os.environ.get("ZB_DB_URL", "postgres://zentbase:zentbase@127.0.0.1:5432/zentbase")

ROWS = 10_000          # quy mô "grid 10 nghìn dòng" của G10
NEEDLE = "hội thảo zentrix"   # từ khoá đo tìm kiếm toàn cục
SAMPLES = 20           # số lần đo mỗi thao tác (sau 3 lần làm nóng)
WARMUP = 3

# Ngưỡng p95 tối đa (ms) của từng nhóm thao tác — G3 giữ 150ms cho danh sách,
# G10 chốt thêm: trang đầy đủ 250ms, phản hồi 304 phải dưới 50ms.
THRESHOLDS = {
    "pages": 250,
    "blocks": 150,
    "search": 250,
    "not_modified": 50,
}


def register_and_login():
    name = f"g10bench{int(time.time())}"
    s = requests.Session()
    r = s.post(f"{BASE_URL}/register", data={
        "username": name, "email": f"{name}@zentbase.dev",
        "password": "du-doan-roi-2026"}, timeout=30)
    r.raise_for_status()
    r = s.get(f"{BASE_URL}/app", timeout=10)
    if "ZentBase" not in r.text:
        raise SystemExit("không đăng nhập được sau đăng ký")
    return s


def make_png():
    w = h = 96
    raw = b"".join(b"\x00" + b"\x20\x40\xd0" * w for _ in range(h))

    def chunk(t, d):
        c = t + d
        return struct.pack(">I", len(d)) + c + struct.pack(">I", zlib.crc32(c) & 0xFFFFFFFF)

    return (b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw))
            + chunk(b"IEND", b""))


def setup_data(session):
    """Tạo base + bảng + 10 nghìn bản ghi + tệp / ghi chú / sự kiện khớp từ khoá."""
    base = session.post(f"{BASE_URL}/api/v1/bases", json={
        "name": "Hiệu năng G10", "description": "baseline p95"}, timeout=30).json()
    table = session.post(f"{BASE_URL}/api/v1/bases/{base['id']}/tables", json={
        "name": "Đơn hàng", "fields": [
            {"key": "ten", "name": "Tên", "field_type": "single_line", "is_primary": True},
            {"key": "so_luong", "name": "Số lượng", "field_type": "number"},
        ]}, timeout=30).json()

    conn = psycopg2.connect(DB_URL)
    cur = conn.cursor()
    cur.execute("select physical_name from db_tables where id = %s", (table["id"],))
    physical = cur.fetchone()[0]
    buf = io.StringIO()
    for i in range(ROWS):
        ten = f"{NEEDLE} số {i}" if i % 200 == 0 else f"Đơn hàng thường số {i}"
        buf.write(f"{i}|{ten}\n")
    buf.seek(0)
    cur.copy_expert(
        f"copy {physical} (seq, f_ten) from stdin with (format csv, delimiter '|')", buf)
    conn.commit()

    # View grid mặc định của bảng để đo thao tác cuộn.
    cur.execute("select id from db_views where table_id = %s and view_type = 'grid' order by created_at limit 1",
                (table["id"],))
    view_id = cur.fetchone()[0]
    cur.close()
    conn.close()

    session.post(f"{BASE_URL}/api/v1/notes", json={
        "title": f"Chuẩn bị {NEEDLE}", "body": "ghi chú phục vụ đo hiệu năng",
        "tags": []}, timeout=30)
    session.post(f"{BASE_URL}/api/v1/calendar/events", json={
        "title": f"Sự kiện {NEEDLE}", "body": "", "location": "Hà Nội",
        "starts_at": "2026-12-20T09:00:00Z", "ends_at": "2026-12-20T11:00:00Z"}, timeout=30)
    png = make_png()
    f = session.post(f"{BASE_URL}/api/v1/files",
                    files={"file": ("anh-zentrix-do-hieu-nang.png", png, "image/png")},
                    timeout=30).json()["file"]
    return view_id, f["id"]


class Probe:
    """Một thao tác cần đo: tên, nhóm ngưỡng và hàm trả về response."""

    def __init__(self, name, group, fn):
        self.name = name
        self.group = group
        self.fn = fn
        self.times = []


def run_probe(probe: Probe):
    for _ in range(WARMUP):
        probe.fn()
    for _ in range(SAMPLES):
        t0 = time.perf_counter()
        probe.fn()
        probe.times.append((time.perf_counter() - t0) * 1000.0)


def percentile(values, p):
    ordered = sorted(values)
    k = max(0, min(len(ordered) - 1, int(round(p / 100.0 * (len(ordered) - 1)))))
    return ordered[k]


def main():
    print(f"Chuẩn bị dữ liệu: {ROWS} bản ghi, server {BASE_URL}…")
    session = register_and_login()
    view_id, file_id = setup_data(session)
    view_url = f"{BASE_URL}/app/views/{view_id}"
    q = requests.utils.quote(NEEDLE)

    # Lấy etag của tệp tĩnh và thumbnail để đo phản hồi 304.
    etag_static = session.get(f"{BASE_URL}/static/css/app.css", timeout=10).headers["ETag"]
    thumb = session.get(f"{BASE_URL}/app/files/{file_id}/thumbnail", timeout=30)
    etag_thumb = thumb.headers["ETag"]

    state = {"rows_url": None}

    def get_view():
        session.get(view_url, timeout=10)

    def first_rows_block():
        # Khối đầu của cuộn: fragment rows với cursor rỗng.
        state["rows_url"] = f"{BASE_URL}/app/views/{view_id}/rows"
        session.get(state["rows_url"], timeout=10)

    def next_rows_block():
        # Cuộn tiếp: lấy URL khối kế tiếp từ nút "Tải thêm" trong #load-more
        # (các hx-get trước đó là link sửa ô của từng dòng).
        r = session.get(state["rows_url"], timeout=10)
        tail = r.text.split('id="load-more"', 1)[-1]
        m = re.search(r'hx-get="([^"]+)"', tail.replace("&amp;", "&"))
        if not m:
            raise RuntimeError("hết khối để cuộn — dữ liệu không đủ 10 nghìn dòng?")
        state["rows_url"] = BASE_URL + m.group(1)

    def search_api():
        session.get(f"{BASE_URL}/api/v1/search?q={q}", timeout=10).raise_for_status()

    def search_page():
        session.get(f"{BASE_URL}/app/search?q={q}", timeout=10)

    probes = [
        Probe("Trang tổng quan /app", "pages", get_view),
        Probe("Trang grid (khối đầu render sẵn)", "pages", get_view),
        Probe("Khối grid đầu (rows fragment)", "blocks", first_rows_block),
        Probe("Cuộn sâu (khối kế tiếp)", "blocks", next_rows_block),
        Probe("Tìm toàn cục qua API", "search", search_api),
        Probe("Trang tìm toàn cục", "search", search_page),
        Probe("Trang Tệp", "pages", lambda: session.get(f"{BASE_URL}/app/files", timeout=10)),
        Probe("Trang Ghi chú", "pages", lambda: session.get(f"{BASE_URL}/app/notes", timeout=10)),
        Probe("Trang Lịch", "pages", lambda: session.get(f"{BASE_URL}/app/calendar", timeout=10)),
        Probe("Tĩnh CSS (ETag)", "not_modified",
              lambda: session.get(f"{BASE_URL}/static/css/app.css", timeout=10)),
        Probe("Thumbnail (ETag)", "not_modified",
              lambda: session.get(f"{BASE_URL}/app/files/{file_id}/thumbnail", timeout=10)),
    ]
    # Bỏ đo hai trang đầu trùng URL /app; đo đúng một lần.
    del probes[0]
    probes[0].name = "Trang grid (khối đầu render sẵn)"

    print("Đo thao tác…")
    for probe in probes:
        run_probe(probe)

    now = datetime.datetime.now().strftime("%Y-%m-%d %H:%M")
    print(f"\n### Baseline p95 — {now} (server local, {ROWS} bản ghi)\n")
    print("| Thao tác | p50 (ms) | p95 (ms) | max (ms) | Ngưỡng p95 | Kết quả |")
    print("| --- | --- | --- | --- | --- | --- |")
    ok_all = True
    for probe in probes:
        threshold = THRESHOLDS[probe.group]
        p95 = percentile(probe.times, 95)
        ok = p95 <= threshold
        ok_all = ok_all and ok
        print(f"| {probe.name} | {percentile(probe.times, 50):.0f} | {p95:.0f} | "
              f"{max(probe.times):.0f} | ≤ {threshold} ms | {'ĐẠT' if ok else 'VƯỢT'} |")
    print()
    print("Kết luận: " + ("ĐẠT mọi ngưỡng p95 của G10." if ok_all else
                         "KHÔNG ĐẠT — thao tác vượt ngưỡng cần xem lại."))
    raise SystemExit(0 if ok_all else 1)


if __name__ == "__main__":
    main()
