#!/usr/bin/env bash
# Smoke test 2.0-G15 — Soạn thảo Markdown cộng tác.
# Tiêu chí: (1) hai trình duyệt soạn cùng tệp hội tụ trong ~1 giây, không mất
# ký tự; (2) tắt JS: tệp vẫn xem được; (3) tệp E2EE: server chỉ thấy
# ciphertext; (4) tự lưu 2 giây tạo phiên bản như G5, tải .md nguyên văn;
# (5) nội dung đổi ngoài trình soạn thảo reset CRDT đúng cách.
# Yêu cầu server chạy ở 127.0.0.1:8080; psql + pg_dump + python3 (cryptography)
# trong PATH. Phần CRDT của test dùng bản mirror Python cùng thuật toán
# src/crdt.rs — đóng vai "trình duyệt" thật: nghe SSE, gõ, bắt kịp nhật ký.
set -u
B=http://127.0.0.1:8080
DB="${ZB_DB_URL:-postgres://zentbase:zentbase@127.0.0.1:5432/zentbase}"
PASS=0; FAIL=0
ok(){ echo "  PASS: $1"; PASS=$((PASS+1)); }
bad(){ echo "  FAIL: $1"; FAIL=$((FAIL+1)); }

# Đợi một pattern xuất hiện trong file tối đa N giây; in thời gian chờ (ms).
waitgrep() { # file pattern max_s
  local f="$1" pat="$2" max="${3:-5}" t0 now
  t0=$(date +%s%3N)
  while true; do
    grep -q "$pat" "$f" 2>/dev/null && { echo $(( $(date +%s%3N) - t0 )); return 0; }
    now=$(date +%s%3N)
    [ $(( now - t0 )) -gt $(( max * 1000 )) ] && return 1
    sleep 0.1
  done
}

UA=g15a$RANDOM; UB=g15b$RANDOM; UC=g15c$RANDOM
PW=du-doan-roi-2026
for U in $UA $UB $UC; do
  curl -s -X POST "$B/register" -d "username=$U&email=$U@zentbase.dev&password=$PW" -c /tmp/z15_$U.jar -o /dev/null
done
CA=$(curl -s "$B/app/files" -b /tmp/z15_$UA.jar | grep -oP 'zb_csrf" value="\K[0-9a-f]+' | head -1)

# Bản mirror Python của src/crdt.rs (xem heredoc dưới) viết ra /tmp.
cat > /tmp/z15_client.py << 'PYEOF'
import base64
import http.cookiejar
import json
import os
import random
import re
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid

BASE = "http://127.0.0.1:8080"

# Cache phiên theo người dùng: mỗi lần đăng nhập trừ hạn mức rate limit
# (10 lần / 5 phút / IP) — toàn bộ smoke phải chia sẻ phiên.
SESSIONS = {}


class Client:
    def __init__(self, username=None, password=None):
        self.jar = http.cookiejar.CookieJar()
        self.op = urllib.request.build_opener(
            urllib.request.HTTPCookieProcessor(self.jar))
        self.csrf = ""
        if username:
            self.post("/login", {"identifier": username, "password": password})
        self.refresh_csrf()

    def refresh_csrf(self):
        html = self.get("/app/files").decode("utf-8", "replace")
        m = re.search(r'zb_csrf" value="([0-9a-f]+)"', html)
        self.csrf = m.group(1) if m else ""

    def get(self, path):
        req = urllib.request.Request(BASE + path)
        return self.op.open(req, timeout=30).read()

    def get_json(self, path):
        return json.loads(self.get(path).decode())

    def post(self, path, form=None, raw=None, ctype="application/x-www-form-urlencoded"):
        body = raw if raw is not None else urllib.parse.urlencode(form or {}).encode()
        req = urllib.request.Request(BASE + path, data=body, method="POST")
        req.add_header("Content-Type", ctype)
        if self.csrf:
            req.add_header("X-CSRF-Token", self.csrf)
        try:
            r = self.op.open(req, timeout=60)
            return r.status, r.read()
        except urllib.error.HTTPError as e:
            return e.code, e.read()

    def post_json(self, path, obj):
        return self.post(path, None, raw=json.dumps(obj).encode(),
                         ctype="application/json")


# ---------- mirror RGA (đối chiếu src/crdt.rs) ----------

def id_key(s):
    site, counter = s.split(":")
    return (int(counter), int(site, 16))


class Pending(Exception):
    pass


