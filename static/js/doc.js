// ZentBase — G15 client soạn thảo Markdown cộng tác (Alpine.js CSP, HTMX 4).
//
// Chạy đồng bộ trong <head> TRƯỚC alpine.min.js (giống chat.js): component
// đăng ký qua alpine:init, không có biểu thức tự do trong HTML (CSP).
//
// Kiến trúc client:
//   - Mirror RGA của src/crdt.rs (cùng luật: con cùng cha sắp theo id giảm
//     dần, mộ không rời cây, counter nhảy theo độ dài run). Mọi thay đổi
//     gõ vào ô textarea được diff thành op nhỏ (chèn run / xoá run), áp
//     ngay vào cây cục bộ (gõ optimism) rồi xếp hàng gửi server.
//   - Server là relay duy nhất: op lên server theo thứ tự gửi (một POST
//     đang bay mỗi lúc, mã hoá nối tiếp theo chuỗi promise), server phát
//     lại cho cả phòng qua SSE của hub G7. Op của chính mình quay về qua
//     echo — cây bỏ qua id đã biết (Dup).
//   - Mất kết nối: EventSource tự gắn lại; khi mở lại, client đọc phần op
//     bỏ lỡ theo mốc id rồi xả hàng chờ. Không bao giờ nạp lại trang hay
//     mất chữ đang gõ.
//   - Tệp E2EE (G13): mọi op và lần lưu đều là ciphertext AES-GCM của DEK
//     không gian (unwrap như chat.js). Quy ước blob tệp: 12 byte IV + AES-
//     GCM ciphertext — server chỉ thấy mớ bytes mù.
//   - Con trỏ người khác: neo theo id phần tử CRDT, vẽ trên lớp phủ bằng
//     div mirror (chữ trong suốt) để vùng chọn hiện dưới chữ textarea mà
//     không phá IME. Bàn phím Việt gõ ghép vẫn nhìn thấy chữ đang compose
//     vì chữ thật nằm trong textarea.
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

    function postJSON(url, body, keepalive) {
        return fetch(url, {
            method: "POST",
            credentials: "same-origin",
            headers: { "Content-Type": "application/json", "X-CSRF-Token": csrf() },
            body: JSON.stringify(body),
            keepalive: !!keepalive
        });
    }

    function vi() { return document.documentElement.lang !== "en"; }

    // ---------- mirror RGA (đối chiếu src/crdt.rs) ----------

    function parseId(s) {
        var at = s.indexOf(":");
        if (at < 0) { return null; }
        var site = parseInt(s.slice(0, at), 16);
        var counter = parseInt(s.slice(at + 1), 10);
        if (!isFinite(site) || !isFinite(counter)) { return null; }
        return { site: site, counter: counter };
    }

    // Thứ tự giảm dần theo (counter, site) — children luôn sắp theo luật này.
    function idDesc(a, b) {
        var x = parseId(a), y = parseId(b);
        if (x.counter !== y.counter) { return y.counter - x.counter; }
        return y.site - x.site;
    }

    function Rga() {
        this.els = new Map();   // idString -> {ch, dead, parent, children: [id]}
        this.root = [];         // con của gốc, cũng sắp giảm dần
    }

    Rga.prototype.linkChild = function (parent, child) {
        var holder = parent === "0:0" ? { children: this.root } : this.els.get(parent);
        var kids = holder.children;
        var lo = 0, hi = kids.length;
        while (lo < hi) {
            var mid = (lo + hi) >> 1;
            if (idDesc(kids[mid], child) >= 0) { lo = mid + 1; } else { hi = mid; }
        }
        kids.splice(lo, 0, child);
    };

    // Trả true nếu cây đổi; false = trùng; ném "pending" nếu cha chưa thấy.
    Rga.prototype.applyIns = function (parent, id, run) {
        var chars = Array.from(run);
        if (!chars.length || this.els.has(id)) { return false; }
        if (parent !== "0:0" && !this.els.has(parent)) { throw "pending"; }
        var p = parseId(id);
        var prev = id;
        for (var i = 0; i < chars.length; i++) {
            var cur = p.site.toString(16) + ":" + (p.counter + i);
            var parentId = i === 0 ? parent : prev;
            this.linkChild(parentId, cur);
            this.els.set(cur, { ch: chars[i], dead: false, parent: parentId, children: [] });
            prev = cur;
        }
        return true;
    };

    Rga.prototype.applyDel = function (id, n) {
        var p = parseId(id);
        for (var i = 0; i < n; i++) {
            var el = this.els.get(p.site.toString(16) + ":" + (p.counter + i));
            if (!el) { throw "pending"; }
            el.dead = true;
        }
        return true;
    };

    Rga.prototype.walk = function (cb) {
        var stack = [{ kids: this.root, idx: 0 }];
        while (stack.length) {
            var frame = stack[stack.length - 1];
            if (frame.idx >= frame.kids.length) { stack.pop(); continue; }
            var id = frame.kids[frame.idx++];
            var el = this.els.get(id);
            if (el) {
                cb(id, el);
                stack.push({ kids: el.children, idx: 0 });
            }
        }
    };

    // Mảng tra cứu hai chiều theo vị trí live (vị trí = code point).
    Rga.prototype.index = function () {
        var posToId = [], idToPos = new Map(), text = "";
        this.walk(function (id, e) {
            if (!e.dead) {
                idToPos.set(id, posToId.length);
                posToId.push(id);
                text += e.ch;
            }
        });
        return { posToId: posToId, idToPos: idToPos, text: text };
    };

    Rga.prototype.snapshotRows = function () {
        var rows = [];
        this.walk(function (id, e) {
            rows.push([id, e.ch, e.dead ? 1 : 0, e.parent]);
        });
        return rows;
    };

    Rga.prototype.loadSnapshot = function (rows) {
        var rga = new Rga();
        for (var i = 0; i < rows.length; i++) {
            var r = rows[i];
            if (r.length !== 4 || rga.els.has(r[0])) { throw "snap hỏng"; }
            if (r[3] !== "0:0" && !rga.els.has(r[3])) { throw "snap hỏng"; }
            rga.linkChild(r[3], r[0]);
            rga.els.set(r[0], { ch: r[1], dead: r[2] === 1, parent: r[3], children: [] });
        }
        return rga;
    };

    // ---------- diff một vùng (input event luôn là một thay đổi liên tục) ----------

    // Kéo hai ranh giới ra khỏi cặp surrogate để không cắt đôi code point.
    function diffHull(oldText, newText) {
        var p = 0;
        var maxP = Math.min(oldText.length, newText.length);
        while (p < maxP && oldText.charCodeAt(p) === newText.charCodeAt(p)) { p++; }
        if (p > 0 && p < maxP) {
            var c = newText.charCodeAt(p);
            if (c >= 0xDC00 && c <= 0xDFFF) { p++; }
        }
        var s = 0;
        var maxS = Math.min(oldText.length, newText.length) - p;
        while (s < maxS && oldText.charCodeAt(oldText.length - 1 - s) === newText.charCodeAt(newText.length - 1 - s)) { s++; }
        if (s > 0 && s < maxS) {
            var c2 = newText.charCodeAt(newText.length - s);
            if (c2 >= 0xDC00 && c2 <= 0xDFFF) { s++; }
        }
        return {
            pos: p,
            delLen: oldText.length - p - s,
            insLen: newText.length - p - s,
            inserted: newText.slice(p, newText.length - s)
        };
    }

    // Vị trí code point của một offset code-unit (cặp surrogate tính 1).
    function cpOffset(s, unit) {
        var n = 0;
        for (var i = 0; i < unit && i < s.length; i++) {
            var c = s.charCodeAt(i);
            if (c >= 0xD800 && c <= 0xDBFF) { i++; }
            n++;
        }
        return n;
    }

    // Ngược lại: code-unit offset của vị trí code point.
    function unitOffset(s, cp) {
        var n = 0, u = 0;
        while (u < s.length && n < cp) {
            var c = s.charCodeAt(u);
            u += (c >= 0xD800 && c <= 0xDBFF) ? 2 : 1;
            n++;
        }
        return u;
    }

    // ---------- Markdown renderer client (mirror src/markdown.rs) ----------
    // Chỉ dùng cho tệp E2EE khi đang gõ — tệp thường render ở server. Tập
    // quy tắc và escape giống hệt bản Rust: không HTML gốc, link chỉ
    // http(s) hoặc đường dẫn nội bộ.

    function mdEscape(s) {
        return s.replace(/&/g, "&amp;").replace(/</g, "&lt;")
            .replace(/>/g, "&gt;").replace(/"/g, "&quot;");
    }

    function mdSafeUrl(u) {
        u = u.trim();
        if (!u || u.length > 2048) { return null; }
        if (u.charAt(0) === "#") { return u; }
        var colon = u.indexOf(":");
        if (colon > 0) {
            var scheme = u.slice(0, colon).toLowerCase();
            return (scheme === "http" || scheme === "https") ? u : null;
        }
        return (u.charAt(0) === "/" && u.charAt(1) !== "/") ? u : null;
    }

    function mdInline(s) {
        var out = "", i = 0;
        while (i < s.length) {
            var c = s.charAt(i);
            if (c === "`") {
                var end = s.indexOf("`", i + 1);
                if (end > i) {
                    out += "<code>" + mdEscape(s.slice(i + 1, end)) + "</code>";
                    i = end + 1;
                    continue;
                }
            }
            if (c === "[" || (c === "!" && s.charAt(i + 1) === "[")) {
                var bang = c === "!" ? 1 : 0;
                var close = s.indexOf("]", i + 1 + bang);
                if (close > 0 && s.charAt(close + 1) === "(") {
                    var endParen = s.indexOf(")", close + 2);
                    if (endParen > 0) {
                        var text = s.slice(i + 1 + bang, close);
                        var safe = mdSafeUrl(s.slice(close + 2, endParen));
                        if (safe !== null) {
                            if (bang) {
                                out += '<img src="' + mdEscape(safe) + '" alt="' + mdEscape(text) + '" loading="lazy">';
                            } else {
                                out += '<a href="' + mdEscape(safe) + '" rel="noopener noreferrer">' + mdInline(text) + "</a>";
                            }
                            i = endParen + 1;
                            continue;
                        }
                    }
                }
            }
            if (c === "*" || c === "~") {
                var endD = s.indexOf(c + c, i + 2);
                if (s.substr(i, 2) === c + c && endD > 0) {
                    var tag = c === "*" ? "strong" : "del";
                    out += "<" + tag + ">" + mdInline(s.slice(i + 2, endD)) + "</" + tag + ">";
                    i = endD + 2;
                    continue;
                }
                if (c === "*") {
                    var endS = s.indexOf("*", i + 1);
                    if (endS > 0) {
                        var inner = s.slice(i + 1, endS);
                        if (inner.trim()) {
                            out += "<em>" + mdInline(inner) + "</em>";
                            i = endS + 1;
                            continue;
                        }
                    }
                }
            }
            out += mdEscape(c);
            i++;
        }
        return out;
    }

    function mdIsHr(t) { return /^(---+|\*\*\*+|___+)$/.test(t); }

    function mdHeading(t) {
        var m = /^(#{1,6}) (.*)$/.exec(t);
        return m ? { level: m[1].length, text: m[2].trim() } : null;
    }

    function mdListItem(t) {
        var m = /^([-*+] |\d{1,9}[.)] )(.*)$/.exec(t);
        return m ? { ordered: /\d/.test(m[1].charAt(0)), text: m[2].trim() } : null;
    }

    function mdTableSep(t) {
        var inner = t.replace(/^\|/, "").replace(/\|$/, "");
        if (!inner.trim()) { return false; }
        return inner.split("|").every(function (c) {
            return /^[\s:-]*$/.test(c) && c.indexOf("-") >= 0;
        });
    }

    function mdRender(src) {
        var lines = src.split(/\r?\n/);
        var out = [], i = 0;
        while (i < lines.length) {
            var t = lines[i].trim();
            if (!t) { i++; continue; }
            if (/^(```|~~~)/.test(t)) {
                var fence = t.charAt(0);
                i++;
                var code = [];
                while (i < lines.length && lines[i].trim().charAt(0) !== fence) { code.push(lines[i]); i++; }
                i++;
                out.push("<pre><code>" + mdEscape(code.join("\n")) + "</code></pre>");
                continue;
            }
            var h = mdHeading(t);
            if (h) {
                out.push("<h" + h.level + ">" + mdInline(h.text) + "</h" + h.level + ">");
                i++;
                continue;
            }
            if (mdIsHr(t)) { out.push("<hr>"); i++; continue; }
            if (t.charAt(0) === ">") {
                var inner = [];
                while (i < lines.length && lines[i].trim().charAt(0) === ">") {
                    inner.push(lines[i].trim().replace(/^>\s?/, ""));
                    i++;
                }
                out.push("<blockquote>" + mdRender(inner.join("\n")) + "</blockquote>");
                continue;
            }
            if (t.indexOf("|") >= 0 && i + 1 < lines.length && mdTableSep(lines[i + 1].trim())) {
                var head = t.replace(/^\|/, "").replace(/\|$/, "").split("|").map(function (c) { return c.trim(); });
                i += 2;
                var rows = [];
                while (i < lines.length && lines[i].trim() && lines[i].trim().indexOf("|") >= 0) {
                    rows.push(lines[i].trim().replace(/^\|/, "").replace(/\|$/, "").split("|").map(function (c) { return c.trim(); }));
                    i++;
                }
                var tbl = '<div class="md-table"><table><thead><tr>';
                head.forEach(function (c) { tbl += "<th>" + mdInline(c) + "</th>"; });
                tbl += "</tr></thead><tbody>";
                rows.forEach(function (r) {
                    tbl += "<tr>";
                    r.forEach(function (c) { tbl += "<td>" + mdInline(c) + "</td>"; });
                    tbl += "</tr>";
                });
                out.push(tbl + "</tbody></table></div>");
                continue;
            }
            if (mdListItem(t)) {
                var items = [];
                while (i < lines.length) {
                    var raw = lines[i], tt = raw.trim();
                    if (!tt) { break; }
                    var li = mdListItem(tt);
                    if (!li) { break; }
                    items.push({ indent: raw.length - raw.replace(/^\s+/, "").length, ordered: li.ordered, text: li.text });
                    i++;
                }
                var html = "", open = [], liOpen = false;
                items.forEach(function (it) {
                    while (open.length && open[open.length - 1][0] > it.indent) {
                        html += "</li></" + open.pop()[1] + ">";
                        liOpen = true;
                    }
                    if (open.length && open[open.length - 1][0] === it.indent) {
                        if (liOpen) { html += "</li>"; }
                        html += "<li>" + mdInline(it.text);
                        liOpen = true;
                    } else {
                        var tag = it.ordered ? "ol" : "ul";
                        html += "<" + tag + "><li>" + mdInline(it.text);
                        liOpen = true;
                        open.push([it.indent, tag]);
                    }
                });
                while (open.length) { html += "</li></" + open.pop()[1] + ">"; }
                out.push(html);
                continue;
            }
            var para = [t];
            i++;
            while (i < lines.length) {
                var nt = lines[i].trim();
                if (!nt || /^(```|~~~)/.test(nt) || mdHeading(nt) || mdIsHr(nt) ||
                    nt.charAt(0) === ">" || mdListItem(nt) ||
                    (nt.indexOf("|") >= 0 && i + 1 < lines.length && mdTableSep(lines[i + 1].trim()))) { break; }
                para.push(nt);
                i++;
            }
            out.push("<p>" + mdInline(para.join("\n")) + "</p>");
        }
        return out.join("\n");
    }

    // ---------- component Alpine ----------

    document.addEventListener("alpine:init", function () {
        window.Alpine.data("zbDoc", function (fileId, isE2ee, spaceId, canEdit) {
            // Trạng thái nặng giữ trong closure — Alpine chỉ cần vài field
            // reactive cho thanh presence và nhãn trạng thái.
            var rga = new Rga();
            var text = "";            // bản mirror chữ hiện tại của cây
            var savedText = null;     // chữ của lần lưu cuối (null = chưa lưu lần nào)
            var posToId = [], idToPos = new Map();
            var site = null, counter = 0;
            var queue = [];            // payload op (JSON hoặc ciphertext) chờ gửi
            var encChain = Promise.resolve(); // giữ thứ tự khi mã hoá nối tiếp
            var sending = false;
            var lastSeen = -1;
            var connId = null;
            var me = null;
            var dek = null;
            var es = null;
            var wasConnected = false;
            var pendingOps = [];       // op cha chưa tới — đệm chờ
            var composing = false;
            var remoteHeld = null;      // mẻ remote tới trong lúc IME đang ghép
            var flushTimer = null, saveTimer = null, previewTimer = null, cursorTimer = null;
            var self = null;
            var ta = null, mirrorEl = null, caretsEl = null, previewEl = null;

            function rebuild() {
                var idx = rga.index();
                posToId = idx.posToId;
                idToPos = idx.idToPos;
                text = idx.text;
            }

            // ---------- mã hoá / giải op (E2EE) ----------

            function encodePayload(obj) {
                var json = JSON.stringify(obj);
                if (!isE2ee) { return Promise.resolve(json); }
                var iv = crypto.getRandomValues(new Uint8Array(12));
                var data = new TextEncoder().encode(json);
                return crypto.subtle.encrypt({ name: "AES-GCM", iv: iv }, dek, data).then(function (ct) {
                    return JSON.stringify({ enc: b64(ct), iv: b64(iv) });
                });
            }

            function decodePayload(p) {
                if (!isE2ee) {
                    try { return Promise.resolve(JSON.parse(p)); }
                    catch (e) { return Promise.resolve(null); }
                }
                if (!dek) { return Promise.resolve(null); }
                var wrap;
                try { wrap = JSON.parse(p); } catch (e) { return Promise.resolve(null); }
                if (!wrap || !wrap.enc || !wrap.iv) { return Promise.resolve(null); }
                return crypto.subtle.decrypt(
                    { name: "AES-GCM", iv: unb64(wrap.iv) }, dek, unb64(wrap.enc)
                ).then(function (pt) {
                    try { return JSON.parse(new TextDecoder().decode(pt)); }
                    catch (e) { return null; }
                }).catch(function () { return null; });
            }

            // API lưu nhận {enc, iv} riêng; server ghép thành blob
            // IV(12 byte) + ciphertext khi ghi kho.
            function encryptText(t) {
                var iv = crypto.getRandomValues(new Uint8Array(12));
                var data = new TextEncoder().encode(t);
                return crypto.subtle.encrypt({ name: "AES-GCM", iv: iv }, dek, data).then(function (ct) {
                    return { enc: b64(ct), iv: b64(iv) };
                });
            }

            function decryptText(buf) {
                var bytes = new Uint8Array(buf);
                if (bytes.length <= 12) { throw new Error("blob quá ngắn"); }
                return crypto.subtle.decrypt(
                    { name: "AES-GCM", iv: bytes.slice(0, 12) }, dek, bytes.slice(12)
                ).then(function (pt) {
                    return new TextDecoder().decode(pt);
                });
            }

            // ---------- áp op từ xa ----------

            function applyOp(op) {
                try {
                    if (op.t === "i") { return rga.applyIns(op.p, op.id, op.s); }
                    if (op.t === "d") { return rga.applyDel(op.id, op.n); }
                } catch (e) {
                    if (e === "pending") { pendingOps.push(op); return false; }
                    throw e;
                }
                return false;
            }

            function retryPending() {
                var keep = [];
                for (var i = 0; i < pendingOps.length; i++) {
                    try {
                        if (pendingOps[i].t === "i") {
                            rga.applyIns(pendingOps[i].p, pendingOps[i].id, pendingOps[i].s);
                        } else {
                            rga.applyDel(pendingOps[i].id, pendingOps[i].n);
                        }
                    } catch (e) {
                        if (e === "pending") { keep.push(pendingOps[i]); }
                    }
                }
                pendingOps = keep;
            }

            // Vị trí mới của con trỏ sau một mẻ remote: neo theo phần tử
            // sống gần nhất quanh vị trí cũ, đúng ngữ nghĩa CRDT.
            function movedPos(oldPos, oldPosToId) {
                for (var right = oldPos; right < oldPosToId.length; right++) {
                    var rid = oldPosToId[right];
                    if (idToPos.has(rid)) { return idToPos.get(rid); }
                }
                for (var left = oldPos - 1; left >= 0; left--) {
                    var lid = oldPosToId[left];
                    if (idToPos.has(lid)) { return idToPos.get(lid) + 1; }
                }
                return 0;
            }

            // Áp một mẻ dòng remote (op / ảnh chụp). Không đụng textarea khi
            // IME đang ghép — giữ lại xử lý sau.
            function applyRows(rows) {
                if (!rows || !rows.length) { return Promise.resolve(); }
                if (composing) {
                    remoteHeld = (remoteHeld || []).concat(rows);
                    return Promise.resolve();
                }
                var oldPosToId = posToId;
                var jobs = rows.map(function (row) {
                    return decodePayload(row.p).then(function (obj) {
                        // V2-71: trước đây decode lỗi → bỏ op im lặng → client
                        // diverge, chữ người khác "biến mất" ở một client. Báo
                        // rõ để người dùng tải lại thay vì nhìn bản sao hỏng.
                        if (!obj) {
                            console.warn("ZentBase: op không giải mã được, bỏ qua và cần tải lại — dòng", row.id);
                            if (!document.getElementById("zb-decode-warn")) {
                                var warn = document.createElement("div");
                                warn.id = "zb-decode-warn";
                                warn.className = "muted";
                                warn.textContent = "Một số thao tác chưa giải mã được — hãy tải lại trang để đồng bộ lại tài liệu.";
                                var host = document.querySelector(".doc-toolbar") || document.body;
                                host.insertBefore(warn, host.firstChild);
                            }
                            return;
                        }
                        if (obj.t === "snap") {
                            try {
                                rga = rga.loadSnapshot(obj.els);
                                pendingOps = [];
                            } catch (e) { /* ảnh chụp hỏng: giữ trạng thái hiện tại */ }
                        } else if (applyOp(obj)) {
                            retryPending();
                        }
                    });
                });
                return Promise.all(jobs).then(function () {
                    var selStart = ta ? ta.selectionStart : 0;
                    var selEnd = ta ? ta.selectionEnd : 0;
                    var scrollTop = ta ? ta.scrollTop : 0;
                    var oldText = text;
                    rebuild();
                    if (ta && text !== oldText) {
                        var ns = movedPos(cpOffset(oldText, selStart), oldPosToId);
                        var ne = movedPos(cpOffset(oldText, selEnd), oldPosToId);
                        ta.value = text;
                        ta.selectionStart = unitOffset(text, ns);
                        ta.selectionEnd = unitOffset(text, ne);
                        ta.scrollTop = scrollTop;
                    }
                    syncMirror();
                    schedulePreview();
                });
            }

            function newSite() {
                var s;
                do {
                    var b = crypto.getRandomValues(new Uint8Array(6));
                    s = "";
                    for (var i = 0; i < b.length; i++) { s += (b[i] < 16 ? "0" : "") + b[i].toString(16); }
                } while (s === "000000000001"); // site 1 dành cho server gieo hạt
                return s;
            }

            // ---------- hàng gửi / lưu ----------

            function pushQueue(payload) {
                queue.push(payload);
                if (!flushTimer) {
                    flushTimer = window.setTimeout(function () {
                        flushTimer = null;
                        flush();
                    }, 90);
                }
            }

            function enqueue(op) {
                self.dirty = true;
                scheduleSave();
                schedulePreview();
                if (!isE2ee) { pushQueue(JSON.stringify(op)); return; }
                // Mã hoá nối tiếp theo chuỗi — thứ tự đưa vào hàng không đổi.
                encChain = encChain.then(function () {
                    return encodePayload(op);
                }).then(pushQueue).catch(function () {});
            }

            function flush(keepalive) {
                if (sending || queue.length === 0) { return; }
                var batch = queue.splice(0, 100);
                if (queue.length > 0 && !keepalive) {
                    flushTimer = window.setTimeout(function () {
                        flushTimer = null;
                        flush();
                    }, 120);
                }
                sending = true;
                postJSON("/app/files/" + fileId + "/doc/ops", { ops: batch }, keepalive)
                    .then(function (r) {
                        sending = false;
                        if (r.status === 409) {
                            // Nội dung đã bị reset ngoài — nạp lại từ đầu.
                            location.reload();
                            return null;
                        }
                        if (!r.ok) { throw new Error("HTTP " + r.status); }
                        return r.json();
                    })
                    .then(function (j) {
                        if (j && j.id > lastSeen) { lastSeen = j.id; }
                        self.offline = false;
                        if (queue.length > 0 && !keepalive) { flush(); }
                    })
                    .catch(function () {
                        sending = false;
                        // Mất mạng: xếp lại đầu hàng, thử lại sau 1.5 giây.
                        queue = batch.concat(queue);
                        self.offline = true;
                        window.setTimeout(function () { flush(); }, 1500);
                    });
            }

            function scheduleSave() {
                if (!canEdit) { return; }
                if (saveTimer) { window.clearTimeout(saveTimer); }
                saveTimer = window.setTimeout(save, 2000);
            }

            function save() {
                saveTimer = null;
                if (!canEdit || !site) { return; }
                if (isE2ee && !dek) { return; }
                if (text === savedText) { return; }
                if (!text.length) { scheduleSave(); return; } // rỗng không lưu đè
                self.status = vi() ? "Đang lưu…" : "Saving…";
                (isE2ee ? encryptText(text) : Promise.resolve(null))
                    .then(function (enc) {
                        return postJSON("/app/files/" + fileId + "/doc/save", enc ? enc : { text: text });
                    })
                    .then(function (r) {
                        if (!r.ok) { throw new Error("HTTP " + r.status); }
                        return r.json();
                    })
                    .then(function (j) {
                        savedText = text;
                        self.dirty = false;
                        var time = new Date().toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
                        self.status = (vi() ? "Đã lưu " : "Saved ") + time +
                            (j && j.version ? " · " + (vi() ? "phiên bản " : "version ") + j.version : "");
                    })
                    .catch(function () {
                        self.status = vi() ? "Chưa lưu — sẽ thử lại" : "Not saved — retrying";
                        scheduleSave();
                    });
            }

            function schedulePreview() {
                if (previewTimer) { return; }
                previewTimer = window.setTimeout(function () {
                    previewTimer = null;
                    refreshPreview();
                }, 400);
            }

            function refreshPreview() {
                if (!previewEl) { return; }
                if (isE2ee) {
                    previewEl.innerHTML = mdRender(text);
                    return;
                }
                postJSON("/app/files/" + fileId + "/doc/preview", { text: text })
                    .then(function (r) { return r.ok ? r.text() : ""; })
                    .then(function (html) {
                        if (html) { previewEl.innerHTML = html; }
                    })
                    .catch(function () {});
            }

            // ---------- diff input → op ----------

            function onInput() {
                if (composing || !canEdit || !site) { return; }
                if (isE2ee && !dek) { return; }
                var nt = ta.value;
                if (nt === text) { return; }
                var d = diffHull(text, nt);
                // Xoá: nhóm phần tử liên tiếp cùng site theo counter thành run.
                if (d.delLen > 0) {
                    var i = d.pos;
                    while (i < d.pos + d.delLen) {
                        var id = posToId[i];
                        var pid = parseId(id);
                        var n = 1;
                        while (i + n < d.pos + d.delLen) {
                            var nid = parseId(posToId[i + n]);
                            if (nid.site === pid.site && nid.counter === pid.counter + n) { n++; }
                            else { break; }
                        }
                        rga.applyDel(id, n); // phần tử do chính state vừa có
                        enqueue({ t: "d", id: id, n: n });
                        i += n;
                    }
                    rebuild();
                }
                // Chèn run mới sau phần tử ngay trước vị trí chèn.
                if (d.insLen > 0) {
                    var parent = d.pos > 0 ? posToId[d.pos - 1] : "0:0";
                    counter += 1;
                    var op = { t: "i", p: parent, id: site + ":" + counter, s: d.inserted };
                    counter += Array.from(d.inserted).length - 1;
                    rga.applyIns(parent, op.id, op.s);
                    rebuild();
                    enqueue(op);
                }
                sendCursorSoon();
            }

            // ---------- mirror + con trỏ người khác ----------

            function syncMirror() {
                if (!mirrorEl) { return; }
                // Vùng chọn từng peer (vị trí live) vẽ thành span nền nằm
                // dưới chữ textarea; chữ trong mirror trong suốt.
                var marks = [];
                (self.peers || []).forEach(function (p) {
                    if (!p.cursor) { return; }
                    if (me && p.user_id === me.user_id) { return; }
                    var a = idToPos.has(p.cursor.a) ? idToPos.get(p.cursor.a) : -1;
                    var h = idToPos.has(p.cursor.h) ? idToPos.get(p.cursor.h) : -1;
                    if (a < 0 || h < 0) { return; }
                    if (a > h) { var tmp = a; a = h; h = tmp; }
                    marks.push({ a: a, h: h + 1, color: p.color });
                });
                marks.sort(function (x, y) { return x.a - y.a; });
                mirrorEl.textContent = "";
                var at = 0; // code-unit offset đã ghi ra mirror
                marks.forEach(function (m) {
                    var uA = unitOffset(text, m.a), uH = unitOffset(text, m.h);
                    if (uA < at) { uA = at; }
                    if (uH <= uA) { return; }
                    if (uA > at) { mirrorEl.appendChild(document.createTextNode(text.slice(at, uA))); }
                    var span = document.createElement("span");
                    span.className = "doc-sel";
                    span.style.background = m.color;
                    span.textContent = text.slice(uA, uH);
                    mirrorEl.appendChild(span);
                    at = uH;
                });
                mirrorEl.appendChild(document.createTextNode(text.slice(at)));
                renderCarets();
            }

            function renderCarets() {
                if (!caretsEl || !mirrorEl) { return; }
                caretsEl.textContent = "";
                var wrapRect = mirrorEl.getBoundingClientRect();
                (self.peers || []).forEach(function (p) {
                    if (!p.cursor) { return; }
                    if (me && p.user_id === me.user_id) { return; }
                    var pos = idToPos.has(p.cursor.h) ? idToPos.get(p.cursor.h) + 1 : -1;
                    if (pos < 0 || pos > posToId.length) { return; }
                    var unit = unitOffset(text, pos);
                    try {
                        // tìm text node chứa offset: nhảy qua các span đánh dấu.
                        var walker = document.createTreeWalker(mirrorEl, NodeFilter.SHOW_TEXT);
                        var cur = walker.nextNode(), off = unit;
                        while (cur) {
                            var len = cur.nodeValue.length;
                            if (off <= len) { break; }
                            off -= len;
                            cur = walker.nextNode();
                        }
                        if (!cur) { return; }
                        var range = document.createRange();
                        range.setStart(cur, Math.min(off, cur.nodeValue.length));
                        range.setEnd(cur, Math.min(off, cur.nodeValue.length));
                        var rect = range.getBoundingClientRect();
                        if (!rect.height && !rect.width) {
                            rect = range.getClientRects()[0];
                        }
                        if (!rect) { return; }
                        var caret = document.createElement("div");
                        caret.className = "doc-caret";
                        caret.style.background = p.color;
                        caret.style.left = (rect.left - wrapRect.left) + "px";
                        caret.style.top = (rect.top - wrapRect.top) + "px";
                        caret.style.height = Math.max(rect.height, 16) + "px";
                        var label = document.createElement("span");
                        label.className = "doc-caret-label";
                        label.style.background = p.color;
                        label.textContent = p.name;
                        caret.appendChild(label);
                        caretsEl.appendChild(caret);
                    } catch (e) { /* bỏ qua caret này */ }
                });
            }

            // ---------- con trỏ của mình ----------

            function sendCursorSoon() {
                if (!canEdit || connId === null) { return; }
                if (cursorTimer) { return; }
                cursorTimer = window.setTimeout(function () {
                    cursorTimer = null;
                    if (!ta || connId === null) { return; }
                    var start = cpOffset(text, ta.selectionStart);
                    var end = cpOffset(text, ta.selectionEnd);
                    var a = start > 0 ? posToId[start - 1] : "0:0";
                    var h = end > 0 ? posToId[end - 1] : "0:0";
                    postJSON("/app/files/" + fileId + "/doc/cursor", { conn: connId, a: a, h: h })
                        .catch(function () {});
                }, 250);
            }

            // ---------- đồng bộ / SSE ----------

            function fetchOps(after) {
                var url = "/app/files/" + fileId + "/doc/ops" + (after >= 0 ? "?after=" + after : "");
                return fetch(url, {
                    credentials: "same-origin",
                    headers: { "X-CSRF-Token": csrf() }
                }).then(function (r) {
                    if (!r.ok) { throw new Error("HTTP " + r.status); }
                    return r.json();
                });
            }

            function loadE2eeDek() {
                if (!isE2ee) { return Promise.resolve(true); }
                var note = document.getElementById("doc-enc-note");
                return idbGet("device-key").then(function (rec) {
                    if (!rec || !rec.private) {
                        throw new Error(vi()
                            ? "chưa bật E2EE trên thiết bị này"
                            : "E2EE is not enabled on this device");
                    }
                    return fetch("/api/v1/e2ee", {
                        headers: { "X-CSRF-Token": csrf() }, credentials: "same-origin"
                    }).then(function (r) { return r.json(); }).then(function (st) {
                        var myJwk = JSON.stringify(JSON.parse(rec.public));
                        var mine = (st.devices || []).filter(function (d) {
                            return d.public_jwk === myJwk && !d.revoked;
                        });
                        if (mine.length === 0) { throw new Error(vi() ? "thiết bị chưa được xác minh" : "device not verified"); }
                        return fetch("/api/v1/e2ee/wrapped-deks?space_id=" + spaceId, {
                            headers: { "X-CSRF-Token": csrf() }, credentials: "same-origin"
                        }).then(function (r) { return r.json(); }).then(function (wd) {
                            var entry = (wd.wrapped_deks || []).filter(function (w) {
                                return w.device_id === mine[0].id;
                            })[0];
                            if (!entry) { throw new Error(vi() ? "khoá không gian chưa bọc cho thiết bị này" : "space key not wrapped for this device"); }
                            return crypto.subtle.decrypt(
                                { name: "RSA-OAEP" }, rec.private, unb64(entry.ciphertext)
                            ).then(function (raw) {
                                return crypto.subtle.importKey("raw", raw, { name: "AES-GCM" }, false, ["encrypt", "decrypt"]);
                            });
                        });
                    });
                }).then(function (k) {
                    dek = k;
                    return true;
                }).catch(function (e) {
                    if (note) {
                        note.textContent = (vi() ? "Tệp riêng tư: " : "Private file: ") + e.message;
                    }
                    return false;
                });
            }

            // Tải ciphertext tệp E2EE rồi giải ra văn bản ban đầu.
            function fetchE2eeContent() {
                if (!dek) { return Promise.resolve(""); }
                return fetch("/api/v1/e2ee/files/" + fileId + "/download", {
                    credentials: "same-origin",
                    headers: { "X-CSRF-Token": csrf() }
                }).then(function (r) {
                    if (!r.ok) { throw new Error("HTTP " + r.status); }
                    return r.arrayBuffer();
                }).then(function (buf) {
                    return decryptText(buf);
                }).catch(function () { return ""; });
            }

            // Gieo hạt tệp E2EE khi nhật ký trống rồi đẩy ảnh chụp ciphertext.
            function seedAndPushSnap() {
                site = newSite();
                rga = new Rga();
                var t0 = ta.value; // nội dung gốc (đã giải mã) của tệp
                if (t0.length > 0) {
                    counter = 1;
                    rga.applyIns("0:0", site + ":1", t0);
                    counter = Array.from(t0).length;
                }
                rebuild();
                if (text.length === 0) { return Promise.resolve(); }
                return encodePayload({ t: "snap", els: rga.snapshotRows() })
                    .then(function (payload) {
                        return postJSON("/app/files/" + fileId + "/doc/snap", { after: -1, snap: payload });
                    })
                    .then(function (r) {
                        if (r.status === 409) {
                            // Người khác gieo trước rồi: đọc lại hạt của họ.
                            return fetchOps(-1).then(function (j) {
                                var rows = j.rows || [];
                                lastSeen = rows.length ? rows[rows.length - 1].id : -1;
                                return applyRows(rows);
                            });
                        }
                        if (!r.ok) { throw new Error("HTTP " + r.status); }
                        return r.json().then(function (j) { lastSeen = j.id; });
                    });
            }

            // Trợ giúp nén nhật ký E2EE sau một lần replay dài.
            function pushSnap() {
                return encodePayload({ t: "snap", els: rga.snapshotRows() })
                    .then(function (payload) {
                        return postJSON("/app/files/" + fileId + "/doc/snap", { after: lastSeen, snap: payload });
                    })
                    .then(function (r) {
                        if (r.ok) { return r.json().then(function (j) { lastSeen = j.id; }); }
                    })
                    .catch(function () {});
            }

            function afterLoad() {
                self.status = vi() ? "Sẵn sàng" : "Ready";
                if (canEdit) { ta.readOnly = false; }
                connect();
                sendCursorSoon();
            }

            function bootstrap() {
                return fetchOps(-1).then(function (j) {
                    // Tệp thường: site do server gán theo (người dùng, tệp) —
                    // không tự sinh (server chặn op mang site sai).
                    if (!isE2ee && j.site) { site = String(j.site); }
                    var rows = j.rows || [];
                    if (rows.length === 0) {
                        if (isE2ee) {
                            // Chưa ai gieo hạt: tự gieo từ nội dung đã giải mã.
                            return seedAndPushSnap().then(afterLoad);
                        }
                        // Tệp thường: server gieo ngay trong lần đọc — nếu vẫn
                        // trống nghĩa là tệp rỗng, mọi người chèn từ gốc.
                        rga = new Rga();
                        rebuild();
                        return afterLoad();
                    }
                    lastSeen = rows[rows.length - 1].id;
                    return applyRows(rows).then(function () {
                        if (isE2ee && canEdit && rows.length > 500) { pushSnap(); }
                        afterLoad();
                    });
                });
            }

            function open() {
                self.status = vi() ? "Đang tải tài liệu…" : "Loading document…";
                return loadE2eeDek()
                    .then(function (ok) {
                        if (isE2ee && !ok) {
                            // Không mở được khoá: giữ readonly; trang xem
                            // trước tệp vẫn đọc được bình thường.
                            self.status = vi() ? "Chưa mở được khoá" : "Locked";
                            return null;
                        }
                        if (isE2ee) {
                            return fetchE2eeContent().then(function (t0) {
                                ta.value = t0;
                                return bootstrap();
                            });
                        }
                        // Tệp thường: nội dung đã nhúng server-side.
                        rebuild();
                        return bootstrap();
                    })
                    .catch(function (e) {
                        self.status = (vi() ? "Lỗi tải: " : "Load error: ") + e.message;
                        self.offline = true;
                        // Thử lại sau 2 giây — server có thể chưa lên.
                        window.setTimeout(function () { open(); }, 2000);
                        return null;
                    });
            }

            function connect() {
                if (es) { es.close(); }
                es = new EventSource("/app/files/" + fileId + "/doc/events");
                es.addEventListener("hello", function (e) {
                    var d = JSON.parse(e.data);
                    me = d.me;
                    connId = d.conn_id;
                    self.peers = d.peers || [];
                    syncMirror();
                });
                es.addEventListener("presence", function (e) {
                    self.peers = JSON.parse(e.data);
                    syncMirror();
                });
                es.addEventListener("doc", function (e) {
                    onDocEvent(JSON.parse(e.data));
                });
                es.onopen = function () {
                    self.offline = false;
                    if (wasConnected) {
                        // Gắn lại sau khi đứt: đọc phần bỏ lỡ rồi xả hàng chờ.
                        fetchOps(lastSeen)
                            .then(function (j) {
                                var rows = j.rows || [];
                                if (rows.length) {
                                    lastSeen = Math.max(lastSeen, rows[rows.length - 1].id);
                                }
                                return applyRows(rows);
                            })
                            .then(function () {
                                flush();
                                scheduleSave();
                            })
                            .catch(function () {});
                    }
                    wasConnected = true;
                };
                es.onerror = function () {
                    self.offline = true;
                };
            }

            function onDocEvent(ev) {
                if (ev.event === "doc.ops") {
                    (ev.rows || []).forEach(function (row) {
                        if (row.id > lastSeen) { lastSeen = row.id; }
                    });
                    applyRows(ev.rows || []);
                } else if (ev.event === "doc.snap") {
                    if (ev.id > lastSeen) { lastSeen = ev.id; }
                } else if (ev.event === "doc.saved") {
                    if (!me || ev.actor_id !== me.user_id) {
                        var time = new Date().toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
                        self.status = ev.actor + (vi() ? " đã lưu " : " saved ") + time;
                    }
                } else if (ev.event === "doc.reset") {
                    // Nội dung đổi ngoài trình soạn thảo: nạp lại từ đầu.
                    location.reload();
                }
            }

            // ---------- Alpine ----------

            return {
                status: "",
                offline: false,
                dirty: false,
                peers: [],

                init: function () {
                    self = this;
                    ta = document.getElementById("doc-input");
                    mirrorEl = document.getElementById("doc-mirror");
                    caretsEl = document.getElementById("doc-carets");
                    previewEl = document.getElementById("doc-preview");
                    if (!ta) { return; }
                    // Chờ cây CRDT và nhật ký tải xong mới cho gõ — không có
                    // chữ nào rơi vào khoảng mù giữa hai mốc (xem afterLoad).
                    ta.readOnly = true;

                    ta.addEventListener("compositionstart", function () { composing = true; });
                    ta.addEventListener("compositionend", function () {
                        composing = false;
                        if (remoteHeld) {
                            var rows = remoteHeld;
                            remoteHeld = null;
                            applyRows(rows);
                        }
                        onInput();
                    });
                    ta.addEventListener("input", onInput);
                    ta.addEventListener("keyup", sendCursorSoon);
                    ta.addEventListener("click", sendCursorSoon);
                    ta.addEventListener("select", sendCursorSoon);
                    ta.addEventListener("scroll", function () {
                        if (mirrorEl) { mirrorEl.style.transform = "translateY(" + (-ta.scrollTop) + "px)"; }
                        if (caretsEl) { caretsEl.style.transform = "translateY(" + (-ta.scrollTop) + "px)"; }
                    });
                    window.addEventListener("pagehide", function () {
                        if (!canEdit || !site) { return; }
                        flush(true);
                        if (text !== savedText && text.length > 0) {
                            if (isE2ee) {
                                if (dek) {
                                    encryptText(text).then(function (enc) {
                                        return postJSON("/app/files/" + fileId + "/doc/save", enc, true);
                                    }).catch(function () {});
                                }
                            } else {
                                postJSON("/app/files/" + fileId + "/doc/save", { text: text }, true).catch(function () {});
                            }
                        }
                    });

                    open();
                }
            };
        });
    });
})();
