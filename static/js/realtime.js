// G7 — cộng tác thời gian thực cho trang view.
// Mở một EventSource tới /app/views/<id>/events: nhận presence (ai đang xem,
// ai đang sửa bản ghi nào) và thay đổi bản ghi / cấu trúc bảng. JS tắt thì
// trang vẫn dùng được như cũ — chỉ không tự cập nhật.
(function () {
    'use strict';

    var root = document.querySelector('[data-realtime-view]');
    if (!root || typeof EventSource === 'undefined') return;

    var viewId = root.getAttribute('data-realtime-view');
    var isTrash = root.getAttribute('data-trash') === '1';
    var isGrouped = root.getAttribute('data-grouped') === '1';
    var gridBody = document.getElementById('grid-body');
    var canRowSwap = !!gridBody && !isGrouped;
    var me = null;          // {user_id, username} từ sự kiện hello
    var connId = null;
    var wasConnected = false;
    var postedEditing = null; // record_id đã báo cho server
    var reloadTimer = null;

    // ---------- presence ----------

    function uniqUsers(peers) {
        var seen = {};
        var out = [];
        for (var i = 0; i < peers.length; i++) {
            var p = peers[i];
            if (!seen[p.user_id]) {
                seen[p.user_id] = { name: p.name, editing: p.editing };
                out.push(seen[p.user_id]);
            } else if (p.editing) {
                seen[p.user_id].editing = p.editing;
            }
        }
        return out;
    }

    function renderPresence(peers) {
        var bar = document.getElementById('presence-bar');
        var text = document.getElementById('presence-text');
        if (!bar || !text) return;
        var users = uniqUsers(peers);
        if (users.length < 2) {
            bar.hidden = true;
            applyEditing({});
            return;
        }
        var names = users.map(function (u) { return u.name; });
        var label = names.slice(0, 3).join(', ');
        if (names.length > 3) label += ' + ' + (names.length - 3);
        text.textContent = 'Đang xem: ' + label;
        bar.hidden = false;
        applyEditing(peers);
    }

    // Khóa mềm: gắn dấu ai khác đang sửa bản ghi nào.
    function applyEditing(peers) {
        var editing = {};
        for (var i = 0; i < peers.length; i++) {
            var p = peers[i];
            if (p.editing && (!me || p.user_id !== me.user_id)) {
                editing[p.editing] = p.name;
            }
        }
        var rows = document.querySelectorAll('tr[data-record-id]');
        for (var j = 0; j < rows.length; j++) {
            var id = rows[j].getAttribute('data-record-id');
            var who = editing[id];
            rows[j].classList.toggle('being-edited', !!who);
            rows[j].title = who ? who + ' đang sửa bản ghi này' : '';
        }
        warnPanelEditing(editing);
    }

    function warnPanelEditing(editing) {
        var panel = document.querySelector('#panel-host [data-panel-record]');
        var host = document.getElementById('panel-host');
        if (!host) return;
        var note = document.getElementById('editing-warn');
        if (!panel) {
            if (note) note.remove();
            return;
        }
        var who = editing[panel.getAttribute('data-panel-record')];
        if (!who) {
            if (note) note.remove();
            return;
        }
        if (!note) {
            note = document.createElement('p');
            note.id = 'editing-warn';
            note.className = 'note';
            host.insertBefore(note, host.firstChild);
        }
        note.textContent = '⚠ ' + who + ' đang sửa bản ghi này — lưu lại có thể ghi đè lên thay đổi của họ.';
    }

    // ---------- khóa mềm: báo mình đang sửa gì ----------

    function currentEditingRecord() {
        var panel = document.querySelector('#panel-host [data-panel-record]');
        if (panel && panel.getAttribute('data-panel-record')) {
            return panel.getAttribute('data-panel-record');
        }
        var form = document.querySelector('form.cell-form');
        if (form) {
            var m = (form.getAttribute('hx-post') || form.action || '')
                .match(/records\/([0-9a-fA-F-]{36})\/cell/);
            if (m) return m[1];
        }
        return null;
    }

    function syncEditing() {
        var record = currentEditingRecord();
        if (record === postedEditing) return;
        postedEditing = record;
        var body = new URLSearchParams();
        body.set('record', record || '');
        if (connId !== null) body.set('conn', connId);
        fetch('/app/views/' + viewId + '/presence', {
            method: 'POST',
            body: body.toString(),
            credentials: 'same-origin',
            headers: { 'Content-Type': 'application/x-www-form-urlencoded' }
        }).catch(function () {});
    }

    // ---------- dòng grid ----------

    function rowEl(id) {
        return document.querySelector('tr[data-record-id="' + id + '"]');
    }

    function removeRow(id) {
        var el = rowEl(id);
        if (el) el.remove();
    }

    function isEditedLocally(id) {
        var row = rowEl(id);
        // Đang có form sửa ô trong dòng này — không đổi DOM dưới tay người dùng.
        return !row || !!row.querySelector('form.cell-form');
    }

    function refreshRow(id) {
        if (isEditedLocally(id)) return;
        var url = '/app/views/' + viewId + '/rows/one?record_id=' + encodeURIComponent(id);
        if (isTrash) url += '&trash=1';
        fetch(url, { credentials: 'same-origin' })
            .then(function (res) {
                if (!res.ok) throw new Error('http ' + res.status);
                return res.text();
            })
            .then(function (html) {
                var tpl = document.createElement('template');
                tpl.innerHTML = html.trim();
                var tr = tpl.content.firstElementChild;
                if (!tr || tr.tagName !== 'TR') return; // 204: không khớp view
                var old = rowEl(id);
                if (old) {
                    old.replaceWith(tr);
                } else {
                    gridBody.insertBefore(tr, gridBody.firstChild);
                }
            })
            .catch(function () { /* tải lại lần sau */ });
    }

    function scheduleReload() {
        if (reloadTimer) return;
        reloadTimer = setTimeout(function () {
            reloadTimer = null;
            location.reload();
        }, 600);
    }

    function onRecordEvent(ev) {
        if (me && ev.actor_id && ev.actor_id === me.user_id) return;
        if (!canRowSwap || ev.kind === 'reload') {
            scheduleReload();
            return;
        }
        if (ev.kind === 'updated') {
            refreshRow(ev.record_id);
        } else if (ev.kind === 'created') {
            if (!isTrash) refreshRow(ev.record_id);
        } else if (ev.kind === 'trashed') {
            if (isTrash) refreshRow(ev.record_id); else removeRow(ev.record_id);
        } else if (ev.kind === 'restored') {
            if (isTrash) removeRow(ev.record_id); else refreshRow(ev.record_id);
        } else if (ev.kind === 'purged') {
            removeRow(ev.record_id);
        }
    }

    // ---------- kết nối ----------

    var es = new EventSource('/app/views/' + viewId + '/events');

    es.addEventListener('hello', function (e) {
        var d = JSON.parse(e.data);
        me = d.me;
        connId = d.conn_id;
        renderPresence(d.peers);
        syncEditing();
    });

    es.addEventListener('presence', function (e) {
        renderPresence(JSON.parse(e.data));
    });

    es.addEventListener('record', function (e) {
        onRecordEvent(JSON.parse(e.data));
    });

    es.addEventListener('structure', function () {
        // Thêm / xoá / đổi tên cột: render lại cả view cho đúng cấu trúc.
        scheduleReload();
    });

    es.onopen = function () {
        if (wasConnected) {
            // Đứt rồi nối lại: đồng bộ lại cả trang, không để lệch dữ liệu.
            location.reload();
            return;
        }
        wasConnected = true;
    };

    es.onerror = function () {
        // EventSource tự thử lại; khi thành công, onopen tải lại trang cho khớp.
    };

    // Panel / ô sửa đổi qua HTMX — báo lại trạng thái đang sửa.
    document.body.addEventListener('htmx:afterSwap', syncEditing);
    window.addEventListener('pagehide', function () {
        if (postedEditing) {
            var body = new URLSearchParams();
            body.set('record', '');
            if (connId !== null) body.set('conn', connId);
            navigator.sendBeacon(
                '/app/views/' + viewId + '/presence',
                new Blob([body.toString()], { type: 'application/x-www-form-urlencoded' })
            );
        }
    });
})();
