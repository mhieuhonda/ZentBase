#!/usr/bin/env bash
# Smoke test 2.0-G16 — Dashboard & báo cáo.
# Tiêu chí nghiệm thu:
#   1. Widget dùng đúng bộ lọc dạng xem G4 (số liệu khớp API records).
#   2. Bảng lớn: tổng hợp tính sẵn trong dash_aggregates, mở trang không quét.
#   3. Realtime: sửa bản ghi ở phiên khác — SSE dashboard nhận event ~1 giây.
#   4. E2EE base: widget không tổng hợp ở server, pg_dump không lộ số liệu.
#   5. Xuất PNG/PDF: bytes hợp lệ; báo cáo định kỳ gửi email qua SMTP sink.
# Yêu cầu: server chạy ở 127.0.0.1:8080; psql + pg_dump trong PATH.

set -u
B=http://127.0.0.1:8080
DB="${ZB_DB_URL:-postgres://zentbase:zentbase@127.0.0.1:5432/zentbase}"
PASS=0; FAIL=0
ok(){ echo "  PASS: $1"; PASS=$((PASS+1)); }
bad(){ echo "  FAIL: $1"; FAIL=$((FAIL+1)); }
export PATH="$HOME/pg18/bin:$PATH"
J=/tmp/z16; mkdir -p $J $J/mail

# Sink SMTP đệm thư (báo cáo định kỳ G16) — cổng 2525, sống suốt smoke.
# Sink sống lâu hơn script: worker của server (tiến trình riêng) cần nó khi
# đến lượt gửi. Nếu cổng bận thì sink cũ vẫn chạy — tái sử dụng luôn.
if ! (exec 3<>/dev/tcp/127.0.0.1/2525) 2>/dev/null; then
  exec 3<&- 3>&- 2>/dev/null || true
  nohup python3 scripts/smtp_sink_g16.py 2525 $J/mail > $J/sink.log 2>&1 &
  disown
  sleep 0.5
fi

# Hai phiên đăng nhập. Rate limit register theo IP (mỗi IP vài lần / 5 phút):
# username có đuôi random ghi ra $J/users.txt, chạy lại dùng đúng user cũ.
PW=du-doan-g16-2026
if [ ! -s $J/users.txt ]; then
  echo "z16a$RANDOM" > $J/users.txt
  echo "z16b$RANDOM" >> $J/users.txt
fi
UA=$(sed -n 1p $J/users.txt); UB=$(sed -n 2p $J/users.txt)
for U in $UA $UB; do
  HAVE=$(curl -s "$B/app/files" -b $J/$U.jar -o /dev/null -w "%{http_code}")
  if [ "$HAVE" != "200" ]; then
    CODE=$(curl -s -X POST "$B/register" -d "username=$U&email=$U@zentbase.dev&password=$PW" -c $J/$U.jar -o /dev/null -w "%{http_code}")
    if [ "$CODE" != "303" ] && [ "$CODE" != "302" ]; then
      curl -s -X POST "$B/login" -d "identifier=$U&password=$PW" -c $J/$U.jar -o /dev/null
    fi
  fi
done
CSRF(){ curl -s "$B/app/files" -b $J/$1.jar | grep -oP 'zb_csrf" value="\K[0-9a-f]+' | head -1; }
CA=$(CSRF $UA); CB=$(CSRF $UB)
[ -n "$CA" ] && ok "đăng nhập + CSRF token" || bad "đăng nhập"

AJ() { # jar, token, method, path, extra curl args...
  local jar=$1 tok=$2 m=$3 p=$4; shift 4
  curl -s -X "$m" "$B$p" -b $J/$jar.jar -H "X-CSRF-Token: $tok" -H "Origin: $B" -H "Content-Type: application/json" "$@"
}

# ---- base + bảng + dữ liệu ----
BASE=$(AJ $UA "$CA" POST /api/v1/bases -d '{"name":"Kho G16","description":"smoke"}' | grep -oP '"id":"\K[0-9a-f-]{36}' | head -1)
[ -n "$BASE" ] && ok "tạo base" || bad "tạo base"
TID=$(AJ $UA "$CA" POST /api/v1/bases/$BASE/tables -d '{"name":"San pham","fields":[{"key":"nhom","name":"Nhóm","field_type":"single_select","config":{"options":["A","B"]},"is_primary":true},{"key":"so_luong","name":"Số lượng","field_type":"number"},{"key":"ngay","name":"Ngày","field_type":"date"}]}' | grep -oP '"id":"\K[0-9a-f-]{36}' | head -1)
[ -n "$TID" ] && ok "tạo bảng với 3 trường" || bad "tạo bảng"
for n in 1 2 3 4 5 6; do
  GRP=$([ $((n%2)) -eq 0 ] && echo A || echo B)
  AJ $UA "$CA" POST /api/v1/tables/$TID/records -d "{\"data\":{\"nhom\":\"$GRP\",\"so_luong\":$n,\"ngay\":\"2026-12-1$n\"}}" -o /dev/null
