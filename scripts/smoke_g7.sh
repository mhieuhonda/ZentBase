#!/usr/bin/env bash
# Smoke test G7 — cộng tác thời gian thực: SSE theo view, presence tự rời khi
# đóng tab, thay đổi bản ghi / cấu trúc đẩy trong ~1 giây, khóa mềm bản ghi,
# cảnh báo xung đột panel + last-write-wins khi ghi đè.
# Chạy chống server local 127.0.0.1:8080; không cần DB trắng.
set -u
B=http://127.0.0.1:8080
J() { curl -s -X "$1" "$B$2" -H "Content-Type: application/json" ${4:+-d "$4"} -b "$3"; }
PY() { python3 -c "$1"; }
PASS=0; FAIL=0
ok()  { echo "  PASS: $1"; PASS=$((PASS+1)); }
bad() { echo "  FAIL: $1"; FAIL=$((FAIL+1)); }
check(){ if [ "$1" = "$2" ]; then ok "$3"; else bad "$3 (mong đợi [$2] nhận [$1])"; fi; }

# Đợi một pattern xuất hiện trong file trong tối đa N giây; in thời gian chờ (ms).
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

echo "== 1. Hai người dùng cùng hệ thống =="
TS=$(date +%s)
A=g7a$TS
V=g7b$TS
curl -s -X POST "$B/register" -d "username=$A&email=$A@zentbase.dev&password=du-doan-roi-2026" -c /tmp/zb7a.jar -o /dev/null
curl -s -X POST "$B/register" -d "username=$V&email=$V@zentbase.dev&password=du-doan-roi-2026" -c /tmp/zb7b.jar -o /dev/null
curl -s "$B/app" -b /tmp/zb7a.jar | grep -q "ZentBase" && ok "A đăng nhập" || bad "A đăng nhập"
curl -s "$B/app" -b /tmp/zb7b.jar | grep -q "ZentBase" && ok "B đăng nhập" || bad "B đăng nhập"

echo "== 2. Base + bảng + bản ghi dùng chung =="
BID=$(J POST /api/v1/bases /tmp/zb7a.jar '{"name":"Vận hành G7"}' | PY "import json,sys; print(json.load(sys.stdin)['id'])")
T=$(J POST "/api/v1/bases/$BID/tables" /tmp/zb7a.jar '{
  "name":"Công việc",
  "fields":[
    {"key":"ten","name":"Tên việc","field_type":"single_line","is_primary":true,"required":true},
    {"key":"trang_thai","name":"Trạng thái","field_type":"single_select","config":{"options":["moi","dang_lam","xong"]}},
    {"key":"gio","name":"Giờ đăng ký","field_type":"number"}
  ]}')
TID=$(echo "$T" | PY "import json,sys; print(json.load(sys.stdin)['id'])")
[ -n "$TID" ] && ok "tạo bảng" || bad "tạo bảng: $T"
RID=$(J POST "/api/v1/tables/$TID/records" /tmp/zb7a.jar '{"data":{"ten":"Dựng kho hàng","trang_thai":"dang_lam","gio":9}}' | PY "import json,sys; print(json.load(sys.stdin)['id'])")
[ -n "$RID" ] && ok "tạo bản ghi" || bad "tạo bản ghi"
VIEW=$(J GET "/api/v1/tables/$TID/views" /tmp/zb7a.jar '' | PY "import json,sys; d=json.load(sys.stdin)['views']; print([v for v in d if v['view_type']=='grid'][0]['id'])")
[ -n "$VIEW" ] && ok "view grid mặc định: $VIEW" || bad "không có view grid"

echo "== 3. Hai trình duyệt mở cùng view (SSE) =="
rm -f /tmp/zb7-sseA.txt /tmp/zb7-sseB.txt
curl -s -N --max-time 90 "$B/app/views/$VIEW/events" -b /tmp/zb7a.jar > /tmp/zb7-sseA.txt 2>/dev/null &
SSEA=$!
curl -s -N --max-time 90 "$B/app/views/$VIEW/events" -b /tmp/zb7b.jar > /tmp/zb7-sseB.txt 2>/dev/null &
SSEB=$!
sleep 1
grep -q "event: hello" /tmp/zb7-sseA.txt && ok "A nhận hello từ SSE" || bad "A không nhận hello"
grep -q "event: hello" /tmp/zb7-sseB.txt && ok "B nhận hello từ SSE" || bad "B không nhận hello"
CONN_A=$(grep -A1 "event: hello" /tmp/zb7-sseA.txt | head -2 | tail -1 | sed 's/^data: //' | PY "import json,sys; print(json.load(sys.stdin)['conn_id'])")
CONN_B=$(grep -A1 "event: hello" /tmp/zb7-sseB.txt | head -2 | tail -1 | sed 's/^data: //' | PY "import json,sys; print(json.load(sys.stdin)['conn_id'])")
[ -n "$CONN_A" ] && [ -n "$CONN_B" ] && ok "hello kèm conn_id (A=$CONN_A B=$CONN_B)" || bad "thiếu conn_id"

