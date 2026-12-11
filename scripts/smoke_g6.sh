#!/usr/bin/env bash
# Smoke test G6 — liên kết dữ liệu ↔ tệp: attachment trỏ kho dùng chung
# (không upload lại), bình luận + @mention + đếm chưa đọc, thông báo cho
# người được nhắc, dòng thời gian bản ghi / tệp, gallery đọc attachment.
# Chạy chống server local 127.0.0.1:8080 với DB sạch (user đầu tiên = owner).
set -u
B=http://127.0.0.1:8080
J() { curl -s -X "$1" "$B$2" ${5:+-H "Content-Type: application/json" -d "$5"} -b "$4"; }
PY() { python3 -c "$1"; }
PASS=0; FAIL=0
ok()  { echo "  PASS: $1"; PASS=$((PASS+1)); }
bad() { echo "  FAIL: $1"; FAIL=$((FAIL+1)); }
check(){ if [ "$1" = "$2" ]; then ok "$3"; else bad "$3 (mong [$2] nhận [$1])"; fi; }

echo "== 1. Đăng ký owner và người được nhắc =="
TS=$(date +%s)
U=g6$TS
V=g6v$TS
curl -s -X POST "$B/register" -d "username=$U&email=$U@zentbase.dev&password=du-doan-roi-2026" -c /tmp/zb6.jar -o /dev/null
curl -s -X POST "$B/register" -d "username=$V&email=$V@zentbase.dev&password=du-doan-roi-2026" -c /tmp/zb6v.jar -o /dev/null
curl -s "$B/app" -b /tmp/zb6.jar | grep -q "ZentBase" && ok "owner đăng nhập được" || bad "owner đăng nhập"

echo "== 2. Upload ảnh + tệp văn bản vào kho (một lần duy nhất) =="
python3 -c "
from PIL import Image
Image.new('RGB', (1200, 800), (24, 96, 168)).save('/tmp/s6-photo.png')" 2>/dev/null || \
python3 -c "
import struct, zlib
def png(w, h, rgb):
    def chunk(t, d):
        return struct.pack('>I', len(d)) + t + d + struct.pack('>I', zlib.crc32(t + d))
    raw = b''.join(b'\x00' + bytes(rgb) * w for _ in range(h))
    return b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', w, h, 8, 2, 0, 0, 0)) + chunk(b'IDAT', zlib.compress(raw)) + chunk(b'IEND', b'')
open('/tmp/s6-photo.png', 'wb').write(png(1200, 800, (24, 96, 168)))
"
R=$(curl -s -X POST "$B/api/v1/files" -b /tmp/zb6.jar -F "file=@/tmp/s6-photo.png;type=image/png")
IMG=$(echo "$R" | PY "import json,sys; print(json.load(sys.stdin)['file']['id'])" 2>/dev/null)
[ -n "$IMG" ] && ok "upload ảnh vào kho" || bad "upload ảnh: $R"
printf 'Hợp đồng đối tác 2026 — đã ký.' > /tmp/s6-hopdong.txt
R=$(curl -s -X POST "$B/api/v1/files" -b /tmp/zb6.jar -F "file=@/tmp/s6-hopdong.txt;type=text/plain")
DOC=$(echo "$R" | PY "import json,sys; print(json.load(sys.stdin)['file']['id'])" 2>/dev/null)
[ -n "$DOC" ] && ok "upload văn bản vào kho" || bad "upload văn bản: $R"

echo "== 3. Bảng có trường attachment; gắn tệp từ kho, không upload lại =="
BASE=$(curl -s -X POST "$B/api/v1/bases" -H "Content-Type: application/json" -b /tmp/zb6.jar -d '{"name":"Hồ sơ đối tác"}' | PY "import json,sys; print(json.load(sys.stdin)['id'])")
TBL=$(curl -s -X POST "$B/api/v1/bases/$BASE/tables" -H "Content-Type: application/json" -b /tmp/zb6.jar -d '{
  "name":"Đối tác",
  "fields":[
    {"key":"ten","name":"Tên đối tác","field_type":"single_line","is_primary":true},
    {"key":"ho_so","name":"Hồ sơ đính kèm","field_type":"attachment"}
  ]}' | PY "import json,sys; print(json.load(sys.stdin)['id'])")
[ -n "$TBL" ] && ok "tạo bảng với trường attachment" || bad "tạo bảng"
REC=$(curl -s -X POST "$B/api/v1/tables/$TBL/records" -H "Content-Type: application/json" -b /tmp/zb6.jar \
  -d "{\"data\":{\"ten\":\"Công ty Hoa Dương\",\"ho_so\":[{\"file_id\":\"$IMG\"},{\"file_id\":\"$DOC\"}]}}")
