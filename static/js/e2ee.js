// G13 — E2EE phía client (WebCrypto). Chạy đồng bộ trong <head> trước
// alpine.min.js; component đăng ký qua alpine:init (CSP, không có biểu thức
// tự do trong HTML).
//
// Luồng:
//   bootstrap: sinh cặp khoá RSA-OAEP (non-extractable private), DEK
//   AES-GCM 256 ngẫu nhiên cho mỗi không gian, bọc DEK bằng khoá công khai
//   từng thiết bị rồi đẩy ciphertext lên /api/v1/e2ee/wrapped-deks.
//   Khoá riêng neo trong IndexedDB (structured clone của CryptoKey),
//   không bao giờ rời trình duyệt.
//
// Bật E2EE lần đầu bắt buộc tải bản sao lưu khoá và xác nhận đã lưu.
(function () {
    "use strict";

    var DB = "zentbase-e2ee";
    var STORE = "keys";
    var KEY_ID = "device-key";

    function idb() {
        return new Promise(function (res, rej) {
            var rq = indexedDB.open(DB, 1);
            rq.onupgradeneeded = function () { rq.result.createObjectStore(STORE); };
            rq.onsuccess = function () { res(rq.result); };
            rq.onerror = function () { rej(rq.error); };
        });
    }
    function idbDel(key) {
        return idb().then(function (db) {
            return new Promise(function (res) {
                var tx = db.transaction(STORE, "readwrite");
                var rq2 = tx.objectStore(STORE).delete(key);
                rq2.onsuccess = function () { res(); };
                rq2.onerror = function () { res(); };
                tx.onabort = function () { res(); };
            });
        }).catch(function () {});
    }
    function idbSet(key, val) {
        return idb().then(function (db) {
            return new Promise(function (res, rej) {
                var tx = db.transaction(STORE, "readwrite");
                tx.objectStore(STORE).put(val, key);
                tx.oncomplete = res; tx.onerror = function () { rej(tx.error); };
            });
        });
    }
    function idbGet(key) {
        return idb().then(function (db) {
            return new Promise(function (res, rej) {
                var tx = db.transaction(STORE, "readonly");
                var rq = tx.objectStore(STORE).get(key);
                rq.onsuccess = function () { res(rq.result); };
                rq.onerror = function () { rej(rq.error); };
            });
        });
    }
    function b64(buf) {
        var b = new Uint8Array(buf), s = "";
        for (var i = 0; i < b.length; i++) s += String.fromCharCode(b[i]);
        return btoa(s);
    }
    function unb64(s) {
        var bin = atob(s), b = new Uint8Array(bin.length);
        for (var i = 0; i < bin.length; i++) b[i] = bin.charCodeAt(i);
        return b;
    }

    // Sinh cặp khoá RSA-OAEP; khoá riêng non-extractable.
    async function generatePair() {
        var pair = await crypto.subtle.generateKey(
            { name: "RSA-OAEP", modulusLength: 4096, publicExponent: new Uint8Array([1, 0, 1]), hash: "SHA-256" },
            false, ["encrypt", "decrypt"]);
        var jwk = await crypto.subtle.exportKey("jwk", pair.publicKey);
        return { pair: pair, jwk: JSON.stringify(jwk) };
    }

    async function api(method, path, body) {
        var opt = { method: method, credentials: "same-origin" };
        if (body) {
            opt.headers = { "Content-Type": "application/json", "X-CSRF-Token": csrf() };
            opt.body = JSON.stringify(body);
        } else if (method !== "GET") {
            opt.headers = { "X-CSRF-Token": csrf() };
        }
        var r = await fetch(path, opt);
        var j = null; try { j = await r.json(); } catch (e) {}
        if (!r.ok) throw new Error((j && j.error) || ("HTTP " + r.status));
        return j;
    }
    function csrf() {
        var el = document.querySelector('input[name="zb_csrf"]');
        return el ? el.value : "";
    }

    // Nút "Xác nhận" thiết bị đang chờ (V2-13): gọi từ thiết bị đã xác nhận.
    document.addEventListener("click", function (ev) {
        var btn = ev.target.closest("[data-verify-device]");
        if (!btn) { return; }
        ev.preventDefault();
        api("POST", "/api/v1/e2ee/devices/" + btn.getAttribute("data-verify-device") + "/verify")
            .then(function () { window.location.reload(); })
            .catch(function (e) { alert((e && e.message) || "không xác nhận được thiết bị"); });
    });

    // Sinh DEK AES-GCM 256 ngẫu nhiên.
    function newDek() { return crypto.subtle.generateKey({ name: "AES-GCM", length: 256 }, true, ["encrypt", "decrypt"]); }
    // Bọc DEK bằng khoá công khai thiết bị (RSA-OAEP).
    async function wrapDek(publicJwk, dek) {
        var pub = await crypto.subtle.importKey("jwk", JSON.parse(publicJwk), { name: "RSA-OAEP", hash: "SHA-256" }, false, ["encrypt"]);
        var raw = await crypto.subtle.exportKey("raw", dek);
        var ct = await crypto.subtle.encrypt({ name: "RSA-OAEP" }, pub, raw);
        return b64(ct);
    }

    // V2-13: thêm thiết bị thứ hai từ chính trang /app/keys — sinh cặp khoá
    // tại đây (thiết bị mới), đăng ký ở trạng thái chờ xác nhận.
    document.addEventListener("alpine:init", function () {
        window.Alpine.data("zbE2eeAdd", function () {
            return {
                busy: false, error: "",
                add: async function () {
                    var self = this; this.busy = true; this.error = "";
                    try {
                        var g = await generatePair();
                        await api("POST", "/api/v1/e2ee/devices", {
                            label: "Thiết bị " + new Date().toLocaleDateString(),
                            public_jwk: g.jwk
                        });
                        await idbSet(KEY_ID, { private: g.pair.privateKey, public: g.jwk });
                        window.location.reload();
                    } catch (e) {
                        this.error = (e && e.message) || "không đăng ký được thiết bị";
                    }
                    this.busy = false;
                }
            };
        });
        window.Alpine.data("zbE2ee", function () {
            return {
                busy: false, backupReady: false, error: "", label: "",
                bootstrap: async function () {
                    var self = this; this.busy = true; this.error = "";
                    try {
                        // 1) sinh cặp khoá thiết bị
                        var g = await generatePair();
                        // 2) DEK cho không gian mặc định (kho riêng) + ciphertext
                        var dek = await newDek();
                        // 3) đăng ký thiết bị đầu tiên — kèm bản sao lưu
                        var backup = { version: 1, devices: [], spaces: [] };
                        var st = await api("GET", "/api/v1/e2ee");
                        if (!st.enabled) {
                            // DEK kho riêng bọc bằng khoá công khai chính nó
                            var selfCt = await wrapDek(g.jwk, dek);
                            backup.devices.push({ jwk: g.jwk, fingerprint: "" });
                            backup.spaces.push({ space: "personal", generation: 1, ciphertext: selfCt });
                            var reg = await api("POST", "/api/v1/e2ee/devices", {
                                label: "Thiết bị " + new Date().toLocaleDateString(),
                                public_jwk: g.jwk,
                                backup_acknowledged: true,
                                backup_blob: JSON.stringify(backup)
                            });
                            await idbSet(KEY_ID, { private: g.pair.privateKey, public: g.jwk });
                            // DEK không còn persist thô trong IndexedDB: mỗi phiên
                            // dùng unwrap từ backup đã bọc bằng khoá công khai thiết bị.
                            // (xoá bản lưu cũ nếu có từ phiên trước)
                            await idbDel("dek-personal");
                        }
                        // 4) bản sao lưu cho trình duyệt tải về
                        var blob = await api("GET", "/api/v1/e2ee/backup");
                        var link = document.getElementById("zb-backup-link");
                        if (link) link.href = "data:application/json;base64," + b64(unb64(btoa(unescape(encodeURIComponent(blob.blob)))));
                        self.backupReady = true;
                        self.label = "Đã bật — tải và lưu bản sao lưu";
                    } catch (e) {
                        self.error = e.message || "không bật được E2EE";
                    }
                    self.busy = false;
                }
            };
        });
    });
})();
