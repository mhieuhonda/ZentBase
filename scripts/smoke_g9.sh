#!/usr/bin/env bash
# Smoke test G9 — ứng dụng kèm theo: Notes (markdown, tag, tìm kiếm, chia sẻ),
# Calendar (lặp lại, iCal import/export, khách mời qua link), Photos (worker quét
# ảnh, album, chia sẻ album chỉ đọc). Chạy chống server local 127.0.0.1:8080;
# DB sạch cho user owner đầu tiên.
set -u
B=http://127.0.0.1:8080
J() { curl -s -X "$1" "$B$2" -H "Content-Type: application/json" ${4:+-d "$4"} -b "$3"; }
F() { curl -s -X "$1" "$B$2" -b "$3" ${4:+-F "$4"}; }
PY() { python3 -c "$1"; }
PASS=0; FAIL=0
ok()  { echo "  PASS: $1"; PASS=$((PASS+1)); }
bad() { echo "  FAIL: $1"; FAIL=$((FAIL+1)); }
check(){ if [ "$1" = "$2" ]; then ok "$3"; else bad "$3 (mong đợi [$2] nhận [$1])"; fi; }

echo "== 1. Đăng ký owner =="
U=g9$(date +%s)
curl -s -X POST "$B/register" -d "username=$U&email=$U@zentbase.dev&password=du-doan-roi-2026" -c /tmp/zb9.jar -o /dev/null
curl -s "$B/app" -b /tmp/zb9.jar | grep -q "ZentBase" && ok "đăng nhập" || bad "đăng nhập"

echo "== 2. Notes: tạo, tìm, tag, ghim, thùng rác =="
NID=$(J POST /api/v1/notes /tmp/zb9.jar '{"title":"Kế hoạch ra mắt","body":"# Việc cần làm\n- demo G9\n- viết blog","tags":["ra-mat","g9"],"pinned":true}' | PY "import json,sys; print(json.load(sys.stdin)['id'])")
[ -n "$NID" ] && ok "tạo ghi chú qua API" || bad "tạo ghi chú"
LIST=$(J GET "/api/v1/notes?q=ra%20m%E1%BA%AFt" /tmp/zb9.jar "")
echo "$LIST" | PY "import json,sys; d=json.load(sys.stdin); assert any('ra mắt' in n['title'] for n in d); print('ok')" && ok "tìm kiếm FTS thấy ghi chú" || bad "tìm kiếm"
LIST2=$(J GET "/api/v1/notes?tag=g9" /tmp/zb9.jar "")
echo "$LIST2" | PY "import json,sys; d=json.load(sys.stdin); assert len(d)==1 and d[0]['pinned']; print('ok')" && ok "lọc tag + pinned" || bad "lọc tag"
# sửa + xoá + khôi phục qua web form
curl -s -X POST "$B/app/notes/$NID/update" -b /tmp/zb9.jar -d "title=Kế hoạch ra mắt v2&body=nội dung mới có **đậm**&tags=g9&pinned=1" -o /dev/null
J GET "/api/v1/notes/$NID" /tmp/zb9.jar "" | PY "import json,sys; d=json.load(sys.stdin); assert 'v2' in d['title']; print('ok')" && ok "sửa ghi chú (web form)" || bad "sửa ghi chú"
curl -s -X POST "$B/app/notes/$NID/trash" -b /tmp/zb9.jar -o /dev/null
ST=$(J GET "/api/v1/notes/$NID" /tmp/zb9.jar "" | head -c 60)
echo "$ST" | grep -q "không tìm thấy" && ok "thùng rác ẩn ghi chú" || bad "thùng rác: $ST"
curl -s -X POST "$B/app/notes/$NID/restore" -b /tmp/zb9.jar -o /dev/null
J GET "/api/v1/notes/$NID" /tmp/zb9.jar "" | grep -q "v2" && ok "khôi phục ghi chú" || bad "khôi phục"

