#!/usr/bin/env bash
# Smoke test G4 — dạng xem dữ liệu: 5 kiểu view, bộ lọc/sắp xếp/nhóm,
# sửa ô HTMX, panel, chia sẻ link chỉ đọc, khóa cấu hình, CSV, form công khai.
# Chạy chống server local trên 127.0.0.1:8080 với DB sạch (user đầu tiên của hệ thống
# nhận vai owner — cần DB mới để phần khóa / admin chạy đúng).
set -u
B=http://127.0.0.1:8080
J() { curl -s -X "$1" "$B$2" -H "Content-Type: application/json" ${4:+-d "$4"} ${3:+-b /tmp/zb4.jar -c /tmp/zb4.jar}; }
F() { curl -s -X POST "$B$2" -d "$3" -b /tmp/zb4.jar -c /tmp/zb4.jar; }
PY() { python3 -c "$1"; }
PASS=0; FAIL=0
ok()   { echo "  PASS: $1"; PASS=$((PASS+1)); }
bad()  { echo "  FAIL: $1"; FAIL=$((FAIL+1)); }
check(){ if [ "$1" = "$2" ]; then ok "$3"; else bad "$3 (mong đợi [$2] nhận [$1])"; fi; }

echo "== 1. Đăng ký owner phiên smoke =="
U=g4$(date +%s)
F POST /register "username=$U&email=$U@zentbase.dev&password=du-doan-roi-2026" -o /dev/null
curl -s "$B/app" -b /tmp/zb4.jar | grep -q "Chào mừng" && ok "đăng nhập phiên" || bad "đăng nhập phiên"

echo "== 2. Base + bảng có đủ loại trường cho 5 kiểu view =="
BID=$(J POST /api/v1/bases '{}' '{"name":"Kho G4"}' | PY "import json,sys; print(json.load(sys.stdin)['id'])")
T=$(J POST "/api/v1/bases/$BID/tables" '{}' '{
  "name":"Sản phẩm",
  "fields":[
    {"key":"ten_sp","name":"Tên sản phẩm","field_type":"single_line","is_primary":true,"required":true},
    {"key":"trang_thai","name":"Trạng thái","field_type":"single_select","config":{"options":["moi","dang_ban","ngung"]}},
    {"key":"so_luong","name":"Số lượng","field_type":"number","config":{"min":0}},
    {"key":"gia_ban","name":"Giá bán","field_type":"currency"},
    {"key":"han_dung","name":"Hạn dùng","field_type":"date"},
    {"key":"nhan","name":"Nhãn","field_type":"multi_select","config":{"options":["noibat","giamgia"]}},
    {"key":"tep","name":"Tệp đính kèm","field_type":"attachment"},
    {"key":"gia_tri","name":"Giá trị","field_type":"formula","config":{"expression":"so_luong * gia_ban"}}
  ]
}')
TID=$(echo "$T" | PY "import json,sys; print(json.load(sys.stdin)['id'])")
check "$(echo $TID | wc -c)" "37" "tạo bảng"

echo "== 3. Tạo dữ liệu thật =="
for r in '{"ten_sp":"Gạo ST25","trang_thai":"moi","so_luong":10,"gia_ban":50000,"han_dung":"2026-12-15","nhan":["noibat"],"tep":[]}' \
         '{"ten_sp":"Cà phê Robusta","trang_thai":"dang_ban","so_luong":25,"gia_ban":120000,"han_dung":"2026-12-20","nhan":[],"tep":[]}' \
         '{"ten_sp":"Trà Ô Long","trang_thai":"dang_ban","so_luong":40,"gia_ban":80000,"han_dung":"2027-01-05","nhan":["giamgia"],"tep":[]}' \
         '{"ten_sp":"Mật ong rừng","trang_thai":"ngung","so_luong":5,"gia_ban":200000,"han_dung":"2026-11-30","nhan":[],"tep":[]}'; do
  J POST "/api/v1/tables/$TID/records" '{}' "{\"data\":$r}" -o /dev/null
done
N=$(J GET "/api/v1/tables/$TID/records?limit=50" '{}' '' | PY "import json,sys; print(len(json.load(sys.stdin)['records']))")
check "$N" "4" "4 bản ghi"

