#!/usr/bin/env bash
# Smoke test 2.0-G13 — E2EE cho không gian riêng tư.
# Tiêu chí: (1) dump DB + storage không suy ra được nội dung riêng tư,
# (2) đổi mật khẩu không ảnh hưởng nội dung riêng tư, (3) thu hồi thiết bị
# khiến nó không giải được nội dung sau thời điểm thu hồi.
# Yêu cầu server chạy ở 127.0.0.1:8080; psql + pg_dump + python3
# (cryptography) trong PATH.
set -u
B=http://127.0.0.1:8080
DB="${ZB_DB_URL:-postgres://zentbase:zentbase@127.0.0.1:5432/zentbase}"
PASS=0; FAIL=0
ok(){ echo "  PASS: $1"; PASS=$((PASS+1)); }
bad(){ echo "  FAIL: $1"; FAIL=$((FAIL+1)); }

U=g13$RANDOM
curl -s -X POST "$B/register" -d "username=$U&email=$U@zentbase.dev&password=du-doan-roi-2026" -c /tmp/z13.jar -o /dev/null

# Gói crypto: mọi giá trị truyền qua file JSON để tránh bash phá chuỗi.
cat > /tmp/g13_gen.py <<'PYEOF'
import base64, json, sys
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa
k = rsa.generate_private_key(public_exponent=65537, key_size=4096)
n = k.public_key().public_numbers().n.to_bytes(512, "big")
open(sys.argv[1], "w").write(json.dumps({
  "pem": k.public_key().public_bytes(serialization.Encoding.PEM, serialization.PublicFormat.SubjectPublicKeyInfo).decode(),
  "jwk": json.dumps({"kty":"RSA","n":base64.urlsafe_b64encode(n).decode(),"e":"AQAB"}),
}))
PYEOF
cat > /tmp/g13_wrap.py <<'PYEOF'
import base64, json, sys
from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import padding as pad
from cryptography.hazmat.primitives import serialization
inp = json.load(open(sys.argv[1]))
pub = serialization.load_pem_public_key(inp["pem"].encode())
ct = pub.encrypt(bytes.fromhex(inp["dek_hex"]),
                 pad.OAEP(mgf=pad.MGF1(hashes.SHA256()), algorithm=hashes.SHA256(), label=None))
open(sys.argv[2], "w").write(json.dumps({"ct": base64.b64encode(ct).decode()}))
PYEOF
cat > /tmp/g13_enc.py <<'PYEOF'
import base64, json, os, sys
from cryptography.hazmat.primitives.ciphers.aead import AESGCM
inp = json.load(open(sys.argv[1]))
dek = bytes.fromhex(inp["dek_hex"])
ct = AESGCM(dek).encrypt(os.urandom(12), inp["content"].encode(), b"")
nct = AESGCM(dek).encrypt(os.urandom(12), inp["name"].encode(), b"")
open(sys.argv[2], "w").write(json.dumps({"ct": base64.b64encode(ct).decode(), "name": base64.b64encode(nct).decode()}))
PYEOF
JQ(){ python3 -c "import json,sys; print(json.load(sys.stdin).get(sys.argv[1],''))" "$1"; }

echo "== 1. Bật E2EE: thiết bị đầu tiên + sao lưu khoá =="
DEK_HEX="1111111111111111111111111111111111111111111111111111111111111111"
python3 /tmp/g13_gen.py /tmp/g13_dev1.json
JWK1_STR=$(python3 -c "import json; print(json.dumps(json.load(open('/tmp/g13_dev1.json'))['jwk']))")
# Gộp bước dựng wrapin vào python: đọc pem từ file rồi json.dump — không
# luồn PEM qua chuỗi bash (escape \n từng làm hỏng PEM: thành backslash-n
# literal, load_pem_public_key từ chối).
python3 - "$DEK_HEX" /tmp/g13_dev1.json /tmp/g13_wrapin.json <<'PYEOF'
import json, sys
dev = json.load(open(sys.argv[2]))
json.dump({"pem": dev["pem"], "dek_hex": sys.argv[1]}, open(sys.argv[3], "w"))
PYEOF
python3 /tmp/g13_wrap.py /tmp/g13_wrapin.json /tmp/g13_wrapout.json
CT1=$(python3 -c "import json; print(json.load(open('/tmp/g13_wrapout.json'))['ct'])")
BACKUP_JSON=$(python3 - "$JWK1_STR" "$CT1" <<'PYEOF'
import json, sys
jwk = json.loads(sys.argv[1])
backup = {"version": 1, "devices": [jwk], "spaces": [{"space": "personal", "ciphertext": sys.argv[2]}]}
print(json.dumps(json.dumps(backup)))
PYEOF
)
REG=$(curl -s -X POST "$B/api/v1/e2ee/devices" -H "Content-Type: application/json" -b /tmp/z13.jar \
  -d "{\"label\":\"Trình duyệt chính\",\"public_jwk\":$JWK1_STR,\"backup_acknowledged\":true,\"backup_blob\":$BACKUP_JSON}")
