#!/usr/bin/env bash
# Smoke test 2.0 — đóng gói toàn bộ G13–G19 vào MỘT lệnh (G20):
# dựng server thật trên database riêng, chạy lần lượt 7 giai đoạn 2.0,
# rồi bài nâng cấp 1.x → 2.0 không mất dữ liệu.
#
# Cách dùng (chỉ cần PostgreSQL chạy ở 127.0.0.1:5432):
#   ./scripts/smoke_2_0.sh
# Biến tuỳ chọn:
#   ZB_DB_URL    postgres://… (mặc định postgres://zentbase:zentbase@127.0.0.1:5432)
#   KEEP=1       giữ log khi gỡ lỗi
#
# Yêu cầu: psql + pg_dump + python3 (cryptography) trong PATH; binary release
# đã build hoặc cargo trong PATH (script tự build nếu thiếu).
set -u

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PG="${ZB_DB_URL:-postgres://zentbase:zentbase@127.0.0.1:5432}"
DB=zentbase_2_0
DBU="$PG/$DB"
PORT=8200
PW=du-doan-2-0-2026
J=$(mktemp -d /tmp/z20.XXXXXX)
STORAGE=$(mktemp -d /tmp/z20store.XXXXXX)
PASS=0; FAIL=0
ok(){ echo "  PASS: $1"; PASS=$((PASS+1)); }
bad(){ echo "  FAIL: $1"; FAIL=$((FAIL+1)); }

SRV_PID=""
cleanup(){
  [ -n "$SRV_PID" ] && kill $SRV_PID 2>/dev/null
  [ "${KEEP:-0}" = "1" ] || rm -rf "$J" "$STORAGE"
}
trap cleanup EXIT

q(){ psql "$DBU" -tAc "$1" | tr -d ' '; }
log(){ echo; echo "---- $1 ----"; }

# ---------- dựng server 2.0 trên database riêng ----------

if ! psql "${PG}/postgres" -c "select 1" >/dev/null 2>&1; then
  echo "không nối được PostgreSQL ở $PG (cần psql trong PATH)"
  exit 1
fi
psql "${PG}/postgres" -c "drop database if exists $DB;" >/dev/null 2>&1
psql "${PG}/postgres" -c "create database $DB owner zentbase;" >/dev/null 2>&1

BIN="$ROOT/target/release/zentbase"
if [ ! -x "$BIN" ]; then
  (cd "$ROOT" && cargo build --release) || exit 1
fi

start_server(){
  # $1 = port; server ghi log vào $J/server.log. SMTP trỏ sink 2525 của
  # smoke_g16 (báo cáo định kỳ); các giai đoạn khác không đụng tới.
  # ZB_WEBHOOK_ALLOW_HOSTS: G17/G8 cần webhook đích 127.0.0.1 (receiver của
  # smoke) — allowlist tường minh của admin thay vì mở khoá SSRF toàn cục.
  ZB_LISTEN_ADDR=127.0.0.1:$1 DATABASE_URL=$DBU \
  ZB_STORAGE_DIR=$STORAGE ZB_SESSION_TTL_HOURS=1 \
  ZB_WEBHOOK_ALLOW_HOSTS=127.0.0.1 \
  ZB_SMTP_HOST=127.0.0.1 ZB_SMTP_PORT=2525 ZB_SMTP_FROM=zentbase@test.local \
  "$BIN" > "$J/server_$1.log" 2>&1 &
  SRV_PID=$!
}
wait_ready(){ # $1 port, $2 max_s
  local t0=$(date +%s)
  while true; do
    curl -s "http://127.0.0.1:$1/health/ready" 2>/dev/null | grep -q '"status":"ready"' && return 0
    [ $(( $(date +%s) - t0 )) -gt "$2" ] && return 1
    sleep 0.5
  done
}

log "dựng server 2.0 trên database riêng ($DB, cổng $PORT)"
start_server $PORT
wait_ready $PORT 30 && ok "server 2.0 sẵn sàng (migration tự chạy)" \
  || { bad "server không sẵn sàng"; cat "$J/server_$PORT.log" | tail -20; exit 1; }
# Số migration kỳ vọng = số tệp trong migrations/ (đếm động: fix đợt audit
# thêm 0019–0022, sau này thêm nữa cũng không phải sửa script).
EXPECT_MIG=$(ls "$ROOT/migrations" | grep -cE '^[0-9]{4}_.*\.sql$')
MIG=$(q "select count(*) from _sqlx_migrations")
[ "$MIG" = "$EXPECT_MIG" ] && ok "đủ $EXPECT_MIG migration (11 của 1.x + phần 2.0/fix audit)" || bad "migration lệch: $MIG/$EXPECT_MIG"