echo "== 4. View mặc định của bảng mới =="
V=$(J GET "/api/v1/tables/$TID/views" '{}' '')
GRID_ID=$(echo "$V" | PY "import json,sys; d=json.load(sys.stdin); v=[x for x in d['views'] if x['view_type']=='grid']; print(v[0]['id'])")
check "$(echo "$V" | PY "import json,sys; print(json.load(sys.stdin)['views'][0]['view_type'])")" "grid" "view grid mặc định"

echo "== 5. Tạo 4 view còn lại qua API-first =="
KB=$(J POST "/api/v1/tables/$TID/views" '{}' "{\"name\":\"Theo trạng thái\",\"view_type\":\"kanban\",\"config\":{\"group_field\":\"trang_thai\"}}")
KB_ID=$(echo "$KB" | PY "import json,sys; print(json.load(sys.stdin)['id'])" 2>/dev/null || echo "")
echo "$KB" | grep -q '"id"' && ok "tạo kanban có nhóm" || bad "tạo kanban: $KB"
GL_ID=$(J POST "/api/v1/tables/$TID/views" '{}' '{"name":"Thư viện","view_type":"gallery","config":{"card_field":"tep"}}' | PY "import json,sys; print(json.load(sys.stdin)['id'])")
CL_ID=$(J POST "/api/v1/tables/$TID/views" '{}' '{"name":"Lịch hạn dùng","view_type":"calendar","config":{"date_field":"han_dung"}}' | PY "import json,sys; print(json.load(sys.stdin)['id'])")
FM_ID=$(J POST "/api/v1/tables/$TID/views" '{}' '{"name":"Nhập nhanh","view_type":"form","config":{"form_fields":["ten_sp","trang_thai","so_luong"],"form_title":"Đăng ký sản phẩm","form_public":true}}' | PY "import json,sys; print(json.load(sys.stdin)['id'])")
echo "  grid=$GRID_ID kanban=$KB_ID gallery=$GL_ID calendar=$CL_ID form=$FM_ID"
[ -n "$GRID_ID" ] && [ -n "$KB_ID" ] && [ -n "$GL_ID" ] && [ -n "$CL_ID" ] && [ -n "$FM_ID" ] && ok "đủ 5 kiểu view" || bad "thiếu kiểu view"

echo "== 6. Cấu hình sai bị từ chối rõ ràng =="
ERR=$(J POST "/api/v1/tables/$TID/views" '{}' '{"name":"Kanban sai","view_type":"kanban","config":{}}')
echo "$ERR" | grep -q "trường nhóm" && ok "kanban thiếu nhóm bị chặn" || bad "kanban thiếu nhóm: $ERR"
ERR=$(J PATCH "/api/v1/views/$CL_ID" '{}' '{"config":{"date_field":"ten_sp"}}')
echo "$ERR" | grep -q "date / datetime" && ok "calendar sai kiểu trường bị chặn" || bad "calendar sai kiểu: $ERR"

echo "== 7. Bộ lọc + sắp xếp dạng chồng áp đúng trên dữ liệu thật =="
J PATCH "/api/v1/views/$GRID_ID" '{}' '{"config":{"filters":[{"field":"trang_thai","op":"eq","value":"dang_ban"},{"field":"so_luong","op":"gte","value":30}],"sorts":[{"field":"so_luong","dir":"desc"}]}}' -o /dev/null
R=$(J GET "/api/v1/views/$GRID_ID/records" '{}' '')
LABELS=$(echo "$R" | PY "import json,sys; print(','.join(r['label'] for r in json.load(sys.stdin)['records']))")
check "$LABELS" "Trà Ô Long" "lọc chồng status=dang_ban và sl>=30"
# is_empty / is_not_empty và lọc multi select
J PATCH "/api/v1/views/$GRID_ID" '{}' '{"config":{"filters":[{"field":"nhan","op":"has","value":"noibat"}]}}' -o /dev/null
R=$(J GET "/api/v1/views/$GRID_ID/records" '{}' '')
check "$(echo "$R" | PY "import json,sys; print(len(json.load(sys.stdin)['records']))")" "1" "lọc multi_select has nhãn"
J PATCH "/api/v1/views/$GRID_ID" '{}' '{"config":{"filters":[{"field":"han_dung","op":"after","value":"2026-12-31"}]}}' -o /dev/null
R=$(J GET "/api/v1/views/$GRID_ID/records" '{}' '')
check "$(echo "$R" | PY "import json,sys; print(len(json.load(sys.stdin)['records']))")" "1" "lọc date after"
J PATCH "/api/v1/views/$GRID_ID" '{}' '{"config":{}}' -o /dev/null

