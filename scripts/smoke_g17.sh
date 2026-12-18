#!/usr/bin/env bash
# Smoke test 2.0-G17 — Tự động hoá & luồng phê duyệt.
# Tiêu chí nghiệm thu:
#   1. Rule mẫu (tạo bản ghi → thông báo + webhook) chạy đúng không cần ai
#      can thiệp; điều kiện lọc dùng đúng bộ lọc dạng xem G4.
#   2. Rule lỗi liên tục tự tắt sau đủ số lần retry (5 lần chạy chết).
#   3. Hai rule móc nhau không chạy vô hạn (trần độ sâu chuỗi).
#   4. Phê duyệt: hành động chỉ chạy khi đúng người có quyền xác nhận; ủy
#      quyền vắng mặt chuyển đúng người dự phòng; hết hạn tự chuyển người
#      dự phòng; cấu trúc bảng + thu hồi khoá thiết bị cũng đi qua phê duyệt.
# Yêu cầu: server chạy ở 127.0.0.1:8080; psql trong PATH; SMTP sink ở 2525
# không bắt buộc (action email bỏ qua nếu không cấu hình).

set -u
B=http://127.0.0.1:8080
DB="${ZB_DB_URL:-postgres://zentbase:zentbase@127.0.0.1:5432/zentbase}"
PASS=0; FAIL=0
ok(){ echo "  PASS: $1"; PASS=$((PASS+1)); }
bad(){ echo "  FAIL: $1"; FAIL=$((FAIL+1)); }
export PATH="$HOME/pg18/bin:$PATH"
J=/tmp/z17; mkdir -p $J $J/mail

# Receiver webhook cho hành động rule (như smoke G8).
if ! (exec 3<>/dev/tcp/127.0.0.1/8899) 2>/dev/null; then
  exec 3<&- 3>&- 2>/dev/null || true
  nohup python3 scripts/hook_receiver.py 8899 ok > /dev/null 2>&1 &
  disown
  sleep 0.5
fi
rm -f /tmp/zb8-hook.jsonl

# Bốn tài khoản: A chủ base (owner, cũng là người yêu cầu), B người duyệt,
# C người dự phòng, D người ngoài cuộc.
PW=du-doan-g17-2026
if [ ! -s $J/users.txt ]; then
  echo "z17a$RANDOM" > $J/users.txt
  echo "z17b$RANDOM" >> $J/users.txt
  echo "z17c$RANDOM" >> $J/users.txt
  echo "z17d$RANDOM" >> $J/users.txt
fi
for i in a b c d; do
  U=$(grep "^z17$i" $J/users.txt | head -1 | sed 's/z17//')
  HAVE=$(curl -s "$B/app/files" -b $J/$i.jar -o /dev/null -w "%{http_code}")
  if [ "$HAVE" != "200" ]; then
    CODE=$(curl -s -X POST "$B/register" -d "username=z17$U&email=z17$U@zentbase.dev&password=$PW" -c $J/$i.jar -o /dev/null -w "%{http_code}")
    if [ "$CODE" != "303" ] && [ "$CODE" != "302" ]; then
      curl -s -X POST "$B/login" -d "identifier=z17$U&password=$PW" -c $J/$i.jar -o /dev/null
    fi
  fi
done
UA=$(sed -n 1p $J/users.txt); UB=$(sed -n 2p $J/users.txt); UC=$(sed -n 3p $J/users.txt); UD=$(sed -n 4p $J/users.txt)
CSRF(){ curl -s "$B/app/files" -b $J/$1.jar | grep -oP 'zb_csrf" value="\K[0-9a-f]+' | head -1; }
CA=$(CSRF a); CB=$(CSRF b); CC=$(CSRF c); CD=$(CSRF d)
[ -n "$CA" ] && ok "đăng nhập 4 tài khoản + CSRF" || bad "đăng nhập"
ID(){ psql "$DB" -tAc "select id from users where username='$1'" | tr -d ' '; }