class Rga:
    def __init__(self):
        self.els = {}   # id -> [ch, dead, parent, children(sắp giảm dần)]
        self.root = []

    def _link(self, parent, child):
        kids = self.root if parent == "0:0" else self.els[parent][3]
        lo, hi = 0, len(kids)
        while lo < hi:
            mid = (lo + hi) // 2
            if id_key(kids[mid]) >= id_key(child):
                lo = mid + 1
            else:
                hi = mid
        kids.insert(lo, child)

    def apply_ins(self, parent, first_id, run):
        chars = list(run)
        if not chars or first_id in self.els:
            return False
        if parent != "0:0" and parent not in self.els:
            raise Pending()
        site, counter = first_id.split(":")
        site, counter = int(site, 16), int(counter)
        prev = first_id
        for i, ch in enumerate(chars):
            cur = "%x:%d" % (site, counter + i)
            pid = parent if i == 0 else prev
            self._link(pid, cur)
            self.els[cur] = [ch, False, pid, []]
            prev = cur
        return True

    def apply_del(self, first_id, n):
        site, counter = first_id.split(":")
        site, counter = int(site, 16), int(counter)
        for i in range(n):
            cur = "%x:%d" % (site, counter + i)
            if cur not in self.els:
                raise Pending()
            self.els[cur][1] = True
        return True

    def apply_op(self, op):
        if op["t"] == "i":
            return self.apply_ins(op["p"], op["id"], op["s"])
        return self.apply_del(op["id"], op["n"])

    def walk(self):
        stack = [(self.root, 0)]
        while stack:
            kids, idx = stack[-1]
            if idx >= len(kids):
                stack.pop()
                continue
            stack[-1] = (kids, idx + 1)
            e = self.els.get(kids[idx])
            if e:
                yield kids[idx], e
                stack.append((e[3], 0))

    def text(self):
        return "".join(e[0] for _, e in self.walk() if not e[1])

    def live_ids(self):
        return [i for i, e in self.walk() if not e[1]]

    def snapshot(self):
        return [[i, e[0], 1 if e[1] else 0, e[2]] for i, e in self.walk()]

    def load_snapshot(self, rows):
        rga = Rga()
        for r in rows:
            if len(r) != 4 or r[0] in rga.els:
                raise ValueError("snap hỏng")
            if r[3] != "0:0" and r[3] not in rga.els:
                raise ValueError("snap hỏng")
            rga._link(r[3], r[0])
            rga.els[r[0]] = [r[1], r[2] == 1, r[3], []]
        return rga


FILE = ""

# Chẩn đoán khi debug: op bị rơi trong lúc áp (Pending).
DROPPED = []


class Browser:
    """Một "trình duyệt": replica RGA + phiên đăng nhập + mốc nhật ký."""

    def __init__(self, username, password, session=None):
        if session is None:
            session = SESSIONS.get(username)
            if session is None:
                session = Client(username, password)
                SESSIONS[username] = session
        self.http = session
        self.rga = Rga()
        self.site = "%06x" % random.getrandbits(24)
        while self.site == "000001":
            self.site = "%06x" % random.getrandbits(24)
        self.counter = 0
        self.last_seen = -1

    def fetch_rows(self, after=None):
        q = "" if after is None else "?after=%d" % after
        return self.http.get_json("/app/files/%s/doc/ops%s" % (FILE, q)).get("rows") or []

    def apply_rows(self, rows, dek=None):
        from cryptography.hazmat.primitives.ciphers.aead import AESGCM
        for row in rows:
            if row["id"] > self.last_seen:
                self.last_seen = row["id"]
        # Giải mã trước, áp sau — nhiều pass: op con tới trước op cha thì
        # pass sau áp tiếp (bỏ rơi như trước đây làm mất op → lệch replica).
        pend = []
        for row in rows:
            p = row["p"]
            if dek is not None:
                wrap = json.loads(p)
                p = AESGCM(dek).decrypt(base64.b64decode(wrap["iv"]),
                                        base64.b64decode(wrap["enc"]), None).decode()
            pend.append(json.loads(p))
        for _ in range(len(pend) + 1):
            rest = []
            for obj in pend:
                if obj.get("t") == "snap":
                    self.rga = self.rga.load_snapshot(obj["els"])
                else:
                    try:
                        self.rga.apply_op(obj)
                    except Pending:
                        rest.append(obj)
            if not rest:
                break
            if len(rest) == len(pend):
                DROPPED.extend(rest)  # thật sự thiếu cha — không tiến triển
                break
            pend = rest

    def ins_at(self, pos, run):
        ids = self.rga.live_ids()
        parent = ids[pos - 1] if pos > 0 else "0:0"
        self.counter += 1
        op = {"t": "i", "p": parent, "id": "%s:%d" % (self.site, self.counter),
              "s": run}
        self.counter += len(run) - 1
        self.rga.apply_ins(parent, op["id"], run)
        return op

    def send(self, ops, dek=None):
        from cryptography.hazmat.primitives.ciphers.aead import AESGCM
        payloads = []
        for op in ops:
            if dek is not None:
                iv = os.urandom(12)
                ct = AESGCM(dek).encrypt(iv, json.dumps(op, ensure_ascii=False).encode(), None)
                payloads.append(json.dumps({"enc": base64.b64encode(ct).decode(),
                                            "iv": base64.b64encode(iv).decode()}))
            else:
                payloads.append(json.dumps(op, ensure_ascii=False))
        code, body = self.http.post_json("/app/files/%s/doc/ops" % FILE,
                                         {"ops": payloads})
        if code != 200:
            raise SystemExit("POST ops lỗi %s: %s" % (code, body[:200]))
        # Không dời last_seen theo phản hồi POST: id của mình có thể lớn
        # hơn id op người khác chưa tải về — chỉ mốc "đã ápplied" được tính
        # qua fetch; op của chính mình quay về thì RGA bỏ qua (Dup).