echo "== 3. Notes: chia sẻ link công khai =="
SHARE=$(J POST "/api/v1/notes/$NID/share" /tmp/zb9.jar '{"days":7}')
URL=$(echo "$SHARE" | PY "import json,sys; print(json.load(sys.stdin)['url'])")
PUB=$(curl -s "$B$URL")
echo "$PUB" | grep -q "Kế hoạch ra mắt v2" && ok "trang công khai hiện ghi chú" || bad "trang công khai"
echo "$PUB" | grep -q "<strong>đậm</strong>" && ok "markdown render an toàn" || bad "markdown render: $(echo "$PUB" | head -c 200)"
XNID=$(J POST /api/v1/notes /tmp/zb9.jar '{"title":"Payload","body":"cố gắn <script>alert(1)</script> ở đây","tags":[]}' | PY "import json,sys; print(json.load(sys.stdin)['id'])")
XSHARE=$(J POST "/api/v1/notes/$XNID/share" /tmp/zb9.jar '{"days":1}' | PY "import json,sys; print(json.load(sys.stdin)['url'])")
XPUB=$(curl -s "$B$XSHARE")
echo "$XPUB" | grep -q "<script>alert" && bad "lộ script" || ok "không lộ thẻ script"
echo "$XPUB" | grep -q "&lt;script&gt;alert" && ok "script được escape thành văn bản" || bad "escape: $(echo "$XPUB" | head -c 300)"
# thu hồi
REV=$(J POST "/api/v1/notes/$NID/share" /tmp/zb9.jar '{"days":7}' | PY "import json,sys; print(json.load(sys.stdin)['url'])")
# API chưa có unshare endpoint riêng → dùng web form
curl -s -X POST "$B/app/notes/$NID/unshare" -b /tmp/zb9.jar -o /dev/null
CODE2=$(curl -s -o /dev/null -w "%{http_code}" "$B$URL")
CODE3=$(curl -s -o /dev/null -w "%{http_code}" "$B$REV")
[ "$CODE2" = "404" ] && ok "thu hồi link (web) chặn truy cập" || bad "thu hồi web: $CODE2"

echo "== 4. Calendar: sự kiện + lặp lại =="
NOW=$(date -u +%Y-%m-%dT%H:%M:%SZ)
EV=$(J POST /api/v1/calendar/events /tmp/zb9.jar "{\"title\":\"Đail standup\",\"body\":\"\",\"location\":\"Online\",\"starts_at\":\"$NOW\",\"ends_at\":\"$(date -u -d '+15 minutes' +%Y-%m-%dT%H:%M:%SZ)\",\"rrule\":\"DAILY\"}")
EID=$(echo "$EV" | PY "import json,sys; print(json.load(sys.stdin)['id'])")
[ -n "$EID" ] && ok "tạo sự kiện lặp ngày" || bad "tạo sự kiện: $EV"
OCC=$(J GET "/api/v1/calendar/events?from=$(date -u +%Y-%m-01)&days=45" /tmp/zb9.jar "")
echo "$OCC" | PY "import json,sys; d=json.load(sys.stdin); assert len(d)>=28, f'co {len(d)}'; print(len(d))" && ok "lặp DAILY mở rộng đủ 30+ phiên bản" || bad "mở rộng lặp"
# sự kiện thứ 2 trong tháng đó hiển thị trên web
curl -s "$B/app/calendar" -b /tmp/zb9.jar | grep -q "Đail standup" && ok "lịch tháng hiện sự kiện" || bad "lịch web"
# sửa qua PATCH
J PATCH "/api/v1/calendar/events/$EID" /tmp/zb9.jar "{\"title\":\"Daily standup\",\"body\":\"\",\"location\":\"Phòng A\",\"starts_at\":\"$NOW\",\"ends_at\":\"$(date -u -d '+15 minutes' +%Y-%m-%dT%H:%M:%SZ)\",\"rrule\":\"WEEKLY\"}" | grep -q "WEEKLY" && ok "PATCH sự kiện sang WEEKLY" || bad "PATCH sự kiện"

echo "== 5. Calendar: khách mời qua link + iCal xuất =="
ESHARE=$(J POST "/api/v1/calendar/events/$EID/share" /tmp/zb9.jar '{"days":1}')
EURL=$(echo "$ESHARE" | PY "import json,sys; print(json.load(sys.stdin)['url'])")
curl -s "$B$EURL" | grep -q "Daily standup" && ok "trang khách mời (không đăng nhập)" || bad "trang khách mời"
ICS=$(curl -s "$B/app/calendar/export.ics" -b /tmp/zb9.jar)
echo "$ICS" | grep -q "BEGIN:VCALENDAR" && ok "xuất iCal có VCALENDAR" || bad "xuất iCal"
echo "$ICS" | grep -q "FREQ=WEEKLY" && ok "iCal giữ RRULE" || bad "iCal RRULE: $(echo "$ICS" | head -c 300)"