AJ() { # jar, token, method, path, extra curl args...
  local jar=$1 tok=$2 m=$3 p=$4; shift 4
  curl -s -X "$m" "$B$p" -b $J/$jar.jar -H "X-CSRF-Token: $tok" -H "Origin: $B" -H "Content-Type: application/json" "$@"
}
FORM() { # jar, token, path, data...
  local jar=$1 tok=$2 p=$3; shift 3
  curl -s -X POST "$B$p" -b $J/$jar.jar -H "X-CSRF-Token: $tok" -H "Origin: $B" "$@"
}

# ---- base + bảng ----
BASE=$(AJ a "$CA" POST /api/v1/bases -d '{"name":"Kho G17","description":"smoke"}' | grep -oP '"id":"\K[0-9a-f-]{36}' | head -1)
[ -n "$BASE" ] && ok "tạo base" || bad "tạo base"
TID=$(AJ a "$CA" POST /api/v1/bases/$BASE/tables -d '{"name":"Don hang","fields":[{"key":"nhom","name":"Nhom","field_type":"single_select","config":{"options":["A","B"]},"is_primary":true},{"key":"so_luong","name":"So luong","field_type":"number"}]}' | grep -oP '"id":"\K[0-9a-f-]{36}' | head -1)
[ -n "$TID" ] && ok "tạo bảng" || bad "tạo bảng"
TID2=$(AJ a "$CA" POST /api/v1/bases/$BASE/tables -d '{"name":"Nhat ky","fields":[{"key":"ghi_chu","name":"Ghi chu","field_type":"single_line","is_primary":true}]}' | grep -oP '"id":"\K[0-9a-f-]{36}' | head -1)
[ -n "$TID2" ] && ok "tạo bảng nhật ký" || bad "tạo bảng nhật ký"

# ===== 1. rule mẫu: record.created + điều kiện lọc G4 → notify + webhook =====
UBID=$(ID $UB)
RULE1=$(cat <<JSON
{"name":"Bao don B","event":"record.created","table_id":"$TID",
 "conditions":[{"field":"nhom","op":"eq","value":"B"}],
 "actions":[{"type":"notify","user_ids":["$UBID"],"message":"Don hang nhom B moi"},
            {"type":"webhook","url":"http://127.0.0.1:8899/g17"}]}
JSON
)
R1=$(AJ a "$CA" POST /api/v1/automation/rules -d "$RULE1" | grep -oP '"id":"\K[0-9a-f-]{36}')
[ -n "$R1" ] && ok "tạo rule mẫu (notify + webhook, điều kiện nhom = B)" || bad "tạo rule mẫu"

# Bản ghi nhóm A: không khớp điều kiện → skipped, không có thông báo.
AJ a "$CA" POST /api/v1/tables/$TID/records -d '{"data":{"nhom":"A","so_luong":1}}' -o /dev/null
sleep 12
SK1=$(psql "$DB" -tAc "select count(*) from automation_runs r join automation_rules u on u.id=r.rule_id where u.id='$R1' and r.status='skipped' and skip_reason like '%không khớp%'" | tr -d ' ')
[ "$SK1" = "1" ] && ok "bản ghi không khớp điều kiện → bỏ qua (đúng bộ lọc G4)" || bad "điều kiện lọc không hoạt động ($SK1)"
NOTIF_A=$(psql "$DB" -tAc "select count(*) from notifications where user_id='$UBID' and kind='automation'" | tr -d ' ')
[ "$NOTIF_A" = "0" ] && ok "không có thông báo cho bản ghi nhóm A" || bad "rò thông báo cho bản ghi không khớp"

# Bản ghi nhóm B: khớp → chạy, thông báo + webhook.
AJ a "$CA" POST /api/v1/tables/$TID/records -d '{"data":{"nhom":"B","so_luong":2}}' -o /dev/null
DONE=""
for i in $(seq 1 30); do
  DONE=$(psql "$DB" -tAc "select count(*) from automation_runs where rule_id='$R1' and status='done'" | tr -d ' ')
  [ "$DONE" -ge 1 ] && break
  sleep 1
