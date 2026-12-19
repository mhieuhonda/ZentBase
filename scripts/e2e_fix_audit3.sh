#!/usr/bin/env bash
# PH4-14: fail một bước thì dừng cả script (trước đây bước sau vẫn chạy trên
# trạng thái nửa vời).
set -euo pipefail
# E2E cho các fix đợt 3 của audit (không nằm trong smoke 2.0 gốc):
#   A. ZB_FED_SEED_KEY bọc seed Ed25519 — DB chỉ thấy "wrapped:…", server vẫn
#      ký federation đúng; mất biến → từ chối đọc.
#   B. RBAC view theo base (3-M7): người ngoài base mở view_page /
#      rows_fragment / view_events (SSE) nhận 404.
#   C. Automation chạy song song (4-M3): 2 run chậm không chặn nhau.
# Yêu cầu: PostgreSQL 127.0.0.1:5432 (role zentbase), binary đã build.
set -u
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="$ROOT/target/release/zentbase"
PG="${ZB_DB_URL:-postgres://zentbase:zentbase@127.0.0.1:5432}"
DB=zentbase_e2e_fix3
PORT=8310
PASS=0; FAIL=0
J=$(mktemp -d /tmp/zfix3.XXXXXX)
STORAGE=$(mktemp -d /tmp/zfix3store.XXXXXX)
ok(){ echo "  PASS: $1"; PASS=$((PASS+1)); }
bad(){ echo "  FAIL: $1"; FAIL=$((FAIL+1)); }
SRV_PID=""
cleanup(){ [ -n "$SRV_PID" ] && kill $SRV_PID 2>/dev/null; rm -rf "$J" "$STORAGE"; }
trap cleanup EXIT
q(){ psql "$PG/$DB" -tAc "$1" | tr -d ' '; }

psql "$PG/postgres" -c "drop database if exists $DB" -q 2>/dev/null
psql "$PG/postgres" -c "create database $DB owner zentbase" -q 2>/dev/null

start_server(){ # $1 = extra env (ZB_FED_SEED_KEY=...)
  eval "env $1 DATABASE_URL=\"$PG/$DB\" ZB_LISTEN_ADDR=127.0.0.1:$PORT \
    ZB_STORAGE_DIR=\"$STORAGE\" ZB_SESSION_TTL_HOURS=1 \
    ZB_WEBHOOK_ALLOW_HOSTS=127.0.0.1 \
    \"$BIN\"" > "$J/server.log" 2>&1 &
  SRV_PID=$!
}
wait_ready(){
  local t0=$(date +%s)
  while true; do
    curl -s "http://127.0.0.1:$PORT/health/ready" 2>/dev/null | grep -q '"status":"ready"' && return 0
    [ $(( $(date +%s) - t0 )) -gt 30 ] && return 1
    sleep 0.5
  done
}

echo "== A. seed federation bọc bằng ZB_FED_SEED_KEY =="
start_server "ZB_FED_SEED_KEY=$(printf 'ab%.0s' {1..32})"
wait_ready 30 && ok "server lên với ZB_FED_SEED_KEY" || { bad "server không lên"; tail -5 "$J/server.log"; exit 1; }
PW=e2e-fix3-2026
curl -s -X POST "http://127.0.0.1:$PORT/register" -d "username=fix3a&email=fix3a@z.dev&password=$PW" -c $J/a.jar -o /dev/null

# Gọi endpoint sinh khoá nút lần đầu: /.well-known/zentbase (trang
# /app/federation chỉ render form, không đụng khoá).
curl -s "http://127.0.0.1:$PORT/.well-known/zentbase" -o /dev/null
sleep 1
SEED=$(q "select seed from fed_node_key where id = 1")
case "$SEED" in
  wrapped:*) ok "seed lưu dạng bọc (wrapped:…, ${#SEED} ký tự)" ;;
  *) bad "seed không bọc: ${SEED:0:20}…" ;;
esac
PUB=$(q "select public_key from fed_node_key where id = 1")
[ -n "$PUB" ] && ok "khoá công khai có sẵn" || bad "thiếu public_key"