echo "== 8. Trang grid + sửa ô trực tiếp qua HTMX (không tải lại trang) =="
REC_ID=$(J GET "/api/v1/tables/$TID/records?q=Trà" '{}' '' | PY "import json,sys; print(json.load(sys.stdin)['records'][0]['id'])")
PAGE=$(curl -s "$B/app/views/$GRID_ID" -b /tmp/zb4.jar)
echo "$PAGE" | grep -q 'class="cell editable"' && ok "grid có ô sửa được" || bad "grid thiếu ô sửa"
echo "$PAGE" | grep -q "id=\"grid-body\"" && ok "grid có tbody tải thêm" || bad "grid thiếu grid-body"
# form sửa ô
EDIT=$(curl -s "$B/app/views/$GRID_ID/records/$REC_ID/cell/so_luong" -b /tmp/zb4.jar)
echo "$EDIT" | grep -q "cell-form" && ok "GET form sửa ô" || bad "GET form sửa ô"
# lưu giá trị mới — kiểm tra luôn formula tính lại
SAVED=$(curl -s -X POST "$B/app/views/$GRID_ID/records/$REC_ID/cell/so_luong" -b /tmp/zb4.jar --data-urlencode "value=50")
echo "$SAVED" | grep -q ">50<" && ok "lưu ô hiển thị giá trị mới" || bad "lưu ô: $SAVED"
NEWVAL=$(J GET "/api/v1/tables/$TID/records/$REC_ID" '{}' '' | PY "import json,sys; d=json.load(sys.stdin)['data']; print(d['so_luong'], d['gia_tri'])")
check "$NEWVAL" "50 4000000" "ô đã lưu + formula tính lại"
# lưu giá trị sai → thông báo lỗi, dữ liệu không đổi
ERRCELL=$(curl -s -X POST "$B/app/views/$GRID_ID/records/$REC_ID/cell/so_luong" -b /tmp/zb4.jar --data-urlencode "value=abc")
echo "$ERRCELL" | grep -q "cần số" && ok "lỗi ô hiển thị thông báo" || bad "lỗi ô: $ERRCELL"
STILL=$(J GET "/api/v1/tables/$TID/records/$REC_ID" '{}' '' | PY "import json,sys; print(json.load(sys.stdin)['data']['so_luong'])")
check "$STILL" "50" "dữ liệu không hỏng sau lỗi"

echo "== 9. Panel chi tiết: mở và lưu nhiều trường =="
PANEL=$(curl -s "$B/app/views/$GRID_ID/records/$REC_ID/panel" -b /tmp/zb4.jar -H "HX-Request: true")
echo "$PANEL" | grep -q "panel-head" && ok "panel mở qua HTMX" || bad "panel"
curl -s -X POST "$B/app/views/$GRID_ID/records/$REC_ID/panel" -b /tmp/zb4.jar \
  --data-urlencode "ten_sp=Trà Ô Long đặc biệt" --data-urlencode "so_luong=60" \
  --data-urlencode "gia_ban=80000" --data-urlencode "trang_thai=dang_ban" \
  --data-urlencode "nhan=giamgia, noibat" -o /dev/null
AFTER=$(J GET "/api/v1/tables/$TID/records/$REC_ID" '{}' '' | PY "import json,sys; d=json.load(sys.stdin)['data']; print(d['ten_sp'], ', '.join(d['nhan']))")
check "$AFTER" "Trà Ô Long đặc biệt giamgia, noibat" "panel lưu được nhiều trường"

echo "== 10. Tạo bản ghi qua panel mới =="
curl -s -X POST "$B/app/views/$GRID_ID/records/new/panel" -b /tmp/zb4.jar \
  --data-urlencode "ten_sp=Bánh mì que" --data-urlencode "so_luong=7" \
  --data-urlencode "gia_ban=5000" --data-urlencode "trang_thai=moi" -o /dev/null
N5=$(J GET "/api/v1/tables/$TID/records?q=Bánh" '{}' '' | PY "import json,sys; print(len(json.load(sys.stdin)['records']))")
check "$N5" "1" "tạo bản ghi qua panel"

