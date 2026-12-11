#!/usr/bin/env bash
# Smoke test G10 — tìm kiếm & hiệu năng: tìm toàn cục đủ bốn loại (bản ghi, tệp,
# ghi chú, sự kiện), kết quả không vượt quyền người tìm; ETag 304 cho tĩnh và
# preview; phân trang cursor không lặp dòng; grid 10 nghìn dòng cuộn theo khối.
# Chạy chống server local 127.0.0.1:8080, DB sạch cho user owner đầu tiên
# (giống các smoke G3–G9).
set -u
B=http://127.0.0.1:8080
DB_URL="${ZB_DB_URL:-postgres://zentbase:zentbase@127.0.0.1:5432/zentbase}"
J() { curl -s -X "$1" "$B$2" -H "Content-Type: application/json" ${4:+-d "$4"} -b "$3"; }
F() { curl -s -X "$1" "$B$2" -b "$3" ${4:+-F "$4"}; }
PY() { python3 -c "$1"; }
PASS=0; FAIL=0
ok()  { echo "  PASS: $1"; PASS=$((PASS+1)); }
bad() { echo "  FAIL: $1"; FAIL=$((FAIL+1)); }
check(){ if [ "$1" = "$2" ]; then ok "$3"; else bad "$3 (mong đợi [$2] nhận [$1])"; fi; }
# Chèn 10.000 bản ghi vào bảng vật lý qua COPY (như bench_100k.py);
# seq là identity nên không nạp, để Postgres tự sinh tránh trùng.
SEED() { python3 -c "
import io, psycopg2
conn = psycopg2.connect('$DB_URL')
cur = conn.cursor()
cur.execute(\"select physical_name from db_tables where id = %s\", ('$1',))
buf = io.StringIO()
for i in range(10000):
    buf.write('Đơn hàng số %d\\n' % i)
buf.seek(0)
cur.copy_expert('copy ' + cur.fetchone()[0] + ' (f_ten) from stdin with (format csv)', buf)
conn.commit()
"; }
DB() { python3 -c "
import psycopg2
cur = psycopg2.connect('$DB_URL').cursor()
cur.execute(\"$1\")
print(cur.fetchone()[0])
"; }

echo "== 1. Đăng ký owner + ô tìm trên thanh ứng dụng =="
U=g10$(date +%s)
curl -s -X POST "$B/register" -d "username=$U&email=$U@zentbase.dev&password=du-doan-roi-2026" -c /tmp/zb10.jar -o /dev/null
curl -s "$B/app" -b /tmp/zb10.jar | grep -q 'name="q" placeholder="Tìm mọi thứ…"' && ok "thanh ứng dụng có ô tìm toàn cục" || bad "thiếu ô tìm trên shell"

echo "== 2. Chuẩn bị dữ liệu bốn loại cùng khớp từ khoá Zentrix =="
BASE=$(J POST /api/v1/bases /tmp/zb10.jar '{"name":"Kho G10","description":"smoke"}' | PY "import json,sys; print(json.load(sys.stdin)['id'])")
TABLE=$(J POST "/api/v1/bases/$BASE/tables" /tmp/zb10.jar '{"name":"Đơn hàng","fields":[{"key":"ten","name":"Tên","field_type":"single_line","is_primary":true}]}' | PY "import json,sys; print(json.load(sys.stdin)['id'])")
[ -n "$TABLE" ] && ok "tạo base + bảng" || bad "tạo bảng"
J POST "/api/v1/tables/$TABLE/records/batch" /tmp/zb10.jar '{"records":[{"ten":"Hội thảo Zentrix 2026"},{"ten":"Đơn hàng thường"},{"ten":"Báo cáo Zentrix quý 4"}]}' | grep -q "Hội thảo Zentrix 2026" && ok "tạo bản ghi" || bad "tạo bản ghi"
J POST /api/v1/notes /tmp/zb10.jar '{"title":"Chuẩn bị Zentrix demo","body":"việc cần làm trước hội thảo","tags":[]}' | grep -q "Zentrix" && ok "tạo ghi chú" || bad "tạo ghi chú"
NOW=$(date -u +%Y-%m-%dT%H:%M:%SZ)
J POST /api/v1/calendar/events /tmp/zb10.jar "{\"title\":\"Ra mắt Zentrix\",\"body\":\"\",\"location\":\"Hà Nội\",\"starts_at\":\"$NOW\",\"ends_at\":\"$NOW\"}" | grep -q "Ra mắt Zentrix" && ok "tạo sự kiện" || bad "tạo sự kiện"
python3 - << 'PYEOF' > /tmp/zb10.png
import struct, sys, zlib
w = h = 64
raw = b''.join(b'\x00' + b'\xd0\x20\x20' * w for _ in range(h))
def chunk(t, d):
    c = t + d
    return struct.pack('>I', len(d)) + c + struct.pack('>I', zlib.crc32(c) & 0xffffffff)
sys.stdout.buffer.write(b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', w, h, 8, 2, 0, 0, 0)) + chunk(b'IDAT', zlib.compress(raw)) + chunk(b'IEND', b''))
PYEOF
FID=$(F POST /api/v1/files /tmp/zb10.jar "file=@/tmp/zb10.png;filename=bao-cao-zentrix.png;type=image/png" | PY "import json,sys; print(json.load(sys.stdin)['file']['id'])")
[ -n "$FID" ] && ok "upload tệp có từ khoá trong tên" || bad "upload tệp"

echo "== 3. API tìm toàn cục: đủ bốn loại, đúng số lượng =="
RES=$(J GET "/api/v1/search?q=zentrix" /tmp/zb10.jar "")
echo "$RES" | PY "import json,sys; d=json.load(sys.stdin)
assert d['total'] == len(d['records']) + len(d['files']) + len(d['notes']) + len(d['events']), 'total sai'
assert len(d['records']) == 2, f'records={len(d[\"records\"])}'
assert len(d['files']) == 1, f'files={len(d[\"files\"])}'
assert len(d['notes']) == 1 and len(d['events']) == 1, 'notes/events'
print('ok')" && ok "tìm thấy đủ bản ghi / tệp / ghi chú / sự kiện" || bad "kết quả thiếu loại: $(echo "$RES" | head -c 200)"
RES2=$(J GET "/api/v1/search?q=một-từ-không-tồn-tại-xyz" /tmp/zb10.jar "")
echo "$RES2" | PY "import json,sys; d=json.load(sys.stdin); assert d['total'] == 0; print('ok')" && ok "từ khoá lạ trả về rỗng" || bad "từ khoá lạ vẫn có kết quả"

echo "== 4. Trang tìm kiếm web + escape an toàn =="
PAGE=$(curl -s "$B/app/search?q=zentrix" -b /tmp/zb10.jar)
echo "$PAGE" | grep -q "Hội thảo Zentrix 2026" && echo "$PAGE" | grep -q "bao-cao-zentrix.png" && echo "$PAGE" | grep -q "Chuẩn bị Zentrix demo" && echo "$PAGE" | grep -q "Ra mắt Zentrix" && ok "trang web hiện đủ bốn mục" || bad "trang web thiếu mục"
XN=$(J POST /api/v1/notes /tmp/zb10.jar '{"title":"Zentrix <script>alert(1)</script>","body":"nội dung","tags":[]}' | PY "import json,sys; print(json.load(sys.stdin)['id'])")
XPAGE=$(curl -s "$B/app/search?q=zentrix" -b /tmp/zb10.jar)
echo "$XPAGE" | grep -q "<script>alert" && bad "lộ thẻ script trên trang tìm kiếm" || ok "không lộ thẻ script"
echo "$XPAGE" | grep -Eq "&#60;script&#62;|&lt;script&gt;" && ok "tên ghi chú được escape thành văn bản" || bad "thiếu escape"

echo "== 5. Phân quyền: kết quả không vượt quyền người tìm =="
VU=g10v$(date +%s)
curl -s -X POST "$B/register" -d "username=$VU&email=$VU@zentbase.dev&password=du-doan-roi-2026" -c /tmp/zb10v.jar -o /dev/null
MEMBER=$(J GET "/api/v1/search?q=zentrix" /tmp/zb10v.jar "")
echo "$MEMBER" | PY "import json,sys; d=json.load(sys.stdin)
assert len(d['files']) == 1, 'member có file.manage nên thấy tệp chung'
assert len(d['notes']) == 0 and len(d['events']) == 0, 'ghi chú/sự kiện là của riêng user khác'
print('ok')" && ok "member: thấy tệp chung (file.manage), không thấy ghi chú / sự kiện người khác" || bad "member thấy sai phạm vi"
VID=$(DB "select id from users where email='$VU@zentbase.dev'")
curl -s -X POST "$B/app/admin/members/role" -b /tmp/zb10.jar --data-urlencode "user_id=$VID" --data-urlencode "role=viewer" -o /dev/null
VIEWER=$(J GET "/api/v1/search?q=zentrix" /tmp/zb10v.jar "")
echo "$VIEWER" | PY "import json,sys; d=json.load(sys.stdin)
assert len(d['files']) == 0, f'viewer thấy tệp người khác: {len(d[\"files\"])}'
assert len(d['notes']) == 0 and len(d['events']) == 0, 'viewer thấy ghi chú / sự kiện người khác'
assert len(d['records']) == 2, f'records là dữ liệu chung của nhóm: {len(d[\"records\"])}'
print('ok')" && ok "viewer: không thấy tệp / ghi chú / sự kiện của người khác, vẫn thấy bản ghi chung" || bad "viewer thấy kết quả vượt quyền: $(echo "$VIEWER" | head -c 200)"
VPAGE=$(curl -s "$B/app/search?q=zentrix" -b /tmp/zb10v.jar)
echo "$VPAGE" | grep -q "bao-cao-zentrix.png" && bad "trang web lộ tệp cho viewer" || ok "trang web cũng lọc đúng"

echo "== 6. ETag: tĩnh và preview trả 304 khi còn bản hợp lệ =="
ET=$(curl -s -D- -o /dev/null "$B/static/css/app.css" | grep -i '^etag:' | tr -d '\r' | cut -d' ' -f2)
[ -n "$ET" ] && ok "tệp tĩnh có ETag" || bad "tệp tĩnh thiếu ETag"
CODE=$(curl -s -o /dev/null -w "%{http_code}" -H "If-None-Match: $ET" "$B/static/css/app.css")
check "$CODE" "304" "tĩnh If-None-Match → 304"
TET=$(curl -s -D- -o /dev/null "$B/app/files/$FID/thumbnail" -b /tmp/zb10.jar | grep -i '^etag:' | tr -d '\r' | cut -d' ' -f2)
[ -n "$TET" ] && ok "thumbnail có ETag" || bad "thumbnail thiếu ETag"
CODE=$(curl -s -o /dev/null -w "%{http_code}" -H "If-None-Match: $TET" "$B/app/files/$FID/thumbnail" -b /tmp/zb10.jar)
check "$CODE" "304" "thumbnail If-None-Match → 304"
RET=$(curl -s -D- -o /dev/null "$B/app/files/$FID/raw" -b /tmp/zb10.jar | grep -i '^etag:' | tr -d '\r' | cut -d' ' -f2)
CODE=$(curl -s -o /dev/null -w "%{http_code}" -H "If-None-Match: $RET" "$B/app/files/$FID/raw" -b /tmp/zb10.jar)
check "$CODE" "304" "preview If-None-Match → 304"
CODE=$(curl -s -o /dev/null -w "%{http_code}" -H "If-None-Match: \"etag-khac-hoan-toan\"" "$B/static/css/app.css")
check "$CODE" "200" "ETag khác → vẫn tải 200"

echo "== 7. Phân trang cursor: đi tiếp trang sau không lặp dòng =="
P1=$(J GET "/api/v1/tables/$TABLE/records?limit=2" /tmp/zb10.jar "")
CURSOR=$(echo "$P1" | PY "import json,sys,urllib.parse; n=json.load(sys.stdin)['next']; c=n['cursor']; print(urllib.parse.quote(c[0] if isinstance(c, list) else c))")
CID=$(echo "$P1" | PY "import json,sys; print(json.load(sys.stdin)['next']['cursor_id'])")
P2=$(J GET "/api/v1/tables/$TABLE/records?limit=2&cursor=$CURSOR&cursor_id=$CID" /tmp/zb10.jar "")
echo "$P2" | grep -q '"records"' && ok "trang sau theo cursor trả về bản ghi" || bad "cursor trả lỗi: $(echo "$P2" | head -c 150)"
DUP=$(echo "$P1 $P2" | PY "import json,sys
raw = sys.stdin.read()
ids = []
dec = json.JSONDecoder()
i = 0
while i < len(raw):
    if raw[i] == '{':
        obj, n = dec.raw_decode(raw, i)
        ids += [r['id'] for r in obj.get('records', [])]
        i += n
    else:
        i += 1
dup = [x for x in set(ids) if ids.count(x) > 1]
print(' '.join(dup))")
[ -z "$DUP" ] && ok "hai trang cursor không lặp dòng" || bad "trùng lặp id giữa các trang: $DUP"

echo "== 8. Grid 10 nghìn dòng: cuộn theo khối, mỗi khối nhanh =="
SEED "$TABLE"
ROWS=$(python3 -c "
import psycopg2
cur = psycopg2.connect('$DB_URL').cursor()
cur.execute(\"select physical_name from db_tables where id = '$TABLE'\")
cur.execute(f'select count(*) from {cur.fetchone()[0]}')
print(cur.fetchone()[0])")
check "$ROWS" "10003" "DB có 10.000 bản ghi mới (tổng 10.003)"
VIEW=$(curl -s -o /dev/null -w "%{redirect_url}" "$B/app/tables/$TABLE" -b /tmp/zb10.jar | PY "import sys; print(sys.stdin.read().strip().split('/app/views/')[-1])")
SLOW=0
NEXTURL="/app/views/$VIEW/rows"
IDS=""
for i in 1 2 3 4; do
    T=$(curl -s -o /tmp/zb10block.html -w "%{time_total}" "$B$NEXTURL" -b /tmp/zb10.jar)
    MS=$(PY "print(round($T * 1000))")
    [ "$MS" -gt 500 ] && SLOW=1 && bad "khối $i quá chậm: ${MS}ms" || ok "khối $i tải trong ${MS}ms"
    IDS="$IDS
$(grep -o 'data-record-id="[^"]*"' /tmp/zb10block.html | cut -d'"' -f2)"
    # Nút "Tải thêm" nằm trong div #load-more cuối fragment; các hx-get trước
    # đó là link sửa ô của từng dòng — không được nhầm.
    NEXTURL=$(sed -n '/id="load-more"/,$p' /tmp/zb10block.html | grep -o 'hx-get="[^"]*"' | head -1 | sed 's/hx-get="//;s/"$//' | sed 's/\&amp;/\&/g')
    [ -z "$NEXTURL" ] && break
done
DUPS=$(echo "$IDS" | sort | uniq -d | grep -v '^$' | wc -l)
check "$DUPS" "0" "cuộn bốn khối không lặp dòng"
[ "$SLOW" = "0" ] && ok "grid 10 nghìn dòng cuộn mượt theo khối" || bad "có khối vượt 500ms"

echo "== 9. OpenAPI có endpoint tìm kiếm =="
SPEC=$(curl -s "$B/api/openapi.json")
echo "$SPEC" | PY "import json,sys; d=json.load(sys.stdin); assert '/api/v1/search' in d['paths']; print('ok')" && ok "đặc tả có /api/v1/search" || bad "đặc tả thiếu /api/v1/search"

echo
echo "Kết quả: $PASS pass / $FAIL fail"
[ "$FAIL" -eq 0 ] || exit 1