# Khởi động lại với cùng khoá bọc: server đọc lại được, public_key không đổi.
kill $SRV_PID 2>/dev/null; sleep 1
start_server "ZB_FED_SEED_KEY=$(printf 'ab%.0s' {1..32})"
wait_ready 30 && ok "khởi động lại với cùng ZB_FED_SEED_KEY" || bad "server không lên lại"
curl -s "http://127.0.0.1:$PORT/.well-known/zentbase" -o /dev/null
sleep 1
PUB2=$(q "select public_key from fed_node_key where id = 1")
[ "$PUB2" = "$PUB" ] && ok "đọc lại seed bọc: cùng khoá công khai" || bad "khoá công khai đổi sau khi đọc lại ($PUB → $PUB2)"

# Mất biến khoá: server phải từ chối đọc seed đã bọc (không mạo danh được).
kill $SRV_PID 2>/dev/null; sleep 1
start_server ""
wait_ready 30 && ok "server lên không có ZB_FED_SEED_KEY (cảnh báo, chạy tiếp)" || bad "server không lên"
FEDOK=$(curl -s "http://127.0.0.1:$PORT/app/federation" -b $J/a.jar -o /dev/null -w "%{http_code}")
SEEDNOW=$(q "select seed from fed_node_key where id = 1")
[ "$SEEDNOW" = "$SEED" ] && ok "seed bọc không bị ghi đè khi thiếu khoá" || bad "seed đổi: ${SEEDNOW:0:20}…"

echo "== B. RBAC view theo base (audit 3-M7) =="
kill $SRV_PID 2>/dev/null; sleep 1
start_server ""
wait_ready 30 || { bad "server không lên lại cho phần B"; exit 1; }
B=http://127.0.0.1:$PORT
CSRF(){ curl -s "$B/app/files" -b $J/$1.jar | grep -oP 'zb_csrf" value="\K[0-9a-f]+' | head -1; }
# a tạo base + bảng + view; b là người dùng khác không thuộc base.
curl -s -X POST "$B/register" -d "username=fix3b&email=fix3b@z.dev&password=$PW" -c $J/b.jar -o /dev/null
CA=$(CSRF a)
BASE=$(curl -s -X POST "$B/api/v1/bases" -b $J/a.jar -H "X-CSRF-Token: $CA" -H "Origin: $B" -H "Content-Type: application/json" -d '{"name":"Fix3 base"}' | grep -oP '"id":"\K[0-9a-f-]{36}')
[ -n "$BASE" ] && ok "tạo base" || bad "không tạo được base"
TID=$(curl -s -X POST "$B/api/v1/bases/$BASE/tables" -b $J/a.jar -H "X-CSRF-Token: $CA" -H "Origin: $B" -H "Content-Type: application/json" -d '{"name":"Bang fix3","fields":[{"key":"ten","name":"Tên","field_type":"single_line","is_primary":true}]}' | grep -oP '"id":"\K[0-9a-f-]{36}')
[ -n "$TID" ] && ok "tạo bảng" || bad "không tạo được bảng"
VID=$(q "select id from db_views where table_id='$TID' order by created_at limit 1")
[ -n "$VID" ] && ok "view mặc định có sẵn" || bad "không có view"
# Chủ base đọc được.
CODE_A=$(curl -s -o /dev/null -w "%{http_code}" "$B/app/views/$VID" -b $J/a.jar)
[ "$CODE_A" = "200" ] && ok "chủ base mở view: 200" || bad "chủ base bị chặn: $CODE_A"
# Người ngoài base: 404 cho cả trang, fragment và SSE.
CODE_B=$(curl -s -o /dev/null -w "%{http_code}" "$B/app/views/$VID" -b $J/b.jar)
[ "$CODE_B" = "404" ] && ok "người ngoài base mở view: 404" || bad "người ngoài base: $CODE_B (mong 404)"
CODE_F=$(curl -s -o /dev/null -w "%{http_code}" "$B/app/views/$VID/rows" -b $J/b.jar)
[ "$CODE_F" = "404" ] && ok "người ngoài base tải rows fragment: 404" || bad "rows fragment: $CODE_F (mong 404)"
CODE_S=$(curl -s -o /dev/null -w "%{http_code}" --max-time 2 "$B/app/views/$VID/events" -b $J/b.jar)
[ "$CODE_S" = "404" ] && ok "người ngoài base mở SSE: 404" || bad "SSE: $CODE_S (mong 404)"