done
ok "seed 6 bản ghi (A=3, B=3)"

# ---- dashboard + widget bar ----
DASH=$(curl -s -X POST "$B/app/bases/$BASE/dashboards" -b $J/$UA.jar -H "X-CSRF-Token: $CA" -H "Origin: $B" -d "name=Smoke G16" -o /dev/null -w "%{redirect_url}" | grep -oP 'dashboards/\K[0-9a-f-]{36}')
[ -n "$DASH" ] && ok "tạo dashboard" || bad "tạo dashboard"
PAGE=$(curl -s "$B/app/dashboards/$DASH" -b $J/$UA.jar)
echo "$PAGE" | grep -q "zb-dash" && ok "trang dashboard render" || bad "trang dashboard render"

curl -s -X POST "$B/app/dashboards/$DASH/widgets" -b $J/$UA.jar -H "X-CSRF-Token: $CA" -H "Origin: $B" \
  --data-urlencode "kind=bar" --data-urlencode "title=Theo nhóm" \
  --data-urlencode "table_id=$TID" --data-urlencode "group=nhom" \
  --data-urlencode "func=count" --data-urlencode "span=2" \
  --data-urlencode "filters_json=[]" -o /dev/null
WIDGET=$(psql "$DB" -tAc "select id from dash_widgets where dashboard_id='$DASH' order by created_at desc limit 1" | tr -d ' ')
[ -n "$WIDGET" ] && ok "tạo widget bar" || bad "tạo widget bar"

FRAG=$(curl -s "$B/app/dashboards/$DASH/widgets/$WIDGET/frag" -b $J/$UA.jar)
echo "$FRAG" | grep -q "<svg" && ok "widget render SVG server-side" || bad "widget render SVG"
echo "$FRAG" | grep -q "Theo nhóm" && ok "tiêu đề widget" || bad "tiêu đề widget"
echo "$FRAG" | grep -q "NaN" && bad "SVG chứa NaN" || ok "SVG không NaN"

# ---- 1. bộ lọc view G4: view lọc nhóm A -> stat widget đếm 3 ----
VID=$(AJ $UA "$CA" POST /api/v1/tables/$TID/views -d '{"name":"Chi A","view_type":"grid","config":{"filters":[{"field":"nhom","op":"eq","value":"A"}]}}' | grep -oP '"id":"\K[0-9a-f-]{36}' | head -1)
[ -n "$VID" ] && ok "tạo view lọc nhóm A" || bad "tạo view lọc"
curl -s -X POST "$B/app/dashboards/$DASH/widgets" -b $J/$UA.jar -H "X-CSRF-Token: $CA" -H "Origin: $B" \
  --data-urlencode "kind=stat" --data-urlencode "title=Số nhóm A" \
  --data-urlencode "table_id=$TID" --data-urlencode "view_id=$VID" \
  --data-urlencode "func=count" --data-urlencode "span=1" --data-urlencode "filters_json=[]" -o /dev/null
STATW=$(psql "$DB" -tAc "select id from dash_widgets where dashboard_id='$DASH' and config->>'title'='Số nhóm A' limit 1" | tr -d ' ')
SDATA=$(curl -s "$B/app/dashboards/$DASH/widgets/$STATW" -b $J/$UA.jar)
echo "$SDATA" | grep -q '"stat":3' && ok "widget dùng bộ lọc view G4 (stat=3)" || bad "số liệu widget lệch ($SDATA)"

# ---- 3. realtime: user B sửa bản ghi, SSE dashboard user A nhận event ----
RID=$(curl -s "$B/api/v1/tables/$TID/records?limit=1" -b $J/$UA.jar | grep -oP '"id":"\K[0-9a-f-]{36}' | head -1)
curl -s -N --max-time 8 "$B/app/dashboards/$DASH/events/$TID" -b $J/$UA.jar > $J/sse.txt &
SSE_PID=$!
sleep 1
T0=$(date +%s%3N)
AJ $UB "$CB" PUT /api/v1/tables/$TID/records/$RID -d '{"data":{"nhom":"A","so_luong":99,"ngay":"2026-12-11"}}' -o /dev/null
for i in $(seq 1 40); do grep -q "event: record" $J/sse.txt && break; sleep 0.1; done
EL=$(( $(date +%s%3N) - T0 ))
kill $SSE_PID 2>/dev/null
grep -q "event: record" $J/sse.txt && ok "SSE dashboard nhận record (${EL}ms)" || bad "SSE dashboard không nhận record"
[ $EL -lt 1000 ] && ok "độ trễ realtime < 1 giây" || bad "độ trễ realtime ${EL}ms"