echo "== 11. Kanban: nhóm đúng + chuyển thẻ =="
KBPAGE=$(curl -s "$B/app/views/$KB_ID" -b /tmp/zb4.jar)
echo "$KBPAGE" | grep -q "moi" && echo "$KBPAGE" | grep -q "dang_ban" && echo "$KBPAGE" | grep -q "ngung" && ok "kanban đủ các cột nhóm" || bad "kanban thiếu cột"
echo "$KBPAGE" | grep -q "Bánh mì que" && ok "thẻ nằm đúng cột" || bad "thẻ kanban"
curl -s -X POST "$B/app/views/$KB_ID/records/$REC_ID/move" -b /tmp/zb4.jar -d "value=ngung" -o /dev/null
MOVED=$(J GET "/api/v1/tables/$TID/records/$REC_ID" '{}' '' | PY "import json,sys; print(json.load(sys.stdin)['data']['trang_thai'])")
check "$MOVED" "ngung" "chuyển thẻ kanban đổi nhóm"

echo "== 12. Gallery + Calendar + Form =="
GLPAGE=$(curl -s "$B/app/views/$GL_ID" -b /tmp/zb4.jar)
echo "$GLPAGE" | grep -q "gallery-card" && ok "gallery render thẻ" || bad "gallery"
CLPAGE=$(curl -s "$B/app/views/$CL_ID?month=2026-12" -b /tmp/zb4.jar)
echo "$CLPAGE" | grep -q "Tháng 12/2026" && echo "$CLPAGE" | grep -q "Gạo ST25" && ok "calendar hiện sự kiện đúng tháng" || bad "calendar"
FMPAGE=$(curl -s "$B/app/views/$FM_ID" -b /tmp/zb4.jar)
echo "$FMPAGE" | grep -q "Đăng ký sản phẩm" && echo "$FMPAGE" | grep -q "Tên sản phẩm" && ok "form nhập nhanh" || bad "form"
curl -s -X POST "$B/app/views/$FM_ID/form/submit" -b /tmp/zb4.jar \
  --data-urlencode "ten_sp=Form-nhanh" --data-urlencode "trang_thai=moi" -o /dev/null
NF=$(J GET "/api/v1/tables/$TID/records?q=Form-nhanh" '{}' '' | PY "import json,sys; print(len(json.load(sys.stdin)['records']))")
check "$NF" "1" "form nhập nhanh ghi bản ghi"

echo "== 13. Xuất CSV view hiện tại =="
CSV=$(curl -s "$B/app/views/$GRID_ID/export.csv" -b /tmp/zb4.jar)
echo "$CSV" | head -1 | grep -q $'\xef\xbb\xbf'"id" && ok "CSV có BOM + cột id" || bad "CSV header"
echo "$CSV" | grep -q "Bánh mì que" && echo "$CSV" | grep -q "Gạo ST25" && ok "CSV đủ dữ liệu" || bad "CSV dữ liệu"

echo "== 14. Hiển thị theo người dùng: ẩn cột, độ rộng, chiều cao =="
TENH=$(curl -s -X POST "$B/app/views/$GRID_ID/display" -b /tmp/zb4.jar \
  --data-urlencode "row_height=compact" --data-urlencode "w_ten_sp=220" -o /dev/null -w "%{http_code}" \
  --data-urlencode "hide_mo_ta=x" --data-urlencode "hide_khong_co=x")
check "$TENH" "303" "lưu hiển thị"
DPAGE=$(curl -s "$B/app/views/$GRID_ID" -b /tmp/zb4.jar)
echo "$DPAGE" | grep -q "row-compact" && ok "chiều cao hàng áp dụng" || bad "row height"
# ten_sp bị ẩn? — dùng trường có thật: ẩn nhan
curl -s -X POST "$B/app/views/$GRID_ID/display" -b /tmp/zb4.jar --data-urlencode "hide_nhan=x" --data-urlencode "row_height=normal" -o /dev/null
DPAGE=$(curl -s "$B/app/views/$GRID_ID" -b /tmp/zb4.jar)
echo "$DPAGE" | grep -q ">Nhãn<" && bad "cột ẩn vẫn hiện" || ok "cột ẩn được áp dụng"