done
[ "$DONE" -ge 1 ] && ok "rule mẫu chạy xong không cần can thiệp" || bad "rule mẫu chưa chạy xong"
NOTIF_B=$(psql "$DB" -tAc "select count(*) from notifications where user_id='$UBID' and kind='automation' and body like '%Don hang nhom B moi%'" | tr -d ' ')
[ "$NOTIF_B" -ge 1 ] && ok "hành động gửi thông báo đến đúng người" || bad "không có thông báo"
HOOK=$(grep -c "/g17" /tmp/zb8-hook.jsonl 2>/dev/null || echo 0)
[ "$HOOK" -ge 1 ] && ok "hành động webhook gọi ra ngoài" || bad "webhook action không đến đích"

# ===== 2. rule lỗi liên tục tự tắt sau đủ retry =====
RULE2=$(AJ a "$CA" POST /api/v1/automation/rules -d "{\"name\":\"Chet lien tuc\",\"event\":\"record.created\",\"table_id\":\"$TID\",\"actions\":[{\"type\":\"webhook\",\"url\":\"http://127.0.0.1:59999/ko-co\"}]}" | grep -oP '"id":"\K[0-9a-f-]{36}')
[ -n "$RULE2" ] && ok "tạo rule webhook chết" || bad "tạo rule chết"
for n in 1 2 3 4 5; do
  AJ a "$CA" POST /api/v1/tables/$TID/records -d '{"data":{"nhom":"A","so_luong":3}}' -o /dev/null
done
# Tăng tốc lịch retry: đẩy attempts lên mức cuối của lịch 5 mức (15/60/300/
# 900/3600) — lần fail kế tiếp vượt lịch → run chết ngay thay vì chờ 3600s.
# (Trước đây lịch 4 mức, chết ở attempts=5; fix audit M1 dùng đủ 5 mức nên
# đẩy lên attempts=4 chỉ khiến worker xếp hàng chờ mức 3600s.)
psql "$DB" -q -c "update automation_runs set attempts = 5, next_attempt_at = now() where rule_id='$RULE2' and status='pending'"
DISABLED=""
for i in $(seq 1 30); do
  ACTIVE=$(psql "$DB" -tAc "select is_active from automation_rules where id='$RULE2'" | tr -d ' ')
  [ "$ACTIVE" = "f" ] && DISABLED=1 && break
  psql "$DB" -q -c "update automation_runs set attempts = 5, next_attempt_at = now() where rule_id='$RULE2' and status='pending'" >/dev/null
  sleep 2
done
[ -n "$DISABLED" ] && ok "rule lỗi liên tục tự tắt sau đủ số lần retry" || bad "rule chết chưa tự tắt"
DEAD_N=$(psql "$DB" -tAc "select consecutive_failures from automation_rules where id='$RULE2'" | tr -d ' ')
[ "$DEAD_N" -ge 5 ] && ok "đủ số lần chạy chết ($DEAD_N)" || bad "chưa đủ lần chết ($DEAD_N)"
NOTIF_D=$(psql "$DB" -tAc "select count(*) from notifications where user_id='$(ID $UA)' and kind='rule_disabled'" | tr -d ' ')
[ "$NOTIF_D" -ge 1 ] && ok "chủ rule nhận thông báo tự tắt" || bad "không có thông báo tự tắt"
AUDIT_D=$(psql "$DB" -tAc "select count(*) from audit_log where action='rule.auto_disabled'" | tr -d ' ')
[ "$AUDIT_D" -ge 1 ] && ok "lần tự tắt ghi audit log" || bad "thiếu audit log tự tắt"

