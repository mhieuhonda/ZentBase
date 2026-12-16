#!/usr/bin/env bash
# Smoke test 2.0-G19 — Hệ plugin.
#
# Tiêu chí nghiệm thu:
# 1. Plugin giao diện đổi chủ đề màu + logo, CSP giữ nguyên như trước.
# 2. Plugin backend bị chậm / treo không làm nghẽn trang web.
# 3. (Kèm theo) plugin có tài khoản API riêng, audit entry riêng; token plugin
#    gọi được API đúng quyền và bị chặn ở mọi đường E2EE.
#
# Yêu cầu: PostgreSQL chạy ở 127.0.0.1:5432 với role zentbase:zentbase có quyền
# tạo database; binary release đã build hoặc cargo trong PATH.

set -u
export PATH="$HOME/pg18/bin:$HOME/pg18/usr/lib/postgresql/18/bin:$PATH"
export LD_LIBRARY_PATH="$HOME/pg18/lib:$HOME/pg18/usr/lib/x86_64-linux-gnu${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="$ROOT/target/release/zentbase"
DB=zentbase_g19
PORT=8190
B=http://127.0.0.1:$PORT
PG=postgres://zentbase:zentbase@127.0.0.1:5432
DBU="$PG/$DB"
PW=du-doan-g19-2026
J=$(mktemp -d /tmp/z19.XXXXXX)
STORAGE=$(mktemp -d /tmp/z19store.XXXXXX)
PASS=0; FAIL=0
ok(){ echo "  PASS: $1"; PASS=$((PASS+1)); }
bad(){ echo "  FAIL: $1"; FAIL=$((FAIL+1)); }

SRV_PID=""
cleanup(){
  [ -n "$SRV_PID" ] && kill $SRV_PID 2>/dev/null
  # KEEP=1 để giữ thư mục khi gỡ lỗi (log server, tệp cấu hình plugin).
  [ "${KEEP:-0}" = "1" ] || rm -rf "$J" "$STORAGE"
}
trap cleanup EXIT

q(){ psql "$DBU" -tAc "$1" | tr -d ' '; }
CSRF(){ curl -s "$B/app/files" -b $J/a.jar | grep -oP 'zb_csrf" value="\K[0-9a-f]+' | head -1; }

# ---------- dựng server với plugin giao diện + ba plugin backend ----------

psql -h 127.0.0.1 -U postgres -c "select 1" >/dev/null 2>&1 || { echo "không nối được PostgreSQL"; exit 1; }
psql -h 127.0.0.1 -U postgres -c "drop database if exists $DB;" >/dev/null 2>&1
psql -h 127.0.0.1 -U postgres -c "create database $DB owner zentbase;" >/dev/null 2>&1

if [ ! -x "$BIN" ]; then
  (cd "$ROOT" && cargo build --release) || exit 1
fi

# Logo riêng: SVG vuông màu đỏ, khác hẳn ô Z xanh lục mặc định.
cat > $J/logo.svg <<'SVG'
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><rect width="32" height="32" rx="7" fill="#b3402f"/><text x="16" y="22" font-size="16" text-anchor="middle" fill="#fff" font-family="serif">A</text></svg>
SVG

# Ba plugin:
# - do-api: gọi REST bằng token của chính nó, thử đâm vào E2EE, in kết quả.
# - treo-lau: ngủ 120 giây — vượt trần 4 giây, worker phải kết thúc tiến trình.
# - that-bai: thoát 7 ngay — nhật ký phải ghi failed.
cat > $J/do-api.sh <<'SH'
#!/usr/bin/env bash
echo "token=$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $ZENTBASE_TOKEN" $ZENTBASE_URL/api/v1/tokens)"
echo "e2ee=$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $ZENTBASE_TOKEN" $ZENTBASE_URL/api/v1/e2ee)"
exit 0
SH
cat > $J/treo-lau.sh <<'SH'
#!/usr/bin/env bash
sleep 120
SH
cat > $J/that-bai.sh <<'SH'
#!/usr/bin/env bash
echo "ra lenh roi chet" >&2
exit 7
SH
chmod +x $J/do-api.sh $J/treo-lau.sh $J/that-bai.sh

cat > $J/plugins.json <<JSON
[
  {"name":"do-api","command":"$J/do-api.sh","interval_secs":3600,"timeout_secs":30,"write":false},
  {"name":"treo-lau","command":"$J/treo-lau.sh","interval_secs":3600,"timeout_secs":5,"write":false},
  {"name":"that-bai","command":"$J/that-bai.sh","interval_secs":3600,"timeout_secs":30,"write":false}
]
JSON

