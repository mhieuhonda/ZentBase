#!/usr/bin/env bash
# Smoke test G11 — bảo mật & vận hành: header bảo mật + CSP chặt (không
# unsafe-inline cho script), CSRF mọi biểu mẫu + chặn request từ site khác,
# rate limit phân tầng, phiên hết hạn không hoạt động + thu hồi từng thiết
# bị, metrics Prometheus, healthcheck sâu, và sao lưu chạy được. Server local
# 127.0.0.1:8080, DB sạch cho user owner đầu tiên; psql cần có trên PATH
# (mặc định postgres://zentbase:zentbase@127.0.0.1:5432/zentbase).
set -u
B=http://127.0.0.1:8080
DB_URL="${ZB_DB_URL:-postgres://zentbase:zentbase@127.0.0.1:5432/zentbase}"
J() { curl -s -X "$1" "$B$2" -H "Content-Type: application/json" ${4:+-d "$4"} -b "$3"; }
DB() { python3 -c "
import psycopg2
cur = psycopg2.connect('$DB_URL').cursor()
cur.execute(\"$1\")
print(cur.fetchone()[0])
"; }
PASS=0; FAIL=0
ok()  { echo "  PASS: $1"; PASS=$((PASS+1)); }
bad() { echo "  FAIL: $1"; FAIL=$((FAIL+1)); }
check(){ if [ "$1" = "$2" ]; then ok "$3"; else bad "$3 (mong đợi [$2] nhận [$1])"; fi; }

echo "== 1. Đăng ký owner =="
U=g11$(date +%s)
curl -s -X POST "$B/register" -d "username=$U&email=$U@zentbase.dev&password=du-doan-roi-2026" -c /tmp/zb11.jar -o /dev/null
curl -s "$B/app" -b /tmp/zb11.jar | grep -q ZentBase && ok "đăng nhập" || bad "đăng nhập"

echo "== 2. Header bảo mật + CSP chặt trên mọi loại phản hồi =="
HEADERS=$(curl -s -D- -o /dev/null "$B/app" -b /tmp/zb11.jar)
echo "$HEADERS" | grep -qi 'content-security-policy:.*script-src .self.' && ok "CSP có script-src 'self'" || bad "thiếu script-src 'self'"
echo "$HEADERS" | grep -qi 'content-security-policy:.*script-src[^;]*unsafe' && bad "CSP còn unsafe cho script" || ok "script-src KHÔNG unsafe-inline / unsafe-eval"
echo "$HEADERS" | grep -qi 'x-content-type-options: nosniff' && ok "nosniff" || bad "thiếu nosniff"
echo "$HEADERS" | grep -qi 'x-frame-options: SAMEORIGIN' && ok "X-Frame-Options SAMEORIGIN (iframe preview vẫn chạy)" || bad "thiếu X-Frame-Options"
echo "$HEADERS" | grep -qi 'referrer-policy: strict-origin' && ok "Referrer-Policy" || bad "thiếu Referrer-Policy"
SHEADERS=$(curl -s -D- -o /dev/null "$B/static/css/app.css")
echo "$SHEADERS" | grep -qi 'content-security-policy' && ok "tệp tĩnh cũng mang CSP" || bad "tĩnh thiếu CSP"
# Không còn script inline: các trang đã render không có on* handler hay <script> nội dòng.
INLINE=0
for P in /app/notes /app/files /app/calendar /app/account; do
    BODY=$(curl -s "$B$P" -b /tmp/zb11.jar)
    echo "$BODY" | grep -qE '<script>[^<]| on[a-z]+="[^"]*confirm' && INLINE=$((INLINE+1)) || true
done
check "$INLINE" "0" "các trang không còn script / handler inline (CSP chạy được)"

echo "== 3. CSRF: mọi biểu mẫu mang token; request từ site khác bị chặn =="
FORMS=0; MISSING=0
for P in /app/notes /app/account /app/files /app/webhooks /app/notifications; do
    BODY=$(curl -s "$B$P" -b /tmp/zb11.jar)
    N=$(echo "$BODY" | grep -o 'method="post"' | wc -l)
    M=$(echo "$BODY" | python3 -c '
import re, sys
body = sys.stdin.read()
forms = re.findall(r"<form\b[^>]*method=.post.[^>]*>.*?</form>", body, re.S)
with_token = [f for f in forms if "zb_csrf" in f]
print(len(with_token))')
    [ "$N" -eq "$M" ] || MISSING=$((MISSING+1))
    FORMS=$((FORMS+N))
done
[ "$MISSING" -eq 0 ] && ok "$FORMS form POST trên 5 trang đều có zb_csrf" || bad "có trang thiếu form token ($MISSING trang)"
curl -s "$B/app/files" -b /tmp/zb11.jar | grep -q 'upload?zb_csrf=' && ok "form multipart mang token qua query (không đọc body upload)" || bad "form upload thiếu token query"
TOK=$(curl -s "$B/app/notes" -b /tmp/zb11.jar | grep -o 'name="zb_csrf" value="[a-f0-9]*"' | head -1 | cut -d'"' -f4)
[ -n "$TOK" ] && ok "token phiên lấy được từ form" || bad "không thấy token"
CODE=$(curl -s -o /dev/null -w "%{http_code}" -X POST "$B/app/notes" -b /tmp/zb11.jar -H "Origin: https://evil.example" -d "title=X&body=Y")
check "$CODE" "403" "POST từ Origin lạ → 403"
CODE=$(curl -s -o /dev/null -w "%{http_code}" -X POST "$B/app/notes" -b /tmp/zb11.jar -H "Sec-Fetch-Site: cross-site" -d "title=X&body=Y")
check "$CODE" "403" "POST với Sec-Fetch-Site: cross-site → 403"
CODE=$(curl -s -o /dev/null -w "%{http_code}" -X POST "$B/app/notes" -b /tmp/zb11.jar -d "title=Ghi chú có token&body=Nội dung&tags=&zb_csrf=$TOK")
check "$CODE" "303" "POST có token đúng → được chấp nhận"
CODE=$(curl -s -o /dev/null -w "%{http_code}" -X POST "$B/app/notes" -b /tmp/zb11.jar -d "title=X&body=Y&zb_csrf=deadbeef0000")
check "$CODE" "403" "POST token sai → 403"
CODE=$(curl -s -o /dev/null -w "%{http_code}" -X POST "$B/app/notes" -b /tmp/zb11.jar -d "title=Client ngoài trình duyệt&body=OK&tags=")
check "$CODE" "303" "client không phải trình duyệt (không header) vẫn chạy — API script không gãy"
CODE=$(curl -s -o /dev/null -w "%{http_code}" -X POST "$B/api/v1/notes" -H "Content-Type: application/json" -H "Origin: https://evil.example" -d '{"title":"X","body":"Y","tags":[]}' -b /tmp/zb11.jar)
check "$CODE" "403" "API JSON qua cookie từ site khác → 403 (không thể preflight giả)"

echo "== 4. Healthcheck sâu + metrics Prometheus =="
READY=$(curl -s "$B/health/ready")
echo "$READY" | grep -q '"migrations":true' && echo "$READY" | grep -q '"storage":true' && echo "$READY" | grep -q '"database":true' && ok "/health/ready: db + migration + storage đều đạt" || bad "health sâu không đạt: $READY"
if [ -n "${ZB_METRICS_TOKEN:-}" ]; then
    M=$(curl -s -H "Authorization: Bearer $ZB_METRICS_TOKEN" "$B/metrics")
else
    M=$(curl -s "$B/metrics")
fi
echo "$M" | grep -q 'zentbase_requests_total{' && ok "/metrics có counter request" || bad "metrics thiếu counter"
echo "$M" | grep -q 'zentbase_uptime_seconds' && echo "$M" | grep -q 'zentbase_request_duration_seconds_bucket' && ok "metrics có uptime + histogram" || bad "metrics thiếu gauge/histogram"
if [ -n "${ZB_METRICS_TOKEN:-}" ]; then
    CODE=$(curl -s -o /dev/null -w "%{http_code}" "$B/metrics")
    check "$CODE" "404" "/metrics không token (server có ZB_METRICS_TOKEN) → 404"
    CODE=$(curl -s -o /dev/null -w "%{http_code}" -H "Authorization: Bearer $ZB_METRICS_TOKEN" "$B/metrics")
    check "$CODE" "200" "/metrics với token đúng → 200"
    CODE=$(curl -s -o /dev/null -w "%{http_code}" -H "Authorization: Bearer sai-token" "$B/metrics")
    check "$CODE" "404" "/metrics với token sai → 404 (không hé lộ)"
else
    echo "  (server không đặt ZB_METRICS_TOKEN — bỏ qua nhánh token, loopback đã pass)"
fi

echo "== 5. Phiên: danh sách thiết bị, thu hồi từng phiên, hết hạn không hoạt động =="
curl -s -X POST "$B/login" -d "identifier=$U&password=du-doan-roi-2026" -c /tmp/zb11b.jar -o /dev/null -A "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/126.0"
ACC=$(curl -s "$B/app/account" -b /tmp/zb11b.jar)
echo "$ACC" | grep -q "Chrome · Windows" && ok "danh sách thiết bị hiện tên thân thiện (Chrome · Windows)" || bad "thiếu nhãn thiết bị"
echo "$ACC" | grep -q "Hoạt động cuối" && ok "cột hoạt động cuối hiển thị" || bad "thiếu hoạt động cuối"
SID2=$(python3 -c "
import psycopg2
cur = psycopg2.connect('$DB_URL').cursor()
cur.execute(\"select s.id from sessions s join users u on u.id = s.user_id where u.username = '$U' and s.revoked_at is null order by s.created_at desc limit 1\")
print(cur.fetchone()[0])")
CS=$(curl -s "$B/app/account" -b /tmp/zb11.jar | grep -o 'name="zb_csrf" value="[a-f0-9]*"' | head -1 | cut -d'"' -f4)
CODE=$(curl -s -o /dev/null -w "%{http_code}" -X POST "$B/app/account/sessions/$SID2/revoke" -b /tmp/zb11.jar --data-urlencode "zb_csrf=$CS")
check "$CODE" "303" "thu hồi phiên thiết bị khác qua form (kèm token)"
CODE=$(curl -s -o /dev/null -w "%{http_code}" "$B/app" -b /tmp/zb11b.jar)
check "$CODE" "303" "cookie của phiên bị thu hồi → văng ra đăng nhập"
curl -s "$B/app" -b /tmp/zb11.jar | grep -q ZentBase && ok "phiên chính vẫn sống" || bad "phiên chính bị ảnh hưởng ngoài ý muốn"
# Hết hạn không hoạt động: đẩy last_seen về 13 giờ trước (mặc định 12 giờ).
curl -s -X POST "$B/login" -d "identifier=$U&password=du-doan-roi-2026" -c /tmp/zb11c.jar -o /dev/null
SIDC=$(python3 -c "
import psycopg2
cur = psycopg2.connect('$DB_URL').cursor()
cur.execute(\"select s.id from sessions s join users u on u.id = s.user_id where u.username = '$U' and s.revoked_at is null order by s.created_at desc limit 1\")
print(cur.fetchone()[0])")
python3 -c "
import psycopg2
conn = psycopg2.connect('$DB_URL')
cur = conn.cursor()
cur.execute(\"update sessions set last_seen_at = now() - interval '13 hours' where id = '$SIDC'\")
conn.commit()"
CODE=$(curl -s -o /dev/null -w "%{http_code}" "$B/app" -b /tmp/zb11c.jar)
check "$CODE" "303" "phiên lặng 13 giờ (trần 12 giờ) → văng ra đăng nhập"

echo "== 6. Sao lưu chạy được và dump khôi phục được =="
rm -rf /tmp/zb-smoke-backup && mkdir -p /tmp/zb-smoke-backup
OUT=$(./scripts/backup.sh /tmp/zb-smoke-backup 2>&1)
DUMP=$(ls /tmp/zb-smoke-backup/zb-*-db.dump 2>/dev/null | head -1)
TARBALL=$(ls /tmp/zb-smoke-backup/zb-*-storage.tar.gz 2>/dev/null | head -1)
[ -n "$DUMP" ] && [ -s "$DUMP" ] && ok "pg_dump chạy ra tệp khác rỗng" || bad "backup DB lỗi: $OUT"
[ -n "$TARBALL" ] && [ -s "$TARBALL" ] && ok "tar kho tệp chạy ra tệp khác rỗng" || bad "backup storage lỗi"
pg_restore --list "$DUMP" 2>/dev/null | grep -q "TABLE DATA.*sessions" && ok "dump liệt kê được dữ liệu bảng (khôi phục được)" || bad "dump hỏng không liệt kê được"
[ -f docs/backup.md ] && grep -q "pg_dump" docs/backup.md && ok "runbook backup có trong docs/backup.md" || bad "thiếu runbook"
[ -f docs/upgrade.md ] && grep -q "health/ready" docs/upgrade.md && ok "runbook nâng cấp có trong docs/upgrade.md" || bad "thiếu runbook nâng cấp"

echo "== 7. Rate limit phân tầng: hết trần → 429 kèm Retry-After =="
mkdir -p /tmp/zb11d && cp /tmp/zb11.jar /tmp/zb11d/
LIMITED=0
for i in $(seq 1 260); do
    CODE=$(curl -s -o /dev/null -w "%{http_code}" "$B/api/v1/bases" -b /tmp/zb11.jar)
    [ "$CODE" = "429" ] && LIMITED=$((LIMITED+1)) && break
done
[ "$LIMITED" -ge 1 ] && ok "API bị chặn sau khi vượt trần (lần thử $i)" || bad "hammer 260 lần không thấy 429"
RA=$(curl -s -D- -o /dev/null "$B/api/v1/bases" -b /tmp/zb11.jar | grep -i retry-after | tr -d '\r' | cut -d' ' -f2)
[ -n "$RA" ] && ok "429 kèm Retry-After: $RA giây" || bad "thiếu Retry-After"
BODY=$(curl -s "$B/api/v1/bases" -b /tmp/zb11.jar)
echo "$BODY" | grep -q "quá nhiều yêu cầu" && ok "thân 429 là JSON tiếng Việt" || bad "thân 429 lạ: $BODY"

echo
echo "Kết quả: $PASS pass / $FAIL fail"
[ "$FAIL" -eq 0 ] || exit 1
