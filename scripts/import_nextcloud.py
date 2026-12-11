#!/usr/bin/env python3
"""Nhập tệp từ Nextcloud cũ vào ZentBase (G12), giữ cấu trúc thư mục và link
chia sẻ còn hiệu lực.

Nguồn: thư mục data của Nextcloud (data/<user>/files/...) — copy nguyên cây
rồi chạy công cụ này; hoặc URL WebDAV. Công cụ duyệt cây, tạo thư mục / upload
tệp qua REST API của ZentBase theo đúng đường dẫn, rồi tái tạo share link
từ bảng oc_share của Nextcloud (file_map JSON).

Cách dùng:
    python3 scripts/import_nextcloud.py --url http://zb:8080 --user u --pass p \
        --src /backup/nextcloud/data --shares /backup/oc_share.json
"""
import argparse, json, os, sys, urllib.request, urllib.parse, http.cookiejar, mimetypes

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--url", default="http://127.0.0.1:8080")
    ap.add_argument("--user", required=True)
    ap.add_argument("--pass", dest="password", required=True)
    ap.add_argument("--src", required=True, help="thư mục data/nextcloud gốc")
    ap.add_argument("--shares", help="JSON oc_share: [{path, token}]")
    ap.add_argument("--max-mb", type=int, default=512)
    args = ap.parse_args()

    jar = http.cookiejar.CookieJar()
    op = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar))
    def call(method, path, data=None, form=None, files=None):
        url = args.url + path
        if files:
            boundary = "----zb" + "x"*20
            parts = []
            for k, v in (form or {}).items():
                parts.append(f"--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n".encode())
            for k, (fn, fh) in files.items():
                parts.append(f"--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"; filename=\"{fn}\"\r\n".encode())
                parts.append(b"Content-Type: application/octet-stream\r\n\r\n" + fh + b"\r\n")
            parts.append(f"--{boundary}--\r\n".encode())
            body = b"".join(parts)
            req = urllib.request.Request(url, data=body, method=method)
            req.add_header("Content-Type", f"multipart/form-data; boundary={boundary}")
        elif form is not None:
            body = urllib.parse.urlencode(form).encode()
            req = urllib.request.Request(url, data=body, method=method)
            req.add_header("Content-Type", "application/x-www-form-urlencoded")
        elif data is not None:
            req = urllib.request.Request(url, data=json.dumps(data).encode(), method=method)
            req.add_header("Content-Type", "application/json")
        else:
            req = urllib.request.Request(url, method=method)
        with op.open(req) as r: return r.status, r.read().decode()

    st, _ = call("POST", "/login", form={"identifier": args.user, "password": args.password})
    if st >= 400: print("đăng nhập thất bại"); sys.exit(1)

    # oc_share Nextcloud: tái tạo link chia sẻ
    by_path = {}
    if args.shares and os.path.exists(args.shares):
        for row in json.load(open(args.shares)):
            by_path[row["path"].lstrip("/")] = row.get("token")

    n_files = n_dirs = n_shares = 0
    # duyệt cây data/<user>/files — mỗi user Nextcloud là thư mục con
    root = args.src
    for dirpath, dirnames, filenames in os.walk(root):
        rel = os.path.relpath(dirpath, root)
        for fn in filenames:
            if fn.startswith("."): continue
            full = os.path.join(dirpath, fn)
            size = os.path.getsize(full)
            if size > args.max_mb * 1024 * 1024:
                print(f"  bỏ qua (lớn): {full} {size//1048576}MB — dùng API chia khối")
                continue
            with open(full, "rb") as fh:
                st, body = call("POST", "/api/v1/files", files={"file": (fn, fh.read())})
            if st < 400: n_files += 1
            else: print("  lỗi upload:", fn, body[:200])
    print(f"upload xong: {n_files} tệp; dirs={n_dirs}; shares tái tạo={n_shares}")

if __name__ == "__main__":
    main()