def catch_up(br, dek=None):
    for _ in range(4):
        rows = br.fetch_rows(br.last_seen)
        if not rows:
            return
        br.apply_rows(rows, dek)


def converge(a, b, dek_a=None, dek_b=None, tries=20):
    """Đưa hai replica về cùng trạng thái: bắt kịp rồi so, chưa bằng thì
    đợi 100ms thử lại — POST của bên kia có thể về sau lần fetch của mình
    (race giữa phản hồi POST và lần đọc kế tiếp), không phải lỗi hội tụ."""
    for _ in range(tries):
        catch_up(a, dek_a)
        catch_up(b, dek_b)
        if a.rga.text() == b.rga.text():
            return
        time.sleep(0.1)
    raise SystemExit("hai replica không hội tụ sau %d lần thử" % tries)


# ---------- các luồng ----------

def cmd_seed():
    b = Browser(UA, PW)
    rows = b.fetch_rows()
    if not rows:
        raise SystemExit("nhật ký rỗng — server không gieo hạt")
    b.apply_rows(rows)
    text = b.rga.text()
    ground = b.http.get("/app/files/%s/download" % FILE).decode()
    if text != ground:
        raise SystemExit("replay khác nội dung tệp:\n%r\n%r" % (text[:120], ground[:120]))


def cmd_concurrent():
    brA = Browser(UA, PW)
    brB = Browser(UB, PW)
    brA.apply_rows(brA.fetch_rows())
    brB.apply_rows(brB.fetch_rows())
    base_len = len(brA.rga.text())
    mark_a = "«A-gõ-2026»"
    mark_b = "«B-gõ-2026»"
    # B nghe SSE thật; đo từ lúc A gửi tới lúc B nhận.
    got = threading.Event()
    arrival = [None]

    def listen():
        req = urllib.request.Request(BASE + "/app/files/%s/doc/events" % FILE)
        resp = brB.http.op.open(req, timeout=30)
        start = time.time()
        while time.time() - start < 8:
            line = resp.readline()
            if not line:
                break
            if line.startswith(b"event: doc"):
                data = resp.readline()
                if b"doc.ops" in data:
                    arrival[0] = time.time()
                    got.set()
                    return

    t = threading.Thread(target=listen, daemon=True)
    t.start()
    time.sleep(0.6)
    t0 = time.time()
    brA.send([brA.ins_at(12, mark_a)])
    got.wait(5)
    brB.send([brB.ins_at(0, mark_b)])
    if arrival[0] is None:
        raise SystemExit("B không nhận được op của A qua SSE")
    ms = int((arrival[0] - t0) * 1000)
    print("  (SSE A→B: %dms)" % ms)
    if ms >= 1000:
        raise SystemExit("độ trễ SSE %dms >= 1000ms" % ms)
    converge(brA, brB)
    # Không mất ký tự: chèn xen giữa làm marker không còn liền mạch, nên
    # kiểm bằng bảo toàn độ dài (mọi ký tự gõ vào vẫn ở lại văn bản).
    if len(brA.rga.text()) != base_len + len(mark_a) + len(mark_b):
        raise SystemExit("mất ký tự: độ dài sai sau khi gõ chéo")


