// ZentBase — G14 chat client (Alpine.js CSP build, HTMX 4).
//
// Chạy đồng bộ trong <head> TRƯỚC alpine.min.js: bản CSP tự start() trong
// microtask và bắn "alpine:init" — component phải đăng ký listener trước
// thời điểm đó (giống app.js / realtime.js). CSP chặt không cho biểu thức
// tự do trong HTML; toàn bộ hành vi nằm trong Alpine.data() tại đây.
//
// Hai chế độ phòng:
//   - Phòng thường: gửi qua HTMX (hx-post trên form), realtime qua SSE,
//     JS chỉ phụ trách presence "đang gõ", tự đánh dấu đã xem và cập nhật
//     dòng tin khi nhận sự kiện SSE "message". JS tắt: form vẫn gửi, trang
//     tải lại — đọc được như thường.
//   - Phòng riêng tư (E2EE, G13): nội dung được mã hoá AES-GCM bằng DEK
//     không gian chat trước khi lên server; server chỉ thấy ciphertext.
//     Mở khoá: unwrap DEK bằng khoá riêng thiết bị trong IndexedDB. Manager
//     lần đầu vào bọc DEK cho mọi thiết bị thành viên (khóa công khai).
//
// SSE: đúng kênh hub G7 — hello / presence / message / ping.