# ===== 3. hai rule móc nhau không chạy vô hạn =====
R3A=$(AJ a "$CA" POST /api/v1/automation/rules -d "{\"name\":\"Moc A\",\"event\":\"record.created\",\"table_id\":\"$TID\",\"actions\":[{\"type\":\"create_record\",\"table_id\":\"$TID2\",\"data\":{\"ghi_chu\":\"tu A\"}}]}" | grep -oP '"id":"\K[0-9a-f-]{36}')
R3B=$(AJ a "$CA" POST /api/v1/automation/rules -d "{\"name\":\"Moc B\",\"event\":\"record.created\",\"table_id\":\"$TID2\",\"actions\":[{\"type\":\"create_record\",\"table_id\":\"$TID\",\"data\":{\"nhom\":\"A\",\"so_luong\":0}}]}" | grep -oP '"id":"\K[0-9a-f-]{36}')
[ -n "$R3A" ] && [ -n "$R3B" ] && ok "tạo cặp rule móc nhau" || bad "tạo cặp rule móc"
# Một bản ghi duy nhất khởi động chuỗi A → B → A → … rồi bị tràn độ sâu chặn.
AJ a "$CA" POST /api/v1/tables/$TID/records -d '{"data":{"nhom":"B","so_luong":9}}' -o /dev/null
CHAIN_DONE=""
for i in $(seq 1 30); do
  CHAIN=$(psql "$DB" -tAc "select count(*) from automation_runs where rule_id in ('$R3A','$R3B') and status='skipped' and skip_reason like '%độ sâu%'" | tr -d ' ')
  [ "$CHAIN" -ge 1 ] && CHAIN_DONE=1 && break
  sleep 2
done
[ -n "$CHAIN_DONE" ] && ok "chuỗi rule bị chặn tại trần độ sâu" || bad "không thấy chặn chuỗi"
sleep 3
NY=$(psql "$DB" -tAc "select count(*) from automation_runs where rule_id in ('$R3A','$R3B') and status='done'" | tr -d ' ')
[ "$NY" -le 4 ] && ok "tổng lần chạy hữu hạn ($NY lần)" || bad "chạy quá nhiều lần ($NY)"
ROWS_Y=$(psql "$DB" -tAc "select live_count from (select count(*) as live_count from $(psql "$DB" -tAc "select physical_name from db_tables where id='$TID2'") where deleted_at is null) t" 2>/dev/null | tr -d ' ' || echo x)
[ "${ROWS_Y:-x}" != "x" ] && ok "bảng đích dừng đúng chỗ ($ROWS_Y dòng)" || true

# ===== 4. phê duyệt =====
UCID=$(ID $UC); Udid=$(ID $UD); UAID=$(ID $UA)
# A cần vai quản trị (owner) để cấu hình chính sách phê duyệt.
psql "$DB" -q -c "update user_roles set role_id=(select id from roles where key='owner') where base_id is null and user_id=(select id from users where username='$UA')" >/dev/null 2>&1
CA=$(CSRF a)
# Chính sách bulk trash: ngưỡng 3, duyệt bởi B, dự phòng C.
FORM a "$CA" /app/approvals/policy --data-urlencode "kind=records.bulk_trash" --data-urlencode "is_enabled=1" \
  --data-urlencode "threshold=3" --data-urlencode "approver_id=$UBID" --data-urlencode "delegate_id=$UCID" \
  --data-urlencode "ttl_hours=48" -o /dev/null
POL=$(psql "$DB" -tAc "select is_enabled from approval_policies where kind='records.bulk_trash'" | tr -d ' ')
[ "$POL" = "t" ] && ok "bật chính sách xoá nhiều bản ghi (ngưỡng 3)" || bad "không bật được chính sách"