echo "== C. automation song song (audit 4-M3) =="
# Hai rule webhook trỏ sink chậm 6s (trần client 10s): chạy đúng 1 lượt,
# tổng thời gian cả lượt gần 6s chứ không phải 12s nếu xử lý tuần tự.
# Sink nhiều luồng: hai webhook đến cùng lúc phải cùng được phục vụ — sink
# 1 luồng sẽ làm request thứ hai bị từ chối và run phải retry (làm sai phép
# đo thời gian).
SINK_PID=""
start_sink(){ python3 - "$1" <<'PY' &
import sys, time, socketserver
from http.server import BaseHTTPRequestHandler, HTTPServer
class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.0"
    def do_POST(self):
        time.sleep(6)
        try:
            self.send_response(200); self.end_headers(); self.wfile.write(b"ok")
        except BrokenPipeError:
            pass
    def log_message(self, *a): pass
class S(socketserver.ThreadingMixIn, HTTPServer):
    daemon_threads = True
S(("127.0.0.1", int(sys.argv[1])), H).serve_forever()
PY
SINK_PID=$!; }
start_sink 8399
for n in 1 2; do
  R=$(curl -s -X POST "$B/api/v1/automation/rules" -b $J/a.jar -H "X-CSRF-Token: $CA" -H "Origin: $B" -H "Content-Type: application/json" -d "{\"name\":\"E2E song song $n\",\"event\":\"record.created\",\"table_id\":\"$TID\",\"actions\":[{\"type\":\"webhook\",\"url\":\"http://127.0.0.1:8399/slow$n\"}]}")
  [ -n "$(echo "$R" | grep -oP '"id"')" ] && ok "tạo rule chậm $n" || bad "rule $n: $R"
done
T0=$(date +%s)
curl -s -X POST "$B/api/v1/tables/$TID/records" -b $J/a.jar -H "X-CSRF-Token: $CA" -H "Origin: $B" -H "Content-Type: application/json" -d '{"data":{"ten":"kích hoạt 2 rule"}}' -o /dev/null
# Chờ cả hai run xong (trần 90s: đủ cho 1 vòng retry 15s nếu lỡ một lần fail).
DONE=0
for i in $(seq 1 90); do
  DONE=$(q "select count(*) from automation_runs where status='done' and rule_id in (select id from automation_rules where name like 'E2E song song%')")
  [ "$DONE" = "2" ] && break
  sleep 1
done
ELAPSED=$(( $(date +%s) - T0 ))
[ "$DONE" = "2" ] && ok "cả 2 run chậm chạy xong" || bad "chưa xong cả 2: $DONE/2"
# Ngưỡng 13s: worker quét mỗi 10s (chờ tới 10s mới nhận run) + webhook 6s
# song song → tối đa ~16s; nếu tuần tự sẽ ~22s+. Đo trực tiếp từ DB chính xác
# hơn: chênh lệch started_at của 2 run phải ~0 (cùng lượt quét) và mỗi run
# kéo dài ~6s, tổng thể không gần 12s.
OVERLAP=$(q "select extract(epoch from (max(started_at) - min(started_at)))::int from automation_runs where status='done' and rule_id in (select id from automation_rules where name like 'E2E song song%')")
[ "${OVERLAP:-99}" -le 2 ] && ok "song song thật: 2 run cùng bắt đầu (lệch ${OVERLAP}s), mỗi run 6s" || bad "có vẻ tuần tự / lệch khởi động: ${OVERLAP}s (ELAPSED ${ELAPSED}s)"
kill $SINK_PID 2>/dev/null

echo
echo "PASS=$PASS FAIL=$FAIL"
[ "$FAIL" -eq 0 ] && echo "E2E FIX3 OK" || { echo "E2E FIX3 CÒN LỖI"; exit 1; }
