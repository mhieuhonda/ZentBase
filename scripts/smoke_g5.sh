#!/usr/bin/env bash
# Smoke test G5 — tệp & chia sẻ: upload đơn + chia khối tiếp tục được, checksum,
# phiên bản, cây thư mục, thùng rác, share link (hết hạn / mật khẩu / chỉ tải /
# thu hồi), quota, thumbnail, tìm kiếm FTS và UI web.
# Chạy chống server local 127.0.0.1:8080 với DB sạch (user đầu tiên = owner).
set -u
B=http://127.0.0.1:8080
J() { curl -s -X "$1" "$B$2" ${5:+-H "Content-Type: application/json" -d "$5"} -b /tmp/zb5.jar; }
PY() { python3 -c "$1"; }
PASS=0; FAIL=0
ok()  { echo "  PASS: $1"; PASS=$((PASS+1)); }
bad() { echo "  FAIL: $1"; FAIL=$((FAIL+1)); }
check(){ if [ "$1" = "$2" ]; then ok "$3"; else bad "$3 (mong [$2] nhận [$1])"; fi; }

echo "== 1. Đăng ký owner phiên smoke =="
U=g5$(date +%s)
curl -s -X POST "$B/register" -d "username=$U&email=$U@zentbase.dev&password=du-doan-roi-2026" -c /tmp/zb5.jar -o /dev/null
curl -s "$B/app/files" -b /tmp/zb5.jar | grep -q "Đã dùng" && ok "trang Tệp mở được" || bad "trang Tệp"

echo "== 2. Upload đơn: checksum khớp + tìm nội dung FTS =="
printf 'Báo cáo nội bộ: kế hoạch quý bốn đã duyệt.' > /tmp/s5.txt
R=$(curl -s -X POST "$B/api/v1/files" -b /tmp/zb5.jar -F "file=@/tmp/s5.txt;type=text/plain")
FID=$(echo "$R" | PY "import json,sys; print(json.load(sys.stdin)['file']['id'])" 2>/dev/null)
[ -n "$FID" ] && ok "upload đơn tạo tệp" || bad "upload đơn: $R"
A=$(curl -s "$B/api/v1/files/$FID/download" -b /tmp/zb5.jar | sha256sum | awk '{print $1}')
C=$(sha256sum /tmp/s5.txt | awk '{print $1}')
[ "$A" = "$C" ] && ok "checksum tải về khớp" || bad "checksum đơn"
sleep 2
N=$(curl -s "$B/api/v1/files?q=k%E1%BA%BF%20ho%E1%BA%A1ch%20qu%C3%BD%20b%E1%BB%91n" -b /tmp/zb5.jar | PY "import json,sys; print(len(json.load(sys.stdin)['files']))")
check "$N" "1" "FTS tìm theo nội dung"

echo "== 3. Upload chia khối 32 MB: gián đoạn rồi tiếp tục, checksum khớp =="
head -c 32M /dev/urandom > /tmp/s5-big.bin
SHA=$(sha256sum /tmp/s5-big.bin | awk '{print $1}')
INIT=$(curl -s -X POST "$B/api/v1/files/uploads" -H "Content-Type: application/json" -b /tmp/zb5.jar \
  -d "{\"name\":\"big.bin\",\"size\":33554432,\"checksum\":\"$SHA\",\"chunk_size\":4194304}")
UPID=$(echo "$INIT" | PY "import json,sys; print(json.load(sys.stdin)['id'])" 2>/dev/null)
[ -n "$UPID" ] && ok "khởi tạo phiên upload" || bad "init upload: $INIT"
rm -f /tmp/s5c_*; split -b 4194304 -d /tmp/s5-big.bin /tmp/s5c_
# mạng chập chờn: chỉ 5 mảnh đầu tới được
for i in 0 1 2 3 4; do
  curl -s -X PUT "$B/api/v1/files/uploads/$UPID/chunks/$i" -b /tmp/zb5.jar \
    --data-binary @/tmp/s5c_0$i -H "Content-Type: application/octet-stream" -o /dev/null
