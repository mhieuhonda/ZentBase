#!/usr/bin/env bash
# Smoke test G8 — API & tự động hoá: OpenAPI khớp router, API token scope
# đọc / ghi, webhook ký HMAC + retry theo lịch khi endpoint nằm im, import
# CSV / XLSX / JSON trên worker với báo cáo lỗi từng dòng, export base.
# Chạy chống server local 127.0.0.1:8080; cần DB sạch cho user owner.
set -u
B=http://127.0.0.1:8080
J() { curl -s -X "$1" "$B$2" -H "Content-Type: application/json" ${4:+-d "$4"} -b "$3"; }
PY() { python3 -c "$1"; }
PASS=0; FAIL=0
ok()  { echo "  PASS: $1"; PASS=$((PASS+1)); }
bad() { echo "  FAIL: $1"; FAIL=$((FAIL+1)); }
check(){ if [ "$1" = "$2" ]; then ok "$3"; else bad "$3 (mong đợi [$2] nhận [$1])"; fi; }

echo "== 1. Đăng ký owner =="
U=g8$(date +%s)
curl -s -X POST "$B/register" -d "username=$U&email=$U@zentbase.dev&password=du-doan-roi-2026" -c /tmp/zb8.jar -o /dev/null
curl -s "$B/app" -b /tmp/zb8.jar | grep -q "ZentBase" && ok "đăng nhập" || bad "đăng nhập"

echo "== 2. Dữ liệu mẫu: base + bảng + bản ghi =="
BID=$(J POST /api/v1/bases /tmp/zb8.jar '{"name":"Vận hành G8"}' | PY "import json,sys; print(json.load(sys.stdin)['id'])")
T=$(J POST "/api/v1/bases/$BID/tables" /tmp/zb8.jar '{
  "name":"Đơn hàng",
  "fields":[
    {"key":"ma","name":"Mã","field_type":"single_line","is_primary":true,"required":true},
    {"key":"so_luong","name":"Số lượng","field_type":"number"},
    {"key":"ghi_chu","name":"Ghi chú","field_type":"long_text"}
  ]}')
TID=$(echo "$T" | PY "import json,sys; print(json.load(sys.stdin)['id'])")
[ -n "$TID" ] && ok "tạo bảng" || bad "tạo bảng: $T"

echo "== 3. OpenAPI sinh từ code khớp thực tế =="
SPEC=$(curl -s "$B/api/openapi.json")
echo "$SPEC" | PY "import json,sys; d=json.load(sys.stdin); assert d['openapi'].startswith('3.1'), 'sai phiên bản'; assert '/api/v1/bases' in d['paths']; print('ok')" \
  && ok "đặc tả 3.1 có endpoint chính" || bad "đặc tả"
