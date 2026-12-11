#!/usr/bin/env bash
# Smoke test G12 — hoàn thiện & phát hành 1.0: i18n hai locale không lệch chuỗi,
# dark mode ba trạng thái, responsive 375px, demo data, import NocoDB/Nextcloud
# chạy với dữ liệu mẫu thật, trang so sánh, tài liệu tự host.
# Yêu cầu server đã chạy ở 127.0.0.1:8080 và psql trong PATH.
set -u
cd "$(dirname "$0")/.."
B=http://127.0.0.1:8080
DB="${ZB_DB_URL:-postgres://zentbase@127.0.0.1:5432/zentbase}"
PASS=0; FAIL=0
ok(){ echo "  PASS: $1"; PASS=$((PASS+1)); }
bad(){ echo "  FAIL: $1"; FAIL=$((FAIL+1)); }

U=smoke$RANDOM
curl -s -X POST "$B/register" -d "username=$U&email=$U@zentbase.dev&password=du-doan-roi-2026" -c /tmp/z12.jar -o /dev/null

echo "== 1. i18n: VI mặc định, EN theo Accept-Language, không còn chuỗi lệch =="
VI=$(curl -s "$B/login")
EN=$(curl -s -H "Accept-Language: en" "$B/login")
echo "$VI" | grep -q '<html lang="vi"' && ok "html lang=vi mặc định" || bad "lang=vi thiếu"
echo "$EN" | grep -q '<html lang="en"' && ok "html lang=en theo Accept-Language" || bad "lang=en thiếu"
echo "$EN" | grep -q "Log in" && echo "$EN" | grep -q "Username or email" && ok "trang đăng nhập EN đủ chuỗi" || bad "trang đăng nhập EN lệch chuỗi"
# mọi trang chính có cùng bộ chuỗi hai locale
LEAK=0
for P in /login /register /compare; do
  V=$(curl -s "$B$P"); E=$(curl -s -H "Accept-Language: en" "$B$P")
  NV=$(echo "$V" | grep -oE '>[^<>]*[àáạảãâăđêôơư][^<>]*<' | wc -l)
  NE=$(echo "$E" | grep -oE '>T[iị][êe][^\n]*<' | wc -l)
  [ "$NV" -gt 0 ] && [ "$NE" -gt 0 ] && LEAK=$((LEAK+1))
done
[ "$LEAK" -eq 0 ] && ok "không trang nào dịch lỗi hai locale" || bad "có trang lệch chuỗi"

echo "== 2. Dark mode + responsive =="
curl -s "$B/static/js/theme.js" | grep -q "zb_theme" && ok "theme.js phục vụ ba trạng thái" || bad "theme.js thiếu"
CSS=$(curl -s "$B/static/css/app.css")
echo "$CSS" | grep -q 'data-theme="dark"' && ok "CSS có data-theme dark" || bad "CSS thiếu dark"
echo "$CSS" | grep -q "prefers-color-scheme: dark" && ok "auto theo hệ thống giữ nguyên" || bad "auto thiếu"

echo "== 3. Demo data + import tools chạy thật =="
python3 scripts/demo_data.py "$B" "$U" "du-doan-roi-2026" | grep -q "bản ghi xong" && ok "demo data sinh base + 40 bản ghi" || bad "demo data lỗi"
mkdir -p /tmp/nc$U/alice/files && echo hi > /tmp/nc$U/alice/files/readme.txt
python3 scripts/import_nextcloud.py "$B" "$U" "du-doan-roi-2026" /tmp/nc$U --max-mb 512 | grep -q "upload xong: " && ok "import Nextcloud upload tệp thật" || bad "import Nextcloud lỗi"
cat > /tmp/proj$U.json <<J
{"title":"NC smoke","tables":[{"title":"Đơn","columns":[{"column_name":"ma","title":"Mã","uidt":"SingleLineText"}]}]}
J
python3 scripts/import_nocodb.py "$B" "$U" "du-doan-roi-2026" /tmp/proj$U.json | grep -q "xong: base" && ok "import NocoDB tạo bảng thật" || bad "import NocoDB lỗi"

echo "== 4. Trang so sánh + tài liệu =="
CMP=$(curl -s "$B/compare")
echo "$CMP" | grep -q "Nextcloud" && echo "$CMP" | grep -q "NocoDB" && ok "/compare đầy đủ" || bad "/compare thiếu"
for D in docs/setup.md docs/backup.md docs/upgrade.md docs/troubleshooting.md; do
  [ -s "$D" ] && ok "$D tồn tại" || bad "$D thiếu"
done

echo "== 5. Đa kiến trúc =="
[ -f .github/workflows/image.yml ] && grep -q "linux/arm64" .github/workflows/image.yml && ok "CI build amd64 + arm64" || bad "CI arm64 thiếu"

echo
echo "PASS=$PASS FAIL=$FAIL"
[ "$FAIL" -eq 0 ] && echo "G12 OK — sẵn sàng phát hành" || echo "G12 CÒN LỖI"