done
ST=$(curl -s "$B/api/v1/files/uploads/$UPID" -b /tmp/zb5.jar)
echo "$ST" | PY "import json,sys; d=json.load(sys.stdin); print('  đã nhận:', d['received'], '/', d['size'], '— mảnh:', d['chunks'])"
RCV=$(echo "$ST" | PY "import json,sys; print(json.load(sys.stdin)['received'])")
check "$RCV" "20971520" "trạng thái báo đúng 20 MB đã nhận (để tiếp tục)"
# kết nối trở lại: gửi nốt 3 mảnh còn lại
for i in 5 6 7; do
  curl -s -X PUT "$B/api/v1/files/uploads/$UPID/chunks/$i" -b /tmp/zb5.jar \
    --data-binary @/tmp/s5c_0$i -H "Content-Type: application/octet-stream" -o /dev/null
done
CODE=$(curl -s -X POST "$B/api/v1/files/uploads/$UPID/complete" -b /tmp/zb5.jar -o /tmp/s5comp.json -w "%{http_code}")
check "$CODE" "200" "hoàn tất upload sau khi tiếp tục"
BIGID=$(PY "import json; print(json.load(open('/tmp/s5comp.json'))['file']['id'])")
A=$(curl -s "$B/api/v1/files/$BIGID/download" -b /tmp/zb5.jar | sha256sum | awk '{print $1}')
[ "$A" = "$SHA" ] && ok "checksum 32 MB khớp sau ghép mảnh" || bad "checksum big"
# mảnh hỏng bị chặn ngay nhờ header checksum
echo x > /tmp/s5bad
CODE=$(curl -s -X PUT "$B/api/v1/files/uploads/$UPID/chunks/0" -b /tmp/zb5.jar \
  --data-binary @/tmp/s5bad -H "X-Chunk-Sha256: 0000000000000000000000000000000000000000000000000000000000000000" -o /dev/null -w "%{http_code}")
check "$CODE" "422" "mảnh sai checksum bị từ chối"

echo "== 4. Phiên bản: ghi đè tên, khôi phục bản cũ =="
printf 'nội dung bản hai' > /tmp/s5v2.txt
curl -s -X POST "$B/api/v1/files/$FID/upload" -b /tmp/zb5.jar -F "file=@/tmp/s5v2.txt;filename=s5.txt;type=text/plain" -o /dev/null
V=$(curl -s "$B/api/v1/files/$FID" -b /tmp/zb5.jar | PY "import json,sys; print(json.load(sys.stdin)['file']['current_version'])")
check "$V" "2" "ghi đè tên tạo phiên bản 2"
CUR=$(curl -s "$B/api/v1/files/$FID/download" -b /tmp/zb5.jar)
check "$CUR" "nội dung bản hai" "phiên bản hiện tại là bản mới"
CODE=$(curl -s -X POST "$B/api/v1/files/$FID/versions/1/restore" -b /tmp/zb5.jar -o /dev/null -w "%{http_code}")
check "$CODE" "200" "khôi phục phiên bản 1"
CUR=$(curl -s "$B/api/v1/files/$FID/download" -b /tmp/zb5.jar)
echo "$CUR" | grep -q "kế hoạch quý bốn" && ok "nội dung về bản gốc" || bad "nội dung bản gốc: $CUR"