env DATABASE_URL="$DBU" ZB_LISTEN_ADDR="127.0.0.1:$PORT" \
    ZB_STORAGE=local ZB_STORAGE_DIR="$STORAGE" \
    ZB_SERVER_NAME="ZentBase G19" ZB_PUBLIC_URL="$B" \
    ZB_UI_ACCENT="#b3402f" ZB_UI_RADIUS=8 ZB_UI_NAME="Công ty AAA" \
    ZB_UI_LOGO="$J/logo.svg" ZB_PLUGINS_FILE="$J/plugins.json" \
    RUST_LOG=zentbase=warn "$BIN" > $J/server.log 2>&1 &
SRV_PID=$!

for i in $(seq 1 40); do
  CODE=$(curl -s -o /dev/null -w "%{http_code}" $B/health/ready 2>/dev/null)
  [ "$CODE" = "200" ] && break
  sleep 1
done
[ "$CODE" = "200" ] && ok "server sẵn sàng trên :$PORT" || bad "server không lên — xem $J/server.log"

# ---------- 1. plugin giao diện: màu + logo + CSP giữ nguyên ----------

THEME=$(curl -s $B/brand/theme.css)
echo "$THEME" | grep -q -- '--accent: #b3402f;' && ok "theme.css mang màu nhấn khai báo" || bad "theme.css thiếu màu nhấn"
echo "$THEME" | grep -q -- '--radius: 8px;' && ok "theme.css mang bo góc khai báo" || bad "theme.css thiếu bo góc"
echo "$THEME" | grep -q 'data-theme="dark"' && ok "màu nhấn áp cho cả chủ đề tối" || bad "theme.css thiếu chủ đề tối"

LOGO_TYPE=$(curl -s -o $J/logo.out -w "%{content_type}" $B/brand/logo)
[ "$LOGO_TYPE" = "image/svg+xml" ] && grep -q '#b3402f' $J/logo.out && ok "/brand/logo phục vụ đúng tệp logo" || bad "/brand/logo sai nội dung ($LOGO_TYPE)"

LOGIN_HTML=$(curl -s $B/login)
echo "$LOGIN_HTML" | grep -q 'Công ty AAA' && ok "wordmark hiện tên khai báo" || bad "wordmark không đổi tên"
echo "$LOGIN_HTML" | grep -q '/brand/logo' && ok "logo trang đăng nhập trỏ /brand/logo" || bad "logo trang đăng nhập không trỏ /brand/logo"
echo "$LOGIN_HTML" | grep -q '/brand/theme.css' && ok "mọi trang nạp theme.css cùng nguồn" || bad "trang công khai thiếu theme.css"

# CSP giữ nguyên đúng từng chữ như trước G19 — giá trị chuẩn lấy từ src/security.rs.
CSP_EXPECT="default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none'; frame-src 'self'; base-uri 'self'; form-action 'self'; frame-ancestors 'self'"
CSP_GET(){ curl -s -D - -o /dev/null "$1" | awk -F': ' 'tolower($1)=="content-security-policy"{sub(/\r$/,""); print $2}'; }
CSP_LOGIN=$(CSP_GET $B/login)
CSP_APP=$(CSP_GET $B/brand/theme.css)
[ "$CSP_LOGIN" = "$CSP_EXPECT" ] && ok "CSP trang web giữ nguyên từng chữ" || bad "CSP trang web bị đổi: $CSP_LOGIN"
[ "$CSP_APP" = "$CSP_EXPECT" ] && ok "CSP phủ cả tệp /brand/* như tĩnh khác" || bad "CSP thiếu trên /brand/*: $CSP_APP"

# ---------- 2. tài khoản + quyền + token của plugin backend ----------

sleep 2
UID_DB=$(q "select id from users where username='plugin-do-api' and is_service")
[ -n "$UID_DB" ] && ok "plugin có tài khoản API riêng plugin-do-api (ẩn is_service)" || bad "không có tài khoản plugin-do-api"
ROLE=$(q "select count(*) from roles where key='plugin:do-api'")
[ "$ROLE" = "1" ] && ok "plugin có vai riêng plugin:do-api" || bad "thiếu vai plugin:do-api"
GRANT0=$(q "select count(*) from role_permissions rp join roles r on r.id=rp.role_id where r.key='plugin:do-api'")
[ "$GRANT0" = "0" ] && ok "vai plugin khởi đầu không có quyền gì" || bad "vai plugin lén có $GRANT0 quyền"
MEMBERS_OK=$(q "select count(*) from users where is_service")
[ "$MEMBERS_OK" = "3" ] && ok "ba tài khoản plugin ẩn khỏi bảng người dùng" || bad "tài khoản service lọt vào danh sách người dùng"
TOKEN_N=$(q "select count(*) from api_tokens t join users u on u.id=t.user_id where u.username='plugin-do-api' and t.revoked_at is null")
[ "$TOKEN_N" = "1" ] && ok "token của plugin xoay mỗi lần khởi động, một bản sống" || bad "số token sống của plugin = $TOKEN_N"

