#!/usr/bin/env bash
# Smoke test 2.0-G14 — Chat nội bộ.
# Tiêu chí: (1) hai trình duyệt nhắn tin thấy nhau trong ~1 giây, presence
# đúng người đang gõ; (2) phòng riêng tư: dump DB không đọc được nội dung;
# (3) tìm kiếm không trả tin nhắn của phòng người dùng không có quyền xem.
# Yêu cầu server chạy ở 127.0.0.1:8080; psql + python3 (cryptography) trong PATH.
set -u
B=http://127.0.0.1:8080
DB="${ZB_DB_URL:-postgres://zentbase:zentbase@127.0.0.1:5432/zentbase}"
PASS=0; FAIL=0
ok(){ echo "  PASS: $1"; PASS=$((PASS+1)); }
bad(){ echo "  FAIL: $1"; FAIL=$((FAIL+1)); }
JQ(){ python3 -c "import json,sys; print(json.load(sys.stdin).get(sys.argv[1],''))" "$1"; }

# Đợi một pattern xuất hiện trong file tối đa N giây; in thời gian chờ (ms).
waitgrep() { # file pattern max_s
  local f="$1" pat="$2" max="${3:-5}" t0 now
  t0=$(date +%s%3N)
  while true; do
    grep -q "$pat" "$f" 2>/dev/null && { echo $(( $(date +%s%3N) - t0 )); return 0; }
    now=$(date +%s%3N)
    [ $(( now - t0 )) -gt $(( max * 1000 )) ] && return 1
    sleep 0.1
  done
}

UA=g14a$RANDOM; UB=g14b$RANDOM; UC=g14c$RANDOM
for U in $UA $UB $UC; do
  curl -s -X POST "$B/register" -d "username=$U&email=$U@zentbase.dev&password=du-doan-roi-2026" -c /tmp/z14_$U.jar -o /dev/null
done
CA=$(curl -s "$B/app/chat" -b /tmp/z14_$UA.jar | grep -oP 'zb_csrf" value="\K[0-9a-f]+' | head -1)

echo "== 1. Phòng 1-1, gửi và đọc khi JS tắt =="
curl -s -X POST "$B/app/chat" -d "kind=direct&username=$UB&zb_csrf=$CA" -b /tmp/z14_$UA.jar -D /tmp/z14r.h -o /dev/null
ROOM=$(grep -i '^location' /tmp/z14r.h | grep -oP 'rooms/\K[0-9a-f-]+')
[ -n "$ROOM" ] && ok "tạo phòng 1-1" || bad "không tạo được phòng 1-1"
curl -s -X POST "$B/app/chat/rooms/$ROOM/messages" -d "body=chao-ban-2026&zb_csrf=$CA" -b /tmp/z14_$UA.jar -o /dev/null
curl -s "$B/app/chat/rooms/$ROOM" -b /tmp/z14_$UB.jar | grep -q "chao-ban-2026" && ok "phòng render đọc được khi JS tắt" || bad "không đọc được tin khi JS tắt"
# Người ngoài phòng không mở được.
OUT=$(curl -s "$B/app/chat/rooms/$ROOM" -b /tmp/z14_$UC.jar -o /dev/null -w "%{http_code}")
[ "$OUT" = "404" ] && ok "người ngoài phòng không thấy phòng" || bad "phòng lộ cho người ngoài ($OUT)"

echo "== 2. Hai trình duyệt realtime qua SSE, dưới 1 giây =="
rm -f /tmp/z14-sseA.txt /tmp/z14-sseB.txt
curl -s -N --max-time 90 "$B/app/chat/rooms/$ROOM/events" -b /tmp/z14_$UA.jar > /tmp/z14-sseA.txt 2>/dev/null &
curl -s -N --max-time 90 "$B/app/chat/rooms/$ROOM/events" -b /tmp/z14_$UB.jar > /tmp/z14-sseB.txt 2>/dev/null &
sleep 1
grep -q "event: hello" /tmp/z14-sseA.txt && ok "A nhận hello từ SSE" || bad "A không nhận hello"
grep -q "event: hello" /tmp/z14-sseB.txt && ok "B nhận hello từ SSE" || bad "B không nhận hello"
CONNB=$(grep -A1 "event: hello" /tmp/z14-sseB.txt | tail -1 | sed 's/^data: //' | python3 -c "import json,sys; print(json.load(sys.stdin)['conn_id'])")
T0=$(date +%s%3N)
curl -s -X POST "$B/app/chat/rooms/$ROOM/messages" -d "body=realtime-2026&zb_csrf=$CA" -b /tmp/z14_$UA.jar -o /dev/null
MS=$(waitgrep /tmp/z14-sseB.txt "event: message" 5)
if [ -n "$MS" ] && [ "$MS" -lt 1000 ]; then ok "B nhận sự kiện message trong ${MS}ms (< 1s)"; else bad "độ trễ tới B: ${MS}ms"; fi
curl -s -X POST "$B/app/chat/rooms/$ROOM/typing" -d "conn=$CONNB&typing=1" -b /tmp/z14_$UB.jar -o /dev/null
TP=$(waitgrep /tmp/z14-sseA.txt '"typing":true' 5)
[ -n "$TP" ] && ok "A thấy B đang gõ sau ${TP}ms (presence)" || bad "không có tín hiệu đang gõ"