B=http://127.0.0.1:$PORT
export ZB_DB_URL="$DBU"

# Người chủ hệ thống: tài khoản đầu tiên là owner.
U=chuhe$RANDOM
curl -s -X POST "$B/register" -d "username=$U&email=$U@zentbase.dev&password=$PW" -c $J/a.jar -o /dev/null

# ---------- 1..7: bảy giai đoạn 2.0 chạy đúng script riêng ----------

# G13–G17 cần server ở 127.0.0.1:8080 theo đúng script riêng của từng giai
# đoạn: dựng tiếp server phụ trên 8080 trỏ cùng DB (chỉ khác cổng).
PORT2=8080
log "G13–G17: server phụ trên cổng 8080 cho smoke riêng từng giai đoạn"
start_server $PORT2
if wait_ready $PORT2 30; then ok "server cổng 8080 sẵn sàng"; else
  bad "server phụ không lên được (cổng 8080 bận?) — tắt tiến trình đang chiếm rồi chạy lại"
  kill $SRV_PID 2>/dev/null; SRV_PID=""; exit 1
fi

# Chạy một smoke giai đoạn: các script giai đoạn luôn exit 0, verdict nằm ở
# dòng tổng kết "Gxx OK —" / "Gxx CÒN LỖI" — soi chữ đó, không tin exit code.
run_stage(){ # $1 = số giai đoạn
  local out; out=$(bash "$ROOT/scripts/smoke_g$1.sh" 2>&1)
  echo "$out"
  if echo "$out" | tail -3 | grep -q "CÒN LỖI"; then
    return 1
  elif echo "$out" | tail -3 | grep -q "OK —"; then
    return 0
  fi
  return 1  # không có dòng tổng kết = coi như lỗi
}

for G in 13 14 15 16 17; do
  log "2.0-G$G"
  # Khởi động lại server phụ trước mỗi giai đoạn: bộ đếm rate-limit register
  # nằm trong process — chạy dồn 7 giai đoạn cùng một IP sẽ lock đăng ký
  # của giai đoạn sau (G16/G17 tạo user riêng). Restart cho mỗi giai đoạn
  # đúng như từng smoke chạy độc lập.
  [ -n "$SRV_PID" ] && kill $SRV_PID 2>/dev/null
  sleep 1
  start_server $PORT2
  if wait_ready $PORT2 30; then :; else
    bad "server phụ không lên lại trước G$G"
    continue
  fi
  if run_stage $G; then
    ok "G$G đóng"
  else
    bad "G$G còn lỗi (xem đầu ra ngay trên)"
  fi
done

# G18 + G19 tự dựng server riêng trên database riêng — chạy trực tiếp.
kill $SRV_PID 2>/dev/null; SRV_PID=""
sleep 1
for G in 18 19; do
  log "2.0-G$G"
  if run_stage $G; then
    ok "G$G đóng"
  else
    bad "G$G còn lỗi (xem đầu ra ngay trên)"
  fi
done

# ---------- 8: nâng cấp thật 1.x → 2.0 không mất dữ liệu ----------

log "nâng cấp 1.x → 2.0: dựng DB đời 1.x rồi nâng binary"

DB1=zentbase_2_0_upgrade
DBU1="$PG/$DB1"
psql "${PG}/postgres" -c "drop database if exists $DB1;" >/dev/null 2>&1
psql "${PG}/postgres" -c "create database $DB1 owner zentbase;" >/dev/null 2>&1

# "1.x": schema 1.0 = 11 migration đầu. Chạy từng migration 1..11 thủ công
# vào DB mới, rồi ghi nhận vào _sqlx_migrations với checksum THẬT copy từ
# DB zentbase_2_0 (do đúng binary này chạy migration) — SQLx đối chiếu
# checksum, ghi tay 0 sẽ bị coi là migration bị sửa và chặn khởi động.
psql "$DBU1" -q -c "create table if not exists _sqlx_migrations (version bigint primary key, description text not null, installed_on timestamp default now(), success boolean not null, checksum bytea not null, execution_time bigint)"
for f in $(ls "$ROOT/migrations/" | grep -E '^00(0[1-9]|1[01])_' | sort); do
  psql "$DBU1" -q -v ON_ERROR_STOP=0 -f "$ROOT/migrations/$f" >/dev/null 2>&1 || true