RID=$(echo "$REC" | PY "import json,sys; print(json.load(sys.stdin)['id'])" 2>/dev/null)
[ -n "$RID" ] && ok "tạo bản ghi gắn 2 tệp từ kho" || bad "tạo bản ghi: $REC"
# API trả kèm tên / dung lượng tệp đã gắn — client không phải tra hai API.
N=$(curl -s "$B/api/v1/tables/$TBL/records/$RID" -b /tmp/zb6.jar | PY "import json,sys; d=json.load(sys.stdin); print(d['data']['ho_so'][0]['name'])")
check "$N" "s6-photo.png" "API trả về tên tệp đã đôn vào attachment"

echo "== 4. Chặn tệp không tồn tại; quyền gắn tệp theo vai =="
CODE=$(curl -s -X POST "$B/api/v1/tables/$TBL/records" -H "Content-Type: application/json" -b /tmp/zb6.jar \
  -d '{"data":{"ten":"Ảo","ho_so":[{"file_id":"00000000-0000-0000-0000-000000000009"}]}}' -o /tmp/s6err.json -w "%{http_code}")
check "$CODE" "422" "file_id lạ bị từ chối"
grep -q "không tồn tại" /tmp/s6err.json && ok "lỗi nêu rõ lý do" || bad "thông báo lỗi: $(cat /tmp/s6err.json)"
# người dùng khác cũng upload được tệp trùng tên ở thư mục gốc (kho theo từng người)
R=$(curl -s -X POST "$B/api/v1/files" -b /tmp/zb6v.jar -F "file=@/tmp/s6-hopdong.txt;type=text/plain")
OF=$(echo "$R" | PY "import json,sys; print(json.load(sys.stdin)['file']['id'])" 2>/dev/null)
[ -n "$OF" ] && ok "tệp trùng tên của người khác không xung đột" || bad "upload trùng tên: $R"
# member có file.manage (gồm cả quyền truy cập tệp của người khác) gắn được
CODE=$(curl -s -X POST "$B/api/v1/tables/$TBL/records" -H "Content-Type: application/json" -b /tmp/zb6v.jar \
  -d "{\"data\":{\"ten\":\"Bản sao của \\\\@$V\",\"ho_so\":[{\"file_id\":\"$IMG\"}]}}" -o /dev/null -w "%{http_code}")