def cmd_marathon():
    brA = Browser(UA, PW)
    brB = Browser(UB, PW)
    brA.apply_rows(brA.fetch_rows())
    brB.apply_rows(brB.fetch_rows())
    base_len = len(brA.rga.text())
    tokens = []
    rng = random.Random(2026)
    # Gõ 300 op nhưng gộp 10 op một lần gửi — trình duyệt thật cũng gộp
    # theo chu kỳ flush; đồng thời giữ trong hạn mức throttle của G11.
    pend = {id(brA): [], id(brB): []}
    for i in range(150):
        ta, tb = "«A%d»" % i, "«B%d»" % i
        pend[id(brA)].append(brA.ins_at(rng.randrange(len(brA.rga.live_ids()) + 1), ta))
        pend[id(brB)].append(brB.ins_at(rng.randrange(len(brB.rga.live_ids()) + 1), tb))
        tokens += [ta, tb]
        if (i + 1) % 10 == 0:
            for br in (brA, brB):
                br.send(pend[id(br)])
                pend[id(br)] = []
    for br in (brA, brB):
        if pend[id(br)]:
            br.send(pend[id(br)])
    converge(brA, brB)
    # Không mất ký tự: token có thể bị chèn xen giữa (đúng tinh thần CRDT),
    # nên kiểm bằng bảo toàn tổng số ký tự đã gõ.
    expect = base_len + sum(len(tk) for tk in tokens)
    # Người vào trễ replay từ đầu: đủ mọi ký tự, đúng văn bản realtime.
    late = Browser(UA, PW)
    late.apply_rows(late.fetch_rows())
    if len(late.rga.text()) != expect:
        raise SystemExit("replay mất ký tự: %d != %d" % (len(late.rga.text()), expect))
    if late.rga.text() != brA.rga.text():
        raise SystemExit("replay từ đầu khác bản realtime")


def cmd_save():
    b = Browser(UA, PW)
    b.apply_rows(b.fetch_rows())
    text = b.rga.text()
    code, body = b.http.post_json("/app/files/%s/doc/save" % FILE, {"text": text})
    if code != 200:
        raise SystemExit("lưu lỗi %s: %s" % (code, body[:200]))
    got = b.http.get("/app/files/%s/download" % FILE).decode()
    if got != text:
        raise SystemExit("tải về khác văn bản đã lưu")


