#!/usr/bin/env bash
# Khôi phục ZentBase (G11) từ bản sao lưu của backup.sh: xoá sạch DB + kho
# tệp rồi trả lại toàn bộ metadata và tệp. Server PHẢI đang dừng (một bản
# ghi đang chạy sẽ giữ kết nối và ghi đè dữ liệu vừa khôi phục).
#
# Cách dùng:
#   ./scripts/restore.sh <file .dump> <file storage.tar.gz>
# Biến môi trường (mặc định như docker-compose):
#   ZB_DB_URL       — chuỗi kết nối đến DB đích
#   ZB_STORAGE_DIR  — thư mục gốc kho tệp đích
set -euo pipefail
DUMP="${1:?cần đường dẫn tệp .dump}"
TARBALL="${2:?cần đường dẫn tệp storage.tar.gz}"
DB_URL="${ZB_DB_URL:-postgres://zentbase:zentbase@127.0.0.1:5432/zentbase}"
STORAGE="${ZB_STORAGE_DIR:-data/storage}"

[ -f "$DUMP" ] || { echo "Lỗi: không có tệp $DUMP" >&2; exit 1; }
[ -f "$TARBALL" ] || { echo "Lỗi: không có tệp $TARBALL" >&2; exit 1; }

# Tách db name + server quản trị (postgres) từ URL để drop / create.
# V2-85: strip hẳn query string (trước đây %%\?* chỉ cắt nếu có ?; URL có
# query vẫn rò vào dirname) và owner lấy từ URL thay vì hardcode zentbase.
DB_URL_CLEAN="${DB_URL%%\?*}"
DB_NAME=$(basename "$DB_URL_CLEAN")
DB_ADMIN_URL="$(dirname "$DB_URL_CLEAN")/postgres"
DB_OWNER=$(basename "$(dirname "$DB_URL_CLEAN")" | sed 's/:%.*//')
DB_USER=$(echo "$DB_URL_CLEAN" | sed -E 's#^postgres(ql)?://([^:/@]+)(:[^@/]+)?@.*#\2#')

if [ "${1:-}" != "--yes" ] && [ "${3:-}" != "--yes" ]; then
    echo "CẢNH BÁO: mọi dữ liệu hiện tại của '$DB_NAME' và '$STORAGE' sẽ bị XOÁ."
    echo "Bấm Ctrl-C trong 5 giây để dừng…"
    sleep 5
fi

# 0) Xác nhận dump đọc được TRƯỚC khi phá DB — pg_restore -l chỉ đọc mục lục
# của tệp custom, nhanh và không đụng DB đích. Dump hỏng phải thoát trước
# khi bất kỳ dữ liệu nào bị xoá.
pg_restore --list "$DUMP" > /dev/null || { echo "Lỗi: dump $DUMP hỏng hoặc không đọc được — KHÔNG xoá DB." >&2; exit 1; }
tar -tzf "$TARBALL" > /dev/null || { echo "Lỗi: kho tệp $TARBALL hỏng — KHÔNG xoá gì." >&2; exit 1; }

T0=$(date +%s.%N)
# 1) Xoá sạch DB và dựng lại rỗng.
psql "$DB_ADMIN_URL" -c "drop database if exists $DB_NAME with (force)"
psql "$DB_ADMIN_URL" -c "create database $DB_NAME owner ${DB_USER:-zentbase}"
# 2) Trả metadata — song song, không owner (đích có thể khác user nguồn).
pg_restore --dbname "$DB_URL" --no-owner -j 4 "$DUMP"
T1=$(date +%s.%N)
# 3) Trả kho tệp về đúng vị trí gốc.
rm -rf "$STORAGE"
mkdir -p "$(dirname "$STORAGE")"
tar -C "$(dirname "$STORAGE")" -xzf "$TARBALL"
T2=$(date +%s.%N)

echo "Khôi phục xong:"
echo "  DB      : mất $(awk "BEGIN{printf \"%.1f\", $T1 - $T0}")s"
echo "  Kho tệp: mất $(awk "BEGIN{printf \"%.1f\", $T2 - $T1}")s"
echo "Bật lại server — migration tự chạy phần còn thiếu (nếu có) rồi kiểm tra /health/ready."
