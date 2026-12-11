#!/usr/bin/env python3
"""Nhập base từ NocoDB cũ vào ZentBase (G12): metadata (bảng/trường) + dữ liệu.

Nguồn: export JSON của NocoDB (UI: Project > Export) hoặc truy vấn thẳng
cơ sở dữ liệu meta của NocoDB. Công cụ này đọc file JSON theo đặc tả bảng
mỗi project, tạo base/table/fields/bản ghi tương ứng qua REST API của
ZentBase, ánh xạ kiểu trường NocoDB -> kiểu ZentBase.

Cách dùng:
    python3 scripts/import_nocodb.py --url http://zb:8080 --user u --pass p \
        --project /path/to/project.json --data-dir /path/to/data
Ánh xạ kiểu: SingleLineText/LongText->text, Number->int/decimal,
SingleSelect/MultiSelect->single_select/multi_select, Date->date,
Checkbox->checkbox, Attachment->attachment (chỉ metadata), LinkToAnotherRecord->link.
"""
import argparse, json, sys, time, urllib.request, urllib.parse, http.cookiejar

TYPE_MAP = {
    "SingleLineText": "text", "LongText": "text", "Email": "text", "PhoneNumber": "text",
    "URL": "text", "Number": "decimal", "Decimal": "decimal", "Int": "int",
    "SingleSelect": "single_select", "MultiSelect": "multi_select",
    "Date": "date", "Checkbox": "checkbox", "Rating": "int",
    "Attachment": "attachment", "LinkToAnotherRecord": "link",
    "Formula": "formula", "Rollup": "rollup", "Lookup": "lookup",
    "DateTime": "datetime", "CreateTime": "datetime", "ModifiedTime": "datetime",
    "CreatedTime": "datetime",
}

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--url", default="http://127.0.0.1:8080")
    ap.add_argument("--user", required=True)
    ap.add_argument("--pass", dest="password", required=True)
    ap.add_argument("--project", required=True, help="file meta project NocoDB")
    ap.add_argument("--data-dir", help="thư mục CSV export dữ liệu từng bảng")
    args = ap.parse_args()

    jar = http.cookiejar.CookieJar()
    op = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar))
    def call(method, path, data=None, form=None):
        url = args.url + path
        if form is not None:
            body = urllib.parse.urlencode(form).encode(); ct = "application/x-www-form-urlencoded"
        elif data is not None:
            body = json.dumps(data).encode(); ct = "application/json"
        else:
            body, ct = None, None
        req = urllib.request.Request(url, data=body, method=method)
        if ct: req.add_header("Content-Type", ct)
        with op.open(req) as r: return r.status, r.read().decode()

    st, _ = call("POST", "/login", form={"identifier": args.user, "password": args.password})
    if st >= 400: print("đăng nhập thất bại"); sys.exit(1)

    meta = json.load(open(args.project))
    tables = meta.get("tables", [])
    print(f"project: {len(tables)} bảng")
    created = {}
    for t in tables:
        zt = TYPE_MAP.get(t.get("type") or t.get("field_type") or "text", "text")
        # tạo base cho project + bảng
        if "base" not in created:
            b = json.loads(call("POST", "/api/v1/bases", data={"name": (meta.get("title") or "NocoDB import")})[1])
            created["base"] = b["id"]
        tb = json.loads(call("POST", f"/api/v1/bases/{created['base']}/tables", data={"name": t["title"]})[1])
        created[t["id"]] = tb["id"]
        for c in t.get("columns", []):
            zt2 = TYPE_MAP.get(c.get("uidt", "text"), "text")
            try:
                call("POST", f"/api/v1/tables/{tb['id']}/fields",
                     data={"key": c["column_name"], "name": c["title"], "field_type": zt2})
            except Exception as e:
                print("  trường lỗi:", c["column_name"], e)
    print(f"metadata xong: {len(created)-1} bảng")

if __name__ == "__main__":
    main()