# ---------- 3. worker chạy plugin; chậm / treo không nghẽn web ----------

# do-api chạy ngay sau khi server lên (next_run_at = now): chờ kết quả.
DO_OUT=""
for i in $(seq 1 30); do
  DO_OUT=$(q "select stdout from plugin_runs r join plugins p on p.id=r.plugin_id where p.name='do-api' and r.status='done' order by started_at desc limit 1")
  [ -n "$DO_OUT" ] && break
  sleep 1
done
[ -n "$DO_OUT" ] && ok "plugin do-api chạy xong trong worker" || bad "do-api không chạy xong"
echo "$DO_OUT" | grep -q "token=200" && ok "token của plugin gọi được REST (200)" || bad "token plugin không gọi được API: $DO_OUT"
echo "$DO_OUT" | grep -q "e2ee=403" && ok "token plugin bị chặn khỏi /api/v1/e2ee (403)" || bad "token plugin lọt vào E2EE: $DO_OUT"

AUDIT_RUN=$(q "select count(*) from audit_log a join users u on u.id=a.actor_id where u.username='plugin-do-api' and a.action='plugin.run'")
[ "$AUDIT_RUN" -ge 1 ] 2>/dev/null && ok "mỗi lần chạy có audit entry riêng, actor là plugin" || bad "thiếu audit plugin.run"
AUDIT_E2EE=$(q "select count(*) from audit_log where action='e2ee.token_denied'")
[ "$AUDIT_E2EE" -ge 1 ] 2>/dev/null && ok "lượt chặn E2EE cũng ghi audit" || bad "thiếu audit e2ee.token_denied"

# treo-lau: đang chạy → trang web vẫn phải nhanh; sau 4 giây bị kết thúc.
RUNNING=""
for i in $(seq 1 30); do
  RUNNING=$(q "select count(*) from plugin_runs r join plugins p on p.id=r.plugin_id where p.name='treo-lau' and r.status='running'")
  [ "$RUNNING" = "1" ] && break
  sleep 1
done
[ "$RUNNING" = "1" ] && ok "plugin treo-lau đang chạy (treo thật)" || bad "treo-lau không vào trạng thái running"

T0=$(date +%s%3N)
CODE_WEB=$(curl -s -o /dev/null -w "%{http_code}" --max-time 2 $B/login)
T1=$(date +%s%3N)
DUR=$((T1-T0))
[ "$CODE_WEB" = "200" ] && [ "$DUR" -lt 1500 ] && ok "trang web vẫn trả trong ${DUR}ms khi plugin đang treo" || bad "trang web chậm / lỗi khi plugin treo (${DUR}ms, $CODE_WEB)"

# trong lúc đó that-bai vẫn chạy xong — không xếp hàng sau plugin treo.
FAIL_DONE=""
for i in $(seq 1 30); do
  FAIL_DONE=$(q "select count(*) from plugin_runs r join plugins p on p.id=r.plugin_id where p.name='that-bai' and r.status='failed'")
  [ "$FAIL_DONE" = "1" ] && break
  sleep 1
done
[ "$FAIL_DONE" = "1" ] && ok "plugin khác vẫn chạy xong khi một plugin đang treo" || bad "plugin khác bị giữ lại sau plugin treo"
FAIL_EXIT=$(q "select exit_code from plugin_runs r join plugins p on p.id=r.plugin_id where p.name='that-bai' limit 1")
[ "$FAIL_EXIT" = "7" ] && ok "exit code thất bại được ghi đúng" || bad "exit code sai: $FAIL_EXIT"

TIMEOUT=""
for i in $(seq 1 20); do
  TIMEOUT=$(q "select count(*) from plugin_runs r join plugins p on p.id=r.plugin_id where p.name='treo-lau' and r.status='timeout'")
  [ "$TIMEOUT" = "1" ] && break
  sleep 1
done
[ "$TIMEOUT" = "1" ] && ok "plugin treo quá trần bị worker kết thúc (timeout)" || bad "plugin treo không bị kết thúc"

# ---------- 4. quản trị qua web + REST ----------

CODE=$(curl -s -X POST "$B/register" -d "username=z19qa&email=z19qa@zentbase.dev&password=$PW" -c $J/a.jar -o /dev/null -w "%{http_code}")
[ "$CODE" = "303" ] || [ "$CODE" = "302" ] && ok "đăng ký quản trị viên" || bad "đăng ký lỗi ($CODE)"
# Nâng owner để có quyền plugin.manage, đúng như G17/G18 làm.
q "update user_roles set role_id=(select id from roles where key='owner') where user_id=(select id from users where username='z19qa')" >/dev/null
TOK=$(CSRF)

