#!/usr/bin/env python3
"""Sinh dữ liệu mẫu demo (G12): base + bảng + 40 bản ghi, qua REST API
như client thật: đăng nhập, tạo token API write rồi thao tác."""
import json, random, re, sys, time, http.cookiejar, urllib.parse, urllib.request
BASE = sys.argv[1] if len(sys.argv) > 1 else "http://127.0.0.1:8080"
USER = sys.argv[2] if len(sys.argv) > 2 else "demo"
PASS = sys.argv[3] if len(sys.argv) > 3 else "du-doan-roi-2026"
jar = http.cookiejar.CookieJar()
op = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar))
TOKEN = None
def call(method, path, data=None, form=None, auth=True):
    req = urllib.request.Request(BASE + path, method=method)
    if form is not None:
        req.data = urllib.parse.urlencode(form).encode()
        req.add_header("Content-Type", "application/x-www-form-urlencoded")
    elif data is not None:
        req.data = json.dumps(data).encode(); req.add_header("Content-Type", "application/json")
    if auth and TOKEN: req.add_header("Authorization", "Bearer " + TOKEN)
    try:
        with op.open(req) as r: return r.status, r.read().decode()
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode()
def must(*a, **k):
    st, b = call(*a, **k)
    if st >= 400: print("FAIL", a, b[:300]); sys.exit(1)
    return b
def setup():
    global TOKEN
    must("POST", "/login", form={"identifier": USER, "password": PASS}, auth=False)
    b = must("GET", "/app/account")
    c = re.search(r'name="zb_csrf" value="([0-9a-f]+)"', b)
    assert c, "không lấy được CSRF"
    b = must("POST", "/app/account/tokens", form={"name": "demo-tool", "write": "on", "zb_csrf": c.group(1)})
    t = re.search(r'(zt_[A-Za-z0-9_-]{20,})', b)
    assert t, "không tạo được token: " + b[:200]
    TOKEN = t.group(1)
def main():
    random.seed(2026); t0 = time.time(); setup()
    bid = json.loads(must("POST", "/api/v1/bases", data={"name": "Kho demo", "description": "Dữ liệu mẫu G12"}))["id"]
    tid = json.loads(must("POST", f"/api/v1/bases/{bid}/tables", data={"name": "Sản phẩm", "fields": [{"key": "ten", "name": "Tên", "field_type": "single_line", "is_primary": True}]}))["id"]
    must("POST", f"/api/v1/tables/{tid}/fields", data={"key": "so_luong", "name": "Số lượng", "field_type": "number"})
    must("POST", f"/api/v1/tables/{tid}/fields", data={"key": "gia", "name": "Giá", "field_type": "decimal"})
    names = ["Gạo","Đường","Muối","Nước mắm","Cà phê","Trà","Bánh","Sữa","Phô mai","Trứng",
             "Mì","Dầu ăn","Nước ngọt","Bia","Rượu","Kẹo","Socola","Bột","Chả","Giò"]
    for i, n in enumerate(names * 2):
        must("POST", f"/api/v1/tables/{tid}/records",
             data={"data": {"ten": f"{n} #{i+1}", "so_luong": random.randint(0, 500), "gia": round(random.uniform(10, 500), 2)}})
    print(f"base + 40 bản ghi xong sau {time.time()-t0:.1f}s — mở {BASE}/app để xem")
if __name__ == "__main__": main()