echo "== 3. Mention, kênh gắn base, đã xem / chưa đọc =="
curl -s -X POST "$B/app/chat/rooms/$ROOM/messages" -d "body=oi @$UB xem giup&zb_csrf=$CA" -b /tmp/z14_$UA.jar -o /dev/null
N=$(psql "$DB" -tAc "select count(*) from notifications n join users u on u.id=n.user_id where u.username='$UB' and n.kind='chat_mention' and n.body like '%@$UA nhắc%'")
[ "$N" -ge 1 ] && ok "@mention tạo thông báo cho người được nhắc" || bad "mention không tạo thông báo"
# psql >= 18 in thêm command tag "INSERT 0 1" khi lệnh có RETURNING —
# lấy dòng đầu để base_id chỉ còn uuid.
BASE=$(psql "$DB" -tAc "insert into bases (name, owner_id) values ('Base G14 $RANDOM', (select id from users where username='$UA')) returning id" | head -1)
curl -s -X POST "$B/app/chat" -d "kind=channel&name=thong-bao&base_id=$BASE&zb_csrf=$CA" -b /tmp/z14_$UA.jar -D /tmp/z14ch.h -o /dev/null
CH=$(grep -i '^location' /tmp/z14ch.h | grep -oP 'rooms/\K[0-9a-f-]+')
[ -n "$CH" ] && ok "tạo kênh gắn base" || bad "không tạo được kênh"
curl -s -X POST "$B/app/chat/rooms/$CH/messages" -d "body=kenh-cong-khai-2026&zb_csrf=$CA" -b /tmp/z14_$UA.jar -o /dev/null
# B mở kênh: tự vào thành thành viên, đọc được, mốc đã xem cập nhật.
CB=$(curl -s "$B/app/chat/rooms/$CH" -b /tmp/z14_$UB.jar | grep -oP 'zb_csrf" value="\K[0-9a-f]+' | head -1)
curl -s "$B/app/chat/rooms/$CH" -b /tmp/z14_$UB.jar | grep -q "kenh-cong-khai-2026" && ok "kênh mở cho người dùng khác của base" || bad "kênh không mở"
MEMB=$(psql "$DB" -tAc "select count(*) from chat_room_members m join users u on u.id=m.user_id where m.room_id='$CH' and u.username='$UB'")
[ "$MEMB" -ge 1 ] && ok "mở kênh lần đầu tự ghi thành viên (mốc đã xem)" || bad "không có hàng thành viên"
BADGE0=$(curl -s "$B/app/chat/badge" -b /tmp/z14_$UC.jar | grep -oP '>\K[0-9]+' | head -1)
[ -n "$BADGE0" ] && [ "$BADGE0" -ge 1 ] && ok "badge chat đếm tin chưa đọc của kênh" || bad "badge kênh: $BADGE0"
curl -s "$B/app/chat/rooms/$CH" -b /tmp/z14_$UC.jar -o /dev/null
BADGE1=$(curl -s "$B/app/chat/badge" -b /tmp/z14_$UC.jar | grep -oP '>\K[0-9]+' | head -1)
[ -z "$BADGE1" ] || [ "$BADGE1" = "0" ] && ok "mở phòng xong hết chưa đọc" || bad "badge sau khi mở: $BADGE1"

echo "== 4. Tìm kiếm FTS lọc quyền trước khi trả kết quả =="
HITSA=$(curl -s "$B/app/chat/search?q=realtime" -b /tmp/z14_$UA.jar | grep -c "realtime-2026")
[ "$HITSA" -ge 1 ] && ok "A tìm thấy tin trong phòng của A" || bad "A không tìm thấy"
HITSC=$(curl -s "$B/app/chat/search?q=chao-ban" -b /tmp/z14_$UC.jar | grep -c "chao-ban-2026")
[ "$HITSC" -eq 0 ] && ok "C không nhận được tin phòng C không có quyền" || bad "lộ tin phòng riêng qua tìm kiếm"
HITSK=$(curl -s "$B/app/chat/search?q=kenh" -b /tmp/z14_$UC.jar | grep -c "kenh-cong-khai")
[ "$HITSK" -ge 1 ] && ok "kênh công khai tìm được cho mọi người" || bad "kênh không tìm được"