PAGE=$(curl -s "$B/app/plugins" -b $J/a.jar)
echo "$PAGE" | grep -q 'do-api' && echo "$PAGE" | grep -q 'treo-lau' && ok "trang /app/plugins liệt kê đủ plugin" || bad "trang plugin thiếu nội dung"
echo "$PAGE" | grep -q 'plugin-do-api' && ok "trang hiện tài khoản riêng từng plugin" || bad "trang không hiện tài khoản plugin"
echo "$PAGE" | grep -q 'CSP giữ nguyên' && ok "trang giải thích tầng giao diện giữ CSP" || bad "trang thiếu phần plugin giao diện"

FORM() { # path, data...
  local p=$1; shift
  curl -s -X POST "$B$p" -b $J/a.jar -H "X-CSRF-Token: $TOK" -H "Origin: $B" "$@"
}
FORM /app/plugins/treo-lau/toggle -o /dev/null
OFF=$(q "select is_active from plugins where name='treo-lau'")
[ "$OFF" = "f" ] && ok "tắt plugin qua trang web" || bad "tắt plugin không ăn"

# Cấp quyền cho vai plugin qua form rồi xác nhận hiệu lực.
FORM /app/plugins/do-api/permissions --data-urlencode "perms=app.use" -o /dev/null
GRANT1=$(q "select count(*) from role_permissions rp join roles r on r.id=rp.role_id where r.key='plugin:do-api'")
[ "$GRANT1" = "1" ] && ok "cấp quyền cho plugin qua trang web" || bad "cấp quyền không ăn ($GRANT1)"

# REST: danh sách + chạy ngay + chặn người không đủ quyền.
# Tạo token API cho quản trị viên bằng REST — token hiện đúng một lần ở đây.
NEW=$(curl -s -X POST "$B/api/v1/tokens" -b $J/a.jar -H "X-CSRF-Token: $TOK" -H "Origin: $B" -H "Content-Type: application/json" -d '{"name":"smoke-g19-api","write":true}')
API_TOKEN=$(echo "$NEW" | grep -oP '"token":"\K[^"]+')
[ -n "$API_TOKEN" ] && ok "tạo token qua REST" || bad "không tạo được token REST"

LIST=$(curl -s -H "Authorization: Bearer $API_TOKEN" $B/api/v1/plugins)
echo "$LIST" | grep -q '"name":"do-api"' && ok "REST GET /api/v1/plugins" || bad "REST list sai: $LIST"
QUEUED=$(curl -s -o /dev/null -w "%{http_code}" -X POST -H "Authorization: Bearer $API_TOKEN" $B/api/v1/plugins/do-api/run)
[ "$QUEUED" = "202" ] && ok "REST hẹn chạy ngay trả 202" || bad "REST run sai ($QUEUED)"

RAN2=0
for i in $(seq 1 30); do
  RAN2=$(q "select count(*) from plugin_runs r join plugins p on p.id=r.plugin_id where p.name='do-api' and r.status='done'")
  [ "$RAN2" -ge 2 ] && break
  sleep 1
done
[ "$RAN2" -ge 2 ] && ok "plugin chạy lại sau khi hẹn" || bad "plugin không chạy lại qua REST"

# Người thường không có plugin.manage phải bị 403.
curl -s -X POST "$B/register" -d "username=z19qb&email=z19qb@zentbase.dev&password=$PW" -c $J/b.jar -o /dev/null
DENIED=$(curl -s -o /dev/null -w "%{http_code}" -b $J/b.jar $B/api/v1/plugins)
[ "$DENIED" = "403" ] && ok "người thường bị chặn khỏi REST plugin" || bad "người thường lọt REST plugin ($DENIED)"
PAGE_B=$(curl -s -o /dev/null -w "%{http_code}" -b $J/b.jar $B/app/plugins)
[ "$PAGE_B" = "403" ] && ok "người thường bị chặn khỏi trang plugin" || bad "người thường lọt trang plugin ($PAGE_B)"
MEM_PAGE=$(curl -s -b $J/a.jar $B/app/admin/members)
echo "$MEM_PAGE" | grep -q 'plugin-do-api' && bad "tài khoản plugin lọt trang thành viên" || ok "trang thành viên ẩn tài khoản plugin"

echo
echo "PASS=$PASS FAIL=$FAIL"
if [ "$FAIL" -eq 0 ]; then
  echo "G19 OK — hệ plugin đạt tiêu chí nghiệm thu"
  exit 0
else
  echo "G19 CÒN LỖI — xem log server tại $J"
  exit 1
fi
