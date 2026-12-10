#!/usr/bin/env bash
# Smoke test G3 API — chạy chống server local trên 127.0.0.1:8080.
set -u
B=http://127.0.0.1:8080
# POST form-encoded (đăng ký) không có cookie; API JSON có cookie phiên.
J() { curl -s -X "$1" "$B$2" -H "Content-Type: application/json" ${4:+-d "$4"} ${3:+-b /tmp/zb.jar -c /tmp/zb.jar}; }
F() { curl -s -X POST "$B$2" -d "$3" -c /tmp/zb.jar; }

echo "== 1. Đăng ký / đăng nhập (phiên smoke) =="
U=smoke$(date +%s)
F POST /register "username=$U&email=$U@zentbase.dev&password=du-doan-roi-2026" -o /dev/null
curl -s "$B/app" -b /tmp/zb.jar | grep -o "Chào mừng[^<]*" | head -1

echo "== 2. Tạo base =="
BASE=$(J POST /api/v1/bases '{}' '{"name":"Kho hàng","description":"Kiểm thử G3"}')
echo "$BASE"
BASE_ID=$(echo "$BASE" | python3 -c "import json,sys; print(json.load(sys.stdin)['id'])")

echo "== 3. Tạo bảng với 22 kiểu trường (5 kiểu tự sinh được hệ thống thêm sẵn ở mọi bảng) =="
# is_primary yêu cầu duy nhất: dùng single_line ten_sp làm nhãn.
TABLE=$(J POST "/api/v1/bases/$BASE_ID/tables" '{}' '{
  "name": "Sản phẩm",
  "fields": [
    {"key":"ten_sp","name":"Tên sản phẩm","field_type":"single_line","is_primary":true,"required":true},
    {"key":"mo_ta","name":"Mô tả","field_type":"long_text"},
    {"key":"so_luong","name":"Số lượng","field_type":"number","config":{"min":0,"max":100000}},
    {"key":"gia_von","name":"Giá vốn","field_type":"decimal"},
    {"key":"gia_ban","name":"Giá bán","field_type":"currency"},
    {"key":"giam_gia","name":"Giảm giá %","field_type":"percent"},
    {"key":"han_dung","name":"Hạn dùng","field_type":"date"},
    {"key":"nhap_kho","name":"Nhập kho lúc","field_type":"datetime"},
    {"key":"thoi_gian_bh","name":"Bảo hành (giờ)","field_type":"duration"},
    {"key":"con_hang","name":"Còn hàng","field_type":"checkbox"},
    {"key":"trang_thai","name":"Trạng thái","field_type":"single_select","config":{"options":["moi","dang_ban","ngung"]}},
    {"key":"nhan","name":"Nhãn","field_type":"multi_select","config":{"options":["giamgia","noibat","moi"]}},
    {"key":"nguoi_phu_trach","name":"Người phụ trách","field_type":"user"},
    {"key":"tep_dinh_kem","name":"Tệp đính kèm","field_type":"attachment"},
    {"key":"lien_ket","name":"Liên kết","field_type":"link_to_record","config":{"target_table_id":"00000000-0000-0000-0000-000000000000"}},
    {"key":"gia_tri","name":"Giá trị","field_type":"formula","config":{"expression":"so_luong * gia_ban"}},
    {"key":"xem_gia","name":"Xem giá","field_type":"lookup","config":{"link_field_id":"00000000-0000-0000-0000-000000000000","target_field_id":"00000000-0000-0000-0000-000000000000"}},
    {"key":"tong_sl","name":"Tổng SL","field_type":"rollup","config":{"link_field_id":"00000000-0000-0000-0000-000000000000","target_field_id":"00000000-0000-0000-0000-000000000000","aggregate":"sum"}}
  ]
}')
echo "$TABLE" | head -c 300; echo
TABLE_ID=$(echo "$TABLE" | python3 -c "import json,sys; print(json.load(sys.stdin).get('id',''))" 2>/dev/null)
echo "TABLE_ID=$TABLE_ID"

echo "== 4. Danh sách trường (18 người định nghĩa + 5 hệ thống = 23 kiểu trường) =="
J GET "/api/v1/tables/$TABLE_ID/fields" '{}' '' | python3 -c "
import json,sys
d=json.load(sys.stdin)
fs=d['fields']
print('Số trường:', len(fs))
from collections import Counter
print('Theo kiểu:', dict(Counter(f['type'] for f in fs)))
"

echo "== 5. Tạo bản ghi (chỉ trường người dùng, không gửi auto/computed) =="
R=$(J POST "/api/v1/tables/$TABLE_ID/records" '{}' '{"data":{
  "ten_sp":"Gạo ST25 túi 5kg",
  "mo_ta":"Gạo thơm nguyên bao",
  "so_luong":120,
  "gia_von":95000.5,
  "gia_ban":120000.75,
  "giam_gia":5.5,
  "han_dung":"2027-06-30",
  "nhap_kho":"2026-12-10T09:00:00Z",
  "thoi_gian_bh":24,
  "con_hang":true,
  "trang_thai":"dang_ban",
  "nhan":["noibat","giamgia"],
  "tep_dinh_kem":[],
  "lien_ket":[]
}}')
echo "$R" | python3 -m json.tool | head -30
REC_ID=$(echo "$R" | python3 -c "import json,sys; print(json.load(sys.stdin).get('id',''))")

echo "== 6. Kiểm tra trường tự sinh sau ghi =="
J GET "/api/v1/tables/$TABLE_ID/records/$REC_ID" '{}' '' | python3 -c "
import json,sys
d=json.load(sys.stdin)['data']
for k in ['so_tt','tao_luc','sua_luc','nguoi_tao','nguoi_sua','so_luong','nhan','gia_tri']:
    print(f'{k}:', d.get(k))
"