echo "== 5. Phòng riêng tư E2EE: server chỉ thấy ciphertext =="
curl -s -X POST "$B/app/chat" -d "kind=group&name=Rieng-tu-14&members=$UB&zb_csrf=$CA" -b /tmp/z14_$UA.jar -D /tmp/z14g.h -o /dev/null
GR=$(grep -i '^location' /tmp/z14g.h | grep -oP 'rooms/\K[0-9a-f-]+')
# Thiết bị E2EE cho A và B (giống luồng G13, khoá sinh bằng python).
cat > /tmp/z14_dev.py <<'PYEOF'
import base64, json, sys
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa
k = rsa.generate_private_key(public_exponent=65537, key_size=2048)
n = k.public_key().public_numbers().n.to_bytes(256, "big")
open(sys.argv[1], "w").write(json.dumps({
  "pem": k.public_key().public_bytes(serialization.Encoding.PEM, serialization.PublicFormat.SubjectPublicKeyInfo).decode(),
  "jwk": json.dumps({"kty":"RSA","n":base64.urlsafe_b64encode(n).decode(),"e":"AQAB"}),
}))
PYEOF
python3 /tmp/z14_dev.py /tmp/z14_devA.json
python3 /tmp/z14_dev.py /tmp/z14_devB.json
JWKA=$(python3 -c "import json; print(json.load(open('/tmp/z14_devA.json'))['jwk'])")
JWKB=$(python3 -c "import json; print(json.load(open('/tmp/z14_devB.json'))['jwk'])")
REGA=$(curl -s -X POST "$B/api/v1/e2ee/devices" -H "Content-Type: application/json" -b /tmp/z14_$UA.jar -d "{\"label\":\"DevA\",\"public_jwk\":$(python3 -c "import json,sys; print(json.dumps(sys.argv[1]))" "$JWKA"),\"backup_acknowledged\":true,\"backup_blob\":\"{}\"}")
REGB=$(curl -s -X POST "$B/api/v1/e2ee/devices" -H "Content-Type: application/json" -b /tmp/z14_$UB.jar -d "{\"label\":\"DevB\",\"public_jwk\":$(python3 -c "import json,sys; print(json.dumps(sys.argv[1]))" "$JWKB"),\"backup_acknowledged\":true,\"backup_blob\":\"{}\"}")
DEVA=$(echo "$REGA" | JQ id); DEVB=$(echo "$REGB" | JQ id)
[ -n "$DEVA" ] && ok "thiết bị A đăng ký khoá" || bad "đăng ký thiết bị A: $REGA"
[ -n "$DEVB" ] && ok "thiết bị B đăng ký khoá" || bad "đăng ký thiết bị B: $REGB"
curl -s -X POST "$B/api/v1/e2ee/devices/$DEVB/verify" -H "Content-Type: application/json" -b /tmp/z14_$UA.jar -d '{}' -o /dev/null
SPACE=$(curl -s -X POST "$B/api/v1/e2ee/spaces" -H "Content-Type: application/json" -b /tmp/z14_$UA.jar -d "{\"kind\":\"chat\",\"space_id\":\"$GR\"}")
SID=$(echo "$SPACE" | JQ space_id)
[ -n "$SID" ] && ok "bật E2EE cho phòng chat (kind chat)" || bad "space chat: $SPACE"
# Manager bọc DEK cho cả hai thiết bị (ciphertext do client tạo).
W1=$(curl -s -X POST "$B/api/v1/e2ee/wrapped-deks" -H "Content-Type: application/json" -b /tmp/z14_$UA.jar -d "{\"space_id\":\"$SID\",\"device_id\":\"$DEVA\",\"ciphertext\":\"d3JhcHBlZC1B\",\"generation\":1}")
W2=$(curl -s -X POST "$B/api/v1/e2ee/wrapped-deks" -H "Content-Type: application/json" -b /tmp/z14_$UA.jar -d "{\"space_id\":\"$SID\",\"device_id\":\"$DEVB\",\"ciphertext\":\"d3JhcHBlZC1C\",\"generation\":1}")
echo "$W1$W2" | grep -q stored && ok "manager bọc DEK cho thiết bị thành viên" || bad "wrapped-dek: $W1 $W2"
WL=$(curl -s "$B/api/v1/e2ee/wrapped-deks?space_id=$SID" -b /tmp/z14_$UB.jar | python3 -c "import json,sys; print(len(json.load(sys.stdin)['wrapped_deks']))")
[ "$WL" -ge 2 ] && ok "thành viên đọc được wrapped-deks để mở khoá ($WL bản)" || bad "B không đọc được wrapped-deks"
# B (không phải manager) không được đẩy wrapped-dek.
WNO=$(curl -s -X POST "$B/api/v1/e2ee/wrapped-deks" -H "Content-Type: application/json" -b /tmp/z14_$UB.jar -d "{\"space_id\":\"$SID\",\"device_id\":\"$DEVB\",\"ciphertext\":\"YXRhY2g\",\"generation\":1}")
echo "$WNO" | grep -q "error" && ok "thành viên thường không tự bọc được DEK" || bad "wrapped-dek cho phép sai quyền: $WNO"
ENC_CT=$(python3 -c "import base64; print(base64.b64encode(b'bi-mat-e2ee-2026').decode())")
IVV=$(python3 -c "import base64; print(base64.b64encode(b'nonce1234567').decode())")
curl -s -X POST "$B/app/chat/rooms/$GR/messages" -d "body=&body_enc=$ENC_CT&iv=$IVV&zb_csrf=$CA" -b /tmp/z14_$UA.jar -o /dev/null
BODYDB=$(psql "$DB" -tAc "select body from chat_messages where room_id='$GR' and body_enc is not null limit 1")
[ -z "$BODYDB" ] && ok "body trong DB rỗng — server không thấy plaintext" || bad "body lộ: $BODYDB"
if psql "$DB" -tAc "select body_enc, iv from chat_messages where room_id='$GR'" | grep -q "bi-mat-e2ee-2026"; then bad "plaintext lộ trong ciphertext"; else ok "ciphertext không chứa plaintext"; fi
if pg_dump "$DB" 2>/dev/null | grep -q "bi-mat-e2ee-2026"; then bad "pg_dump lộ nội dung"; else ok "pg_dump toàn DB không suy ra được nội dung"; fi
ENCS=$(curl -s "$B/app/chat/search?q=bi-mat-e2ee" -b /tmp/z14_$UA.jar | grep -c "bi-mat-e2ee-2026")
[ "$ENCS" -eq 0 ] && ok "FTS không trả nội dung phòng riêng tư" || bad "lộ nội dung mã hoá qua tìm kiếm"
curl -s -X POST "$B/app/chat/rooms/$GR/messages" -d "body=plaintext-khong-duoc&zb_csrf=$CA" -b /tmp/z14_$UA.jar -D /tmp/z14p.h -o /dev/null
psql "$DB" -tAc "select count(*) from chat_messages where body='plaintext-khong-duoc'" | grep -q 0 && ok "phòng riêng tư từ chối tin plaintext" || bad "chấp nhận plaintext ở phòng riêng"