echo "== 5. Cây thư mục: tạo / đổi tên / sao chép / thùng rác / khôi phục =="
D=$(curl -s -X POST "$B/api/v1/folders" -H "Content-Type: application/json" -b /tmp/zb5.jar -d '{"name":"Hồ sơ 2026"}')
DID=$(echo "$D" | PY "import json,sys; print(json.load(sys.stdin)['id'])")
curl -s -X PATCH "$B/api/v1/folders/$DID" -H "Content-Type: application/json" -b /tmp/zb5.jar -d '{"name":"Hồ sơ nhân sự"}' -o /dev/null -w "" > /dev/null
curl -s -X POST "$B/api/v1/files/$FID/copy" -H "Content-Type: application/json" -b /tmp/zb5.jar -d "{\"folder\":\"$DID\"}" -o /dev/null
N=$(curl -s "$B/api/v1/files?folder=$DID" -b /tmp/zb5.jar | PY "import json,sys; print(len(json.load(sys.stdin)['files']))")
check "$N" "1" "sao chép tệp vào thư mục"
CP=$(curl -s -X POST "$B/api/v1/folders/$DID/copy" -H "Content-Type: application/json" -b /tmp/zb5.jar -d '{}' -o /dev/null -w "%{http_code}")
check "$CP" "201" "sao chép cả thư mục"
curl -s -X DELETE "$B/api/v1/folders/$DID" -b /tmp/vb5.jar -o /dev/null 2>/dev/null
CODE=$(curl -s -X DELETE "$B/api/v1/folders/$DID" -b /tmp/zb5.jar -o /dev/null -w "%{http_code}")
check "$CODE" "200" "bỏ thư mục vào thùng rác"
N=$(curl -s "$B/api/v1/files?folder=$DID" -b /tmp/zb5.jar | PY "import json,sys; print(len(json.load(sys.stdin)['files']))")
check "$N" "0" "tệp trong thư mục đã xoá không còn hiện"
CODE=$(curl -s -X POST "$B/api/v1/folders/$DID/restore" -b /tmp/zb5.jar -o /dev/null -w "%{http_code}")
check "$CODE" "200" "khôi phục thư mục"
N=$(curl -s "$B/api/v1/files?folder=$DID" -b /tmp/zb5.jar | PY "import json,sys; print(len(json.load(sys.stdin)['files']))")
check "$N" "1" "tệp trong thư mục về theo thư mục"

echo "== 6. Thùng rác tệp: xoá → khôi phục giữ nguyên phiên bản =="
V0=$(curl -s "$B/api/v1/files/$FID" -b /tmp/zb5.jar | PY "import json,sys; print(len(json.load(sys.stdin)['versions']))")
curl -s -X DELETE "$B/api/v1/files/$FID" -b /tmp/zb5.jar -o /dev/null
N=$(curl -s "$B/api/v1/files?trash=true" -b /tmp/zb5.jar | PY "import json,sys; print(len(json.load(sys.stdin)['files']))")
[ "$N" -ge 1 ] && ok "tệp hiện trong thùng rác" || bad "thùng rác trống"
curl -s -X POST "$B/api/v1/files/$FID/restore" -b /tmp/zb5.jar -o /dev/null
V1=$(curl -s "$B/api/v1/files/$FID" -b /tmp/zb5.jar | PY "import json,sys; print(len(json.load(sys.stdin)['versions']))")
check "$V1" "$V0" "khôi phục giữ nguyên số phiên bản"