(function () {
    "use strict";

    // ---------- trợ giúp chung ----------

    function b64(buf) {
        var bytes = new Uint8Array(buf);
        var s = "";
        for (var i = 0; i < bytes.length; i++) { s += String.fromCharCode(bytes[i]); }
        return btoa(s);
    }

    function unb64(s) {
        var raw = atob(s);
        var bytes = new Uint8Array(raw.length);
        for (var i = 0; i < raw.length; i++) { bytes[i] = raw.charCodeAt(i); }
        return bytes;
    }

    // Khoá thiết bị sống trong IndexedDB "zentbase-e2ee" (dùng chung với
    // e2ee.js; CryptoKey clone qua structured clone).
    function idbGet(key) {
        return new Promise(function (resolve, reject) {
            var open = indexedDB.open("zentbase-e2ee", 1);
            open.onupgradeneeded = function () { open.result.createObjectStore("keys"); };
            open.onerror = function () { reject(open.error); };
            open.onsuccess = function () {
                var db = open.result;
                var tx = db.transaction("keys", "readonly");
                var req = tx.objectStore("keys").get(key);
                req.onerror = function () { reject(req.error); };
                req.onsuccess = function () { resolve(req.result); db.close(); };
            };
        });
    }

    function csrf() {
        var el = document.querySelector('input[name="zb_csrf"]');
        return el ? el.value : "";
    }

    // POST urlencoded cùng nguồn — sec-fetch-site same-origin vượt lớp 2,
    // vẫn gắn thêm X-CSRF-Token cho lớp 3.
    function post(url, params) {
        var body = new URLSearchParams();
        Object.keys(params).forEach(function (k) {
            var v = params[k];
            if (Array.isArray(v)) { v.forEach(function (item) { body.append(k, item); }); }
            else if (v !== null && v !== undefined) { body.set(k, v); }
        });
        return fetch(url, {
            method: "POST",
            body: body.toString(),
            credentials: "same-origin",
            headers: { "Content-Type": "application/x-www-form-urlencoded", "X-CSRF-Token": csrf() }
        });
    }

    // Bóc @username trong plaintext (giống mention_candidates của server).
    function mentionNames(text) {
        var out = [];
        var re = /(^|[^A-Za-z0-9._-])@([A-Za-z0-9._-]{3,32})/g;
        var m;
        while ((m = re.exec(text)) !== null) { out.push(m[2]); }
        return out;
    }

    function nearBottom(el) {
        return el.scrollHeight - el.scrollTop - el.clientHeight < 120;
    }

    // ---------- component ----------

    document.addEventListener("alpine:init", function () {
        window.Alpine.data("zbChat", function (roomId, isPrivate, spaceId) {
            return {
                roomId: roomId,
                isPrivate: isPrivate,
                spaceId: spaceId,
                connId: null,
                me: null,
                typingLabel: "",
                dek: null,
                encStatus: "",
                es: null,
                wasConnected: false,
                lastTyping: 0,
                typingTimer: null,
                readTimer: null,

                init: function () {
                    var self = this;
                    this.connect();
                    var input = document.getElementById("chat-input");
                    if (input) { input.addEventListener("input", function () { self.onTyping(); }); }
                    var compose = document.getElementById("chat-compose");
                    if (compose && this.isPrivate) {
                        compose.addEventListener("submit", function (ev) { self.sendEncrypted(ev); });
                    }
                    // HTMX nối dòng mới (phòng thường) → dọn ô soạn + cuộn.
                    var msgs = document.getElementById("chat-msgs");
                    if (msgs) {
                        msgs.addEventListener("htmx:afterSwap", function (ev) {
                            var src = ev.detail && ev.detail.requestConfig && ev.detail.requestConfig.elt;
                            var fromCompose = !!(src && (src.id === "chat-compose" ||
                                (src.closest && src.closest("#chat-compose"))));
                            self.loadOlderSwap = !fromCompose;
                            self.afterAppend(fromCompose);
                        });
                    }
                    if (this.isPrivate) { this.initCrypto(); }
                    var history = document.getElementById("chat-history");
                    if (history) { history.scrollTop = history.scrollHeight; }
                },

                connect: function () {
                    var self = this;
                    this.es = new EventSource("/app/chat/rooms/" + this.roomId + "/events");
                    this.es.addEventListener("hello", function (e) {
                        var d = JSON.parse(e.data);
                        self.me = d.me;
                        self.connId = d.conn_id;
                        self.renderTyping(d.peers);
                    });
                    this.es.addEventListener("presence", function (e) {
                        self.renderTyping(JSON.parse(e.data));
                    });
                    this.es.addEventListener("message", function (e) {
                        self.onMessageEvent(JSON.parse(e.data));
                    });
                    this.es.onopen = function () {
                        if (self.wasConnected) {
                            // Đợi ổn định 5 giây trước khi tải lại — chống vòng reload khi server flapping.
                            if (self.stableTimer) { clearTimeout(self.stableTimer); }
                            self.stableTimer = setTimeout(function () { location.reload(); }, 5000);
                            return;
                        }
                        self.wasConnected = true;
                    };
                },

                renderTyping: function (peers) {
                    var self = this;
                    var typing = (peers || []).filter(function (p) {
                        return p.typing && (!self.me || p.user_id !== self.me.user_id);
                    });
                    if (typing.length === 0) { this.typingLabel = ""; return; }
                    var label = typing.map(function (p) { return p.name; }).join(", ");
                    this.typingLabel = label + " " + (document.documentElement.lang === "en" ? "is typing…" : "đang gõ…");
                },

                onMessageEvent: function (ev) {
                    var self = this;
                    if (this.me && ev.actor_id === this.me.user_id) { return; }
                    var url = "/app/chat/rooms/" + this.roomId + "/messages/" + ev.message_id;
                    if (ev.kind === "deleted") {
                        var row = document.querySelector('[data-message-id="' + ev.message_id + '"]');
                        if (row) { row.remove(); }
                        return;
                    }
                    fetch(url, { credentials: "same-origin" })
                        .then(function (r) { return r.ok ? r.text() : ""; })
                        .then(function (html) {
                            if (!html) { return; }
                            var msgs = document.getElementById("chat-msgs");
                            if (!msgs) { return; }
                            if (ev.kind === "edited") {
                                var old = msgs.querySelector('[data-message-id="' + ev.message_id + '"]');
                                if (old) { old.remove(); }
                            }
                            msgs.insertAdjacentHTML("beforeend", html);
                            self.afterAppend(false);
                        })
                        .catch(function () {});
                    if (document.visibilityState === "visible") { this.markRead(); }
                },

                afterAppend: function (ownMessage) {
                    this.decryptPending();
                    // V2-29: chỉ xoá ô soạn khi CHÍNH MÌNH vừa gửi (echo
                    // thành công) — tin của người khác đến không còn xoá
                    // trắng tin đang gõ dở.
                    if (ownMessage) {
                        var input = document.getElementById("chat-input");
                        if (input) { input.value = ""; }
                    }
                    // "Tải tin nhắn cũ hơn" nối vào đầu danh sách: không cuộn
                    // đáy, giữ nguyên vị trí đọc của người dùng.
                    var loadOlder = this.loadOlderSwap === true;
                    this.loadOlderSwap = false;
                    var history = document.getElementById("chat-history");
                    if (history && !loadOlder) { history.scrollTop = history.scrollHeight; }
                },

                // ---------- đã xem / đang gõ ----------

                markRead: function () {
                    var self = this;
                    if (this.readTimer) { return; }
                    this.readTimer = window.setTimeout(function () {
                        self.readTimer = null;
                        post("/app/chat/rooms/" + self.roomId + "/read", {}).catch(function () {});
                    }, 1500);
                },

                onTyping: function () {
                    var self = this;
                    var now = Date.now();
                    if (now - this.lastTyping < 1500) { return; }
                    this.lastTyping = now;
                    var params = { typing: "1" };
                    if (this.connId !== null) { params.conn = this.connId; }
                    post("/app/chat/rooms/" + this.roomId + "/typing", params).catch(function () {});
                    if (this.typingTimer) { window.clearTimeout(this.typingTimer); }
                    this.typingTimer = window.setTimeout(function () {
                        var stop = { typing: "0" };
                        if (self.connId !== null) { stop.conn = self.connId; }
                        post("/app/chat/rooms/" + self.roomId + "/typing", stop).catch(function () {});
                    }, 3000);
                },

                // ---------- E2EE phòng riêng tư ----------

                initCrypto: function () {
                    var self = this;
                    var note = document.querySelector(".chat-enc-note");
                    var setNote = function (msg) {
                        self.encStatus = msg;
                        if (note) { note.textContent = msg; }
                    };
                    idbGet("device-key").then(function (rec) {
                        if (!rec || !rec.private) {
                            setNote(document.documentElement.lang === "en"
                                ? "Private room: enable E2EE from the Keys page on this device first."
                                : "Phòng riêng tư: hãy bật E2EE từ trang Khóa trên thiết bị này trước.");
                            return;
                        }
                        return self.loadDek(rec);
                    }).catch(function () {
                        setNote(document.documentElement.lang === "en"
                            ? "Private room: cannot unlock on this device."
                            : "Phòng riêng tư: không mở được khoá trên thiết bị này.");
                    });
                },

                // Tìm thiết bị của trình duyệt này (khớp khoá công khai trong
                // IndexedDB với danh sách thiết bị), rồi unwrap DEK không gian.
                loadDek: function (rec) {
                    var self = this;
                    return fetch("/api/v1/e2ee", {
                        headers: { "X-CSRF-Token": csrf() }, credentials: "same-origin"
                    }).then(function (r) { return r.json(); }).then(function (st) {
                        var myJwk = JSON.stringify(JSON.parse(rec.public));
                        var mine = (st.devices || []).filter(function (d) {
                            return d.public_jwk === myJwk && !d.revoked;
                        });
                        if (mine.length === 0) { return null; }
                        return fetch("/api/v1/e2ee/wrapped-deks?space_id=" + self.spaceId, {
                            headers: { "X-CSRF-Token": csrf() }, credentials: "same-origin"
                        }).then(function (r) { return r.json(); }).then(function (wd) {
                            var entry = (wd.wrapped_deks || []).filter(function (w) {
                                return w.device_id === mine[0].id;
                            })[0];
                            if (!entry) {
                                // Space đã có DEK cho thiết bị khác: thiết bị này
                                // phải chờ manager bọc thêm — gieo DEK mới tại
                                // đây sẽ đè khoá cũ và lịch sử tin cũ mất hết.
                                if ((wd.wrapped_deks || []).length > 0) {
                                    return self.wrapFallback();
                                }
                                return self.wrapForEveryone(mine[0], rec);
                            }
                            return crypto.subtle.decrypt(
                                { name: "RSA-OAEP" },
                                rec.private,
                                unb64(entry.ciphertext)
                            ).then(function (raw) {
                                return crypto.subtle.importKey("raw", raw, { name: "AES-GCM" }, false, ["encrypt", "decrypt"]);
                            });
                        });
                    }).then(function (dek) {
                        self.dek = dek;
                        self.decryptPending();
                        if (!dek) { self.wrapFallback(); }
                    });
                },

                // Chưa có DEK cho thiết bị này và không phải manager: chờ
                // manager bọc; hiển thị gợi ý.
                wrapFallback: function () {
                    var note = document.querySelector(".chat-enc-note");
                    var msg = document.documentElement.lang === "en"
                        ? "Private room: the room key has not been wrapped for this device yet."
                        : "Phòng riêng tư: khoá phòng chưa được bọc cho thiết bị này.";
                    this.encStatus = msg;
                    if (note) { note.textContent = msg; }
                },

                // Manager vào phòng riêng chưa có DEK: sinh DEK mới và bọc cho
                // mọi thiết bị đã xác minh của mọi thành viên (khóa công khai).
                wrapForEveryone: function (myDevice, rec) {
                    var self = this;
                    return fetch("/api/v1/chat/rooms/" + this.roomId + "/devices", {
                        headers: { "X-CSRF-Token": csrf() }, credentials: "same-origin"
                    }).then(function (r) { return r.json(); }).then(function (st) {
                        if (!st.devices || st.devices.length === 0) { return null; }
                        return crypto.subtle.generateKey({ name: "AES-GCM", length: 256 }, true, ["encrypt", "decrypt"])
                            .then(function (dek) {
                                var raw = crypto.subtle.exportKey("raw", dek);
                                var jobs = st.devices.map(function (d) {
                                    return raw.then(function (bytes) {
                                        return crypto.subtle.importKey(
                                            "jwk", JSON.parse(d.public_jwk),
                                            { name: "RSA-OAEP", hash: "SHA-256" }, false, ["encrypt"]
                                        ).then(function (pub) {
                                            return crypto.subtle.encrypt({ name: "RSA-OAEP" }, pub, bytes);
                                        }).then(function (ct) {
                                            return post("/api/v1/e2ee/wrapped-deks", {
                                                space_id: self.spaceId,
                                                device_id: d.device_id,
                                                ciphertext: b64(ct),
                                                generation: 1
                                            });
                                        });
                                    });
                                });
                                return Promise.all(jobs).then(function () {
                                    // Thiết bị này unwrap bằng chính khoá riêng của nó.
                                    var own = st.devices.filter(function (d) { return d.device_id === myDevice.id; })[0];
                                    if (!own) { return dek; }
                                    return crypto.subtle.importKey(
                                        "jwk", JSON.parse(own.public_jwk),
                                        { name: "RSA-OAEP", hash: "SHA-256" }, false, ["encrypt"]
                                    ).then(function (pub) {
                                        return crypto.subtle.exportKey("raw", dek).then(function (bytes) {
                                            return crypto.subtle.encrypt({ name: "RSA-OAEP" }, pub, bytes);
                                        });
                                    }).then(function (ct) {
                                        return crypto.subtle.decrypt({ name: "RSA-OAEP" }, rec.private, ct);
                                    }).then(function (raw) {
                                        return crypto.subtle.importKey("raw", raw, { name: "AES-GCM" }, false, ["encrypt", "decrypt"]);
                                    }).catch(function () { return dek; });
                                });
                            });
                    }).catch(function () { return null; });
                },

                encryptBody: function (text) {
                    var iv = crypto.getRandomValues(new Uint8Array(12));
                    var data = new TextEncoder().encode(text);
                    var self = this;
                    return crypto.subtle.encrypt({ name: "AES-GCM", iv: iv }, this.dek, data).then(function (ct) {
                        return { iv: b64(iv), ct: b64(ct) };
                    });
                },

                decryptRow: function (li) {
                    var self = this;
                    if (!this.dek) { return; }
                    var enc = li.getAttribute("data-enc");
                    var iv = li.getAttribute("data-iv");
                    if (!enc || !iv) { return; }
                    crypto.subtle.decrypt(
                        { name: "AES-GCM", iv: unb64(iv) }, this.dek, unb64(enc)
                    ).then(function (pt) {
                        var text = new TextDecoder().decode(pt);
                        var body = li.querySelector(".chat-msg-body");
                        if (body) {
                            body.textContent = text;
                            body.classList.remove("enc-pending");
                            body.classList.remove("muted");
                        }
                    }).catch(function () { /* sai khoá thế hệ — để nguyên placeholder */ });
                },

                decryptPending: function () {
                    var self = this;
                    var msgs = document.getElementById("chat-msgs");
                    if (!msgs) { return; }
                    var rows = msgs.querySelectorAll("li[data-enc]");
                    for (var i = 0; i < rows.length; i++) { this.decryptRow(rows[i]); }
                },

                sendEncrypted: function (ev) {
                    var self = this;
                    ev.preventDefault();
                    if (!this.dek) { return; }
                    var form = ev.target;
                    var input = form.querySelector("#chat-input");
                    var text = (input.value || "").trim();
                    if (!text) { return; }
                    var fileIds = [];
                    var boxes = form.querySelectorAll('input[name="file_ids"]:checked');
                    for (var i = 0; i < boxes.length; i++) { fileIds.push(boxes[i].value); }
                    this.encryptBody(text).then(function (enc) {
                        var params = {
                            body: "",
                            body_enc: enc.ct,
                            iv: enc.iv
                        };
                        var names = mentionNames(text);
                        if (names.length > 0) { params.mention_names = names; }
                        if (fileIds.length > 0) { params.file_ids = fileIds; }
                        return post("/app/chat/rooms/" + self.roomId + "/messages", params);
                    }).then(function (r) {
                        if (!r.ok) { return r.text().then(function (t) { self.flashEncError(t); }); }
                        return r.text().then(function (html) {
                            var msgs = document.getElementById("chat-msgs");
                            if (msgs) {
                                var empty = msgs.querySelector(".chat-empty-note");
                                if (empty) { empty.remove(); }
                                msgs.insertAdjacentHTML("beforeend", html);
                            }
                            self.afterAppend(true);
                        });
                    }).catch(function () {});
                },

                flashEncError: function (msg) {
                    var note = document.querySelector(".chat-enc-note");
                    if (note) { note.textContent = msg; }
                },

                // ---------- sửa / xoá ----------

                startEdit: function (ev) {
                    var btn = ev.target;
                    var li = btn.closest("li[data-message-id]");
                    if (!li || li.querySelector(".chat-edit-box")) { return; }
                    var id = li.getAttribute("data-message-id");
                    var enc = li.getAttribute("data-enc");
                    var body = li.querySelector(".chat-msg-body");
                    var self = this;
                    var plain = body ? body.textContent : "";
                    var isPending = body && body.classList.contains("enc-pending");
                    if (enc && (!this.dek || isPending)) { return; }

                    var box = document.createElement("div");
                    box.className = "chat-edit-box";
                    var ta = document.createElement("textarea");
                    ta.rows = 2;
                    ta.value = isPending ? "" : plain;
                    var save = document.createElement("button");
                    save.type = "button";
                    save.className = "btn-primary";
                    save.textContent = document.documentElement.lang === "en" ? "Save" : "Lưu";
                    var cancel = document.createElement("button");
                    cancel.type = "button";
                    cancel.className = "btn-ghost";
                    cancel.textContent = document.documentElement.lang === "en" ? "Cancel" : "Huỷ";

                    var cleanup = function () { box.remove(); };
                    var submitEdit = function () {
                        var text = ta.value.trim();
                        if (!text) { return; }
                        var finish = function (params) {
                            post("/app/chat/rooms/" + self.roomId + "/messages/" + id + "/edit", params)
                                .then(function (r) { return r.ok ? r.text() : ""; })
                                .then(function (html) {
                                    if (!html) { cleanup(); return; }
                                    var tmp = document.createElement("div");
                                    tmp.innerHTML = html;
                                    var fresh = tmp.firstElementChild;
                                    if (fresh && li.parentNode) { li.parentNode.replaceChild(fresh, li); }
                                    self.decryptPending();
                                })
                                .catch(function () { cleanup(); });
                        };
                        if (self.isPrivate && self.dek) {
                            self.encryptBody(text).then(function (e2) {
                                finish({ body: "", body_enc: e2.ct, iv: e2.iv });
                            });
                        } else {
                            finish({ body: text });
                        }
                    };
                    save.addEventListener("click", submitEdit);
                    cancel.addEventListener("click", cleanup);
                    ta.addEventListener("keydown", function (e) {
                        if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) { submitEdit(); }
                    });
                    box.appendChild(ta);
                    box.appendChild(save);
                    box.appendChild(cancel);
                    li.appendChild(box);
                    ta.focus();
                },

                delMsg: function (ev) {
                    var li = ev.target.closest("li[data-message-id]");
                    if (!li) { return; }
                    var id = li.getAttribute("data-message-id");
                    var self = this;
                    var msg = document.documentElement.lang === "en"
                        ? "Delete this message?" : "Xoá tin nhắn này?";
                    if (!window.confirm(msg)) { return; }
                    post("/app/chat/rooms/" + this.roomId + "/messages/" + id + "/delete", {})
                        .then(function (r) { return r.ok ? r.text() : ""; })
                        .then(function (html) {
                            if (!html) { li.remove(); return; }
                            var tmp = document.createElement("div");
                            tmp.innerHTML = html;
                            var fresh = tmp.firstElementChild;
                            if (fresh && li.parentNode) { li.parentNode.replaceChild(fresh, li); }
                        })
                        .catch(function () {});
                }
            };
        });
    });
})();