echo "== 4. Presence: hai người cùng thấy nhau =="
grep -q "\"name\":\"$V\"" /tmp/zb7-sseA.txt && ok "A thấy B trong presence" || bad "A không thấy B"
grep -q "\"name\":\"$A\"" /tmp/zb7-sseB.txt && ok "B thấy A trong presence" || bad "B không thấy A"
N=$(grep -A1 "event: presence" /tmp/zb7-sseA.txt | tail -1 | sed 's/^data: //' | PY "import json,sys; print(len(json.load(sys.stdin)))")
check "$N" "2" "presence đếm đúng 2 người"

echo "== 5. Khóa mềm: B báo đang sửa bản ghi =="
curl -s -X POST "$B/app/views/$VIEW/presence" -b /tmp/zb7b.jar \
  --data-urlencode "record=$RID" --data-urlencode "conn=$CONN_B" -o /dev/null
MS=$(waitgrep /tmp/zb7-sseA.txt "\"editing\":\"$RID\"" 3) \
  && ok "A nhận tín hiệu B đang sửa bản ghi (${MS}ms)" \
  || bad "không nhận tín hiệu đang sửa"
# mạo danh kết nối của người khác bị bỏ qua
curl -s -X POST "$B/app/views/$VIEW/presence" -b /tmp/zb7b.jar \
  --data-urlencode "record=$RID" --data-urlencode "conn=$CONN_A" -o /dev/null
AFTER=$(grep -A1 "event: presence" /tmp/zb7-sseA.txt | tail -1 | sed 's/^data: //' | PY "import json,sys; d=json.load(sys.stdin); print([p['editing'] for p in d if p['name']=='$A'][0])")
check "$AFTER" "None" "mạo danh conn người khác không đổi presence"

echo "== 6. Sửa ô ở một phía hiện ở phía kia trong ~1 giây =="
T0=$(date +%s%3N)
curl -s -X POST "$B/app/views/$VIEW/records/$RID/cell/gio" -b /tmp/zb7b.jar --data-urlencode "value=11" -o /dev/null
MS=$(waitgrep /tmp/zb7-sseA.txt "\"kind\":\"updated\"" 5) && ok "A nhận sự kiện record updated" || bad "A không nhận record updated"
echo "  độ trễ đẩy sự kiện: ${MS}ms"
[ "$MS" -lt 1000 ] && ok "đẩy dưới 1 giây" || bad "đẩy chậm hơn 1 giây (${MS}ms)"
# dòng grid realtime trả đúng giá trị mới
ROW=$(curl -s "$B/app/views/$VIEW/rows/one?record_id=$RID" -b /tmp/zb7a.jar)
echo "$ROW" | grep -q ">11<" && ok "fragment dòng grid hiện giá trị mới" || bad "fragment dòng: $ROW"
echo "$ROW" | grep -q "data-record-id=\"$RID\"" && ok "dòng fragment gắn data-record-id" || bad "thiếu data-record-id"

echo "== 7. Tạo / xoá / khôi phục đẩy đúng loại sự kiện =="
RID2=$(J POST "/api/v1/tables/$TID/records" /tmp/zb7b.jar '{"data":{"ten":"Nạp kho","trang_thai":"moi","gio":8}}' | PY "import json,sys; print(json.load(sys.stdin)['id'])")
MS=$(waitgrep /tmp/zb7-sseA.txt "\"kind\":\"created\"" 5) && ok "A nhận record created (${MS}ms)" || bad "A không nhận record created"
ROW2=$(curl -s "$B/app/views/$VIEW/rows/one?record_id=$RID2" -b /tmp/zb7a.jar)
echo "$ROW2" | grep -q "Nạp kho" && ok "dòng mới hiện được ở phía A" || bad "dòng mới: $ROW2"
curl -s -X POST "$B/app/views/$VIEW/records/$RID2/trash" -b /tmp/zb7b.jar -o /dev/null
MS=$(waitgrep /tmp/zb7-sseA.txt "\"kind\":\"trashed\"" 5) && ok "A nhận record trashed (${MS}ms)" || bad "A không nhận record trashed"
CODE=$(curl -s -o /dev/null -w "%{http_code}" "$B/app/views/$VIEW/rows/one?record_id=$RID2" -b /tmp/zb7a.jar)
check "$CODE" "204" "bản ghi đã xoá không còn dòng cho view sống"
TR=$(curl -s "$B/app/views/$VIEW/rows/one?record_id=$RID2&trash=1" -b /tmp/zb7a.jar)
echo "$TR" | grep -q "Nạp kho" && ok "dòng bản ghi xoá hiện ở thùng rác" || bad "thùng rác realtime"

echo "== 8. Đồng bộ cấu trúc: thêm cột đẩy ngay =="
curl -s -X POST "$B/api/v1/tables/$TID/fields" -H "Content-Type: application/json" -b /tmp/zb7b.jar \
  -d '{"key":"nguoi_giao","name":"Người giao","field_type":"single_line"}' -o /dev/null
