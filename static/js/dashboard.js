// G16 — dashboard: realtime SSE mỗi bảng, kéo thả lưu bố cục, E2EE client.
// CSP build: component đăng ký qua alpine:init như app.js / chat.js — Alpine
// bản CSP chỉ resolve identifier trong scope Alpine.data, nên hàm gắn thẳng
// vào window (bản cũ) bị ném "Undefined variable" và toàn trang dashboard
// chết êm. Kéo thả nối qua @dragstart/@dragover.prevent/@drop.prevent trên
// #zb-grid trong dashboard_detail.html.
(function () {
    "use strict";

    function csrfToken() {
        var el = document.querySelector("input[name='zb_csrf']");
        return el ? el.value : "";
    }

    document.addEventListener("alpine:init", function () {
        window.Alpine.data("zbDashboard", function (dashId) {
            return {
                dashId: dashId,
                es: [],
                debounce: null,
                dragEl: null,

                init: function () {
                    this.connect();
                    this.unlockPending();
                },

                // ---- realtime: một SSE mỗi bảng có widget ----
                connect: function () {
                    var self = this;
                    var host = document.querySelector(".zb-dash[data-dashboard]");
                    var tables = [];
                    try { tables = JSON.parse((host && host.getAttribute("data-tables")) || "[]"); } catch (e) { tables = []; }
                    tables.forEach(function (tid) {
                        try {
                            var es = new EventSource("/app/dashboards/" + self.dashId + "/events/" + tid);
                            es.addEventListener("record", function () {
                                if (self.debounce) { clearTimeout(self.debounce); }
                                self.debounce = setTimeout(function () { self.onRecord(); }, 250);
                            });
                            self.es.push(es);
                        } catch (e) { /* SSE không mở được: trang vẫn xem tĩnh */ }
                    });
                },

                refreshWidget: function (el) {
                    var self = this;
                    var wid = el.getAttribute("data-widget");
                    if (!wid) { return; }
                    fetch("/app/dashboards/" + self.dashId + "/widgets/" + wid + "/frag", {
                        headers: { "Accept": "text/html" }
                    }).then(function (r) { return r.text(); }).then(function (html) {
                        var doc = new DOMParser().parseFromString(html, "text/html");
                        var fresh = doc.querySelector("[data-widget='" + wid + "']");
                        if (fresh && el.parentNode) {
                            el.parentNode.replaceChild(fresh, el);
                            self.unlockPending();
                        }
                    }).catch(function () { /* lỗi mạng: lần realtime sau thử lại */ });
                },

                onRecord: function () {
                    var self = this;
                    document.querySelectorAll("[data-widget]").forEach(function (el, i) {
                        setTimeout(function () { self.refreshWidget(el); }, i * 80);
                    });
                },

                // ---- kéo thả: sắp lại rồi POST bố cục ----
                onDragStart: function (e) {
                    this.dragEl = e.target.closest("[data-widget]");
                    if (this.dragEl) { e.dataTransfer.effectAllowed = "move"; }
                },
                onDragOver: function (e) {
                    e.preventDefault();
                    e.dataTransfer.dropEffect = "move";
                },
                onDrop: function (e) {
                    e.preventDefault();
                    var dragEl = this.dragEl;
                    var target = e.target.closest("[data-widget]");
                    this.dragEl = null;
                    if (!dragEl || !target || dragEl === target) { return; }
                    var grid = document.getElementById("zb-grid");
                    var items = Array.prototype.slice.call(grid.children);
                    var from = items.indexOf(dragEl);
                    var to = items.indexOf(target);
                    if (from < 0 || to < 0) { return; }
                    grid.removeChild(dragEl);
                    grid.insertBefore(dragEl, to > from ? target.nextSibling : target);
                    this.saveLayout();
                },

                saveLayout: function () {
                    var grid = document.getElementById("zb-grid");
                    if (!grid) { return; }
                    var layout = Array.prototype.map.call(grid.children, function (el, i) {
                        return { id: el.getAttribute("data-widget"), x: i % 2, y: Math.floor(i / 2), w: 2, h: 1 };
                    });
                    fetch("/app/dashboards/" + this.dashId + "/layout", {
                        method: "post",
                        headers: {
                            "Content-Type": "application/x-www-form-urlencoded",
                            "X-CSRF-Token": csrfToken()
                        },
                        body: "layout=" + encodeURIComponent(JSON.stringify(layout)),
                        credentials: "same-origin"
                    }).catch(function () { /* lưu bố cục thất bại: không chặn việc xem */ });
                },

                // ---- E2EE: client mở khoá rồi tự tổng hợp ----
                unlockPending: function () {
                    var self = this;
                    document.querySelectorAll("[data-e2ee-widget]").forEach(function (el) {
                        if (el.getAttribute("data-done") !== "1") {
                            el.setAttribute("data-done", "1");
                            self.computeE2ee(el);
                        }
                    });
                },

                loadDek: function (baseId) {
                    var self = this;
                    if (self.dekCache[baseId]) { return self.dekCache[baseId]; }
                    var p = new Promise(function (resolve, reject) {
                        var req = indexedDB.open("zentbase-e2ee");
                        req.onsuccess = function () {
                            var db = req.result;
                            var tx = db.transaction("keys", "readonly");
                            var get = tx.objectStore("keys").get("device-key");
                            get.onsuccess = function () {
                                var rec = get.result;
                                if (!rec || !rec.private) { reject(new Error(self.vi() ? "chưa bật E2EE trên thiết bị" : "E2EE is not enabled on this device")); return; }
                                fetch("/api/v1/e2ee").then(function (r) { return r.json(); }).then(function (st) {
                                    var mine = st.devices.filter(function (d) {
                                        return !d.revoked && d.public_jwk === JSON.stringify(JSON.parse(rec.public));
                                    });
                                    if (!mine.length) { reject(new Error(self.vi() ? "thiết bị chưa xác minh" : "device not verified")); return; }
                                    fetch("/api/v1/e2ee/wrapped-deks?space_id=" + baseId)
                                        .then(function (r) { return r.json(); })
                                        .then(function (w) {
                                            var entry = w.wrapped_deks.filter(function (x) { return x.device_id === mine[0].id; })[0];
                                            if (!entry) { reject(new Error(self.vi() ? "chưa có khoá cho thiết bị này" : "no key wrapped for this device")); return; }
                                            crypto.subtle.decrypt({ name: "RSA-OAEP" }, rec.private, self.unb64(entry.ciphertext))
                                                .then(function (raw) {
                                                    return crypto.subtle.importKey("raw", raw, { name: "AES-GCM" }, false, ["encrypt", "decrypt"]);
                                                })
                                                .then(function (dek) { self.dekCache[baseId] = dek; resolve(dek); });
                                        });
                                });
                            };
                        };
                        req.onerror = function () { reject(new Error(self.vi() ? "Không mở được kho thiết bị" : "Cannot open the device key store")); };
                    });
                    self.dekCache[baseId] = p;
                    return p;
                },

                computeE2ee: function (el) {
                    var self = this;
                    var wid = el.getAttribute("data-e2ee-widget");
                    var baseId = el.getAttribute("data-space");
                    fetch("/app/dashboards/" + self.dashId + "/widgets/" + wid)
                        .then(function (r) { return r.json(); })
                        .then(function (d) {
                            if (!d.e2ee) { return; }
                            return self.loadDek(baseId).then(function () { return d; });
                        })
                        .then(function (d) {
                            if (!d) { return; }
                            var func = d.func || "count";
                            var vals = d.records.map(function (r) {
                                var v = r.f;
                                return v === null || v === undefined ? null : Number(v);
                            }).filter(function (v) { return v !== null && !isNaN(v); });
                            var html;
                            if (d.kind === "stat") {
                                var v = func === "count" ? d.records.length
                                    : func === "sum" ? vals.reduce(function (a, b) { return a + b; }, 0)
                                    : func === "avg" ? (vals.length ? vals.reduce(function (a, b) { return a + b; }, 0) / vals.length : 0)
                                    : func === "min" ? (vals.length ? Math.min.apply(null, vals) : 0)
                                    : (vals.length ? Math.max.apply(null, vals) : 0);
                                html = '<p class="zb-stat-num">' + v.toLocaleString(self.vi() ? "vi-VN" : "en-US") + "</p>";
                            } else {
                                var groups = {};
                                d.records.forEach(function (r) {
                                    var key = d.kind === "time" ? String(r.d || "").slice(0, 10)
                                        : String(r.g === null || r.g === undefined ? "(Trống)" : r.g);
                                    groups[key] = (groups[key] || 0) + 1;
                                });
                                var keys = Object.keys(groups).sort();
                                html = '<div class="zb-e2ee-rows">';
                                if (!keys.length) { html += '<div class="muted">' + (self.vi() ? "Không có dữ liệu." : "No data.") + "</div>"; }
                                // Nhãn nhóm là dữ liệu người dùng nhập nên phải escape trước khi
                                // đưa vào innerHTML; số đếm là số nên ép kiểu qua Number.
                                keys.forEach(function (k) {
                                    html += '<div class="zb-e2ee-row"><span>' + self.esc(k) + '</span><b>' + Number(groups[k]) + "</b></div>";
                                });
                                html += "</div>";
                            }
                            if (d.truncated) {
                                html += '<p class="muted zb-e2ee-truncated">' + (self.vi()
                                    ? "Bảng lớn hơn mức widget đọc được: số liệu trên chỉ tính trên "
                                    : "The table is larger than the widget reads: the figures cover only the first ")
                                    + d.records.length.toLocaleString(self.vi() ? "vi-VN" : "en-US") + (self.vi() ? " bản ghi đầu tiên." : " records.") + "</p>";
                            }
                            el.innerHTML = html;
                            el.classList.remove("muted");
                        })
                        .catch(function (e) {
                            el.textContent = self.vi()
                                ? "Không mở được khoá trên thiết bị này: " + (e.message || e)
                                : "Cannot unlock on this device: " + (e.message || e);
                        });
                },

                // ---- trợ giúp chung ----
                vi: function () { return document.documentElement.lang !== "en"; },
                unb64: function (s) {
                    var b = atob(s), out = new Uint8Array(b.length);
                    for (var i = 0; i < b.length; i++) { out[i] = b.charCodeAt(i); }
                    return out;
                },
                esc: function (s) {
                    return String(s).replace(/[&<>"']/g, function (c) {
                        return { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c];
                    });
                },

                dekCache: {}
            };
        });
    });
})();
