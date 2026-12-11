#!/usr/bin/env bash
# Sao lưu ZentBase (G11): pg_dump định dạng custom (nén, restore song song)
# + tar toàn bộ kho tệp (blobs + thumbnails). Metadata nằm trọn trong DB —
# hai tệp này là đủ để khôi phục toàn bộ hệ thống.
#
# Cách dùng:
#   ./scripts/backup.sh [thư_mục_đích]
# Biến môi trường (mặc định như docker-compose):
#   ZB_DB_URL       — chuỗi kết nối PostgreSQL
#   ZB_STORAGE_DIR  — thư mục gốc kho tệp (local)
set -euo pipefail
DEST="${1:-.}"
DB_URL="${ZB_DB_URL:-postgres://zentbase:zentbase@127.0.0.1:5432/zentbase}"
STORAGE="${ZB_STORAGE_DIR:-data/storage}"

if [ ! -d "$STORAGE" ]; then
    echo "Lỗi: không thấy thư mục kho tệp $STORAGE (đặt ZB_STORAGE_DIR)" >&2
    exit 1
fi

mkdir -p "$DEST"
STAMP=$(date +%Y%m%d-%H%M%S)
DUMP="$DEST/zb-$STAMP-db.dump"
TARBALL="$DEST/zb-$STAMP-storage.tar.gz"

T0=$(date +%s.%N)
pg_dump "$DB_URL" -Fc -f "$DUMP"
T1=$(date +%s.%N)
tar -C "$(dirname "$STORAGE")" -czf "$TARBALL" "$(basename "$STORAGE")"
T2=$(date +%s.%N)

DB_SIZE=$(du -h "$DUMP" | cut -f1)
ST_SIZE=$(du -h "$TARBALL" | cut -f1)
echo "Sao lưu xong:"
echo "  DB      : $DUMP ($DB_SIZE, mất $(awk "BEGIN{printf \"%.1f\", $T1 - $T0}")s)"
echo "  Kho tệp: $TARBALL ($ST_SIZE, mất $(awk "BEGIN{printf \"%.1f\", $T2 - $T1}")s)"
echo "Khôi phục bằng: ./scripts/restore.sh $DUMP $TARBALL"