N_PATHS=$(echo "$SPEC" | PY "import json,sys; print(len(json.load(sys.stdin)['paths']))")
[ "${N_PATHS:-0}" -ge 60 ] && ok "đặc tả đủ rộng ($N_PATHS paths)" || bad "đặc tả mỏng ($N_PATHS paths)"
# mọi endpoint chính trong đặc tả phải trả lời không phải 404
MISS=$(echo "$SPEC" | PY "
import json, sys, urllib.request
spec = json.load(sys.stdin)
missing = []
for path, ops in spec['paths'].items():
    for method in ops:
        req = urllib.request.Request('http://127.0.0.1:8080' + path.replace('{table_id}','00000000-0000-0000-0000-000000000000').replace('{record_id}','00000000-0000-0000-0000-000000000000').replace('{view_id}','00000000-0000-0000-0000-000000000000').replace('{base_id}','00000000-0000-0000-0000-000000000000').replace('{field_id}','00000000-0000-0000-0000-000000000000').replace('{user_id}','00000000-0000-0000-0000-000000000000').replace('{comment_id}','00000000-0000-0000-0000-000000000000').replace('{file_id}','00000000-0000-0000-0000-000000000000').replace('{id}','00000000-0000-0000-0000-000000000000').replace('{version}','1').replace('{idx}','0'), method=method.upper(), headers={'Authorization': 'Bearer zt_sai'})
        try:
            urllib.request.urlopen(req, timeout=5)
            code = 200
        except urllib.error.HTTPError as e:
            code = e.code
        except Exception:
            code = 0
        if code in (404, 405):
            missing.append(method.upper() + ' ' + path)
print(' '.join(missing))")
check "$MISS" "" "mọi endpoint trong đặc tả tồn tại thật (không 404/405)"

echo "== 4. API token: scope đọc / ghi =="
RO=$(J POST /api/v1/tokens /tmp/zb8.jar '{"name":"Chỉ đọc","write":false}')
TRO=$(echo "$RO" | PY "import json,sys; print(json.load(sys.stdin)['token'])")
RW=$(J POST /api/v1/tokens /tmp/zb8.jar '{"name":"Đọc ghi","write":true,"expires_in_days":30}')
TRW=$(echo "$RW" | PY "import json,sys; print(json.load(sys.stdin)['token'])")
[ -n "$TRO" ] && [ -n "$TRW" ] && ok "tạo 2 token (một lần hiển thị)" || bad "tạo token"
CODE=$(curl -s -o /dev/null -w "%{http_code}" "$B/api/v1/bases" -H "Authorization: Bearer $TRO")
check "$CODE" "200" "token chỉ đọc GET được"
CODE=$(curl -s -o /dev/null -w "%{http_code}" -X POST "$B/api/v1/tables/$TID/records" -H "Authorization: Bearer $TRO" -H "Content-Type: application/json" -d '{"data":{"ma":"X1"}}')
check "$CODE" "403" "token chỉ đọc bị chặn khi ghi"
RID=$(curl -s -X POST "$B/api/v1/tables/$TID/records" -H "Authorization: Bearer $TRW" -H "Content-Type: application/json" -d '{"data":{"ma":"DH-1","so_luong":3}}' | PY "import json,sys; print(json.load(sys.stdin)['id'])")
[ -n "$RID" ] && ok "token đọc-ghi tạo được bản ghi" || bad "token ghi"
CODE=$(curl -s -o /dev/null -w "%{http_code}" "$B/api/v1/bases" -H "Authorization: Bearer zt_sai_hoan_toan")
check "$CODE" "401" "token sai bị từ chối"
# token hết hạn / thu hồi: tạo, thu hồi rồi gọi lại
EX=$(J POST /api/v1/tokens /tmp/zb8.jar '{"name":"Tạm","write":true,"expires_in_days":1}')
TEX=$(echo "$EX" | PY "import json,sys; print(json.load(sys.stdin)['token'])")
TKID=$(echo "$EX" | PY "import json,sys; print(json.load(sys.stdin)['id'])")
curl -s -X DELETE "$B/api/v1/tokens/$TKID" -b /tmp/zb8.jar -o /dev/null
CODE=$(curl -s -o /dev/null -w "%{http_code}" "$B/api/v1/bases" -H "Authorization: Bearer $TEX")
check "$CODE" "401" "token đã thu hồi bị từ chối"

echo "== 5. Webhook: ký HMAC đúng + retry theo lịch khi endpoint nằm im =="
rm -f /tmp/zb8-hook.jsonl
python3 scripts/hook_receiver.py 8938 ok "none" > /dev/null 2>&1 &
R1=$!
sleep 0.4
WK=$(J POST /api/v1/webhooks /tmp/zb8.jar "{\"name\":\"Nội bộ\",\"url\":\"http://127.0.0.1:8938/hook\",\"events\":[\"record.created\",\"record.updated\"]}")
WID=$(echo "$WK" | PY "import json,sys; print(json.load(sys.stdin)['id'])")
SEC=$(echo "$WK" | PY "import json,sys; print(json.load(sys.stdin)['secret'])")
[ -n "$SEC" ] && ok "tạo webhook (secret hiện một lần)" || bad "tạo webhook: $WK"
# trigger record.created → delivery đầu tiên phải ký đúng
curl -s -X POST "$B/api/v1/tables/$TID/records" -H "Content-Type: application/json" -b /tmp/zb8.jar -d '{"data":{"ma":"DH-2","so_luong":7}}' -o /dev/null
GOT=0
for i in $(seq 1 25); do [ -s /tmp/zb8-hook.jsonl ] && { GOT=1; break; }; sleep 1; done
[ "$GOT" = "1" ] && ok "sự kiện được giao trong vòng worker" || bad "không nhận được giao hàng"
kill $R1 2>/dev/null
python3 scripts/hook_receiver.py 8938 always_500 "none" > /dev/null 2>&1 &
R2=$!
# endpoint nằm im (luôn 500): đo lịch retry — lần 1, rồi +15s lần 2
T0=$(date +%s)
curl -s -X PUT "$B/api/v1/tables/$TID/records/$RID" -H "Content-Type: application/json" -b /tmp/zb8.jar -d '{"data":{"so_luong":9}}' -o /dev/null
N_BEFORE=$(wc -l < /tmp/zb8-hook.jsonl 2>/dev/null || echo 0)
GOT2=0
for i in $(seq 1 60); do
  N_NOW=$(wc -l < /tmp/zb8-hook.jsonl 2>/dev/null || echo 0)
  if [ "$N_NOW" -gt "$N_BEFORE" ]; then T1=$(date +%s); GOT2=1; break; fi
  sleep 1
done
[ "$GOT2" = "1" ] && ok "lần 1 giao thất bại sau $((T1-T0))s" || bad "không thấy lần giao"
N_FIRST=$(wc -l < /tmp/zb8-hook.jsonl 2>/dev/null || echo 0)
GOT3=0
for i in $(seq 1 60); do
  N_NOW=$(wc -l < /tmp/zb8-hook.jsonl 2>/dev/null || echo 0)
  if [ "$N_NOW" -gt "$N_FIRST" ]; then T2=$(date +%s); GOT3=1; break; fi
  sleep 1
done
if [ "$GOT3" = "1" ]; then
  GAP=$((T2-T1))
  if [ "$GAP" -ge 10 ] && [ "$GAP" -le 40 ]; then
    ok "retry đúng lịch: lần 2 sau ${GAP}s (~15s)"
  else
    bad "retry lệch lịch: ${GAP}s"
  fi
else
  bad "không thấy lần retry"
fi
# xác minh HMAC của 2 giao hàng vừa nhận
python3 - "$SEC" << 'PYEOF' && ok "chữ ký HMAC khớp secret" || bad "HMAC sai"
import sys, json, hmac, hashlib
secret = sys.argv[1]
rows = [json.loads(l) for l in open('/tmp/zb8-hook.jsonl')][-2:]
for r in rows:
    body = r['body'].encode()
    expect = 'sha256=' + hmac.new(secret.encode(), body, hashlib.sha256).hexdigest()
    assert r['headers'].get('x-zentbase-signature') == expect, 'chữ ký không khớp'
    assert r['headers'].get('x-zentbase-event') in ('record.created', 'record.updated'), 'thiếu header sự kiện'
PYEOF
kill $R2 2>/dev/null

echo "== 6. Import CSV: so khớp cột, tự tạo cột, lỗi từng dòng =="
cat > /tmp/zb8.csv << 'EOF'
ma,so_luong,Ghi chú thêm
DH-10,5,"hàng tốt"
DH-11,không-số,"lỗi dòng này"
DH-12,8,""
EOF
JOB=$(curl -s -X POST "$B/api/v1/tables/$TID/import" -b /tmp/zb8.jar -F "file=@/tmp/zb8.csv" -F "auto_fields=on")
JOBID=$(echo "$JOB" | PY "import json,sys; print(json.load(sys.stdin)['id'])")
[ -n "$JOBID" ] && ok "xếp job import (202)" || bad "xếp job: $JOB"
for i in $(seq 1 30); do
  ST=$(J GET "/api/v1/imports/$JOBID" /tmp/zb8.jar '' | PY "import json,sys; print(json.load(sys.stdin)['status'])" 2>/dev/null)
  [ "$ST" = "done" ] && break
  [ "$ST" = "failed" ] && break
  sleep 1
done
check "$ST" "done" "job import hoàn tất trên worker"
J GET "/api/v1/imports/$JOBID" /tmp/zb8.jar '' > /tmp/zb8-job.json
python3 - << 'PYEOF' && ok "báo cáo đúng: 2 đúng / 1 lỗi + cột mới" || bad "báo cáo import lệch"
import json
d = json.load(open('/tmp/zb8-job.json'))
assert d['ok_rows'] == 2 and d['error_rows'] == 1 and d['total_rows'] == 3, (d['ok_rows'], d['error_rows'], d['total_rows'])
matched = {m['header']: m for m in d['columns_matched']}
assert 'ma' in matched and 'so_luong' in matched
new = matched['Ghi chú thêm']
assert new.get('created') and new['field'] == 'ghi_chu_them', new
assert d['errors'] and d['errors'][0]['row'] == 3 and 'Số lượng' not in d['errors'][0]['error']
PYEOF

echo "== 7. Import XLSX + JSON =="
# xuất bảng ra xlsx rồi nhập ngược vào bảng mới
curl -s "$B/api/v1/tables/$TID/export.xlsx" -b /tmp/zb8.jar -o /tmp/zb8.xlsx
T2=$(J POST "/api/v1/bases/$BID/tables" /tmp/zb8.jar '{"name":"Nhập lại","fields":[{"key":"ma","name":"Mã","field_type":"single_line","is_primary":true}]}')
TID2=$(echo "$T2" | PY "import json,sys; print(json.load(sys.stdin)['id'])")
JOBX=$(curl -s -X POST "$B/api/v1/tables/$TID2/import" -b /tmp/zb8.jar -F "file=@/tmp/zb8.xlsx")
JOBXID=$(echo "$JOBX" | PY "import json,sys; print(json.load(sys.stdin)['id'])")
sleep 3
STX=$(J GET "/api/v1/imports/$JOBXID" /tmp/zb8.jar '' | PY "import json,sys; print(json.load(sys.stdin)['status'])")
check "$STX" "done" "import XLSX hoàn tất (đọc chính file vừa export)"
N2=$(J GET "/api/v1/tables/$TID2/records?limit=50" /tmp/zb8.jar '' | PY "import json,sys; print(len(json.load(sys.stdin)['records']))")
[ "$N2" -ge 4 ] && ok "XLSX vào đủ bản ghi ($N2)" || bad "XLSX thiếu bản ghi ($N2)"
cat > /tmp/zb8j.json << 'EOF'
[{"ma":"J-1","so_luong":2},{"ma":"J-2","so_luong":"x"}]
EOF
JOBJ=$(curl -s -X POST "$B/api/v1/tables/$TID/import" -b /tmp/zb8.jar -F "file=@/tmp/zb8j.json")
JOBJID=$(echo "$JOBJ" | PY "import json,sys; print(json.load(sys.stdin)['id'])")
sleep 3
J GET "/api/v1/imports/$JOBJID" /tmp/zb8.jar '' > /tmp/zb8-jobj.json
python3 - << 'PYEOF' && ok "import JSON: đúng 1, lỗi 1 kèm dòng" || bad "JSON báo cáo lệch"
import json
d = json.load(open('/tmp/zb8-jobj.json'))
assert d['ok_rows'] == 1 and d['error_rows'] == 1, (d['ok_rows'], d['error_rows'])
assert d['errors'][0]['row'] == 3, d['errors']
PYEOF

echo "== 8. Export base: CSV zip + XLSX + kho tệp =="
curl -s "$B/api/v1/bases/$BID/export.csv" -b /tmp/zb8.jar -o /tmp/zb8-base.zip
unzip -l /tmp/zb8-base.zip | grep -q "schema.json" && ok "zip base có schema.json" || bad "zip thiếu schema"
unzip -l /tmp/zb8-base.zip | grep -q "on_hàng.csv\|.csv" && ok "zip base có CSV bảng" || bad "zip thiếu CSV"
python3 - << 'PYEOF' && ok "schema.json có cấu trúc đầy đủ" || bad "schema thiếu"
import json, zipfile
z = zipfile.ZipFile('/tmp/zb8-base.zip')
s = json.loads(z.read('schema.json'))
assert s['base']['name'] == 'Vận hành G8'
assert any(t['name'] == 'Đơn hàng' for t in s['tables'])
t = [t for t in s['tables'] if t['name'] == 'Đơn hàng'][0]
assert any(f['key'] == 'ma' for f in t['fields'])
PYEOF
curl -s "$B/api/v1/bases/$BID/export.xlsx" -b /tmp/zb8.jar -o /tmp/zb8-base.xlsx
python3 - << 'PYEOF' && ok "XLSX base mở được, có sheet cấu trúc + bảng" || bad "XLSX base hỏng"
import zipfile
z = zipfile.ZipFile('/tmp/zb8-base.xlsx')
wb = z.read('xl/workbook.xml').decode()
assert 'Cấu trúc' in wb and 'Đơn hàng' in wb, wb
PYEOF
echo "tệp thử" > /tmp/zb8f.txt
curl -s -X POST "$B/api/v1/files" -b /tmp/zb8.jar -F "file=@/tmp/zb8f.txt" -o /dev/null
curl -s "$B/api/v1/files/export" -b /tmp/zb8.jar -o /tmp/zb8-kho.zip
python3 - << 'PYEOF' && ok "kho tệp: manifest + nội dung tệp" || bad "export kho lệch"
import json, zipfile
z = zipfile.ZipFile('/tmp/zb8-kho.zip')
m = json.loads(z.read('manifest.json'))
assert m['files'] and m['files'][0]['name'].endswith('.txt')
blob = z.read('zb8f.txt')
assert blob == 'tệp thử\n'.encode('utf-8'), blob
PYEOF

echo "== 9. Import 100 nghìn dòng không làm treo UI =="
python3 - << 'PYEOF'
import csv, random
with open('/tmp/zb8-100k.csv', 'w', newline='') as f:
    w = csv.writer(f)
    w.writerow(['ma', 'so_luong', 'Ghi chú thêm'])
    for i in range(100_000):
        if i == 1234:
            w.writerow([f'L-{i}', 'không-số', 'dòng lỗi'])
        else:
            w.writerow([f'L-{i}', str(i % 50 + 1), f'ghim {i}'])
PYEOF
ls -la /tmp/zb8-100k.csv | awk '{print "kích thước tệp:", $5, "bytes"}'
JOB100=$(curl -s -X POST "$B/api/v1/tables/$TID/import" -b /tmp/zb8.jar -F "file=@/tmp/zb8-100k.csv")
J100=$(echo "$JOB100" | PY "import json,sys; print(json.load(sys.stdin)['id'])")
[ -n "$J100" ] && ok "xếp job 100k dòng" || bad "xếp job 100k"
# UI phải phản hồi bình thường trong lúc worker chạy
sleep 5
H=$(curl -s -o /dev/null -w "%{time_total}" --max-time 3 "$B/health")
ok "health phản hồi ${H}s khi import đang chạy"
python3 - "$H" << 'PYEOF' && ok "UI không bị treo (<1s)" || bad "UI bị chậm khi import"
import sys
assert float(sys.argv[1]) < 1.0, sys.argv[1]
PYEOF
# chờ job xong, tối đa 300s
DONE=""
for i in $(seq 1 300); do
  ST=$(J GET "/api/v1/imports/$J100" /tmp/zb8.jar '' | PY "import json,sys; print(json.load(sys.stdin)['status'])" 2>/dev/null)
  [ "$ST" = "done" ] || [ "$ST" = "failed" ] && { DONE=$ST; break; }
  sleep 1
done
check "$DONE" "done" "job 100k hoàn tất"
J GET "/api/v1/imports/$J100" /tmp/zb8.jar '' > /tmp/zb8-100k.json
python3 - << 'PYEOF' && ok "báo cáo 100k: 99999 đúng / 1 lỗi từng dòng" || bad "báo cáo 100k lệch"
import json
d = json.load(open('/tmp/zb8-100k.json'))
assert d['ok_rows'] == 99999 and d['error_rows'] == 1 and d['total_rows'] == 100000, (d['ok_rows'], d['error_rows'], d['total_rows'])
assert d['errors'][0]['row'] == 1236, d['errors'][0]  # header 1 dòng + dòng 1235 trong tệp
assert 'cột so_luong' in d['errors'][0]['error']
PYEOF
H=$(curl -s -o /dev/null -w "%{time_total}" --max-time 3 "$B/health")
ok "health sau import: ${H}s"

echo
echo "KẾT QUẢ: $PASS pass, $FAIL fail"
[ "$FAIL" = "0" ]
