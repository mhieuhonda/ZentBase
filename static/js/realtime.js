// G7 — cộng tác thời gian thực cho trang view, viết lại trên Alpine.js (CSP).
//
// Chạy đồng bộ trong {% block scripts %} của view_page, TRƯỚC alpine.min.js:
// bản CSP tự start() trong microtask ngay sau khi eval và bắn "alpine:init" —
// component phải đăng ký listener trước thời điểm đó. Trang view dùng:
//     <div x-data="zbRealtime('{{ v.view_id }}', isTrash, isGrouped)"> ...
// Bản CSP không cho biểu thức tự do trong HTML — mọi hành vi nằm ở đây.
// JS tắt thì trang vẫn dùng được như cũ — chỉ không tự cập nhật.
(function () {
    "use strict";

    document.addEventListener("alpine:init", function () {
        window.Alpine.data("zbRealtime", function (viewId, isTrash, isGrouped) {
            return {
                viewId: viewId,
                isTrash: !!isTrash,
                isGrouped: !!isGrouped,
                me: null,               // {user_id, username} từ sự kiện hello
                connId: null,
                peers: [],              // presence hiển thị trên thanh
                editingMap: {},         // record_id -> tên người đang sửa
                panelWarn: "",          // cảnh báo xung đột cho panel
                postedEditing: null,
                wasConnected: false,
                es: null,
                reloadTimer: null,
                stableTimer: null,

                // ---------- presence ----------
                uniqUsers: function (list) {
                    var seen = {};
                    var out = [];
                    for (var i = 0; i < list.length; i++) {
                        var p = list[i];
                        if (!seen[p.user_id]) {
                            seen[p.user_id] = { name: p.name, editing: p.editing };
                            out.push(seen[p.user_id]);
                        } else if (p.editing) {
                            seen[p.user_id].editing = p.editing;
                        }
                    }
                    return out;
                },

                presenceLabel: function () {
                    // Chỉ đếm người KHÁC đang xem — trước đây tính cả chính mình
                    // nên nhãn luôn hiện dù chỉ một mình mở view.
                    var others = [];
                    for (var i = 0; i < this.peers.length; i++) {
                        if (!this.me || this.peers[i].user_id !== this.me.user_id) {
                            others.push(this.peers[i]);
                        }
                    }
                    var users = this.uniqUsers(others);
                    if (users.length < 1) return "";
                    var names = users.map(function (u) { return u.name; });
                    var label = names.slice(0, 3).join(", ");
                    if (names.length > 3) label += " + " + (names.length - 3);
                    return (document.documentElement.getAttribute("data-i18n-viewing") || "Đang xem: ") + label;
                },

                editingTitle: function (id) {
                    var who = this.editingMap[id];
                    return who ? who : "";
                },

                // Khóa mềm: gắn dấu ai khác đang sửa bản ghi nào. Thuộc tính
                // being-edited trên từng dòng cập nhật qua effect Alpine —
                // xem partial_grid.html dùng :class để tô dòng đang bị sửa.
                applyEditing: function (list) {
                    var map = {};
                    for (var i = 0; i < list.length; i++) {
                        var p = list[i];
                        if (p.editing && (!this.me || p.user_id !== this.me.user_id)) {
                            map[p.editing] = p.name;
                        }
                    }
                    this.editingMap = map;
                    this.syncPanelWarn();
                },

                syncPanelWarn: function () {
                    var panel = document.querySelector("#panel-host [data-panel-record]");
                    if (!panel) { this.panelWarn = ""; return; }
                    var who = this.editingMap[panel.getAttribute("data-panel-record")];
                    var tpl = document.documentElement.getAttribute("data-i18n-editing")
                        || "đang sửa bản ghi này — lưu lại có thể ghi đè lên thay đổi của họ.";
                    this.panelWarn = who ? "⚠ " + who + " " + tpl : "";
                },

                renderPresence: function (list) {
                    this.peers = list;
                    this.applyEditing(list);
                },

                // ---------- khóa mềm: báo mình đang sửa gì ----------
                currentEditingRecord: function () {
                    var panel = document.querySelector("#panel-host [data-panel-record]");
                    if (panel && panel.getAttribute("data-panel-record")) {
                        return panel.getAttribute("data-panel-record");
                    }
                    var form = document.querySelector("form.cell-form");
                    if (form) {
                        var m = (form.getAttribute("hx-post") || form.action || "")
                            .match(/records\/([0-9a-fA-F-]{36})\/cell/);
                        if (m) return m[1];
                    }
                    return null;
                },

                syncEditing: function () {
                    var record = this.currentEditingRecord();
                    if (record === this.postedEditing) return;
                    this.postedEditing = record;
                    var self = this;
                    var body = new URLSearchParams();
                    body.set("record", record || "");
                    if (this.connId !== null) body.set("conn", this.connId);
                    fetch("/app/views/" + this.viewId + "/presence", {
                        method: "POST",
                        body: body.toString(),
                        credentials: "same-origin",
                        headers: { "Content-Type": "application/x-www-form-urlencoded" }
                    }).catch(function () {});
                },

                // ---------- dòng grid ----------
                rowEl: function (id) {
                    return document.querySelector('tr[data-record-id="' + id + '"]');
                },

                removeRow: function (id) {
                    var el = this.rowEl(id);
                    if (el) el.remove();
                },

                isEditedLocally: function (id) {
                    var row = this.rowEl(id);
                    // Đang có form sửa ô trong dòng này — không đổi DOM dưới tay người dùng.
                    return !row || !!row.querySelector("form.cell-form");
                },

                refreshRow: function (id) {
                    if (this.isEditedLocally(id)) return;
                    var self = this;
                    var url = "/app/views/" + this.viewId + "/rows/one?record_id=" + encodeURIComponent(id);
                    if (this.isTrash) url += "&trash=1";
                    fetch(url, { credentials: "same-origin" })
                        .then(function (res) {
                            if (!res.ok) throw new Error("http " + res.status);
                            return res.text();
                        })
                        .then(function (html) {
                            var tpl = document.createElement("template");
                            tpl.innerHTML = html.trim();
                            var tr = tpl.content.firstElementChild;
                            if (!tr || tr.tagName !== "TR") return; // 204: không khớp view
                            var old = self.rowEl(id);
                            var gridBody = document.getElementById("grid-body");
                            if (old) {
                                old.replaceWith(tr);
                            } else if (gridBody) {
                                gridBody.insertBefore(tr, gridBody.firstChild);
                            }
                        })
                        .catch(function () { /* tải lại lần sau */ });
                },

                scheduleReload: function () {
                    var self = this;
                    if (this.reloadTimer) return;
                    this.reloadTimer = setTimeout(function () {
                        self.reloadTimer = null;
                        location.reload();
                    }, 600);
                },

                onRecordEvent: function (ev) {
                    var gridBody = document.getElementById("grid-body");
                    var canRowSwap = !!gridBody && !this.isGrouped;
                    if (this.me && ev.actor_id && ev.actor_id === this.me.user_id) return;
                    if (!canRowSwap || ev.kind === "reload") {
                        this.scheduleReload();
                        return;
                    }
                    if (ev.kind === "updated") {
                        this.refreshRow(ev.record_id);
                    } else if (ev.kind === "created") {
                        if (!this.isTrash) this.refreshRow(ev.record_id);
                    } else if (ev.kind === "trashed") {
                        if (this.isTrash) this.refreshRow(ev.record_id); else this.removeRow(ev.record_id);
                    } else if (ev.kind === "restored") {
                        if (this.isTrash) this.removeRow(ev.record_id); else this.refreshRow(ev.record_id);
                    } else if (ev.kind === "purged") {
                        this.removeRow(ev.record_id);
                    }
                },

                // ---------- khởi tạo + kết nối SSE ----------
                init: function () {
                    var self = this;
                    this.es = new EventSource("/app/views/" + this.viewId + "/events");
                    this.es.addEventListener("hello", function (e) {
                        var d = JSON.parse(e.data);
                        self.me = d.me;
                        self.connId = d.conn_id;
                        self.renderPresence(d.peers);
                        self.syncEditing();
                    });
                    this.es.addEventListener("presence", function (e) {
                        self.renderPresence(JSON.parse(e.data));
                    });
                    this.es.addEventListener("record", function (e) {
                        self.onRecordEvent(JSON.parse(e.data));
                    });
                    this.es.addEventListener("structure", function () {
                        // Thêm / xoá / đổi tên cột: render lại cả view cho đúng cấu trúc.
                        self.scheduleReload();
                    });
                    this.es.onopen = function () {
                        if (self.wasConnected) {
                            // Đứt rồi nối lại khi server đang flapping sẽ tạo vòng
                            // reload vô hạn — đợi kết nối ổn định 5 giây mới tải lại.
                            if (self.stableTimer) { clearTimeout(self.stableTimer); }
                            self.stableTimer = setTimeout(function () { location.reload(); }, 5000);
                            return;
                        }
                        self.wasConnected = true;
                    };
                    // EventSource tự thử lại; khi thành công, onopen tải lại trang cho khớp.

                    // Panel / ô sửa đổi qua HTMX — báo lại trạng thái đang sửa.
                    document.body.addEventListener("htmx:after:settle", function () {
                        self.syncEditing();
                        self.syncPanelWarn();
                    });
                    window.addEventListener("pagehide", function () {
                        if (self.postedEditing) {
                            var body = new URLSearchParams();
                            body.set("record", "");
                            if (self.connId !== null) body.set("conn", self.connId);
                            navigator.sendBeacon(
                                "/app/views/" + self.viewId + "/presence",
                                new Blob([body.toString()], { type: "application/x-www-form-urlencoded" })
                            );
                        }
                    });
                }
            };
        });
    });
})();