done
# Copy 11 hàng (kèm checksum thật) từ DB zentbase_2_0 — do đúng binary này
# chạy migration. pg_dump bảng này rồi lọc 11 dòng INSERT đầu.
pg_dump "$DBU" --table=_sqlx_migrations --data-only --no-owner --inserts 2>/dev/null \
  | grep "^INSERT INTO" | head -11 > "$J/mig11.sql"
psql "$DBU1" -q -f "$J/mig11.sql"
V11=$(psql "$DBU1" -tAc "select count(*) from information_schema.tables where table_schema='public' and table_name != '_sqlx_migrations'" | tr -d ' ')
MIG11=$(psql "$DBU1" -tAc "select count(*) from _sqlx_migrations" | tr -d ' ')
# Schema 1.x đúng: có bảng lõi 1.x, chưa có bảng nào của 2.0.
HAS1X=$(psql "$DBU1" -tAc "select count(*) from information_schema.tables where table_schema='public' and table_name in ('users','bases','db_tables','fields','files','sessions')" | tr -d ' ')
HAS2X=$(psql "$DBU1" -tAc "select count(*) from information_schema.tables where table_schema='public' and table_name in ('e2ee_devices','e2ee_spaces','chat_rooms','chat_messages','dashboards','automation_rules','fed_peers','plugins')" | tr -d ' ')
{ [ "$MIG11" = "11" ] && [ "$HAS1X" -ge 6 ] && [ "$HAS2X" = "0" ]; } \
  && ok "schema 1.x dựng xong ($V11 bảng, 11 migration, chưa có bảng 2.0)" \
  || bad "schema 1.x lệch: $V11 bảng, $MIG11 migration, bảng 2.0: $HAS2X"