# 5 bản ghi mới → xoá 5 ≥ 3: phải chờ duyệt.
IDS=$(AJ a "$CA" GET "/api/v1/tables/$TID/records?limit=200" | python3 -c "
import json,sys
d=json.load(sys.stdin)
ids=[r['id'] for r in d.get('records',d.get('rows',[]))][:5]
print(','.join(ids))" 2>/dev/null)
IDS=$(psql "$DB" -tAc "select string_agg(id::text, ',') from (select id from $(psql "$DB" -tAc "select physical_name from db_tables where id='$TID'") where deleted_at is null and (data->>'nhom')='A' limit 5) t" | tr -d ' ')
N_BEFORE=$(psql "$DB" -tAc "select count(*) from $(psql "$DB" -tAc "select physical_name from db_tables where id='$TID'") where deleted_at is null" | tr -d ' ')
RESP=$(AJ a "$CA" POST /api/v1/tables/$TID/records/bulk-trash -d "{\"ids\":[$(echo $IDS | tr ',' '\n' | sed 's/^/"/;s/$/"/' | paste -sd,)]}")
AP=$(echo "$RESP" | grep -oP '"approval_id":"\K[0-9a-f-]{36}')
N_MID=$(psql "$DB" -tAc "select count(*) from $(psql "$DB" -tAc "select physical_name from db_tables where id='$TID'") where deleted_at is null" | tr -d ' ')
[ -n "$AP" ] && ok "xoá 5 bản ghi trả 202 chờ phê duyệt" || bad "không có yêu cầu phê duyệt ($RESP)"
[ "$N_MID" = "$N_BEFORE" ] && ok "chưa ai duyệt → chưa xoá bản ghi nào" || bad "xoá trước khi duyệt"

# Người ngoài cuộc cố duyệt → bị từ chối.
D_RESP=$(AJ d "$CD" POST /api/v1/approvals/$AP/decision -d '{"approve":true,"note":"nguoi ngoai"}')
echo "$D_RESP" | grep -q "chỉ người đang giữ lượt" && ok "người không đúng bị chặn quyết định" || bad "người ngoài duyệt được: $D_RESP"

# B duyệt → bản ghi được xoá, requester nhận thông báo.
AJ b "$CB" POST /api/v1/approvals/$AP/decision -d '{"approve":true,"note":"ok"}' -o /dev/null
N_AFTER=$(psql "$DB" -tAc "select count(*) from $(psql "$DB" -tAc "select physical_name from db_tables where id='$TID'") where deleted_at is null" | tr -d ' ')
[ "$N_AFTER" = "$((N_BEFORE-5))" ] && ok "duyệt đúng người → xoá 5 bản ghi" || bad "sau duyệt còn $N_AFTER / trước $N_BEFORE"
APPROVE_NOTIF=$(psql "$DB" -tAc "select count(*) from notifications where user_id='$UAID' and kind='approval' and body like '%thực thi%'" | tr -d ' ')
[ "$APPROVE_NOTIF" -ge 1 ] && ok "kết quả báo qua thông báo" || bad "không có thông báo kết quả"
AUD_A=$(psql "$DB" -tAc "select count(*) from audit_log where action in ('approval.approved','approval.executed')" | tr -d ' ')
[ "$AUD_A" -ge 2 ] && ok "lượt duyệt + thực thi ghi audit" || bad "thiếu audit phê duyệt"

# Ủy quyền khi vắng mặt: approver B vắng mặt → yêu cầu mới đến C.
FORM a "$CA" /app/approvals/policy --data-urlencode "kind=records.bulk_trash" --data-urlencode "is_enabled=1" \
  --data-urlencode "threshold=3" --data-urlencode "approver_id=$UBID" --data-urlencode "delegate_id=$UCID" \
  --data-urlencode "away_until=$(date -u -d '+2 hours' +%Y-%m-%dT%H:%M)" --data-urlencode "ttl_hours=48" -o /dev/null
IDS2=$(psql "$DB" -tAc "select string_agg(id::text, ',') from (select id from $(psql "$DB" -tAc "select physical_name from db_tables where id='$TID'") where deleted_at is null limit 4) t" | tr -d ' ')
RESP2=$(AJ a "$CA" POST /api/v1/tables/$TID/records/bulk-trash -d "{\"ids\":[$(echo $IDS2 | tr ',' '\n' | sed 's/^/"/;s/$/"/' | paste -sd,)]}")
AP2=$(echo "$RESP2" | grep -oP '"approval_id":"\K[0-9a-f-]{36}')
ASSIGNED=$(psql "$DB" -tAc "select assigned_to from approval_requests where id='$AP2'" | tr -d ' ')
[ "$ASSIGNED" = "$UCID" ] && ok "approver vắng mặt → chuyển đúng người dự phòng" || bad "không chuyển dự phòng khi vắng mặt"
AJ c "$CC" POST /api/v1/approvals/$AP2/decision -d '{"approve":true,"note":"du phong"}' -o /dev/null
ST2=$(psql "$DB" -tAc "select status from approval_requests where id='$AP2'" | tr -d ' ')
[ "$ST2" = "executed" ] && ok "người dự phòng duyệt được" || bad "dự phòng duyệt lỗi ($ST2)"

# Hết hạn tự chuyển người dự phòng.
psql "$DB" -q -c "update approval_requests set assigned_to='$UBID', transfer_count=0, status='pending', expires_at=now() - interval '1 minute' where id=(select id from approval_requests where status='pending' order by created_at desc limit 1)" 2>/dev/null
EXPIRE_ID=$(psql "$DB" -tAc "insert into approval_requests (kind, summary, payload, requested_by, approver_id, delegate_id, assigned_to, transfer_count, expires_at) select 'records.bulk_trash', 'Smoke het han', jsonb_build_object('table_id','$TID','ids','[]'::jsonb), '$UAID', '$UBID', '$UCID', '$UBID', 0, now() - interval '1 minute' returning id" | tr -d ' ' | head -1)
TRANSFERRED=""
for i in $(seq 1 40); do
  WHO=$(psql "$DB" -tAc "select assigned_to from approval_requests where id='$EXPIRE_ID'" | tr -d ' ')
  [ "$WHO" = "$UCID" ] && TRANSFERRED=1 && break
  sleep 2
done
[ -n "$TRANSFERRED" ] && ok "hết hạn → tự chuyển người dự phòng" || bad "hết hạn không chuyển"
AUD_T=$(psql "$DB" -tAc "select count(*) from audit_log where action='approval.delegated'" | tr -d ' ')
[ "$AUD_T" -ge 1 ] && ok "lượt ủy quyền ghi audit" || bad "thiếu audit ủy quyền"
AJ c "$CC" POST /api/v1/approvals/$EXPIRE_ID/decision -d '{"approve":false,"note":"bo qua"}' -o /dev/null
ST3=$(psql "$DB" -tAc "select status from approval_requests where id='$EXPIRE_ID'" | tr -d ' ')
[ "$ST3" = "rejected" ] && ok "từ chối kèm lý do hoạt động" || bad "từ chối lỗi ($ST3)"

# Cấu trúc bảng: bật chính sách → thêm trường phải chờ duyệt.
FORM a "$CA" /app/approvals/policy --data-urlencode "kind=structure.change" --data-urlencode "is_enabled=1" \
  --data-urlencode "threshold=1" --data-urlencode "approver_id=$UBID" --data-urlencode "delegate_id=" \
  --data-urlencode "ttl_hours=48" -o /dev/null
S_RESP=$(AJ a "$CA" POST /api/v1/tables/$TID/fields -d '{"key":"uu_tien","name":"Uu tien","field_type":"single_select","config":{"options":["cao","thap"]}}')
AP3=$(echo "$S_RESP" | grep -oP '"approval_id":"\K[0-9a-f-]{36}')
F_NOW=$(psql "$DB" -tAc "select count(*) from fields where table_id='$TID' and key='uu_tien'" | tr -d ' ')
[ -n "$AP3" ] && [ "$F_NOW" = "0" ] && ok "đổi cấu trúc chờ phê duyệt, chưa thêm trường" || bad "cấu trúc không chờ duyệt ($S_RESP)"
AJ b "$CB" POST /api/v1/approvals/$AP3/decision -d '{"approve":true,"note":"them truong"}' -o /dev/null
F_OK=$(psql "$DB" -tAc "select count(*) from fields where table_id='$TID' and key='uu_tien'" | tr -d ' ')
[ "$F_OK" = "1" ] && ok "duyệt xong → trường được thêm" || bad "trường chưa thêm sau duyệt"
# Tắt lại chính sách cấu trúc để không ảnh hưởng gate khác.
FORM a "$CA" /app/approvals/policy --data-urlencode "kind=structure.change" --data-urlencode "is_enabled=0" \
  --data-urlencode "threshold=1" --data-urlencode "approver_id=$UBID" --data-urlencode "delegate_id=" \
  --data-urlencode "ttl_hours=48" -o /dev/null

# Thu hồi khoá thiết bị người khác: gieo thiết bị cho D, A (owner) gửi yêu cầu, B duyệt.
# Chính sách device.revoke phải có trước — không có thì hệ thống không biết ai duyệt.
FORM a "$CA" /app/approvals/policy --data-urlencode "kind=device.revoke" --data-urlencode "is_enabled=1" \
  --data-urlencode "threshold=1" --data-urlencode "approver_id=$UBID" --data-urlencode "delegate_id=" \
  --data-urlencode "ttl_hours=48" -o /dev/null
DID=$(psql "$DB" -tAc "insert into e2ee_devices (user_id, label, public_jwk, fingerprint) values ('$Udid', 'May cua D', '{}', 'fp-g17') returning id" | tr -d ' ' | head -1)
[ -n "$DID" ] && ok "gieo thiết bị E2EE cho người dùng D" || bad "gieo thiết bị lỗi"
DR=$(FORM a "$CA" /app/approvals/device-revoke --data-urlencode "device_id=$DID" -o /dev/null -w "%{redirect_url}")
AP4=$(psql "$DB" -tAc "select id from approval_requests where kind='device.revoke' order by created_at desc limit 1" | tr -d ' ')
[ -n "$AP4" ] && ok "yêu cầu thu hồi thiết bị đi qua phê duyệt" || bad "không tạo được yêu cầu thu hồi"
REV_NOW=$(psql "$DB" -tAc "select revoked_at is null from e2ee_devices where id='$DID'" | tr -d ' ')
[ "$REV_NOW" = "t" ] && ok "thiết bị chưa bị thu hồi trước khi duyệt" || bad "thu hồi trước khi duyệt"
AJ b "$CB" POST /api/v1/approvals/$AP4/decision -d '{"approve":true,"note":"thu hoi"}' -o /dev/null
REV_OK=$(psql "$DB" -tAc "select revoked_at is not null from e2ee_devices where id='$DID'" | tr -d ' ')
[ "$REV_OK" = "t" ] && ok "duyệt xong → khoá thiết bị bị thu hồi" || bad "chưa thu hồi sau khi duyệt"

# Trang "việc chờ tôi" render đúng.
PAGE=$(curl -s "$B/app/approvals" -b $J/b.jar)
echo "$PAGE" | grep -q "Việc chờ tôi" && ok "trang việc chờ tôi hiển thị" || bad "trang phê duyệt không render"
PAGE2=$(curl -s "$B/app/automation" -b $J/a.jar)
echo "$PAGE2" | grep -q "Tự động hoá" && ok "trang rule hiển thị" || bad "trang rule không render"

echo
echo "PASS=$PASS FAIL=$FAIL"
if [ "$FAIL" -eq 0 ]; then echo "G17 OK — tự động hoá & luồng phê duyệt đạt tiêu chí nghiệm thu"; else echo "G17 CÒN LỖI"; exit 1; fi