echo "== 7. Chia sẻ link: hết hạn / mật khẩu / chỉ tải / thu hồi =="
S=$(curl -s -X POST "$B/api/v1/files/$FID/shares" -H "Content-Type: application/json" -b /tmp/zb5.jar -d '{"expires_at":"2026-01-01T00:00:00Z"}')
TE=$(echo "$S" | PY "import json,sys; print(json.load(sys.stdin)['url'].split('/')[-1])")
CODE=$(curl -s -o /dev/null -w "%{http_code}" "$B/f/$TE")
check "$CODE" "404" "link đã hết hạn bị chặn"
S=$(curl -s -X POST "$B/api/v1/files/$FID/shares" -H "Content-Type: application/json" -b /tmp/zb5.jar -d '{"password":"hcm-2026","expires_at":"2027-12-31T00:00:00Z"}')
TP=$(echo "$S" | PY "import json,sys; print(json.load(sys.stdin)['url'].split('/')[-1])")
curl -s "$B/f/$TP" | grep -q "bảo vệ bằng mật khẩu" && ok "chưa nhập mật khẩu hiện cổng" || bad "cổng mật khẩu"
curl -s -X POST "$B/f/$TP" -d "password=sai" -c /tmp/zb5p.jar | grep -q "không đúng" && ok "mật khẩu sai bị từ chối" || bad "mật khẩu sai"
CODE=$(curl -s -X POST "$B/f/$TP" -d "password=hcm-2026" -c /tmp/zb5p.jar -o /dev/null -w "%{http_code}")
check "$CODE" "303" "mật khẩu đúng được cấp cookie"
curl -s "$B/f/$TP" -b /tmp/zb5p.jar | grep -q "s5.txt" && ok "xem được sau mật khẩu" || bad "xem sau mật khẩu"
CNT=$(curl -s "$B/f/$TP/download" -b /tmp/zb5p.jar)
echo "$CNT" | grep -q "kế hoạch quý bốn" && ok "tải được sau mật khẩu" || bad "tải sau mật khẩu"
S=$(curl -s -X POST "$B/api/v1/files/$FID/shares" -H "Content-Type: application/json" -b /tmp/zb5.jar -d '{"download_only":true}')
TD=$(echo "$S" | PY "import json,sys; print(json.load(sys.stdin)['url'].split('/')[-1])")
curl -s "$B/f/$TD" | grep -q "chỉ tải xuống" && ok "share chỉ tải xuống không hiện preview" || bad "download only preview"
DISP=$(curl -s -o /dev/null -D - "$B/f/$TD/download" | grep -i content-disposition | head -1)
echo "$DISP" | grep -q attachment && ok "header tải xuống là attachment" || bad "attachment: $DISP"
# thu hồi tức thì
SHID=$(curl -s "$B/api/v1/shares" -b /tmp/zb5.jar | PY "import json,sys; print(json.load(sys.stdin)['shares'][0]['id'])")
curl -s -X DELETE "$B/api/v1/shares/$SHID" -b /tmp/zb5.jar -o /dev/null
CODE=$(curl -s -o /dev/null -w "%{http_code}" "$B/f/$TD")
check "$CODE" "404" "thu hồi là link chết ngay"

echo "== 8. Chia sẻ thư mục: tải trong / ngoài cây =="
S=$(curl -s -X POST "$B/api/v1/folders/$DID/shares" -H "Content-Type: application/json" -b /tmp/zb5.jar -d '{}')
TF=$(echo "$S" | PY "import json,sys; print(json.load(sys.stdin)['url'].split('/')[-1])")
IN=$(curl -s "$B/api/v1/files?folder=$DID" -b /tmp/zb5.jar | PY "import json,sys; print(json.load(sys.stdin)['files'][0]['id'])")
CODE=$(curl -s -o /dev/null -w "%{http_code}" "$B/f/$TF/download?file=$IN")
check "$CODE" "200" "tải tệp trong thư mục chia sẻ"
OUT=$(curl -s "$B/api/v1/files" -b /tmp/zb5.jar | PY "import json,sys; print(json.load(sys.stdin)['files'][0]['id'])")
CODE=$(curl -s -o /dev/null -w "%{http_code}" "$B/f/$TF/download?file=$OUT")
check "$CODE" "404" "tệp ngoài cây chia sẻ bị chặn"