# Nạp dữ liệu 1.x: một người dùng, một base, bảng, 30 bản ghi.
# Password hash sinh bằng python-argon2 đúng tham số Rust (Argon2id m=19456,
# t=2, p=1) — chính là thuật toán hai bản dùng chung, nên đăng nhập sau nâng
# cấp là kiểm chứng thật của "không mất dữ liệu người dùng".
HASH=$(python3 -c "
from argon2 import PasswordHasher
print(PasswordHasher(time_cost=2, memory_cost=19456, parallelism=1).hash('$PW'))")
# -tA lấy giá trị sạch; "returning id" qua psql trả thêm dòng trạng thái nên
# tách bằng head -1.
UID1=$(psql "$DBU1" -tAc "insert into users (username, email, password_hash, is_bootstrap_admin)
  values ('u1x', 'u1x@zentbase.dev', '$HASH', true) returning id" 2>/dev/null | head -1 | tr -d ' ')
[ -n "$UID1" ] && ok "người dùng 1.x nạp được (Argon2id cùng tham số)" || bad "không nạp được người dùng 1.x"
psql "$DBU1" -q -c "insert into user_roles (user_id, role_id) select '$UID1', id from roles where key='owner'"

# Base + bảng + bản ghi 1.x (tên cột của schema 1.x: db_tables, physical rec_1x).
B1ID=$(psql "$DBU1" -tAc "insert into bases (name, owner_id) values ('Kho 1.x', '$UID1') returning id" 2>/dev/null | head -1 | tr -d ' ')
T1ID=$(psql "$DBU1" -tAc "insert into db_tables (base_id, name, physical_name) values ('$B1ID', 'Hang 1.x', 'rec_1x') returning id" 2>/dev/null | head -1 | tr -d ' ')
psql "$DBU1" -q -c "insert into fields (table_id, key, name, field_type, is_primary, position) values ('$T1ID', 'ten', 'Tên', 'single_line', true, 0)"
psql "$DBU1" -q -c "create table rec_1x (id uuid primary key default gen_random_uuid(), created_at timestamptz default now(), modified_at timestamptz default now(), data jsonb not null default '{}')"
for i in $(seq 1 30); do
  psql "$DBU1" -q -c "insert into rec_1x (data) values ('{\"ten\":\"hàng 1.x số $i\",\"so_luong\":$i}')" 2>/dev/null
done
NREC=$(psql "$DBU1" -tAc "select count(*) from rec_1x" | tr -d ' ')
[ "$NREC" = "30" ] && ok "30 bản ghi 1.x nạp xong" || bad "bản ghi 1.x lệch: $NREC"

# Phân quyền 1.x: vai toàn cục nằm ở user_roles (bảng đúng của 1.x).
ROLE1=$(psql "$DBU1" -tAc "select r.name from user_roles ur join roles r on r.id=ur.role_id
  where ur.user_id='$UID1' and ur.base_id is null" 2>/dev/null | head -1 | tr -d ' ')
[ -n "$ROLE1" ] && ok "vai 1.x nạp xong ($ROLE1)" || bad "mất vai 1.x"

# Nâng cấp: binary 2.0 khởi động trên DB 1.x — migration 12+ tự chạy.
UPORT=8201
USTORAGE=$(mktemp -d /tmp/z20up.XXXXXX)
ZB_LISTEN_ADDR=127.0.0.1:$UPORT DATABASE_URL=$DBU1 \
ZB_STORAGE_DIR=$USTORAGE "$BIN" > "$J/up.log" 2>&1 &
UPID=$!
t0=$(date +%s)
READY=1
while true; do
  curl -s "http://127.0.0.1:$UPORT/health/ready" 2>/dev/null | grep -q '"status":"ready"' && break
  [ $(( $(date +%s) - t0 )) -gt 30 ] && READY=0 && break
  sleep 0.5
done
if [ "$READY" = "1" ]; then
  ok "binary 2.0 nâng cấp DB 1.x lên đủ migration khi khởi động"
else
  bad "server nâng cấp không sẵn sàng"; tail -20 "$J/up.log"
fi
MIGUP=$(psql "$DBU1" -tAc "select count(*) from _sqlx_migrations" | tr -d ' ')
[ "$MIGUP" = "$EXPECT_MIG" ] && ok "DB sau nâng cấp đủ $EXPECT_MIG migration" || bad "migration sau nâng cấp lệch: $MIGUP/$EXPECT_MIG"

# Không mất dữ liệu: 30 bản ghi còn nguyên, người dùng đăng nhập được bằng
# mật khẩu cũ, vai không đổi.
NREC2=$(psql "$DBU1" -tAc "select count(*) from rec_1x" | tr -d ' ')
[ "$NREC2" = "30" ] && ok "30 bản ghi 1.x nguyên vẹn sau nâng cấp" || bad "mất bản ghi: $NREC2/30"
code=$(curl -s -o /dev/null -w "%{http_code}" -X POST "http://127.0.0.1:$UPORT/login" -d "identifier=u1x&password=$PW" -c $J/up.jar)
{ [ "$code" = "303" ] || [ "$code" = "302" ]; } && ok "đăng nhập bằng mật khẩu 1.x sau nâng cấp" || bad "đăng nhập sau nâng cấp lỗi ($code)"
ROLE2=$(psql "$DBU1" -tAc "select r.name from user_roles ur join roles r on r.id=ur.role_id
  where ur.user_id='$UID1' and ur.base_id is null" 2>/dev/null | head -1 | tr -d ' ')
[ "$ROLE2" = "$ROLE1" ] && ok "vai người dùng không đổi qua nâng cấp" || bad "vai đổi: $ROLE1 → $ROLE2"

# Tính năng 2.0 dùng được ngay trên DB vừa nâng cấp, E2EE vẫn tắt mặc định:
# chat (bảng mới) hoạt động, E2EE của người dùng cũ ở trạng thái chưa bật.
curl -s -X POST "http://127.0.0.1:$UPORT/login" -d "identifier=u1x&password=$PW" -c $J/up.jar -o /dev/null
E2=$(psql "$DBU1" -tAc "select count(*) from e2ee_user_state where enabled_at is not null" | tr -d ' ')
[ "$E2" = "0" ] && ok "E2EE tắt mặc định sau nâng cấp (người dùng tự bật)" || bad "E2EE bật tự sai: $E2"
curl -s "http://127.0.0.1:$UPORT/app/chat" -b $J/up.jar | grep -qi "chat" && ok "chat 2.0 mở được trên DB vừa nâng cấp" || bad "chat không mở được sau nâng cấp"

kill $UPID 2>/dev/null
rm -rf "$USTORAGE"

# ---------- tổng kết ----------

log "kết quả"
echo "PASS=$PASS FAIL=$FAIL"
if [ "$FAIL" -eq 0 ]; then
  echo "2.0 OK — G13–G19 đóng đủ, nâng cấp 1.x không mất dữ liệu. Sẵn sàng phát hành."
else
  echo "2.0 CÒN LỖI — xem các dòng FAIL ở trên."
  exit 1
fi
