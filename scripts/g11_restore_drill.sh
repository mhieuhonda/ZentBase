#!/usr/bin/env bash
# Bài tập khôi phục G11 (chạy thật, đo thời gian): gieo dữ liệu → sao lưu →
# xoá sạch môi trường → khôi phục → kiểm chứng từng phần.
set -euo pipefail
export PATH=/tmp/pgclient/usr/lib/postgresql/18/bin:/tmp/pg18/bin:$PATH
export LD_LIBRARY_PATH=/tmp/pglibpq/usr/lib/x86_64-linux-gnu${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}
B=http://127.0.0.1:8080
J=/tmp/zbdrill.jar
SEED_DATA=/tmp/drill_seed.json

echo "===== 0. Dựng dữ liệu ban đầu ====="
U=drill$(date +%s)
curl -s -X POST "$B/register" -d "username=$U&email=$U@zentbase.dev&password=du-doan-roi-2026" -c $J -o /dev/null
BASE=$(curl -s -X POST "$B/api/v1/bases" -H "Content-Type: application/json" -d '{"name":"Kho drill","description":""}' -b $J | python3 -c "import json,sys;print(json.load(sys.stdin)['id'])")
TABLE=$(curl -s -X POST "$B/api/v1/bases/$BASE/tables" -H "Content-Type: application/json" -d '{"name":"Đơn hàng","fields":[{"key":"ten","name":"Tên","field_type":"single_line","is_primary":true},{"key":"sl","name":"Số lượng","field_type":"number"}]}' -b $J | python3 -c "import json,sys;print(json.load(sys.stdin)['id'])")
python3 -c "
import io, psycopg2
conn = psycopg2.connect('postgres://zentbase:zentbase@127.0.0.1:5432/zentbase')
cur = conn.cursor()
cur.execute(\"select physical_name from db_tables where id = '$TABLE'\")
buf = io.StringIO()
for i in range(500):
    buf.write('Đơn hàng drill số %d\n' % i)
buf.seek(0)
cur.copy_expert('copy ' + cur.fetchone()[0] + ' (f_ten) from stdin with (format csv)', buf)
conn.commit()"
curl -s -X POST "$B/api/v1/notes" -H "Content-Type: application/json" -d '{"title":"Ghi chú drill","body":"nội dung phục vụ bài tập khôi phục","tags":["drill"]}' -b $J -o /dev/null
NOW=$(date -u +%Y-%m-%dT%H:%M:%SZ)
curl -s -X POST "$B/api/v1/calendar/events" -H "Content-Type: application/json" -d "{\"title\":\"Sự kiện drill\",\"body\":\"\",\"location\":\"Hà Nội\",\"starts_at\":\"$NOW\",\"ends_at\":\"$NOW\"}" -b $J -o /dev/null
python3 -c "
import struct, zlib
w = h = 64
raw = b''.join(b'\x00' + b'\xd0\x20\x20' * w for _ in range(h))
def chunk(t, d):
    c = t + d
    return struct.pack('>I', len(d)) + c + struct.pack('>I', zlib.crc32(c) & 0xffffffff)
open('/tmp/drill.png', 'wb').write(
    b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', w, h, 8, 2, 0, 0, 0))
    + chunk(b'IDAT', zlib.compress(raw)) + chunk(b'IEND', b''))"
FID=$(curl -s -X POST "$B/api/v1/files" -F "file=@/tmp/drill.png;filename=anh-drill.png;type=image/png" -b $J | python3 -c "import json,sys;print(json.load(sys.stdin)['file']['id'])")
SHARE=$(curl -s -X POST "$B/api/v1/files/$FID/shares" -H "Content-Type: application/json" -d '{}' -b $J | python3 -c "import json,sys;print(json.load(sys.stdin)['url'])")
echo "đã dựng: 500 bản ghi, 1 ghi chú, 1 sự kiện, 1 tệp, share=$SHARE"
python3 -c "
import json
json.dump({'table': '$TABLE', 'file': '$FID', 'share': '$SHARE', 'user': '$U'}, open('$SEED_DATA','w'))
"
sleep 1
echo
echo "===== 1. Sao lưu ====="
rm -rf /tmp/zb-backup && mkdir -p /tmp/zb-backup
./scripts/backup.sh /tmp/zb-backup
echo
echo "===== 2. Xoá sạch môi trường (server dừng, DB drop, storage xoá) ====="
pkill -f 'target/release/zentbase'; sleep 2
psql "postgres://zentbase:zentbase@127.0.0.1:5432/postgres" -c "select pg_terminate_backend(pid) from pg_stat_activity where datname='zentbase' and pid <> pg_backend_pid()" -o /dev/null
dropdb -h 127.0.0.1 -U zentbase zentbase
rm -rf data/storage
echo "đã xoá sạch: DB zentbase + data/storage"
ls /tmp/zb-backup > /dev/null
echo
echo "===== 3. Khôi phục ====="
./scripts/restore.sh /tmp/zb-backup/zb-*-db.dump /tmp/zb-backup/zb-*-storage.tar.gz --yes
echo
echo "===== 4. Kiểm chứng ====="
(nohup ./target/release/zentbase > /tmp/zentbase.log 2>&1 &)
for i in $(seq 1 20); do curl -s -o /dev/null $B/health && break; sleep 0.5; done
PASS=0; FAIL=0
ok() { echo "  PASS: $1"; PASS=$((PASS+1)); }
bad() { echo "  FAIL: $1"; FAIL=$((FAIL+1)); }
python3 - << 'PYEOF'
import json, sys
d = json.load(open('/tmp/drill_seed.json'))
open('/tmp/drill_env.json','w').write(json.dumps(d))
PYEOF
curl -s "$B/app" -b $J | grep -q ZentBase && ok "đăng nhập bằng cookie CŨ vẫn hoạt động (phiên nằm trong DB)" || bad "cookie cũ không còn hiệu lực"
curl -s "$B/api/v1/tables/$(python3 -c "import json;print(json.load(open('$SEED_DATA'))['table'])")/records?limit=500" -b $J | python3 -c "import json,sys; d=json.load(sys.stdin); assert len(d['records']) == 500, len(d['records'])" && ok "500 bản ghi nguyên vẹn" || bad "bản ghi mất"
FID=$(python3 -c "import json;print(json.load(open('$SEED_DATA'))['file'])")
curl -s "$B/app/files/$FID/raw" -b $J -o /tmp/restored.png && cmp -s /tmp/drill.png /tmp/restored.png && ok "tệp khôi phục đúng từng byte" || bad "tệp khác gốc"
curl -s "$B/app/files/$FID/thumbnail" -b $J -o /dev/null -w "%{http_code}" | grep -q 200 && ok "thumbnail vẫn hoạt động" || bad "thumbnail lỗi"
curl -s "$B/api/v1/notes?q=drill" -b $J | grep -q "Ghi chú drill" && ok "ghi chú + FTS khôi phục" || bad "ghi chú mất"
curl -s "$B/app/calendar" -b $J | grep -q "Sự kiện drill" && ok "sự kiện khôi phục" || bad "sự kiện mất"
SHARE=$(python3 -c "import json;print(json.load(open('$SEED_DATA'))['share'])")
curl -s "$B$SHARE" | grep -q "anh-drill" && ok "link chia sẻ tệp vẫn hoạt động" || bad "share link hỏng"
echo
echo "Kết quả kiểm chứng: $PASS pass / $FAIL fail"
[ "$FAIL" -eq 0 ] || exit 1