MS=$(waitgrep /tmp/zb7-sseA.txt "event: structure" 5) && ok "A nhận sự kiện cấu trúc (${MS}ms)" || bad "A không nhận sự kiện cấu trúc"

echo "== 9. Đóng tab B: presence tự rời =="
kill $SSEB 2>/dev/null
LEFT=1
for i in $(seq 1 40); do
  N=$(grep -A1 "event: presence" /tmp/zb7-sseA.txt | tail -1 | sed 's/^data: //' | PY "import json,sys; d=json.load(sys.stdin); print(1 if any(p['name']=='$V' for p in d) else 0)" 2>/dev/null || echo 1)
  [ "$N" = "0" ] && { LEFT=0; break; }
  sleep 0.5
done
[ "$LEFT" = "0" ] && ok "B tự rời presence sau khi đóng kết nối" || bad "B vẫn còn trong presence"
N=$(grep -A1 "event: presence" /tmp/zb7-sseA.txt | tail -1 | sed 's/^data: //' | PY "import json,sys; print(len(json.load(sys.stdin)))")
check "$N" "1" "presence còn đúng 1 người"

echo "== 10. Cảnh báo xung đột panel + last-write-wins =="
PANEL=$(curl -s "$B/app/views/$VIEW/records/$RID/panel" -b /tmp/zb7a.jar -H "HX-Request: true")
echo "$PANEL" | grep -q "expected_modified" && ok "panel gửi baseline modified_at" || bad "panel thiếu expected_modified"
BASE=$(echo "$PANEL" | grep -o 'name="expected_modified" value="[^"]*"' | sed 's/.*value="//; s/"$//')
[ -n "$BASE" ] && ok "đọc được baseline" || bad "baseline rỗng"
# B sửa bản ghi sau khi A mở panel
curl -s -X PUT "$B/api/v1/tables/$TID/records/$RID" -H "Content-Type: application/json" -b /tmp/zb7b.jar \
  -d '{"data":{"ten":"Dựng kho hàng (B sửa)"}}' -o /dev/null
# A lưu với baseline cũ → 409 cảnh báo, không ghi
CODE=$(curl -s -o /tmp/zb7-conflict.html -w "%{http_code}" -X POST "$B/app/views/$VIEW/records/$RID/panel" \
  -b /tmp/zb7a.jar -H "HX-Request: true" \
  --data-urlencode "ten=Dựng kho hàng (A đè)" --data-urlencode "trang_thai=dang_lam" --data-urlencode "gio=11" \
  --data-urlencode "expected_modified=$BASE")
check "$CODE" "409" "lưu với baseline cũ trả 409"
grep -q "Ghi đè" /tmp/zb7-conflict.html && ok "panel cảnh báo kèm nút ghi đè" || bad "thiếu nút ghi đè"
NAME=$(J GET "/api/v1/tables/$TID/records/$RID" /tmp/zb7a.jar '' | PY "import json,sys; print(json.load(sys.stdin)['data']['ten'])")
check "$NAME" "Dựng kho hàng (B sửa)" "dữ liệu không bị ghi đè khi chưa xác nhận"
# A xác nhận ghi đè → last-write-wins
curl -s -X POST "$B/app/views/$VIEW/records/$RID/panel" -b /tmp/zb7a.jar \
  --data-urlencode "ten=Dựng kho hàng (A đè)" --data-urlencode "trang_thai=dang_lam" --data-urlencode "gio=11" \
  --data-urlencode "expected_modified=$BASE" --data-urlencode "force=1" -o /dev/null
NAME=$(J GET "/api/v1/tables/$TID/records/$RID" /tmp/zb7a.jar '' | PY "import json,sys; print(json.load(sys.stdin)['data']['ten'])")
check "$NAME" "Dựng kho hàng (A đè)" "ghi đè (last-write-wins) thành công"

echo "== 11. Nối lại sau đứt kết nối không lệch dữ liệu =="
kill $SSEA 2>/dev/null
sleep 0.3
curl -s -X POST "$B/app/views/$VIEW/records/$RID/cell/gio" -b /tmp/zb7b.jar --data-urlencode "value=15" -o /dev/null
sleep 0.5
rm -f /tmp/zb7-sseA2.txt
curl -s -N --max-time 4 "$B/app/views/$VIEW/events" -b /tmp/zb7a.jar > /tmp/zb7-sseA2.txt 2>/dev/null &
SSEA2=$!
sleep 1.5
GIO=$(J GET "/api/v1/tables/$TID/records/$RID" /tmp/zb7a.jar '' | PY "import json,sys; print(json.load(sys.stdin)['data']['gio'])")
check "$GIO" "15" "giá trị mới nhất sau khi nối lại"
ROW=$(curl -s "$B/app/views/$VIEW/rows/one?record_id=$RID" -b /tmp/zb7a.jar)
echo "$ROW" | grep -q ">15<" && ok "dòng realtime khớp dữ liệu mới nhất" || bad "dòng realtime lệch: $ROW"
kill $SSEA2 2>/dev/null

echo
echo "KẾT QUẢ: $PASS pass, $FAIL fail"
[ "$FAIL" = "0" ]