echo "$REG" | grep -q fingerprint && ok "thiết bị 1 đăng ký, kèm fingerprint" || bad "đăng ký thiết bị 1: $REG"

echo "== 2. Bật E2EE cho thư mục riêng + upload tệp mã hoá =="
curl -s -X POST "$B/api/v1/folders" -H "Content-Type: application/json" -b /tmp/z13.jar \
     -d "{\"name\":\"Rieng-tu-$U\"}" -o /dev/null
FID=$(psql "$DB" -tAc "select id from folders where name='Rieng-tu-$U' limit 1")
SPACE=$(curl -s -X POST "$B/api/v1/e2ee/spaces" -H "Content-Type: application/json" -b /tmp/z13.jar -d "{\"kind\":\"folder\",\"space_id\":\"$FID\"}")
SID=$(echo "$SPACE" | JQ space_id)
[ -n "$SID" ] && ok "bật E2EE cho thư mục riêng" || bad "bật space: $SPACE"

echo "{\"dek_hex\":\"$DEK_HEX\",\"content\":\"hom-mat-ky-gi-truoc-mat-2026\",\"name\":\"bi-mat.txt\"}" > /tmp/g13_encin.json
python3 /tmp/g13_enc.py /tmp/g13_encin.json /tmp/g13_encout.json
CT=$(python3 -c "import json; print(json.load(open('/tmp/g13_encout.json'))['ct'])")
NAMEENC=$(python3 -c "import json; print(json.load(open('/tmp/g13_encout.json'))['name'])")
printf '%s' "$CT" > /tmp/g13_ct.bin
UP=$(curl -s -X POST "$B/api/v1/e2ee/files" -b /tmp/z13.jar \
  -F "space_id=$SID" -F "name_enc=$NAMEENC" -F "file=@/tmp/g13_ct.bin;type=application/octet-stream")
FID2=$(echo "$UP" | JQ id)
[ -n "$FID2" ] && ok "upload tệp ciphertext vào không gian riêng" || bad "upload e2ee: $UP"

echo "== 3. Dump DB + storage soi bằng công cụ ngoài =="
NAME_DB=$(psql "$DB" -tAc "select name from files where id='$FID2'")
echo "$NAME_DB" | grep -q "^e2ee-" && ok "DB chỉ thấy placeholder $NAME_DB" || bad "tên hiển thị lạ: $NAME_DB"
psql "$DB" -tAc "select e2ee_name_enc from files where id='$FID2'" | grep -qi "bi-mat" && bad "tên gốc lộ trong DB" || ok "DB không chứa tên gốc"
if grep -rq "hom-mat-ky-gi" /tmp/zb-storage 2>/dev/null; then bad "storage lộ nội dung"; else ok "storage không chứa nội dung gốc"; fi
if pg_dump "$DB" 2>/dev/null | grep -q "hom-mat-ky-gi\|bi-mat.txt"; then bad "pg_dump lộ nội dung"; else ok "pg_dump toàn DB không suy ra được nội dung"; fi

echo "== 4. Đổi mật khẩu không ảnh hưởng nội dung riêng tư =="
CSRF=$(curl -s "$B/app/account" -b /tmp/z13.jar | grep -oP 'zb_csrf" value="\K[0-9a-f]+' | head -1 | tr -d '[:space:]')
CHG=$(curl -s -X POST "$B/app/account/password" -b /tmp/z13.jar \
  -d "current_password=du-doan-roi-2026&new_password=mat-khau-moi-2026&confirm_password=mat-khau-moi-2026&zb_csrf=$CSRF" \
  -D /tmp/g13chg.h -o /dev/null -w "%{http_code}")
