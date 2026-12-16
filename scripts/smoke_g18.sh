#!/usr/bin/env bash
# Smoke test 2.0-G18 — Chia sẻ liên máy chủ (federation).
# Tiêu chí nghiệm thu:
#   1. Hai instance thật chia sẻ bảng chỉ đọc hoạt động đúng quyền đã cấu hình.
#   2. Thu hồi chia sẻ bên phát sinh có hiệu lực bên nhận trong ~1 phút.
#   3. Chính script này dựng hai server thật (không dùng mock / stub gì).
# Phụ: chia sẻ hai chiều, gỡ phía nhận lan ngược, chia sẻ tệp, khác major
# version bị từ chối kèm thông báo rõ, nội dung E2EE không federate, chữ ký
# mã mời sai bị từ chối, audit log ở cả hai đầu.
#
# Yêu cầu: PostgreSQL chạy ở 127.0.0.1:5432 (psql trong PATH hoặc $HOME/pg18),
# role zentbase:zentbase có quyền tạo database; binary release đã build
# (cargo build --release) — hoặc cargo trong PATH để script tự build.

set -u
export PATH="$HOME/pg18/bin:$HOME/pg18/usr/lib/postgresql/18/bin:$PATH"
export LD_LIBRARY_PATH="$HOME/pg18/usr/lib/x86_64-linux-gnu${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="$ROOT/target/release/zentbase"
DB1=zentbase_g18a
DB2=zentbase_g18b
PORT1=8180
PORT2=8181
A=http://127.0.0.1:$PORT1
B=http://127.0.0.1:$PORT2
PG=postgres://zentbase:zentbase@127.0.0.1:5432
DBA="$PG/$DB1"
DBB="$PG/$DB2"
PW=du-doan-g18-2026
PASS=0; FAIL=0
ok(){ echo "  PASS: $1"; PASS=$((PASS+1)); }
bad(){ echo "  FAIL: $1"; FAIL=$((FAIL+1)); }
J=$(mktemp -d /tmp/z18.XXXXXX)
SRV_PID=""
cleanup(){
  [ -n "$SRV_PID" ] && kill $SRV_PID 2>/dev/null
  rm -rf "$J"
}
trap cleanup EXIT

q(){ psql "$1" -tAc "$2" | tr -d ' '; }
CSRF(){ curl -s "$1/app/federation" -b "$2" | grep -oP 'zb_csrf" value="\K[0-9a-f]+' | head -1; }

# ---------- dựng hai server thật ----------

if ! psql -h 127.0.0.1 -U postgres -c "select 1" >/dev/null 2>&1; then
  echo "không nối được PostgreSQL 127.0.0.1:5432 (psql)"; exit 1
fi
if [ ! -x "$BIN" ]; then
  if command -v cargo >/dev/null 2>&1; then
    (cd "$ROOT" && cargo build --release) || { echo "build release thất bại"; exit 1; }
  else
    echo "thiếu $BIN và không có cargo để build"; exit 1
  fi
fi
psql -h 127.0.0.1 -U postgres -c "drop database if exists $DB1" -c "drop database if exists $DB2" >/dev/null
psql -h 127.0.0.1 -U postgres -c "create database $DB1 owner zentbase" -c "create database $DB2 owner zentbase" >/dev/null
STORAGE=$(mktemp -d /tmp/z18store.XXXXXX)

start(){ # $1=db $2=port $3=tên hiển thị $4=log
  env DATABASE_URL="$PG/$1" ZB_LISTEN_ADDR="127.0.0.1:$2" \
      ZB_STORAGE=local ZB_STORAGE_DIR="$STORAGE/$2" \
      ZB_SERVER_NAME="$3" ZB_PUBLIC_URL="http://127.0.0.1:$2" \
      RUST_LOG=zentbase=warn "$BIN" > "$4" 2>&1 &
  echo $!
}
mkdir -p "$STORAGE/$PORT1" "$STORAGE/$PORT2"
SRV_PID="$(start $DB1 $PORT1 "ZentBase A" $J/a.log) $(start $DB2 $PORT2 "ZentBase B" $J/b.log)"

UP=""
for i in $(seq 1 40); do
  H1=$(curl -s -o /dev/null -w "%{http_code}" "$A/health/ready" 2>/dev/null)
  H2=$(curl -s -o /dev/null -w "%{http_code}" "$B/health/ready" 2>/dev/null)
  [ "$H1" = "200" ] && [ "$H2" = "200" ] && UP=1 && break
  sleep 1
