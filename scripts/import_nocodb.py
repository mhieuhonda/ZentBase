#!/usr/bin/env python3
"""Nhập base từ NocoDB cũ (G12): metadata bảng/trường qua REST API ZentBase.
Dùng: python3 scripts/import_nocodb.py URL user pass project.json"""
import json, re, sys, http.cookiejar, urllib.parse, urllib.request, urllib.error
import os
URL, USER, PROJ = sys.argv[1], sys.argv[2], sys.argv[3]
PASS = os.environ.get("ZB_IMPORT_PASSWORD") or (sys.argv[4] if len(sys.argv) > 4 else "")
if not PASS: print("thiếu mật khẩu: truyền qua ZB_IMPORT_PASSWORD (khuyên dùng) hoặc argv"); sys.exit(1)
TYPE_MAP = {"SingleLineText":"single_line","LongText":"long_text","Email":"single_line","PhoneNumber":"single_line",
            "URL":"single_line","Number":"decimal","Decimal":"decimal","Int":"number","SingleSelect":"single_select",
            "MultiSelect":"multi_select","Date":"date","Checkbox":"checkbox","Rating":"number",
            "Attachment":"attachment","LinkToAnotherRecord":"link","Formula":"formula",
            "DateTime":"datetime","CreateTime":"datetime","ModifiedTime":"datetime"}
jar = http.cookiejar.CookieJar()
op = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar))
TOKEN = None
def call(method, path, data=None, form=None):
    req = urllib.request.Request(URL + path, method=method)
    if form is not None:
        req.data = urllib.parse.urlencode(form).encode(); req.add_header("Content-Type", "application/x-www-form-urlencoded")
    elif data is not None:
        req.data = json.dumps(data).encode(); req.add_header("Content-Type", "application/json")
    if TOKEN: req.add_header("Authorization", "Bearer " + TOKEN)
    try:
        with op.open(req) as r: return r.status, r.read().decode()
    except urllib.error.HTTPError as e: return e.code, e.read().decode()
def must(*a, **k):
    st, b = call(*a, **k)
    if st >= 400: print("FAIL", a, b[:200]); sys.exit(1)
    return b
must("POST", "/login", form={"identifier": USER, "password": PASS})
b = must("GET", "/app/account")
c = re.search(r'name="zb_csrf" value="([0-9a-f]+)"', b); assert c
b = must("POST", "/app/account/tokens", form={"name": "nocodb-import", "write": "on", "zb_csrf": c.group(1)})
TOKEN = re.search(r'(zt_[A-Za-z0-9_-]{20,})', b).group(1)
meta = json.load(open(PROJ))
tables = meta.get("tables", [])
print(f"project: {len(tables)} bảng")
bid = json.loads(must("POST", "/api/v1/bases", data={"name": meta.get("title", "NocoDB import")}))["id"]
for t in tables:
    tid = json.loads(must("POST", f"/api/v1/bases/{bid}/tables",
        data={"name": t["title"], "fields": [{"key": "ten", "name": "Tên", "field_type": "single_line", "is_primary": True}]}))["id"]
    for c_ in t.get("columns", []):
        zt = TYPE_MAP.get(c_.get("uidt", "text"), "single_line")
        st, msg = call("POST", f"/api/v1/tables/{tid}/fields",
                       data={"key": c_["column_name"], "name": c_["title"], "field_type": zt})
        if st >= 400: print("  trường lỗi:", c_["column_name"], msg[:120])
print(f"xong: base {bid}, {len(tables)} bảng")