echo "== 9. Quota đầy: từ chối rõ ràng, không ghi rác =="
MYID=$(python3 -c "
import psycopg2
c = psycopg2.connect(host='/tmp', port=55432, user='zentbase', dbname='zentbase')
cur = c.cursor(); cur.execute('select id from users where username = %s', ('$U',)); print(cur.fetchone()[0])")
curl -s -X PUT "$B/api/v1/admin/members/$MYID/quota" -H "Content-Type: application/json" -b /tmp/zb5.jar -d '{"quota_bytes":1048576}' -o /dev/null
head -c 2097152 /dev/urandom > /tmp/s5-qua.bin
N0=$(curl -s "$B/api/v1/files" -b /tmp/zb5.jar | PY "import json,sys; print(len(json.load(sys.stdin)['files']))")
RES=$(curl -s -X POST "$B/api/v1/files" -b /tmp/zb5.jar -F "file=@/tmp/s5-qua.bin")
echo "$RES" | grep -q "vượt quota" && ok "thông báo vượt quota rõ ràng" || bad "thông báo quota: $RES"
N1=$(curl -s "$B/api/v1/files" -b /tmp/zb5.jar | PY "import json,sys; print(len(json.load(sys.stdin)['files']))")
check "$N1" "$N0" "không ghi rác sau khi bị từ chối"
curl -s -X PUT "$B/api/v1/admin/members/$MYID/quota" -H "Content-Type: application/json" -b /tmp/zb5.jar -d '{"quota_bytes":null}' -o /dev/null

echo "== 10. Thumbnail + UI web =="
python3 -c "
from PIL import Image
Image.new('RGB', (900, 600), (20, 130, 80)).save('/tmp/s5-thumb.png')" 2>/dev/null || \
python3 -c "
import struct, zlib
def png(w, h, rgb):
    def chunk(t, d):
        return struct.pack('>I', len(d)) + t + d + struct.pack('>I', zlib.crc32(t + d))
    raw = b''.join(b'\x00' + bytes(rgb) * w for _ in range(h))
    return b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', w, h, 8, 2, 0, 0, 0)) + chunk(b'IDAT', zlib.compress(raw)) + chunk(b'IEND', b'')
open('/tmp/s5-thumb.png', 'wb').write(png(900, 600, (20, 130, 80)))
"
R=$(curl -s -X POST "$B/api/v1/files" -b /tmp/zb5.jar -F "file=@/tmp/s5-thumb.png;type=image/png")
PID=$(echo "$R" | PY "import json,sys; print(json.load(sys.stdin)['file']['id'])" 2>/dev/null)
sleep 2
CODE=$(curl -s -o /tmp/s5th.png -w "%{http_code}" "$B/api/v1/files/$PID/thumbnail" -b /tmp/zb5.jar)
check "$CODE" "200" "endpoint thumbnail trả ảnh"
python3 -c "
from PIL import Image
im = Image.open('/tmp/s5-th.png' if False else '/tmp/s5th.png')
assert im.width <= 512 and im.height <= 512, 'kích thước thumbnail'
print('ok')" 2>/dev/null && ok "thumbnail ≤ 512px" || bad "thumbnail"
curl -s "$B/app/files/$PID" -b /tmp/zb5.jar | grep -q "preview-image" && ok "trang preview ảnh" || bad "preview ảnh"
echo "tải từ web UI" > /tmp/s5-web.txt
CODE=$(curl -s -X POST "$B/app/files/upload" -b /tmp/zb5.jar -F "file=@/tmp/s5-web.txt;type=text/plain" -o /dev/null -w "%{http_code}")
check "$CODE" "303" "upload qua form web"
curl -s "$B/app/files" -b /tmp/zb5.jar | grep -q "s5-web.txt" && ok "tệp web hiện trong kho" || bad "tệp web"

echo "== 11. Audit đã ghi đủ nhịp =="
ACTS=$(python3 -c "
import psycopg2
c = psycopg2.connect(host='/tmp', port=55432, user='zentbase', dbname='zentbase')
cur = c.cursor()
cur.execute(\"select action, count(*) from audit_log where action like 'file.%' or action like 'folder.%' group by action order by 1\")
print(', '.join(f'{a}x{n}' for a, n in cur.fetchall()))")
echo "  $ACTS"
echo "$ACTS" | grep -q "file.uploaded" && echo "$ACTS" | grep -q "file.shared" && echo "$ACTS" | grep -q "folder.trashed" && ok "audit đủ loại hành động" || bad "audit thiếu hành động"

echo
echo "KẾT QUẢ: $PASS pass, $FAIL fail"
[ "$FAIL" = "0" ]