check "$CODE" "201" "member có file.manage gắn được tệp chung"
# vai tuỳ chỉnh chỉ có record.edit (không có file.manage) bị chặn gắn tệp người khác
W=g6w$TS
curl -s -X POST "$B/register" -d "username=$W&email=$W@zentbase.dev&password=du-doan-roi-2026" -c /tmp/zb6w.jar -o /dev/null
DB() { python3 -c "
import psycopg2
c = psycopg2.connect(host='/tmp', port=55432, user='zentbase', dbname='zentbase')
cur = c.cursor()
$1
c.commit()"; }
DB "cur.execute(\"insert into roles (key, name) values ('ky_luat', 'Ky luat') on conflict (key) do nothing\")"
DB "cur.execute(\"insert into role_permissions (role_id, permission_id) select r.id, p.id from roles r, permissions p where r.key = 'ky_luat' and p.key in ('app.use', 'record.edit') on conflict do nothing\")"
DB "cur.execute(\"delete from user_roles ur using users u where ur.user_id = u.id and u.username = '$W' and ur.base_id is null\")"
DB "cur.execute(\"insert into user_roles (user_id, role_id) select u.id, r.id from users u, roles r where u.username = '$W' and r.key = 'ky_luat'\")"
CODE=$(curl -s -X POST "$B/api/v1/tables/$TBL/records" -H "Content-Type: application/json" -b /tmp/zb6w.jar \
  -d "{\"data\":{\"ten\":\"Giật tệp\",\"ho_so\":[{\"file_id\":\"$IMG\"}]}}" -o /tmp/s6err2.json -w "%{http_code}")
check "$CODE" "422" "vai không có file.manage bị chặn gắn tệp người khác"
grep -q "không thuộc về bạn" /tmp/s6err2.json && ok "lý do đúng quyền sở hữu" || bad "lý do: $(cat /tmp/s6err2.json)"

echo "== 5. Mở preview từ bản ghi — không upload lại =="
VID=$(curl -s "$B/api/v1/tables/$TBL/views" -b /tmp/zb6.jar | PY "import json,sys; print(json.load(sys.stdin)['views'][0]['id'])")
sleep 2  # worker kịp tạo thumbnail
PAGE=$(curl -s "$B/app/views/$VID/records/$RID/panel" -b /tmp/zb6.jar)
echo "$PAGE" | grep -q "s6-photo.png" && ok "panel hiện tên tệp đính kèm" || bad "chip tệp"
echo "$PAGE" | grep -q "href=\"/app/files/$IMG\"" && ok "chip dẫn tới trang preview tệp" || bad "link preview"
FILEPAGE=$(curl -s "$B/app/files/$IMG" -b /tmp/zb6.jar)
echo "$FILEPAGE" | grep -q "preview-image" && ok "mở được preview ảnh từ kho gốc" || bad "preview từ kho"
TH=$(curl -s -o /tmp/s6th.png -w "%{http_code}" "$B/app/files/$IMG/thumbnail" -b /tmp/zb6.jar)
check "$TH" "200" "thumbnail dùng chung của kho tệp"
# số tệp trong kho không đổi sau khi gắn — không có bản sao nào được ghi
N=$(curl -s "$B/api/v1/files" -b /tmp/zb6.jar | PY "import json,sys; print(len(json.load(sys.stdin)['files']))")
check "$N" "2" "kho vẫn đúng 2 tệp (không nhân bản)"

echo "== 6. Bình luận + @mention + đếm chưa đọc + thông báo =="
R=$(curl -s -X POST "$B/api/v1/tables/$TBL/records/$RID/comments" -H "Content-Type: application/json" -b /tmp/zb6.jar \
  -d "{\"body\":\"Chờ \\\\@$V duyệt hợp đồng giúp tôi nhé.\"}")
[ -n "$R" ] && ok "owner gửi bình luận có mention" || bad "gửi bình luận: $R"
# người được nhắc có thông báo chưa đọc
UN=$(curl -s "$B/api/v1/notifications" -b /tmp/zb6v.jar | PY "import json,sys; d=json.load(sys.stdin); print(d['unread'])")
check "$UN" "1" "mention tạo đúng một thông báo chưa đọc"
BODY=$(curl -s "$B/api/v1/notifications" -b /tmp/zb6v.jar | PY "import json,sys; print(json.load(sys.stdin)['notifications'][0]['body'])")
echo "$BODY" | grep -q "@$U nhắc bạn" && ok "thông báo ghi đúng tên tác giả nhắc" || bad "nội dung: $BODY"
# đếm chưa đọc của người được nhắc trên chính bản ghi
UN=$(curl -s "$B/api/v1/tables/$TBL/records/$RID/comments" -b /tmp/zb6v.jar | PY "import json,sys; print(json.load(sys.stdin)['unread'])")
check "$UN" "1" "bình luận chưa đọc của người được nhắc = 1"
# mở panel coi như đã đọc
LINK=$(curl -s "$B/api/v1/notifications" -b /tmp/zb6v.jar | PY "import json,sys; print(json.load(sys.stdin)['notifications'][0]['link'])")
curl -s "$B$LINK" -b /tmp/zb6v.jar -o /dev/null
UN=$(curl -s "$B/api/v1/tables/$TBL/records/$RID/comments" -b /tmp/zb6v.jar | PY "import json,sys; print(json.load(sys.stdin)['unread'])")
check "$UN" "0" "mở panel xong hết chưa đọc"
# bình luận trên tệp cũng chạy được
R=$(curl -s -X POST "$B/api/v1/files/$DOC/comments" -H "Content-Type: application/json" -b /tmp/zb6.jar -d '{"body":"Tệp này dùng cho hợp đồng mới."}')
echo "$R" | grep -q "Tệp này dùng" && ok "bình luận trên tệp" || bad "bình luận tệp: $R"

echo "== 7. Dòng thời gian bản ghi: tạo → sửa → thùng rác → khôi phục =="
curl -s -X PUT "$B/api/v1/tables/$TBL/records/$RID" -H "Content-Type: application/json" -b /tmp/zb6.jar \
  -d '{"data":{"ten":"Công ty Hoa Dương (chi nhánh HCM)"}}' -o /dev/null
ACTS=$(curl -s "$B/api/v1/tables/$TBL/records/$RID/activity" -b /tmp/zb6.jar | PY "import json,sys; print(' '.join(a['action'] for a in json.load(sys.stdin)['activities']))")
echo "  dòng thời gian: $ACTS"
echo "$ACTS" | grep -q "record.updated" && ok "sửa bản ghi được ghi" || bad "thiếu record.updated"
DETAIL=$(curl -s "$B/api/v1/tables/$TBL/records/$RID/activity" -b /tmp/zb6.jar | PY "import json,sys; d=json.load(sys.stdin); a=[x for x in d['activities'] if x['action']=='record.updated'][0]; print(a['detail']['fields'][0]['name'], '|', a['detail']['fields'][0]['from'], '→', a['detail']['fields'][0]['to'])")
echo "  chi tiết sửa: $DETAIL"
echo "$DETAIL" | grep -q "Tên đối tác | Công ty Hoa Dương → Công ty Hoa Dương (chi nhánh HCM)" && ok "diff đúng từ → đến" || bad "diff: $DETAIL"
curl -s -X DELETE "$B/api/v1/tables/$TBL/records/$RID" -b /tmp/zb6.jar -o /dev/null
curl -s -X POST "$B/api/v1/tables/$TBL/records/$RID/restore" -b /tmp/zb6.jar -o /dev/null
ACTS=$(curl -s "$B/api/v1/tables/$TBL/records/$RID/activity" -b /tmp/zb6.jar | PY "import json,sys; print(' '.join(a['action'] for a in json.load(sys.stdin)['activities']))")
echo "$ACTS" | grep -q "record.trashed" && echo "$ACTS" | grep -q "record.restored" && ok "thùng rác / khôi phục đủ nhịp" || bad "thiếu nhịp rác: $ACTS"
# sửa ô qua web (HTMX) cũng nằm trong timeline
curl -s -X POST "$B/app/views/$VID/records/$RID/cell/ten" -b /tmp/zb6.jar -d "value=Công ty Hoa Dương" -o /dev/null
ACTS=$(curl -s "$B/api/v1/tables/$TBL/records/$RID/activity" -b /tmp/zb6.jar | PY "import json,sys; print(len(json.load(sys.stdin)['activities']))")
[ "$ACTS" -ge 5 ] && ok "đủ 5+ nhịp cho phiên làm việc" || bad "timeline quá ngắn: $ACTS"

echo "== 8. Dòng thời gian tệp: upload → đổi tên =="
curl -s -X POST "$B/app/files/$DOC/rename" -b /tmp/zb6.jar -d "name=hop-dong-2026.txt" -o /dev/null
ACTS=$(curl -s "$B/api/v1/files/$DOC/activity" -b /tmp/zb6.jar | PY "import json,sys; print(' '.join(a['action'] for a in json.load(sys.stdin)['activities']))")
echo "  dòng thời gian tệp: $ACTS"
echo "$ACTS" | grep -q "file.uploaded" && echo "$ACTS" | grep -q "file.renamed" && ok "tệp ghi upload + đổi tên" || bad "timeline tệp: $ACTS"
PAGE=$(curl -s "$B/app/files/$DOC" -b /tmp/zb6.jar)
echo "$PAGE" | grep -q "Dòng thời gian" && echo "$PAGE" | grep -q "Đổi tên tệp" && ok "trang tệp hiện timeline tiếng Việt" || bad "timeline trang tệp"

echo "== 9. Gallery đọc trực tiếp attachment thành thư viện ảnh =="
VIEW=$(curl -s -X POST "$B/api/v1/tables/$TBL/views" -H "Content-Type: application/json" -b /tmp/zb6.jar \
  -d '{"name":"Thư viện ảnh","view_type":"gallery","config":{"card_field":"ho_so"}}' | PY "import json,sys; print(json.load(sys.stdin)['id'])")
[ -n "$VIEW" ] && ok "tạo gallery view" || bad "tạo gallery view"
GAL=$(curl -s "$B/app/views/$VIEW" -b /tmp/zb6.jar)
echo "$GAL" | grep -q "gallery-thumb" && ok "gallery hiện thumbnail từ attachment" || bad "thumbnail gallery"
echo "$GAL" | grep -q "/app/files/$IMG/thumbnail" && ok "đúng ảnh đã gắn" || bad "ảnh gallery"
echo "$GAL" | grep -q "hop-dong-2026.txt" && ok "tệp không phải ảnh hiện thành chip" || bad "chip tệp gallery"

echo "== 10. Web comment + xoá bình luận =="
CODE=$(curl -s -X POST "$B/app/files/$DOC/comments" -b /tmp/zb6.jar -d "body=Ghi chú nội bộ&back=/app/files/$DOC" -o /dev/null -w "%{http_code}")
check "$CODE" "303" "gửi bình luận qua form web"
PAGE=$(curl -s "$B/app/files/$DOC" -b /tmp/zb6.jar)
echo "$PAGE" | grep -q "Ghi chú nội bộ" && ok "bình luận mới hiện trên trang" || bad "hiện bình luận"
CID=$(curl -s "$B/api/v1/files/$DOC/comments" -b /tmp/zb6.jar | PY "import json,sys; print(json.load(sys.stdin)['comments'][0]['id'])")
CODE=$(curl -s -X DELETE "$B/api/v1/comments/$CID" -b /tmp/zb6.jar -o /dev/null -w "%{http_code}")
check "$CODE" "204" "xoá bình luận của mình"
PAGE=$(curl -s "$B/app/files/$DOC" -b /tmp/zb6.jar)
echo "$PAGE" | grep -q "Ghi chú nội bộ" && bad "bình luận đã xoá vẫn còn" || ok "bình luận biến mất sau khi xoá"

echo
echo "KẾT QUẢ: $PASS pass, $FAIL fail"
[ "$FAIL" = "0" ]