echo "== 15. Chia sẻ link chỉ đọc: bật / tắt =="
SHARE=$(J POST "/api/v1/views/$GRID_ID/share" '{}' '')
TOKEN=$(echo "$SHARE" | PY "import json,sys; print(json.load(sys.stdin)['url'].split('/')[-1])")
echo "  token=$TOKEN"
ANON=$(curl -s "$B/share/$TOKEN")
echo "$ANON" | grep -q "Chỉ đọc" && ok "link chia sẻ đọc được không cần đăng nhập" || bad "share link"
echo "$ANON" | grep -q "cell editable" && bad "share lộ nút sửa" || ok "share chỉ đọc, không có ô sửa"
J DELETE "/api/v1/views/$GRID_ID/share" '{}' '' -o /dev/null
GONE=$(curl -s -o /dev/null -w "%{http_code}" "$B/share/$TOKEN")
check "$GONE" "404" "tắt chia sẻ là link chặn ngay"

echo "== 16. Khóa cấu hình: chỉ admin sửa được =="
J POST "/api/v1/views/$GRID_ID/lock" '{}' '{"locked":true}' -o /dev/null
LOCKED=$(J GET "/api/v1/views/$GRID_ID" '{}' '' | PY "import json,sys; print(json.load(sys.stdin)['is_locked'])")
check "$LOCKED" "True" "khóa view"
# thành viên thường (member) không có base.admin
M=g4m$(date +%s)
curl -s -X POST "$B/register" -d "username=$M&email=$M@zentbase.dev&password=du-doan-roi-2026" -o /dev/null -c /tmp/zb4m.jar
CODE=$(curl -s -o /dev/null -w "%{http_code}" -X PATCH "$B/api/v1/views/$GRID_ID" -b /tmp/zb4m.jar \
  -H "Content-Type: application/json" -d '{"config":{}}')
check "$CODE" "403" "member bị chặn sửa view khóa"
CODE=$(curl -s -o /dev/null -w "%{http_code}" -X POST "$B/api/v1/views/$GRID_ID/share" -b /tmp/zb4m.jar)
check "$CODE" "403" "member bị chặn chia sẻ view khóa"
# admin (owner) vẫn sửa được
CODE=$(curl -s -o /dev/null -w "%{http_code}" -X PATCH "$B/api/v1/views/$GRID_ID" -b /tmp/zb4.jar \
  -H "Content-Type: application/json" -d '{"config":{"sorts":[{"field":"ten_sp","dir":"asc"}]}}')
check "$CODE" "200" "admin sửa được view khóa"
J POST "/api/v1/views/$GRID_ID/lock" '{}' '{"locked":false}' -o /dev/null

echo "== 17. Form công khai: chống spam cơ bản =="
SHARE=$(J POST "/api/v1/views/$FM_ID/share" '{}' '')
FTOKEN=$(echo "$SHARE" | PY "import json,sys; print(json.load(sys.stdin)['url'].split('/')[-1])")
FPAGE=$(curl -s "$B/share/$FTOKEN")
echo "$FPAGE" | grep -q "Đăng ký sản phẩm" && ok "form công khai mở được" || bad "form công khai"
T0=$(( $(date +%s) - 60 ))
curl -s -X POST "$B/share/$FTOKEN/submit" --data-urlencode "t0=$T0" \
  --data-urlencode "ten_sp=Góp-ý-từ-khách" --data-urlencode "trang_thai=moi" -o /dev/null
NF2=$(J GET "/api/v1/tables/$TID/records?q=Góp-ý-từ-khách" '{}' '' | PY "import json,sys; print(len(json.load(sys.stdin)['records']))")
check "$NF2" "1" "form công khai ghi bản ghi"
# bẫy thời gian: gửi ngay lập tức bị chặn
FAST=$(curl -s -o /dev/null -w "%{http_code}" -X POST "$B/share/$FTOKEN/submit" --data-urlencode "t0=$(date +%s)" \
  --data-urlencode "ten_sp=Robot nhanh" --data-urlencode "trang_thai=moi")
check "$FAST" "429" "gửi quá nhanh bị chặn"
# honeypot: điền bẫy → giả vờ thành công, không ghi
curl -s -X POST "$B/share/$FTOKEN/submit" --data-urlencode "t0=$T0" \
  --data-urlencode "website=spam.example" --data-urlencode "ten_sp=Robot-bẫy" --data-urlencode "trang_thai=moi" -o /dev/null