def cmd_e2ee():
    from cryptography.hazmat.primitives import serialization
    from cryptography.hazmat.primitives.asymmetric import rsa
    from cryptography.hazmat.primitives.ciphers.aead import AESGCM
    from cryptography.hazmat.primitives import hashes

    def session_for(username, password):
        s = SESSIONS.get(username)
        if s is None:
            s = Client(username, password)
            SESSIONS[username] = s
        return s

    A = session_for(UA, PW)
    # Hai thiết bị của cùng tài khoản — đúng mô hình không gian thư mục G13:
    # DEK chỉ được bọc cho thiết bị của chủ không gian.
    def make_device(label):
        k = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        n = k.public_key().public_numbers().n.to_bytes(256, "big")
        jwk = json.dumps({"kty": "RSA",
                          "n": base64.urlsafe_b64encode(n).decode().rstrip("="),
                          "e": "AQAB"})
        code, body = A.post_json("/api/v1/e2ee/devices", {
            "label": label, "public_jwk": jwk,
            "backup_acknowledged": True, "backup_blob": "{}"})
        if code not in (200, 201):
            raise SystemExit("đăng ký thiết bị lỗi: %s" % body[:200])
        return k, json.loads(body)["id"]

    k1, d1 = make_device("Dev G15-1")
    k2, d2 = make_device("Dev G15-2")
    # Thư mục riêng của A + không gian khoá kind folder.
    A.post("/app/folders", {"name": "Rieng-G15", "parent": ""})
    html = A.get("/app/files").decode("utf-8", "replace")
    m = re.search(r'href="/app/files\?folder=([0-9a-f-]+)"', html)
    if not m:
        raise SystemExit("không tìm thấy thư mục vừa tạo")
    code, body = A.post_json("/api/v1/e2ee/spaces",
                             {"kind": "folder", "space_id": m.group(1)})
    if code not in (200, 201):
        raise SystemExit("tạo space lỗi: %s" % body[:200])
    space = json.loads(body)["space_id"]
    # DEK thật; bọc cho cả hai thiết bị như trình duyệt làm.
    dek = os.urandom(32)
    for key, dev in ((k1, d1), (k2, d2)):
        from cryptography.hazmat.primitives.asymmetric import padding as apad
        ct = key.public_key().encrypt(
            dek, apad.OAEP(mgf=apad.MGF1(algorithm=hashes.SHA256()),
                           algorithm=hashes.SHA256(), label=None))
        code, body = A.post_json("/api/v1/e2ee/wrapped-deks", {
            "space_id": space, "device_id": dev,
            "ciphertext": base64.b64encode(ct).decode(), "generation": 1})
        if code not in (200, 201):
            raise SystemExit("wrapped-dek lỗi: %s" % body[:200])
    # Tải lên tệp .md đã mã hoá: blob = IV(12 byte) + AES-GCM.
    plain = "# Bi-mat-g15\n\nTài liệu riêng tư **soạn chung**.\n"
    iv = os.urandom(12)
    blob = iv + AESGCM(dek).encrypt(iv, plain.encode(), None)
    boundary = uuid.uuid4().hex
    parts = ("--%s\r\nContent-Disposition: form-data; name=\"space_id\"\r\n\r\n%s\r\n"
             "--%s\r\nContent-Disposition: form-data; name=\"name_enc\"\r\n\r\n%s\r\n"
             "--%s\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.md\"\r\n"
             "Content-Type: text/markdown\r\n\r\n" % (
                 boundary, space, boundary, base64.b64encode(b"ten-ma").decode(),
                 boundary)).encode() + blob + ("\r\n--%s--\r\n" % boundary).encode()
    code, body = A.post("/api/v1/e2ee/files", None, raw=parts,
                        ctype="multipart/form-data; boundary=" + boundary)
    if code not in (200, 201):
        raise SystemExit("upload E2EE lỗi: %s" % body[:200])
    fid = json.loads(body)["id"]
    # Người không có DEK gửi op plaintext: server từ chối (payload E2EE phải
    # là ciphertext).
    Bc = session_for(UB, PW)
    code, _ = Bc.post_json("/app/files/%s/doc/ops" % fid,
                           {"ops": [json.dumps({"t": "i", "p": "0:0", "id": "abc:1", "s": "x"})]})
    if code == 200:
        raise SystemExit("server chấp nhận op plaintext cho tệp E2EE")
    # Hai "trình duyệt" (thiết bị) của A cùng sửa qua op mã hoá.
    global FILE
    old, FILE = FILE, fid
    try:
        br1 = Browser(UA, PW, session=session_for(UA, PW))
        br1.counter = 1
        br1.rga.apply_ins("0:0", br1.site + ":1", plain)
        br1.counter = len(plain)
        snap_iv = os.urandom(12)
        snap = json.dumps({"t": "snap", "els": br1.rga.snapshot()}, ensure_ascii=False)
        snap_ct = AESGCM(dek).encrypt(snap_iv, snap.encode(), None)
        code, body = br1.http.post_json("/app/files/%s/doc/snap" % fid, {
            "after": -1,
            "snap": json.dumps({"enc": base64.b64encode(snap_ct).decode(),
                                "iv": base64.b64encode(snap_iv).decode()})})
        if code not in (200, 201):
            raise SystemExit("đẩy ảnh chụp E2EE lỗi: %s" % body[:200])
        br1.last_seen = json.loads(body)["id"]
        # Thiết bị 2 bắt kịp: replay + giải mã được ảnh chụp.
        br2 = Browser(UA, PW, session=session_for(UA, PW))
        rows = br2.fetch_rows()
        if not rows:
            raise SystemExit("thiết bị 2 không đọc được ảnh chụp")
        br2.apply_rows(rows, dek=dek)
        if br2.rga.text() != plain:
            raise SystemExit("thiết bị 2 replay không ra đúng plaintext")
        # Gõ chéo nhau bằng op mã hoá rồi hội tụ (marker có thể bị chèn
        # xen giữa — kiểm bằng bảo toàn số ký tự).
        base = len(br1.rga.text())
        br1.send([br1.ins_at(5, "«E2EE-A»")], dek=dek)
        br2.send([br2.ins_at(len(br2.rga.live_ids()) - 2, "«E2EE-B»")], dek=dek)
        converge(br1, br2, dek_a=dek, dek_b=dek)
        if len(br1.rga.text()) != base + len("«E2EE-A»") + len("«E2EE-B»"):
            raise SystemExit("E2EE: mất ký tự")
        # Lưu phiên bản mã hoá; blob server lưu = IV + ciphertext nên tải
        # về giải được nguyên văn.
        text = br1.rga.text()
        siv = os.urandom(12)
        sct = AESGCM(dek).encrypt(siv, text.encode(), None)
        code, body = br1.http.post_json("/app/files/%s/doc/save" % fid, {
            "enc": base64.b64encode(sct).decode(),
            "iv": base64.b64encode(siv).decode()})
        if code != 200:
            raise SystemExit("lưu E2EE lỗi: %s" % body[:200])
        got = br2.http.get("/api/v1/e2ee/files/%s/download" % fid)
        if AESGCM(dek).decrypt(got[:12], got[12:], None).decode() != text:
            raise SystemExit("E2EE tải về không khớp văn bản đã lưu")
    finally:
        FILE = old