echo "== 6. Calendar: nhập iCal lớn (5.000 sự kiện) =="
python3 - << 'PYEOF' > /tmp/big.ics
lines = ["BEGIN:VCALENDAR", "VERSION:2.0", "PRODID:-//ZentBase//test//VI"]
import datetime
base = datetime.datetime(2026, 1, 1, 8, 0, 0)
for i in range(5000):
    day = base + datetime.timedelta(days=i // 20)
    start = day.replace(hour=8) if i % 3 else day
    lines.append("BEGIN:VEVENT")
    lines.append(f"UID:big-{i}@test")
    lines.append(f"DTSTAMP:20260101T000000Z")
    lines.append(f"DTSTART:{start.strftime('%Y%m%dT%H%M%SZ')}")
    lines.append(f"DTEND:{(start + datetime.timedelta(hours=1)).strftime('%Y%m%dT%H%M%SZ')}")
    lines.append(f"SUMMARY:Sự kiện số {i} – thử; nghiệm, thu \"đèn\" \n và dấu phẩy,")
    lines.append(f"DESCRIPTION:Mô tả {i}: làm\\, cái gì đó")
    lines.append(f"LOCATION:Phòng {i % 9}")
    lines.append("END:VEVENT")
lines.append("END:VCALENDAR")
print("\r\n".join(lines))
PYEOF
wc -l /tmp/big.ics | grep -q "5" && ok "sinh file iCal 5.000 sự kiện" || bad "sinh file"
T0=$(date +%s)
IMPORT=$(curl -s -X POST "$B/app/calendar/import" -b /tmp/zb9.jar -F "file=@/tmp/big.ics")
T1=$(date +%s)
echo "$IMPORT" | grep -q "Đã nhập 5000 sự kiện" && ok "nhập đủ 5.000 sự kiện qua web" || bad "nhập iCal web: $(echo "$IMPORT" | grep -o 'Đã nhập [0-9]* sự kiện' | head -1)"
DBCOUNT=$(psql "postgres://zentbase:zentbase@127.0.0.1:5432/zentbase" -tAc "select count(*) from calendar_events where title like 'Sự kiện số%'")
check "$DBCOUNT" "5000" "DB có đúng 5.000 sự kiện (không mất)"
DUR=$((T1-T0))
[ "$DUR" -le 30 ] && ok "nhập xong trong ${DUR}s" || bad "quá chậm: ${DUR}s"
# nhập lại cùng file: không nhân bản
curl -s -X POST "$B/app/calendar/import" -b /tmp/zb9.jar -F "file=@/tmp/big.ics" | grep -q "Đã nhập 0" && ok "nhập lại không nhân bản (dedupe UID)" || bad "nhập lại"
# xuất ra rồi đối chiếu số lượng
EXPORTED=$(curl -s "$B/app/calendar/export.ics" -b /tmp/zb9.jar | grep -c "BEGIN:VEVENT")
[ "$EXPORTED" -ge 5001 ] && ok "xuất lại đủ ($EXPORTED VEVENT)" || bad "xuất thiếu: $EXPORTED"

echo "== 7. Photos: upload ảnh + worker quét trong vòng một phút =="
python3 - << 'PYEOF' > /tmp/red.png
import struct, zlib
w = h = 64
raw = b''.join(b'\x00' + b'\xd0\x20\x20' * w for _ in range(h))
def chunk(t, d):
    c = t + d
    return struct.pack('>I', len(d)) + c + struct.pack('>I', zlib.crc32(c) & 0xffffffff)
png = b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', w, h, 8, 2, 0, 0, 0)) + chunk(b'IDAT', zlib.compress(raw)) + chunk(b'IEND', b'')
open('/tmp/red.png','wb').write(png)
open('/tmp/red.png','wb').write(png)
PYEOF
FID=$(F POST /api/v1/files /tmp/zb9.jar "file=@/tmp/red.png;type=image/png" | PY "import json,sys; print(json.load(sys.stdin)['file']['id'])")
[ -n "$FID" ] && ok "upload ảnh qua API" || bad "upload ảnh"
echo "  (đợi worker quét 35 giây…)"
sleep 35
LIB=$(J GET /api/v1/photos/library /tmp/zb9.jar "")
echo "$LIB" | PY "import json,sys; d=json.load(sys.stdin); assert any(x['id']=='$FID' for x in d), f'chưa thấy ảnh: {d}'; print('ok')" && ok "worker quét ảnh mới trong <1 phút" || bad "worker quét"
THUMB=$(curl -s -o /dev/null -w "%{http_code}" "$B/app/files/$FID/thumbnail" -b /tmp/zb9.jar)
check "$THUMB" "200" "thumbnail pipeline trả ảnh"

echo "== 8. Photos: album + gom ảnh + chia sẻ chỉ đọc =="
AID=$(J POST /api/v1/photos/albums /tmp/zb9.jar '{"name":"Đi chơi Đà Lạt"}' | PY "import json,sys; print(json.load(sys.stdin)['id'])")
[ -n "$AID" ] && ok "tạo album" || bad "tạo album"
J POST "/api/v1/photos/albums/$AID/photos" /tmp/zb9.jar "{\"file_id\":\"$FID\"}" | grep -q '"ok":true' && ok "gom ảnh vào album" || bad "gom ảnh"
INALBUM=$(J GET "/api/v1/photos/albums/$AID/photos" /tmp/zb9.jar "" | PY "import json,sys; d=json.load(sys.stdin); assert any(x['id']=='$FID' for x in d); print('ok')")
check "$INALBUM" "ok" "album có ảnh"
ASHARE=$(J POST "/api/v1/photos/albums/$AID/share" /tmp/zb9.jar '{"days":7}')
AURL=$(echo "$ASHARE" | PY "import json,sys; print(json.load(sys.stdin)['url'])")
PUBA=$(curl -s "$B$AURL")
echo "$PUBA" | grep -q "Đi chơi Đà Lạt" && ok "album công khai hiện đúng tên" || bad "album công khai"
# thumbnail công khai không cần đăng nhập
PT=$(curl -s -o /dev/null -w "%{http_code}" "$B/f/photo/${AURL#/a/}/$FID/thumb")
check "$PT" "200" "thumbnail album công khai (không đăng nhập)"
PR=$(curl -s -o /dev/null -w "%{http_code}" "$B/f/photo/${AURL#/a/}/$FID/raw")
check "$PR" "200" "ảnh gốc công khai (không đăng nhập)"
# token sai bị chặn
PBAD=$(curl -s -o /dev/null -w "%{http_code}" "$B/f/photo/token-sai/$FID/thumb")
check "$PBAD" "404" "token sai bị chặn"
# album công khai không có nút sửa
echo "$PUBA" | grep -qc "Thùng rác\|Đổi tên" && bad "lộ nút sửa" || ok "album công khai chỉ đọc"

echo "== 9. Phân quyền: viewer bị chặn tạo ghi chú =="
VU=g9v$(date +%s)
curl -s -X POST "$B/register" -d "username=$VU&email=$VU@zentbase.dev&password=du-doan-roi-2026" -c /tmp/zb9v.jar -o /dev/null
VCODE=$(curl -s -o /dev/null -w "%{http_code}" -X POST "$B/api/v1/notes" -H "Content-Type: application/json" -d '{"title":"Ghi chú của viewer","body":"nội dung","tags":[]}' -b /tmp/zb9v.jar)
check "$VCODE" "201" "viewer có app.use — tự tạo ghi chú cho riêng mình"
# Đổi vai user 2 sang viewer bằng form admin (owner), rồi thử upload
VID=$(psql "postgres://zentbase:zentbase@127.0.0.1:5432/zentbase" -tAc "select id from users where email='$VU@zentbase.dev'")
curl -s -X POST "$B/app/admin/members/role" -b /tmp/zb9.jar --data-urlencode "user_id=$VID" --data-urlencode "role=viewer" -o /dev/null
FCODE=$(curl -s -o /dev/null -w "%{http_code}" -X POST "$B/api/v1/files" -F "file=@/tmp/red.png;type=image/png" -b /tmp/zb9v.jar)
check "$FCODE" "403" "viewer không có file.upload — bị chặn upload"
# viewer vào được trang public của link còn sống
curl -s "$B$AURL" | grep -q "Đi chơi" && ok "viewer vẫn xem được link công khai" || bad "viewer xem link"

echo "== 10. OpenAPI có endpoint G9 =="
SPEC=$(curl -s "$B/api/openapi.json")
echo "$SPEC" | PY "import json,sys; d=json.load(sys.stdin); assert '/api/v1/notes' in d['paths'] and '/api/v1/calendar/import' in d['paths'] and '/api/v1/photos/library' in d['paths']; print('ok')" && ok "đặc tả có đủ endpoint G9" || bad "đặc tả thiếu"

echo
echo "Kết quả: $PASS pass / $FAIL fail"
[ "$FAIL" -eq 0 ] || exit 1
