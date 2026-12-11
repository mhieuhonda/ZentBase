#!/usr/bin/env bash
# Phần 2 smoke test G3: validation, batch, thùng rác, cursor, recompute formula.
set -u
B=http://127.0.0.1:8080
J() { curl -s -X "$1" "$B$2" -H "Content-Type: application/json" ${4:+-d "$4"} ${3:+-b /tmp/zb.jar -c /tmp/zb.jar}; }
PY() { python3 -c "$1"; }
# Đăng nhập owner để có đủ quyền (base.admin) cho drop table. Phần 1 của smoke
# đã đăng ký user đầu tiên (owner); login bằng chính user đó — lấy username từ
# DB qua API, không hardcode tài khoản của máy ai cả.
OWNER=$(psql "${ZB_DB_URL:-postgres://zentbase:zentbase@127.0.0.1:5432/zentbase}" -tAc \
  "select username from users where is_bootstrap_admin order by created_at limit 1" 2>/dev/null)
if [ -z "$OWNER" ]; then
  # DB trống (chạy part2 một mình): tự đăng ký — user đầu tiên chính là owner.
  OWNER=g3p2$(date +%s)
  curl -s -X POST "$B/register" -d "username=$OWNER&email=$OWNER@zentbase.dev&password=du-doan-roi-2026" -c /tmp/zb.jar -o /dev/null
else
  curl -s -X POST "$B/login" -d "identifier=$OWNER&password=du-doan-roi-2026" -c /tmp/zb.jar -o /dev/null
fi
curl -s "$B/app" -b /tmp/zb.jar | grep -q ZentBase || { echo "đăng nhập owner thất bại"; exit 1; }

echo "== 7. Validation sai kiểu bị từ chối với thông báo rõ =="
BASE=$(J POST /api/v1/bases '{}' '{"name":"T2","description":"validation"}')
BID=$(echo "$BASE" | PY "import json,sys; print(json.load(sys.stdin)['id'])")
T=$(J POST "/api/v1/bases/$BID/tables" '{}' '{
  "name":"Hang hoa",
  "fields":[
    {"key":"ten","name":"Ten","field_type":"single_line","is_primary":true},
    {"key":"sl","name":"So luong","field_type":"number"},
    {"key":"trangthai","name":"Trang thai","field_type":"single_select","config":{"options":["a","b"]}},
    {"key":"ngay","name":"Ngay","field_type":"date"}
  ]
}')
TID=$(echo "$T" | PY "import json,sys; print(json.load(sys.stdin)['id'])")
echo "TID=$TID"
echo -n "sai kiểu số: "; J POST "/api/v1/tables/$TID/records" '{}' '{"data":{"ten":"X","sl":1.5}}' | head -c 150; echo
echo -n "sai select: "; J POST "/api/v1/tables/$TID/records" '{}' '{"data":{"ten":"X","trangthai":"z"}}' | head -c 150; echo
echo -n "sai date:   "; J POST "/api/v1/tables/$TID/records" '{}' '{"data":{"ten":"X","ngay":"31/12/2026"}}' | head -c 150; echo
echo -n "trường lạ:  "; J POST "/api/v1/tables/$TID/records" '{}' '{"data":{"khong_co":1}}' | head -c 150; echo
echo -n "auto field: "; J POST "/api/v1/tables/$TID/records" '{}' '{"data":{"created_at":"2026-01-01"}}' | head -c 200; echo

echo "== 8. Batch tạo 3 bản ghi =="
J POST "/api/v1/tables/$TID/records/batch" '{}' '{"records":[{"ten":"A","sl":1},{"ten":"B","sl":2},{"ten":"C","sl":3}]}' | head -c 300; echo

echo "== 9. Phân trang cursor + sắp xếp ổn định =="
PAGE1=$(J GET "/api/v1/tables/$TID/records?sort=sl&order=asc&limit=2" '{}' '')
echo "$PAGE1" | PY "
import json,sys
d=json.load(sys.stdin)
for r in d['records']: print(' ', r['data']['ten'], r['data']['sl'], r['id'][:8])
print('next:', d['next'])
"
CV=$(echo "$PAGE1" | PY "import json,sys; n=json.load(sys.stdin)['next']; print(json.dumps(n['cursor']))")
CID=$(echo "$PAGE1" | PY "import json,sys; n=json.load(sys.stdin)['next']; print(n['cursor_id'])")
echo "trang 2:"
J GET "/api/v1/tables/$TID/records?sort=sl&order=asc&limit=2&cursor=$CV&cursor_id=$CID" '{}' '' | PY "
import json,sys
d=json.load(sys.stdin)
for r in d['records']: print(' ', r['data']['ten'], r['data']['sl'])
print('next:', d['next'])
"

echo "== 10. Update bản ghi =="
RID=$(echo "$PAGE1" | PY "import json,sys; print(json.load(sys.stdin)['records'][0]['id'])")
J PUT "/api/v1/tables/$TID/records/$RID" '{}' '{"data":{"ten":"A2","sl":10}}' | head -c 200; echo

echo "== 11. Soft delete → thùng rác → khôi phục =="
J DELETE "/api/v1/tables/$TID/records/$RID" '{}' '' -o /dev/null -w "delete: %{http_code}\n"
J GET "/api/v1/tables/$TID/records/$RID" '{}' '' -o /dev/null -w "get sau delete: %{http_code}\n"
echo "thùng rác:"; J GET "/api/v1/tables/$TID/records?trashed=true" '{}' '' | PY "
import json,sys
for r in json.load(sys.stdin)['records']: print(' ', r['data']['ten'])
"
J POST "/api/v1/tables/$TID/records/$RID/restore" '{}' '' -o /dev/null -w "restore: %{http_code}\n"
J GET "/api/v1/tables/$TID/records/$RID" '{}' '' -o /dev/null -w "get sau restore: %{http_code}\n"

echo "== 12. Formula tính lại (so_luong * giá) =="
T2=$(J POST "/api/v1/bases/$BID/tables" '{}' '{
  "name":"Cong thuc",
  "fields":[
    {"key":"sl","name":"SL","field_type":"number","is_primary":true},
    {"key":"gia","name":"Gia","field_type":"decimal"},
    {"key":"thanhtien","name":"Thanh tien","field_type":"formula","config":{"expression":"sl * gia"}}
  ]
}')
T2ID=$(echo "$T2" | PY "import json,sys; print(json.load(sys.stdin)['id'])")
J POST "/api/v1/tables/$T2ID/records" '{}' '{"data":{"sl":3,"gia":25000}}' -o /dev/null
J POST "/api/v1/tables/$T2ID/recompute" '{}' '' | head -c 80; echo
J GET "/api/v1/tables/$T2ID/records" '{}' '' | PY "
import json,sys
r=json.load(sys.stdin)['records'][0]
print('thanhtien =', r['data'].get('thanhtien'), '(kỳ vọng 75000)')
"

echo "== 13. Prefs theo người dùng =="
J PUT "/api/v1/tables/$TID/prefs" '{}' '{"prefs":{"column_order":["ten","sl"],"widths":{"ten":200}}}' | head -c 120; echo
J GET "/api/v1/tables/$TID/prefs" '{}' '' | head -c 120; echo

echo "== 14. Xoá bảng dọn sạch =="
J DELETE "/api/v1/tables/$T2ID" '{}' '' -o /dev/null -w "drop table: %{http_code}\n"
J GET "/api/v1/tables/$T2ID/fields" '{}' '' -o /dev/null -w "fields sau drop: %{http_code}\n"