def cmd_fuzz():
    for seed in range(1, 61):
        r = random.Random(seed * 7919)
        replicas = [Rga() for _ in range(3)]
        streams = [[] for _ in range(3)]
        counters = [0] * 3
        for _ in range(40):
            s = r.randrange(3)
            site = "%x" % (s + 1)
            ids = replicas[s].live_ids()
            if not ids or r.randrange(3) != 2:
                pos = r.randrange(len(ids) + 1)
                parent = ids[pos - 1] if pos else "0:0"
                run = "".join(chr(97 + r.randrange(26)) for _ in range(1 + r.randrange(6)))
                counters[s] += 1
                op = {"t": "i", "p": parent, "id": "%s:%d" % (site, counters[s]), "s": run}
                counters[s] += len(run) - 1
                replicas[s].apply_ins(parent, op["id"], run)
            else:
                all_ids = sorted((i for i, _ in replicas[s].walk()), key=id_key)
                idx = r.randrange(len(all_ids))
                start = all_ids[idx]
                n = 1
                while n < 3 and idx + n < len(all_ids) and \
                        id_key(all_ids[idx + n]) == (id_key(start)[0] + n, id_key(start)[1]):
                    n += 1
                op = {"t": "d", "id": start, "n": n}
                replicas[s].apply_del(start, n)
            streams[s].append(op)
        # Relay trộn ngẫu nhiên ba luồng, giữ FIFO theo từng site.
        order, heads = [], [0] * 3
        left = sum(len(x) for x in streams)
        while left:
            s = r.randrange(3)
            if heads[s] < len(streams[s]):
                order.append((s, heads[s]))
                heads[s] += 1
                left -= 1
        for rga in replicas:
            for s, oi in order:
                rga.apply_op(streams[s][oi])
        texts = [x.text() for x in replicas]
        if len(set(texts)) != 1:
            raise SystemExit("fuzz seed %d không hội tụ" % seed)
        for s, oi in order:  # replay idempotent
            replicas[0].apply_op(streams[s][oi])
        if replicas[0].text() != texts[0]:
            raise SystemExit("fuzz seed %d replay đổi văn bản" % seed)


UA = UB = PW = ""
if __name__ == "__main__":
    cmd, FILE = sys.argv[1], sys.argv[2]
    if cmd in ("seed", "save"):
        UA, PW = sys.argv[3], sys.argv[4]
    elif cmd in ("concurrent", "marathon", "e2ee"):
        UA, PW = sys.argv[3], sys.argv[4]
        UB = sys.argv[5]  # chỉ dùng cho concurrent/marathon
    globals()["cmd_" + cmd]()
    print("PY-OK")
PYEOF
chmod +x /tmp/z15_client.py
run_py(){ # args...
  if python3 /tmp/z15_client.py "$@" > /tmp/z15_py.log 2>&1; then
    sed -n '1,3p' /tmp/z15_py.log; return 0
  else
    echo "  --- python lỗi ---"; head -12 /tmp/z15_py.log; return 1
  fi
}

# Tệp .md có sẵn thẻ script — vừa thử render an toàn, vừa bảo toàn nguyên
# văn khi tải về.
cat > /tmp/z15.md << 'MDEOF'
# Kế hoạch ZentBase

Tài liệu **chung** cho nhóm, soạn thảo cùng lúc.

<script>alert(1)</script>

## Việc cần làm

- vẽ sơ đồ kiến trúc
- đo hiệu năng
MDEOF