done
if [ -n "$UP" ]; then ok "hai server thật chạy ở :$PORT1 và :$PORT2"; else bad "không dựng được hai server (xem $J/*.log)"; exit 1; fi

WA=$(curl -s "$A/.well-known/zentbase")
WB=$(curl -s "$B/.well-known/zentbase")
echo "$WA" | grep -q '"public_key"' && [ ${#WA} -gt 100 ] && ok "well-known công bố khoá Ed25519 + phiên bản" || bad "well-known thiếu"
[ "$(echo "$WA" | python3 -c 'import json,sys; print(json.load(sys.stdin)["instance_id"])')" != \
  "$(echo "$WB" | python3 -c 'import json,sys; print(json.load(sys.stdin)["instance_id"])')" ] \
  && ok "mỗi máy chủ một định danh nút riêng" || bad "định danh nút trùng nhau"

# ---------- tài khoản owner hai đầu ----------

for k in a b; do
  curl -s -X POST "$( [ $k = a ] && echo $A || echo $B )/register" \
    -d "username=z18$k&email=z18$k@zentbase.dev&password=$PW" -c $J/$k.jar -o /dev/null
done
psql "$DBA" -q -c "update user_roles set role_id=(select id from roles where key='owner') where base_id is null and user_id=(select id from users where username='z18a')"
psql "$DBB" -q -c "update user_roles set role_id=(select id from roles where key='owner') where base_id is null and user_id=(select id from users where username='z18b')"
CA=$(CSRF $A $J/a.jar); CB=$(CSRF $B $J/b.jar)
[ -n "$CA" ] && [ -n "$CB" ] && ok "đăng nhập + CSRF hai máy chủ" || bad "đăng nhập"

# ---------- khai báo peer hai chiều ----------

R=$(curl -s -X POST "$A/api/v1/federation/peers" -b $J/a.jar -H "X-CSRF-Token: $CA" -H "Origin: $A" -H "Content-Type: application/json" -d "{\"url\":\"$B\"}")
echo "$R" | grep -q '"instance_id"' && ok "A khai báo B (ghim khoá công khai)" || bad "A khai báo B: $R"
R=$(curl -s -X POST "$B/api/v1/federation/peers" -b $J/b.jar -H "X-CSRF-Token: $CB" -H "Origin: $B" -H "Content-Type: application/json" -d "{\"url\":\"$A\"}")
echo "$R" | grep -q '"instance_id"' && ok "B khai báo A (whitelist hai chiều)" || bad "B khai báo A: $R"
PA=$(q "$DBA" "select id from fed_peers limit 1")
PB=$(q "$DBB" "select id from fed_peers limit 1")

P=$(curl -s -X POST "$A/api/v1/federation/peers/$PA/ping" -b $J/a.jar -H "X-CSRF-Token: $CA" -H "Origin: $A")
P2=$(curl -s -X POST "$B/api/v1/federation/peers/$PB/ping" -b $J/b.jar -H "X-CSRF-Token: $CB" -H "Origin: $B")
[ "$P" = '{"ok":true}' ] && [ "$P2" = '{"ok":true}' ] && ok "bắt tay hai chiều thành công" || bad "ping: $P / $P2"

# gọi /fed/v1 không chữ ký → 401
CODE=$(curl -s -o /dev/null -w "%{http_code}" "$A/fed/v1/ping" -X POST)
[ "$CODE" = "401" ] && ok "yêu cầu federation không chữ ký bị từ chối (401)" || bad "fed không ký trả $CODE"

# ---------- bảng gốc trên A + share cho B ----------

BASE=$(curl -s -X POST "$A/api/v1/bases" -b $J/a.jar -H "X-CSRF-Token: $CA" -H "Origin: $A" -H "Content-Type: application/json" -d '{"name":"Kho G18","description":"smoke"}' | grep -oP '"id":"\K[0-9a-f-]{36}' | head -1)
[ -n "$BASE" ] && ok "tạo base trên A" || bad "tạo base"
TID=$(curl -s -X POST "$A/api/v1/bases/$BASE/tables" -b $J/a.jar -H "X-CSRF-Token: $CA" -H "Origin: $A" -H "Content-Type: application/json" -d '{"name":"Don hang","fields":[{"key":"nhom","name":"Nhom","field_type":"single_select","config":{"options":["A","B"]},"is_primary":true},{"key":"so_luong","name":"So luong","field_type":"number"}]}' | grep -oP '"id":"\K[0-9a-f-]{36}' | head -1)
[ -n "$TID" ] && ok "tạo bảng gốc" || bad "tạo bảng"
for n in 1 2 3; do
  curl -s -X POST "$A/api/v1/tables/$TID/records" -b $J/a.jar -H "X-CSRF-Token: $CA" -H "Origin: $A" -H "Content-Type: application/json" -d "{\"data\":{\"nhom\":\"B\",\"so_luong\":$n}}" -o /dev/null
done
PHYA=$(q "$DBA" "select physical_name from db_tables where id='$TID'")
NA=$(q "$DBA" "select count(*) from $PHYA where deleted_at is null")
[ "$NA" = "3" ] && ok "3 bản ghi gốc trên A" || bad "bản ghi gốc $NA"

R=$(curl -s -X POST "$A/api/v1/federation/shares" -b $J/a.jar -H "X-CSRF-Token: $CA" -H "Origin: $A" -H "Content-Type: application/json" -d "{\"kind\":\"table\",\"table_id\":\"$TID\",\"peer_id\":\"$PA\"}")
SHARE=$(echo "$R" | grep -oP '"id":"\K[0-9a-f-]{36}')
INVITE=$(echo "$R" | python3 -c "import json,sys; print(json.load(sys.stdin)['invite'])" 2>/dev/null)
[ -n "$SHARE" ] && [ ${#INVITE} -gt 100 ] && ok "tạo share + mã mời có chữ ký (${#INVITE} ký tự)" || bad "tạo share: $R"

# trang mời công khai hiển thị đúng và mã giả mạo không có trang
PG=$(curl -s "$A/fed/invite/$INVITE")
echo "$PG" | grep -q "ZentBase A" && grep -q "Don hang" <<< "$PG" && ok "liên kết mời công khai hiển thị nội dung" || bad "trang mời"
# đổi chắc chắn một ký tự giữa mã (ký tự vị trí 5) — chữ ký không khớp nữa.
C5="${INVITE:5:1}"; [ "$C5" = "A" ] && C5=B || C5=A
BADINV="${INVITE:0:5}$C5${INVITE:6}"
curl -s -o /dev/null -w "%{http_code}" "$A/fed/invite/$BADINV" | grep -q "404" && ok "mã mời bị sửa một ký tự → không còn trang" || bad "mã giả mạo vẫn hiện"

# ---------- B chấp nhận + mirror chỉ đọc ----------

R=$(curl -s -X POST "$B/api/v1/federation/inbound" -b $J/b.jar -H "X-CSRF-Token: $CB" -H "Origin: $B" -H "Content-Type: application/json" -d "{\"code\":\"$INVITE\"}")
MT=$(echo "$R" | python3 -c "import json,sys; print(json.load(sys.stdin).get('table_id',''))" 2>/dev/null)
[ -n "$MT" ] && ok "B chấp nhận mã mời → bảng mirror" || bad "chấp nhận: $R"
PHYB=$(q "$DBB" "select physical_name from db_tables where id='$MT'")
NB=""
for i in $(seq 1 12); do
  NB=$(q "$DBB" "select count(*) from $PHYB where deleted_at is null")
  [ "$NB" = "3" ] && break
  sleep 5
done
[ "$NB" = "3" ] && ok "mirror nhận đủ 3 bản ghi" || bad "mirror có $NB/3"
V=$(q "$DBB" "select string_agg(f_so_luong::text, ',' order by f_so_luong) from $PHYB where deleted_at is null")
[ "$V" = "1,2,3" ] && ok "giá trị cột riêng (số lượng) đồng bộ đúng" || bad "số lượng mirror: $V"

# đúng quyền đã cấu hình: chỉ đọc — mọi đường ghi bị chặn
E=$(curl -s -X POST "$B/api/v1/tables/$MT/records" -b $J/b.jar -H "X-CSRF-Token: $CB" -H "Origin: $B" -H "Content-Type: application/json" -d '{"data":{"nhom":"A","so_luong":9}}')
echo "$E" | grep -q "chỉ đọc" && ok "tạo bản ghi trên mirror bị chặn" || bad "mirror cho ghi: $E"
RID=$(q "$DBB" "select id from $PHYB limit 1")
E=$(curl -s -X PUT "$B/api/v1/tables/$MT/records/$RID" -b $J/b.jar -H "X-CSRF-Token: $CB" -H "Origin: $B" -H "Content-Type: application/json" -d '{"data":{"so_luong":99}}')
echo "$E" | grep -q "chỉ đọc" && ok "sửa bản ghi trên mirror bị chặn" || bad "mirror cho sửa: $E"
E=$(curl -s -X POST "$B/api/v1/tables/$MT/fields" -b $J/b.jar -H "X-CSRF-Token: $CB" -H "Origin: $B" -H "Content-Type: application/json" -d '{"key":"moi","name":"Moi","field_type":"single_line"}')
echo "$E" | grep -q "chỉ đọc" && ok "thêm trường / đổi cấu trúc bị chặn" || bad "mirror cho thêm trường: $E"
E=$(curl -s -X DELETE "$B/api/v1/tables/$MT" -b $J/b.jar -H "X-CSRF-Token: $CB" -H "Origin: $B")
echo "$E" | grep -q "chỉ đọc" && ok "xoá bảng mirror bị chặn" || bad "mirror cho xoá bảng: $E"
NB2=$(q "$DBB" "select count(*) from $PHYB where deleted_at is null")
[ "$NB2" = "3" ] && ok "mirror nguyên vẹn sau các lần thử ghi" || bad "mirror đổi sau khi chặn"

# ---------- delta: sửa / thêm / thùng rác / khôi phục ----------

RID1=$(q "$DBA" "select id from $PHYA order by created_at limit 1")
curl -s -X PUT "$A/api/v1/tables/$TID/records/$RID1" -b $J/a.jar -H "X-CSRF-Token: $CA" -H "Origin: $A" -H "Content-Type: application/json" -d '{"data":{"so_luong":10}}' -o /dev/null
curl -s -X POST "$A/api/v1/tables/$TID/records" -b $J/a.jar -H "X-CSRF-Token: $CA" -H "Origin: $A" -H "Content-Type: application/json" -d '{"data":{"nhom":"A","so_luong":4}}' -o /dev/null
RID2=$(q "$DBA" "select id from $PHYA order by created_at offset 1 limit 1")
curl -s -X DELETE "$A/api/v1/tables/$TID/records/$RID2" -b $J/a.jar -H "X-CSRF-Token: $CA" -H "Origin: $A" -o /dev/null
DELTA=""
for i in $(seq 1 14); do
  V1=$(q "$DBB" "select f_so_luong from $PHYB where id='$RID1'")
  N=$(q "$DBB" "select count(*) from $PHYB where deleted_at is null")
  D2=$(q "$DBB" "select deleted_at is not null from $PHYB where id='$RID2'")
  [ "$V1" = "10" ] && [ "$N" = "3" ] && [ "$D2" = "t" ] && DELTA=1 && break
  sleep 5
done
[ -n "$DELTA" ] && ok "sửa + thêm + thùng rác lan tới B trong một vòng quét" || bad "delta chưa lan ($V1/$N/$D2)"
curl -s -X POST "$A/api/v1/tables/$TID/records/$RID2/restore" -b $J/a.jar -H "X-CSRF-Token: $CA" -H "Origin: $A" -o /dev/null
REST=""
for i in $(seq 1 14); do
  D2=$(q "$DBB" "select deleted_at is not null from $PHYB where id='$RID2'")
  [ "$D2" = "f" ] && REST=1 && break
  sleep 5
done
[ -n "$REST" ] && ok "khôi phục bản ghi gốc lan tới B" || bad "khôi phục chưa lan"

# ---------- thu hồi lan trong ~1 phút ----------

T0=$(date +%s)
curl -s -X POST "$A/api/v1/federation/shares/$SHARE/revoke" -b $J/a.jar -H "X-CSRF-Token: $CA" -H "Origin: $A" -o /dev/null
GONE=""
for i in $(seq 1 14); do
  sleep 5
  ST=$(q "$DBB" "select status from fed_inbound_shares where origin_share_id='$SHARE'")
  NBASE=$(q "$DBB" "select count(*) from bases where name like 'ZentBase A%'")
  if [ "$ST" = "revoked" ] && [ "$NBASE" = "0" ]; then GONE=1; break; fi
done
T1=$(date +%s)
if [ -n "$GONE" ]; then
  ok "thu hồi bên A có hiệu lực bên B sau $((T1-T0))s (mirror đã gỡ, trạng thái revoked)"
else
  bad "thu hồi chưa có hiệu lực sau $((T1-T0))s (st=$ST base=$NBASE)"
fi
NOTIF=$(q "$DBB" "select count(*) from notifications where kind='federation' and body like '%thu hồi%'")
[ "$NOTIF" -ge 1 ] && ok "quản trị B nhận thông báo thu hồi" || bad "thiếu thông báo thu hồi"
AUD_A=$(q "$DBA" "select count(*) from audit_log where action in ('fed.share_created','fed.share_revoked','fed.share_accepted')")
AUD_B=$(q "$DBB" "select count(*) from audit_log where action in ('fed.share_accepted','fed.inbound_revoked')")
[ "$AUD_A" -ge 3 ] && [ "$AUD_B" -ge 2 ] && ok "audit ghi đủ ở cả hai đầu (A=$AUD_A, B=$AUD_B)" || bad "audit thiếu (A=$AUD_A, B=$AUD_B)"

# ---------- hai chiều: B share ngược cho A ----------

BASE2=$(curl -s -X POST "$B/api/v1/bases" -b $J/b.jar -H "X-CSRF-Token: $CB" -H "Origin: $B" -H "Content-Type: application/json" -d '{"name":"Kho B","description":"nguoc chieu"}' | grep -oP '"id":"\K[0-9a-f-]{36}' | head -1)
TID2=$(curl -s -X POST "$B/api/v1/bases/$BASE2/tables" -b $J/b.jar -H "X-CSRF-Token: $CB" -H "Origin: $B" -H "Content-Type: application/json" -d '{"name":"Nhan vien","fields":[{"key":"ten","name":"Ten","field_type":"single_line","is_primary":true}]}' | grep -oP '"id":"\K[0-9a-f-]{36}' | head -1)
curl -s -X POST "$B/api/v1/tables/$TID2/records" -b $J/b.jar -H "X-CSRF-Token: $CB" -H "Origin: $B" -H "Content-Type: application/json" -d '{"data":{"ten":"An"}}' -o /dev/null
R=$(curl -s -X POST "$B/api/v1/federation/shares" -b $J/b.jar -H "X-CSRF-Token: $CB" -H "Origin: $B" -H "Content-Type: application/json" -d "{\"kind\":\"table\",\"table_id\":\"$TID2\",\"peer_id\":\"$PB\"}")
INV2=$(echo "$R" | python3 -c "import json,sys; print(json.load(sys.stdin)['invite'])" 2>/dev/null)
R=$(curl -s -X POST "$A/api/v1/federation/inbound" -b $J/a.jar -H "X-CSRF-Token: $CA" -H "Origin: $A" -H "Content-Type: application/json" -d "{\"code\":\"$INV2\"}")
MTA=$(echo "$R" | python3 -c "import json,sys; print(json.load(sys.stdin).get('table_id',''))" 2>/dev/null)
[ -n "$MTA" ] && ok "chia sẻ hai chiều: A nhận bảng của B" || bad "A nhận: $R"
PHYA2=$(q "$DBA" "select physical_name from db_tables where id='$MTA'")
N2=$(q "$DBA" "select count(*) from $PHYA2 where deleted_at is null")
[ "$N2" = "1" ] && ok "mirror chiều ngược có đủ bản ghi" || bad "mirror ngược $N2 dòng"
# A tự gỡ → B thấy 'closed' (đồng bộ trạng thái hai chiều)
INB=$(q "$DBA" "select id from fed_inbound_shares where local_table_id='$MTA'")
curl -s -X DELETE "$A/api/v1/federation/inbound/$INB" -b $J/a.jar -H "X-CSRF-Token: $CA" -H "Origin: $A" -o /dev/null
sleep 2
STB=$(q "$DBB" "select status from fed_shares where table_id='$TID2'")
AUDB=$(q "$DBB" "select count(*) from audit_log where action='fed.share_closed'")
[ "$STB" = "closed" ] && [ "$AUDB" -ge 1 ] && ok "bên nhận gỡ → share bên phát sinh 'closed' + audit" || bad "gỡ ngược (st=$STB)"

# ---------- chia sẻ tệp ----------

printf 'Noi dung tep federation G18 - hello B!' > $J/tep.txt
UP=$(curl -s -X POST "$A/api/v1/files" -b $J/a.jar -H "X-CSRF-Token: $CA" -H "Origin: $A" -F "file=@$J/tep.txt")
FID=$(echo "$UP" | grep -oP '"id":"\K[0-9a-f-]{36}' | head -1)
[ -n "$FID" ] && ok "tải tệp lên A" || bad "upload: $UP"
R=$(curl -s -X POST "$A/api/v1/federation/shares" -b $J/a.jar -H "X-CSRF-Token: $CA" -H "Origin: $A" -H "Content-Type: application/json" -d "{\"kind\":\"file\",\"file_id\":\"$FID\",\"peer_id\":\"$PA\"}")
INVF=$(echo "$R" | python3 -c "import json,sys; print(json.load(sys.stdin)['invite'])" 2>/dev/null)
R=$(curl -s -X POST "$B/api/v1/federation/inbound" -b $J/b.jar -H "X-CSRF-Token: $CB" -H "Origin: $B" -H "Content-Type: application/json" -d "{\"code\":\"$INVF\"}")
FB=$(echo "$R" | python3 -c "import json,sys; print(json.load(sys.stdin).get('file_id',''))" 2>/dev/null)
[ -n "$FB" ] && ok "B chấp nhận chia sẻ tệp" || bad "nhận tệp: $R"
DL=$(curl -s "$B/api/v1/files/$FB/download" -b $J/b.jar -H "Origin: $B")
[ "$DL" = "Noi dung tep federation G18 - hello B!" ] && ok "nội dung tệp mirror khớp gốc" || bad "nội dung tệp: $DL"
PAGE=$(curl -s -L -X POST "$B/app/files/$FB/rename" -b $J/b.jar -H "X-CSRF-Token: $CB" -H "Origin: $B" --data-urlencode "name=doi.txt" | grep -oP "chỉ đọc[^<\"]*" | head -1)
[ -n "$PAGE" ] && ok "đổi tên tệp mirror bị chặn — chỉ đọc" || bad "tệp mirror cho đổi tên"

# ---------- khác major version → từ chối kèm thông báo rõ ----------

psql "$DBB" -q -c "update fed_peers set their_version='1.4.2' where id='$PB'"
R=$(curl -s -X POST "$B/api/v1/federation/shares" -b $J/b.jar -H "X-CSRF-Token: $CB" -H "Origin: $B" -H "Content-Type: application/json" -d "{\"kind\":\"table\",\"table_id\":\"$TID2\",\"peer_id\":\"$PB\"}")
INV3=$(echo "$R" | python3 -c "import json,sys; print(json.load(sys.stdin)['invite'])" 2>/dev/null)
E=$(curl -s -X POST "$A/api/v1/federation/inbound" -b $J/a.jar -H "X-CSRF-Token: $CA" -H "Origin: $A" -H "Content-Type: application/json" -d "{\"code\":\"$INV3\"}")
echo "$E" | grep -q "không khớp phiên bản lớn" && ok "khác major từ chối kèm thông báo rõ" || bad "version gate: $E"
psql "$DBB" -q -c "update fed_peers set their_version='0.1.0' where id='$PB'"

# ---------- E2EE không federate ----------

psql "$DBB" -q -c "update db_tables set e2ee_base=true where id='$TID2'"
E=$(curl -s -X POST "$B/api/v1/federation/shares" -b $J/b.jar -H "X-CSRF-Token: $CB" -H "Origin: $B" -H "Content-Type: application/json" -d "{\"kind\":\"table\",\"table_id\":\"$TID2\",\"peer_id\":\"$PB\"}")
echo "$E" | grep -q "E2EE" && ok "bảng trong base E2EE bị từ chối chia sẻ" || bad "E2EE gate: $E"
psql "$DBB" -q -c "update db_tables set e2ee_base=false where id='$TID2'"

# ---------- tổng kết ----------

echo
echo "PASS=$PASS FAIL=$FAIL"
if [ "$FAIL" -eq 0 ]; then
  echo "G18 OK — chia sẻ liên máy chủ đạt tiêu chí nghiệm thu trên hai server thật"
  exit 0
else
  echo "G18 CÒN LỖI — xem log server tại $J"
  exit 1
fi
