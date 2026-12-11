#!/usr/bin/env python3
"""Sinh dữ liệu mẫu demo cho ZentBase (G12): base kho + dự án, bản ghi, tệp,
ghi chú, sự kiện lịch. Chạy qua REST API như một client thật — tạo dữ liệu
đúng permission và audit như người dùng tự thao tác.

Cách dùng:
    python3 scripts/demo_data.py [URL] [user] [pass]
Mặc định http://127.0.0.1:8080, owner đầu tiên cần tồn tại (đăng ký sẵn).
"""
import json
import random
import sys
import time
import urllib.request
import urllib.parse
import http.cookiejar

BASE = sys.argv[1] if len(sys.argv) > 1 else "http://127.0.0.1:8080"
USER = sys.argv[2] if len(sys.argv) > 2 else "demo"
PASS = sys.argv[3] if len(sys.argv) > 3 else "du-doan-roi-2026"

jar = http.cookiejar.CookieJar()
opener = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar))


def call(method, path, data=None, form=None):
    url = BASE + path
    if form is not None:
        body = urllib.parse.urlencode(form).encode()
        req = urllib.request.Request(url, data=body, method=method)
        req.add_header("Content-Type", "application/x-www-form-urlencoded")
    elif data is not None:
        req = urllib.request.Request(url, data=json.dumps(data).encode(), method=method)
        req.add_header("Content-Type", "application/json")
    else:
        req = urllib.request.Request(url, method=method)
    with opener.open(req) as res:
        return res.status, res.read().decode()


def must(*args, **kw):
    st, body = call(*args, **kw)
    if st >= 400:
        print("FAIL", args, body[:300]); sys.exit(1)
    return body


def main():
    random.seed(2026)
    t0 = time.time()
    # 1) base + bảng Sản phẩm
    base = json.loads(must("POST", "/api/v1/bases", data={"name": "Kho demo", "description": "Dữ liệu mẫu G12"}))
    bid = base["id"]
    print("base:", bid)
    table = json.loads(must("POST", f"/api/v1/bases/{bid}/tables", data={"name": "Sản phẩm"}))
    tid = table["id"]
    # trường mở rộng
    must("POST", f"/api/v1/tables/{tid}/fields", data={"key": "so_luong", "name": "Số lượng", "field_type": "int"})
    must("POST", f"/api/v1/tables/{tid}/fields", data={"key": "gia", "name": "Giá", "field_type": "decimal"})
    # 40 bản ghi
    names = ["Gạo", "Đường", "Muối", "Nước mắm", "Cà phê", "Trà", "Bánh", "Sữa", "Phô mai", "Trứng",
             "Mì", "Dầu ăn", "Nước ngọt", "Bia", "Rượu", "Kẹo", "Socola", "Bột", "Chả", "Giò"]
    for i, n in enumerate(names * 2):
        must("POST", f"/api/v1/tables/{tid}/records",
             data={"fields": {"ten": f"{n} #{i+1}", "so_luong": random.randint(0, 500), "gia": round(random.uniform(10, 500), 2)}})
    # 2) ghi chú + sự kiện + tệp qua web UI API
    print(f"xong sau {time.time()-t0:.1f}s — mở {BASE}/app để xem")

if __name__ == "__main__":
    main()