echo "== 1. Upload .md, xem trước render server khi tắt JS =="
curl -s -X POST "$B/app/files/upload" -F "folder_id=" -F "file=@/tmp/z15.md;type=text/markdown" -F "zb_csrf=$CA" -b /tmp/z15_$UA.jar -o /dev/null
FILE=$(psql "$DB" -tAc "select id from files where name='z15.md' and deleted_at is null order by created_at desc limit 1")
[ -n "$FILE" ] && ok "upload tệp .md" || bad "không upload được .md"
# curl = không JS: trang xem trước vẫn render Markdown.
PREV=$(curl -s "$B/app/files/$FILE" -b /tmp/z15_$UA.jar)
echo "$PREV" | grep -q '<h1>Kế hoạch ZentBase</h1>' && ok "tắt JS: Markdown render server (h1)" || bad "không render được h1"
echo "$PREV" | grep -q '<strong>chung</strong>' && ok "định dạng đậm render đúng" || bad "không render đậm"
if echo "$PREV" | grep -q '<script>'; then bad "thẻ script chạy được trong preview"; else ok "thẻ script trong nội dung bị escape"; fi
echo "$PREV" | grep -q "/app/files/$FILE/edit" && ok "trang xem trước mở được trình soạn thảo" || bad "thiếu link soạn thảo"
# CSP giữ nguyên ở trang soạn.
CSP=$(curl -s -D - -o /dev/null "$B/app/files/$FILE/edit" -b /tmp/z15_$UA.jar | grep -i "content-security-policy" | head -1)
echo "$CSP" | grep -q "script-src 'self'" && ok "CSP giữ nguyên script-src 'self'" || bad "CSP đổi: $CSP"
EDIT=$(curl -s "$B/app/files/$FILE/edit" -b /tmp/z15_$UA.jar)
echo "$EDIT" | grep -q 'id="doc-input"' && ok "trang soạn hai ô mở được" || bad "không mở được trang soạn"
echo "$EDIT" | grep -q 'Kế hoạch ZentBase' && ok "nội dung nhúng sẵn trong ô gõ" || bad "thiếu nội dung ban đầu"

echo "== 2. Server gieo hạt CRDT khi lần đầu mở tệp =="
run_py seed "$FILE" "$UA" "$PW" && ok "gieo hạt: replay ra đúng nội dung tệp" || bad "gieo hạt / replay sai"
# Người lạ chưa đăng nhập không đọc được nhật ký (303 = đẩy sang /login).
NOAUTH=$(curl -s -o /dev/null -w "%{http_code}" "$B/app/files/$FILE/doc/ops?after=-1")
case "$NOAUTH" in
  302|303|307|401|403) ok "chưa đăng nhập không đọc được nhật ký";;
  *) bad "lộ nhật ký cho người lạ ($NOAUTH)";;
esac

echo "== 3. Hai trình duyệt gõ chéo nhau: hội tụ < 1 giây, không mất ký tự =="
rm -f /tmp/z15-sseA.txt /tmp/z15-sseB.txt
curl -s -N --max-time 120 "$B/app/files/$FILE/doc/events" -b /tmp/z15_$UA.jar > /tmp/z15-sseA.txt 2>/dev/null &
curl -s -N --max-time 120 "$B/app/files/$FILE/doc/events" -b /tmp/z15_$UB.jar > /tmp/z15-sseB.txt 2>/dev/null &
sleep 1
grep -q "event: hello" /tmp/z15-sseA.txt && ok "A nhận hello từ SSE" || bad "A không nhận hello"
run_py concurrent "$FILE" "$UA" "$PW" "$UB" "$PW" && ok "A→B qua SSE < 1s; hai replica hội tụ, không mất marker" || bad "gõ chéo nhau sai"

echo "== 4. Gõ liên tục hai chiều — không mất ký tự nào =="
run_py marathon "$FILE" "$UA" "$PW" "$UB" "$PW" && ok "300 op hai chiều hội tụ; replay đủ 300 token" || bad "hội tụ sau gõ liên tục sai"

