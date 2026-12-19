#!/usr/bin/env python3
"""Nhập tệp từ Nextcloud cũ (G12): duyệt cây data cũ, upload qua REST API
ZentBase giữ đúng đường dẫn thư mục; tệp lớn hơn --max-mb bỏ qua (dùng API
chia khối). Dùng: python3 scripts/import_nextcloud.py URL user pass /data --max-mb 512"""
import argparse, http.cookiejar, json, re, sys, urllib.parse, urllib.request
import os
ap = argparse.ArgumentParser()
ap.add_argument("url"); ap.add_argument("user"); ap.add_argument("password", nargs="?", default=None)
# Mật khẩu ưu tiên từ env để không hiện trong `ps`: ZB_IMPORT_PASSWORD=... python3 ...
ap.add_argument("src", help="thư mục data Nextcloud gốc (chứa <user>/files)")
ap.add_argument("--max-mb", type=int, default=512)
A = ap.parse_args()
jar = http.cookiejar.CookieJar()
op = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar))
TOKEN = None
def call(method, path, data=None, form=None, file=None, fields=None):
    """`fields` = dict các giá trị text multipart kèm file (V2-61: folder_id)."""
    req = urllib.request.Request(A.url + path, method=method)
    if file is not None:
        bnd = "----zb" + "x"*20; fn, fh = file; parts=[]
        for k, v in {**(fields or {}), **(form or {})}.items():
            parts.append(f"--{bnd}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n".encode())
        parts.append(f"--{bnd}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{fn}\"\r\n".encode())
        parts.append(b"Content-Type: application/octet-stream\r\n\r\n" + fh + b"\r\n")
        parts.append(f"--{bnd}--\r\n".encode())
        req.data = b"".join(parts)
        req.add_header("Content-Type", f"multipart/form-data; boundary={bnd}")
    elif form is not None:
        req.data = urllib.parse.urlencode(form).encode(); req.add_header("Content-Type", "application/x-www-form-urlencoded")
    elif data is not None:
        req.data = json.dumps(data).encode(); req.add_header("Content-Type", "application/json")
    if TOKEN: req.add_header("Authorization", "Bearer " + TOKEN)
    try:
        with op.open(req) as r: return r.status, r.read().decode()
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode()
def must(*a, **k):
    st, b = call(*a, **k)
    if st >= 400: print("FAIL", a, b[:300]); sys.exit(1)
    return b
A.password = A.password or os.environ.get("ZB_IMPORT_PASSWORD") or ""
if not A.password: print("thiếu mật khẩu: truyền qua ZB_IMPORT_PASSWORD (khuyên dùng) hoặc argv"); sys.exit(1)
must("POST", "/login", form={"identifier": A.user, "password": A.password})
b = must("GET", "/app/account")
c = re.search(r'name="zb_csrf" value="([0-9a-f]+)"', b); assert c
b = must("POST", "/app/account/tokens", form={"name": "nc-import", "write": "on", "zb_csrf": c.group(1)})
TOKEN = re.search(r'(zt_[A-Za-z0-9_-]{20,})', b).group(1)
n = skip = 0

# V2-61: dựng lại cây thư mục đúng đường dẫn tương đối (docstring hứa
# "giữ đúng đường dẫn" nhưng thân cũ upload thẳng kho gốc). Map path -> id.
FOLDER_ID = {}

def ensure_folder(rel):
    """Tạo (hoặc lấy) folder theo path tương đối; trả về id cha."""
    if not rel or rel == ".":
        return None
    if rel in FOLDER_ID:
        return FOLDER_ID[rel]
    parent, name = rel.rsplit("/", 1) if "/" in rel else ("", rel)
    parent_id = ensure_folder(parent) if parent else None
    r = must("POST", "/api/v1/folders", data={"name": name, "parent_id": parent_id})
    fid = json.loads(r)["id"]
    FOLDER_ID[rel] = fid
    return fid

for dirpath, dirnames, filenames in os.walk(A.src):
    if "/files/" not in dirpath.replace(os.sep, "/") and not dirpath.endswith("/files"):
        continue
    rel_dir = os.path.relpath(dirpath, A.src).replace(os.sep, "/")
    folder_id = ensure_folder(rel_dir) if rel_dir != "." else None
    for fn in filenames:
        if fn.startswith("."): continue
        full = os.path.join(dirpath, fn); size = os.path.getsize(full)
        if size > A.max_mb * 1048576:
            print(f"  bỏ qua (lớn {size//1048576}MB): {full}"); skip += 1; continue
        with open(full, "rb") as fh:
            try:
                fields = {"folder_id": folder_id} if folder_id else {}
                st, body = call("POST", "/api/v1/files", file=(fn, fh.read()), fields=fields)
                if st >= 400:
                    print("  lỗi upload:", fn, body[:120]); continue
                n += 1
            except SystemExit:
                print("  lỗi upload:", fn)
print(f"upload xong: {n} tệp, bỏ qua {skip}")
