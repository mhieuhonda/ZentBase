#!/usr/bin/env python3
"""Sinh dữ liệu mẫu demo (G12; G20 mở rộng sang 2.0): base + bảng + 40 bản ghi,
phòng chat nhóm + kênh gắn base kèm tin nhắn, rule tự động hoá mẫu, cấu hình
plugin mẫu (tệp JSON sinh sẵn). Qua REST / form như client thật: đăng nhập,
tạo token API write rồi thao tác."""
import json, os, random, re, sys, time, http.cookiejar, urllib.parse, urllib.request
BASE = sys.argv[1] if len(sys.argv) > 1 else "http://127.0.0.1:8080"
USER = sys.argv[2] if len(sys.argv) > 2 else "demo"
PASS = sys.argv[3] if len(sys.argv) > 3 else "du-doan-roi-2026"
jar = http.cookiejar.CookieJar()
op = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar))
TOKEN = None
def call(method, path, data=None, form=None, auth=True):
    req = urllib.request.Request(BASE + path, method=method)
    if form is not None:
        req.data = urllib.parse.urlencode(form, doseq=True).encode()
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
    print(f"base + 40 bản ghi xong")
    demo_2_0(tid, bid)
    print(f"demo 2.0 (chat + kênh + rule + plugin mẫu) xong sau {time.time()-t0:.1f}s — mở {BASE}/app để xem")

def demo_2_0(tid, bid):
    # CSRF cho thao tác form (chat / automation).
    page = must("GET", "/app/chat")
    c = re.search(r'name="zb_csrf" value="([0-9a-f]+)"', page)
    assert c, "không lấy được CSRF ở /app/chat"
    csrf = c.group(1)

    # 1. Phòng chat nhóm + kênh gắn base, kèm tin nhắn mẫu trong phòng nhóm.
    must("POST", "/app/chat", form={"kind": "group", "name": "Văn phòng demo", "zb_csrf": csrf})
    must("POST", "/app/chat", form={"kind": "channel", "name": "kho-hang", "base_id": bid, "zb_csrf": csrf})
    ids = re.findall(r'/app/chat/rooms/([0-9a-f-]{36})', must("GET", "/app/chat"))
    if ids:
        room = ids[0]  # phòng mới tạo đứng đầu danh sách
        for msg in ["Chào mọi người, kho demo đã dựng xong.",
                    "Tệp và bảng mẫu nằm trong base 'Kho demo'.",
                    "Cần báo cáo gì thì nói trong phòng này nhé."]:
            must("POST", f"/app/chat/rooms/{room}/messages",
                 form={"body": msg, "zb_csrf": csrf})

    # 2. Rule tự động hoá mẫu: bản ghi mới → thông báo cho chính mình.
    #    Trang automation render sẵn tùy chọn người nhận (giá trị là UUID).
    auto = must("GET", "/app/automation")
    uid = re.search(r'value="([0-9a-f-]{36})"[^>]*>\s*' + re.escape(USER) + r'\b', auto)
    if uid:
        must("POST", "/app/automation/create", form={
            "name": "Hàng mới vào kho", "event": "record.created", "table_id": tid,
            "a0_type": "notify", "a0_users": uid.group(1),
            "a0_message": "Có hàng mới vào kho demo", "zb_csrf": csrf})
    else:
        print("bỏ qua rule mẫu (không tìm thấy UUID người nhận)")

    # 3. Cấu hình plugin mẫu: sinh tệp JSON cạnh script để khai báo
    #    ZB_PLUGINS_FILE rồi khởi động lại — chủ ý tắt mặc định của G19.
    here = os.path.dirname(os.path.abspath(__file__))
    sample = os.path.join(here, "plugins.demo.json")
    with open(sample, "w") as f:
        json.dump([{
            "name": "demo-hello",
            "command": "/bin/echo",
            "args": ["plugin demo chào từ ZentBase"],
            "interval_secs": 3600,
            "timeout_secs": 10,
            "write": False,
        }], f, indent=2)
    print(f"cấu hình plugin mẫu: {sample} — khai báo ZB_PLUGINS_FILE={sample} rồi khởi động lại")

if __name__ == "__main__": main()