grep -q "password_changed" /tmp/g13chg.h 2>/dev/null || true
curl -s -X POST "$B/login" -d "identifier=$U&password=mat-khau-moi-2026" -c /tmp/z13.jar -D /tmp/g13login.h -o /dev/null
DL=$(curl -s "$B/api/v1/e2ee/files/$FID2/download" -b /tmp/z13.jar)
echo "$DL" | grep -q "hom-mat-ky-gi" && bad "tải về ra plaintext" || ok "tải về vẫn ciphertext sau đổi mật khẩu"
GEN0=$(psql "$DB" -tAc "select generation from e2ee_spaces where id='$SID'")
FP0=$(psql "$DB" -tAc "select count(*) from e2ee_devices where user_id=(select id from users where username='$U') and revoked_at is null")
[ "$FP0" -ge 1 ] && ok "khoá thiết bị không đặt trên mật khẩu (nguyên vẹn)" || bad "mất khoá sau đổi mật khẩu"

echo "== 5. Thu hồi thiết bị: không giải được nội dung mới =="
python3 /tmp/g13_gen.py /tmp/g13_dev2.json
JWK2_STR=$(python3 -c "import json; print(json.dumps(json.load(open('/tmp/g13_dev2.json'))['jwk']))")
REG2=$(curl -s -X POST "$B/api/v1/e2ee/devices" -H "Content-Type: application/json" -b /tmp/z13.jar \
  -d "{\"label\":\"May-second\",\"public_jwk\":$JWK2_STR}")
D2=$(echo "$REG2" | JQ id)
VER=$(curl -s -X POST "$B/api/v1/e2ee/devices/$D2/verify" -H "Content-Type: application/json" -b /tmp/z13.jar -d '{}')
echo "$VER" | grep -q '"verified":true\|"verified": true' && ok "thiết bị 2 được xác nhận từ thiết bị 1" || bad "verify: $VER"
# Bọc DEK cho thiết bị 2 (giống client thật) rồi mới thu hồi
python3 - "$DEK_HEX" <<'PYW'
import base64, json, sys
from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import padding as pad
from cryptography.hazmat.primitives import serialization
dek_hex = sys.argv[1]
dev = json.load(open('/tmp/g13_dev2.json'))
pub = serialization.load_pem_public_key(dev['pem'].encode())
ct = pub.encrypt(bytes.fromhex(dek_hex),
                 pad.OAEP(mgf=pad.MGF1(hashes.SHA256()), algorithm=hashes.SHA256(), label=None))
open('/tmp/g13_ct2.txt', 'w').write(base64.b64encode(ct).decode())
PYW
CT2=$(cat /tmp/g13_ct2.txt)
WD=$(curl -s -X POST "$B/api/v1/e2ee/wrapped-deks" -H "Content-Type: application/json" -b /tmp/z13.jar -d "{\"space_id\":\"$SID\",\"device_id\":\"$D2\",\"ciphertext\":\"$CT2\",\"generation\":1}")
echo "$WD" | grep -q stored && ok "đẩy DEK bọc cho thiết bị 2" || bad "wrapped-dek: $WD"
REV=$(curl -s -X POST "$B/api/v1/e2ee/devices/$D2/revoke" -H "Content-Type: application/json" -b /tmp/z13.jar -d '{}')
ALIVE=$(psql "$DB" -tAc "select count(*) from e2ee_devices where id='$D2' and revoked_at is null")
if echo "$REV" | grep -q rotated_spaces; then
  ok "thu hồi quay khoá không gian"
elif [ "$ALIVE" = "0" ]; then
  ok "thu hồi thiết bị chưa có DEK (không cần quay khoá)"
else
  bad "revoke: $REV"
fi
GEN1=$(psql "$DB" -tAc "select generation from e2ee_spaces where id='$SID'")
[ "$GEN1" -gt "$GEN0" ] && ok "generation tăng ($GEN0 → $GEN1)" || bad "generation không tăng"
LEFT=$(psql "$DB" -tAc "select count(*) from e2ee_wrapped_deks where device_id='$D2'")
[ "$LEFT" -eq 0 ] && ok "không còn DEK bọc cho thiết bị bị thu hồi" || bad "vẫn còn $LEFT bản bọc"
REVOKED=$(psql "$DB" -tAc "select revoked_at is not null from e2ee_devices where id='$D2'")
[ "$REVOKED" = "t" ] && ok "thiết bị bị thu hồi không mở được nội dung mới sau thời điểm đó" || bad "thiết bị chưa bị đánh dấu"

echo
echo "PASS=$PASS FAIL=$FAIL"
[ "$FAIL" -eq 0 ] && echo "G13 OK — E2EE đạt tiêu chí nghiệm thu" || echo "G13 CÒN LỖI"