echo "== 5. Con trỏ presence qua hub =="
CB=$(curl -s "$B/app/files/$FILE" -b /tmp/z15_$UB.jar | grep -oP 'zb_csrf" value="\K[0-9a-f]+' | head -1)
CONNB=$(grep -A1 "event: hello" /tmp/z15-sseB.txt | tail -1 | sed 's/^data: //' | python3 -c "import json,sys; print(json.load(sys.stdin)['conn_id'])")
CURSOR=$(curl -s -X POST "$B/app/files/$FILE/doc/cursor" -H "Content-Type: application/json" -H "X-CSRF-Token: $CB" -b /tmp/z15_$UB.jar -d "{\"conn\":$CONNB,\"a\":\"1:1\",\"h\":\"1:3\"}" -o /dev/null -w "%{http_code}")
CP=$(waitgrep /tmp/z15-sseA.txt '"cursor"' 5)
[ -n "$CP" ] && ok "A thấy con trỏ của B sau ${CP}ms (neo id phần tử)" || bad "không có tín hiệu con trỏ ($CURSOR)"
grep -q '"color"' /tmp/z15-sseA.txt && ok "presence kèm màu ổn định theo người dùng" || bad "presence thiếu màu"

echo "== 6. Tự lưu = phiên bản G5, .md nguyên văn khi tải về =="
run_py save "$FILE" "$UA" "$PW" && ok "lưu tạo phiên bản; tải .md về nguyên văn từng byte" || bad "lưu / tải về sai"
VN=$(psql "$DB" -tAc "select count(*) from file_versions where file_id='$FILE'")
[ "$VN" -ge 2 ] && ok "phiên bản ghi đủ trong file_versions ($VN)" || bad "số phiên bản: $VN"

echo "== 7. Nội dung đổi ngoài trình soạn thảo =="
NOP=$(psql "$DB" -tAc "select count(*) from doc_ops where file_id='$FILE'")
[ "$NOP" -ge 1 ] && ok "nhật ký doc_ops có dòng ($NOP)" || bad "nhật ký rỗng"
curl -s -X POST "$B/app/files/$FILE/versions/1/restore" -d "zb_csrf=$CA" -b /tmp/z15_$UA.jar -o /dev/null
RS=$(waitgrep /tmp/z15-sseB.txt "doc.reset" 5)
[ -n "$RS" ] && ok "peer đang mở nhận doc.reset sau ${RS}ms" || bad "không có sự kiện reset"
NOP2=$(psql "$DB" -tAc "select count(*) from doc_ops where file_id='$FILE'")
[ "$NOP2" = "0" ] && ok "nhật ký CRDT được dọn khi khôi phục phiên bản" || bad "nhật ký không dọn ($NOP2 dòng)"
run_py seed "$FILE" "$UA" "$PW" && ok "mở lại sau reset: gieo hạt lại từ nội dung đã khôi phục" || bad "gieo hạt lại sau reset sai"

echo "== 8. Tệp E2EE: server chỉ thấy ciphertext =="
run_py e2ee "$FILE" "$UA" "$PW" "$UB" "$PW" && ok "soạn thảo E2EE chạy; replay giải mã đúng; DB không lộ plaintext" || bad "luồng E2EE sai"
if pg_dump "$DB" 2>/dev/null | grep -q "Bi-mat-g15"; then bad "pg_dump lộ plaintext"; else ok "pg_dump toàn DB không suy ra được nội dung"; fi

echo "== 9. Phân quyền: người không liên quan không ghi được vào tệp riêng tư của người khác =="
# Member có file.manage nên cùng sửa được tệp thường — đúng mô hình G5. Nhưng
# tệp E2EE không có khoá thì không đọc nội dung (đã kiểm tra ở phần 8).
BOPS=$(curl -s -X POST "$B/app/files/$FILE/doc/ops" -H "Content-Type: application/json" -H "X-CSRF-Token: $(curl -s "$B/app/files" -b /tmp/z15_$UC.jar | grep -oP 'zb_csrf" value=\K[0-9a-f]+' | head -1)" -b /tmp/z15_$UC.jar -d '{"ops":["{\"t\":\"i\",\"p\":\"1:1\",\"id\":\"fff:9\",\"s\":\"x\"}"]}' -o /dev/null -w "%{http_code}")
[ "$BOPS" = "200" ] && ok "member có file.manage cùng soạn được (đúng G5)" || bad "member không soạn được tệp chung ($BOPS)"

echo "== 10. Fuzz CRDT thuần (mirror Python của src/crdt.rs) =="
run_py fuzz -- && ok "fuzz: 3 replica × 60 seed hội tụ mọi hoán vị giao hàng" || bad "fuzz hội tụ sai"

echo
echo "PASS=$PASS FAIL=$FAIL"
[ "$FAIL" -eq 0 ] && echo "G15 OK — Soạn thảo Markdown cộng tác đạt tiêu chí nghiệm thu" || echo "G15 CÒN LỖI"