NF3=$(J GET "/api/v1/tables/$TID/records?q=Robot-bẫy" '{}' '' | PY "import json,sys; print(len(json.load(sys.stdin)['records']))")
check "$NF3" "0" "honeypot chặn spam không ghi"
# rate limit: dồn 10 lần
BLOCKED=0
for i in $(seq 1 11); do
  C=$(curl -s -o /dev/null -w "%{http_code}" -X POST "$B/share/$FTOKEN/submit" --data-urlencode "t0=$T0" \
    --data-urlencode "ten_sp=dồn $i" --data-urlencode "trang_thai=moi")
  [ "$C" = "429" ] && BLOCKED=1
done
[ "$BLOCKED" = "1" ] && ok "rate limit chặn gửi dồn" || bad "rate limit"
J DELETE "/api/v1/views/$FM_ID/share" '{}' '' -o /dev/null
GONE=$(curl -s -o /dev/null -w "%{http_code}" "$B/share/$FTOKEN")
check "$GONE" "404" "tắt form công khai chặn ngay"

echo "== 18. Trình cấu hình qua web (không JS) =="
CFG=$(curl -s "$B/app/views/$GRID_ID/config?add_filter=1&f0_field=trang_thai&f0_op=eq&f0_value=moi" -b /tmp/zb4.jar)
echo "$CFG" | grep -q 'name="f1_field"' && ok "thêm dòng lọc giữ trạng thái" || bad "config editor thêm dòng"
CFG2=$(curl -s -X POST "$B/app/views/$GRID_ID/config" -b /tmp/zb4.jar \
  --data-urlencode "f0_field=trang_thai" --data-urlencode "f0_op=eq" --data-urlencode "f0_value=moi" \
  --data-urlencode "group_field=trang_thai" -o /dev/null -w "%{redirect_url}")
echo "$CFG2" | grep -q "/app/views/$GRID_ID" && ok "lưu cấu hình về view" || bad "lưu cấu hình"
VPAGE=$(curl -s "$B/app/views/$GRID_ID" -b /tmp/zb4.jar)
echo "$VPAGE" | grep -q "group-row" && ok "grid hiện nhóm" || bad "grid nhóm"
echo "$VPAGE" | grep -q 'chip' && ok "chip tóm tắt bộ lọc" || bad "chip bộ lọc"
ONLYMOI=$(J GET "/api/v1/views/$GRID_ID/records" '{}' '' | PY "import json,sys; rs=json.load(sys.stdin)['records']; print(all(r['data']['trang_thai']=='moi' for r in rs) and len(rs)>0)")
check "$ONLYMOI" "True" "grid chỉ còn bản ghi khớp bộ lọc"

echo "== 19. Tải thêm theo khối =="
# Tạo 60 bản ghi nữa để vượt khối 50 dòng của grid.
BATCH=$(J POST "/api/v1/tables/$TID/records/batch" '{}' \
  "$(python3 -c "import json; print(json.dumps({'records':[{'ten_sp':'Hàng loạt %d'%i,'trang_thai':'moi','so_luong':i} for i in range(60)]}))")")
CREATED=$(echo "$BATCH" | PY "import json,sys; print(json.load(sys.stdin).get('created',[]) and len(json.load(open('/dev/null')))|0)" 2>/dev/null || true)
# bỏ bộ lọc nhóm của view về cấu hình đơn giản để đếm khối
J PATCH "/api/v1/views/$GRID_ID" '{}' '{"config":{"sorts":[{"field":"ten_sp","dir":"asc"}]}}' -o /dev/null
PAGE=$(curl -s "$B/app/views/$GRID_ID" -b /tmp/zb4.jar)
MORE_URL=$(echo "$PAGE" | grep -o 'hx-get="[^"]*/rows[^"]*"' | head -1 | sed 's/hx-get="//; s/"$//' | sed 's/\&amp;/\&/g')
if [ -n "$MORE_URL" ]; then
  ok "grid có nút tải thêm khi đủ khối"
  ROWS=$(curl -s "$B$MORE_URL" -b /tmp/zb4.jar)
  echo "$ROWS" | grep -q "<tr" && ok "fragment dòng grid trả về" || bad "fragment dòng"
  echo "$ROWS" | grep -q 'hx-swap-oob' && ok "nút tải mới qua oob swap" || bad "oob swap"
else
  bad "grid có nút tải thêm khi đủ khối"
fi

echo
echo "KẾT QUẢ: $PASS pass, $FAIL fail"
[ "$FAIL" = "0" ]