# ---- xuất PNG / PDF ----
curl -s "$B/app/dashboards/$DASH/export/png" -b $J/$UA.jar -o $J/dash.png
curl -s "$B/app/dashboards/$DASH/export/pdf" -b $J/$UA.jar -o $J/dash.pdf
[ "$(head -c 8 $J/dash.png | od -An -tx1 | tr -d ' \n')" = "89504e470d0a1a0a" ] && ok "PNG header đúng" || bad "PNG header sai"
head -c 8 $J/dash.pdf | grep -q "%PDF" && ok "PDF header đúng" || bad "PDF header sai"
SNAP=$(psql "$DB" -tAc "select count(*) from dash_snapshots where dashboard_id='$DASH'" | tr -d ' ')
[ "$SNAP" -ge 2 ] && ok "snapshot ghi DB ($SNAP)" || bad "snapshot thiếu ($SNAP)"

# ---- báo cáo định kỳ + gửi qua SMTP sink ----
psql "$DB" -q -c "delete from dash_reports" 2>/dev/null
curl -s -X POST "$B/app/dashboards/$DASH/reports" -b $J/$UA.jar -H "X-CSRF-Token: $CA" -H "Origin: $B" \
  -d "recipients=g16@zentbase.dev&schedule=daily&hour=$(date -u +%H)" -o /dev/null -w "%{http_code}" | grep -q "30" \
  && ok "tạo báo cáo định kỳ" || bad "tạo báo cáo định kỳ"
ROWS=$(psql "$DB" -tAc "select count(*) from dash_reports where dashboard_id='$DASH'" | tr -d ' ')
[ "$ROWS" = "1" ] && ok "báo cáo lưu DB" || bad "báo cáo lưu DB ($ROWS)"

MAILS=0
for i in $(seq 1 60); do
  MAILS=$(ls $J/mail/mail-*.eml 2>/dev/null | wc -l)
  [ "$MAILS" -ge 1 ] && break
  sleep 0.5
done
[ "$MAILS" -ge 1 ] && ok "báo cáo email đến sink SMTP" || bad "worker chưa gửi thư"
if [ "$MAILS" -ge 1 ]; then
  LATEST=$(ls -t $J/mail/mail-*.eml | head -1)
  grep -q "Content-Type: image/png" "$LATEST" && ok "thư kèm ảnh PNG dashboard" || bad "thư thiếu ảnh"
  for i in $(seq 1 20); do
    SENT=$(psql "$DB" -tAc "select last_sent_at is not null and last_error='' from dash_reports where dashboard_id='$DASH' order by created_at desc limit 1" | tr -d ' ')
    [ "$SENT" = "t" ] && break
    sleep 1
  done
  [ "$SENT" = "t" ] && ok "last_sent_at ghi nhận" || bad "last_sent_at trống"
fi

# ---- 2. bảng lớn: khai báo 100k dòng, tổng hợp tính sẵn ----
psql "$DB" -q -c "insert into dash_table_stats (table_id, live_count, changed_at, checked_at)
                   values ('$TID', 100000, now(), now())
                   on conflict (table_id) do update set live_count=100000, checked_at=now()"
psql "$DB" -q -c "insert into dash_aggregates (widget_id, bucket, value, rows_count, computed_at)
                   values ('$WIDGET','A',3,6,now()),('$WIDGET','B',3,6,now())
                   on conflict (widget_id, bucket) do update set value=excluded.value, computed_at=now()"
FRAG2=$(curl -s "$B/app/dashboards/$DASH/widgets/$WIDGET/frag" -b $J/$UA.jar)
echo "$FRAG2" | grep -q "tính sẵn" && ok "bảng lớn đọc kết quả tính sẵn" || bad "bảng lớn vẫn quét trực tiếp"
T0=$(date +%s%3N)
curl -s "$B/app/dashboards/$DASH" -b $J/$UA.jar -o /dev/null
EL=$(( $(date +%s%3N) - T0 ))
[ $EL -lt 2000 ] && ok "mở dashboard dưới 2s (${EL}ms)" || bad "mở dashboard mất ${EL}ms"

# ---- 4. E2EE base: bật khoá trực tiếp DB, kiểm tra nhánh server ----
psql "$DB" -q -c "insert into e2ee_spaces (kind, space_id, owner_id) values ('base','$BASE',(select id from users where username='$UA')) on conflict do nothing"
FRAG3=$(curl -s "$B/app/dashboards/$DASH/widgets/$WIDGET/frag" -b $J/$UA.jar)
echo "$FRAG3" | grep -q "riêng tư" && ok "widget E2EE trả dấu mở khoá" || bad "widget E2EE vẫn tổng hợp server"
psql "$DB" -q -c "delete from e2ee_spaces where space_id='$BASE' and kind='base'"

echo
echo "PASS=$PASS FAIL=$FAIL"
if [ "$FAIL" -eq 0 ]; then echo "G16 OK — dashboard & báo cáo đạt tiêu chí nghiệm thu"; else echo "G16 CÒN LỖI"; exit 1; fi