echo "== 6. Sửa trong 5 phút, xoá mềm =="
MID=$(psql "$DB" -tAc "select id from chat_messages where room_id='$ROOM' and body='realtime-2026' limit 1")
EDIT=$(curl -s -X POST "$B/app/chat/rooms/$ROOM/messages/$MID/edit" -H "HX-Request: true" -d "body=realtime-2026-da-sua&zb_csrf=$CA" -b /tmp/z14_$UA.jar)
echo "$EDIT" | grep -q "realtime-2026-da-sua" && ok "sửa tin trong 5 phút trả dòng mới" || bad "sửa: $EDIT"
curl -s -X POST "$B/app/chat/rooms/$ROOM/messages/$MID/delete" -H "HX-Request: true" -d "zb_csrf=$CA" -b /tmp/z14_$UA.jar -o /tmp/z14del.html
grep -q "chat-msg" /tmp/z14del.html && ok "xoá mềm trả dòng đã xoá" || bad "xoá không trả dòng"
DELM=$(psql "$DB" -tAc "select deleted_at is not null from chat_messages where id='$MID'")
[ "$DELM" = "t" ] && ok "xoá mềm, không mất dòng" || bad "không đánh dấu xoá"

echo
echo "PASS=$PASS FAIL=$FAIL"
[ "$FAIL" -eq 0 ] && echo "G14 OK — Chat nội bộ đạt tiêu chí nghiệm thu" || echo "G14 CÒN LỖI"
