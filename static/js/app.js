// ZentBase — script chung của ứng dụng, chạy trên Alpine.js (bản CSP).
//
// Chạy đồng bộ trong <head>, TRƯỚC alpine.min.js: bản CSP tự start() trong
// microtask ngay sau khi eval, bắn sự kiện "alpine:init" — mọi component
// phải đăng ký listener trước thời điểm đó. Tại lúc script này chạy,
// window.Alpine chưa tồn tại (alpine.min.js load sau); listener chỉ cần
// document.addEventListener, không đụng Alpine cho tới khi sự kiện bắn.
//
// CSP chặt (G11) không cho biểu thức tự do trong HTML; toàn bộ hành vi nằm
// trong Alpine.data() tại đây — HTML chỉ tham chiếu tên component.
//
// Thành phần:
//   zbConfirm — xác nhận trước khi submit form nguy hiểm (data-confirm).
//   zbRuleAction — hàng hành động của form rule G17: hiện phần nhập theo
//                  loại hành động đang chọn (x-model "type" + x-show).
//   zbBulk — chọn nhiều bản ghi trong lưới (G17): checkbox hàng loạt và
//            nút "Xoá đã chọn" đi qua phê duyệt khi vượt ngưỡng.
//   ô giờ (datetime-local) — nhập theo giờ máy người dùng, gửi lên dạng UTC.
(function () {
    "use strict";

    document.addEventListener("DOMContentLoaded", function () {
        const sidebar = document.querySelector(".workspace-sidebar");
        if (!sidebar) return;

        const path = location.pathname.replace(/\/$/, "");
        const section = /^\/app\/(?:tables|views|dashboards)(?:\/|$)/.test(path)
            ? "/app/bases"
            : /^\/app\/folders(?:\/|$)/.test(path) ? "/app/files" : path;
        const links = Array.from(sidebar.querySelectorAll(".workspace-link, .workspace-profile"));
        const current = links.find(link => link.pathname === section)
            || links.find(link => link.pathname !== "/app" && section.startsWith(link.pathname + "/"));
        if (current) {
            current.setAttribute("aria-current", current.pathname === path ? "page" : "location");
            const group = current.closest("details");
            if (group) group.open = true;
        }

        const toggle = document.querySelector(".nav-toggle");
        const header = toggle.closest("header");
        const search = header.querySelector("input[type=search]");
        const compact = window.matchMedia("(max-width: 760px)");
        function setOpen(open) {
            toggle.setAttribute("aria-expanded", String(open));
            sidebar.classList.toggle("workspace-sidebar-open", open);
        }

        toggle.hidden = false;
        sidebar.classList.add("workspace-sidebar-enhanced");
        toggle.addEventListener("click", () => setOpen(toggle.getAttribute("aria-expanded") === "false"));
        compact.addEventListener("change", () => setOpen(false));
        document.addEventListener("click", function (event) {
            if (!sidebar.contains(event.target) && !toggle.contains(event.target)) setOpen(false);
        });
        document.addEventListener("keydown", function (event) {
            if (event.key === "Escape" && toggle.getAttribute("aria-expanded") === "true") {
                setOpen(false);
                toggle.focus();
            }
            if (event.key === "/" && !event.altKey && !event.ctrlKey && !event.metaKey
                && !event.target.closest("input, textarea, select, [contenteditable]")) {
                event.preventDefault();
                search.focus();
            }
        });
        header.querySelector("kbd").hidden = false;
    });

    document.addEventListener("alpine:init", function () {
        // Xác nhận trước submit: form đặt attribute data-confirm="thông điệp".
        // Template dùng x-data="zbConfirm" @submit="guard" — CSP build không
        // cho cú pháp tùy ý trong attribute, nên guard đọc attribute gốc.
        window.Alpine.data("zbConfirm", function () {
            return {
                guard: function (ev) {
                    var form = ev.target;
                    var msg = form.getAttribute("data-confirm");
                    if (msg && !window.confirm(msg)) {
                        ev.preventDefault();
                    }
                }
            };
        });

        // Một hàng hành động của form rule; init nhận loại đang chọn để sau
        // lần vẽ lại (hx-get) vẫn giữ đúng khối hiển thị.
        window.Alpine.data("zbRuleAction", function (initial) {
            return {
                type: initial || "notify"
            };
        });

        // Chọn nhiều bản ghi trong lưới (G17): checkbox hàng loạt nằm ngoài
        // form nhưng gắn qua attribute form="zb-bulk-form"; bộ đếm đồng bộ
        // lại khi sự kiện change nổi lên từ bảng.
        window.Alpine.data("zbBulk", function () {
            return {
                n: 0,
                sync: function () {
                    this.n = document.querySelectorAll(".bulk-check:checked").length;
                },
                submitBulk: function (ev) {
                    var form = ev.target;
                    var ids = [];
                    var boxes = document.querySelectorAll(".bulk-check:checked");
                    for (var i = 0; i < boxes.length; i++) {
                        ids.push(boxes[i].value);
                    }
                    if (ids.length === 0) {
                        ev.preventDefault();
                        return;
                    }
                    form.querySelector("input[name=ids]").value = ids.join(",");
                    var msg = form.getAttribute("data-confirm");
                    if (msg && !window.confirm(msg)) {
                        ev.preventDefault();
                    }
                }
            };
        });
    });
    // Ô giờ trong form bản ghi: server gửi giờ UTC trong data-utc của input
    // datetime-local; đổi sang giờ của máy người dùng để họ nhập theo đồng hồ
    // của mình. Khi submit, giá trị đi lên dưới dạng UTC (RFC 3339) qua một
    // input ẩn cùng tên — ô datetime-local bị gỡ name nên không gửi hai lần.
    // Không có JS thì form vẫn chạy, chỉ là giờ hiểu theo UTC như cũ.
    function pad2(n) {
        return (n < 10 ? "0" : "") + n;
    }
    function toUtcIso(localValue) {
        var d = new Date(localValue);
        return isNaN(d.getTime()) ? "" : d.toISOString();
    }
    function toLocalInput(utcValue) {
        var d = new Date(utcValue);
        if (isNaN(d.getTime())) {
            return "";
        }
        var s = d.getFullYear() + "-" + pad2(d.getMonth() + 1) + "-" + pad2(d.getDate()) +
            "T" + pad2(d.getHours()) + ":" + pad2(d.getMinutes());
        if (d.getMilliseconds() || d.getSeconds()) {
            s += ":" + pad2(d.getSeconds());
        }
        return s;
    }
    function syncDatetimeTwin(el) {
        var twin = el.parentNode && el.parentNode.querySelector('input[type=hidden][data-dt-twin="' + el.getAttribute("data-dt-name") + '"]');
        if (twin) {
            twin.value = el.value === "" ? "" : toUtcIso(el.value);
        }
    }
    function localizeDatetime(root) {
        var nodes = (root || document).querySelectorAll("input[type=datetime-local][data-utc]");
        for (var i = 0; i < nodes.length; i++) {
            var el = nodes[i];
            if (el.getAttribute("data-dt-name")) {
                continue;
            }
            var utc = el.getAttribute("data-utc");
            var name = el.getAttribute("name");
            if (utc) {
                el.value = toLocalInput(utc);
                // Giờ có giây lẻ: datetime-local mặc định chỉ nhận bước 60 giây.
                if (el.value.length > 16) {
                    el.setAttribute("step", "1");
                }
            }
            if (!name) {
                continue;
            }
            el.setAttribute("data-dt-name", name);
            el.removeAttribute("name");
            var twin = document.createElement("input");
            twin.type = "hidden";
            twin.name = name;
            twin.value = utc ? utc : "";
            twin.setAttribute("data-dt-twin", name);
            twin.setAttribute("autocomplete", "off");
            el.parentNode.insertBefore(twin, el);
        }
    }
    document.addEventListener("input", function (ev) {
        var el = ev.target;
        if (el && el.matches && el.matches("input[type=datetime-local][data-dt-name]")) {
            syncDatetimeTwin(el);
        }
    });
    document.addEventListener("htmx:after:settle", function (ev) {
        localizeDatetime(ev.target);
    });
    if (document.readyState === "loading") {
        document.addEventListener("DOMContentLoaded", function () {
            localizeDatetime(document);
        });
    } else {
        localizeDatetime(document);
    }
    // G18 — chọn toàn bộ mã mời federation khi bấm vào ô mã (bên ngoài
    // Alpine: listener ủy quyền một dòng, không cần component).
    document.addEventListener("click", function (ev) {
        var el = ev.target.closest("[data-select-all]");
        if (el) {
            el.focus();
            el.select();
        }
    });

    // Menu thả xuống (details.menu) đặt trong khối cuộn ngang (.table-wrap,
    // .grid-wrap, .zb-chart-box…): .menu-body position:absolute bị container
    // cắt mất — form sửa ghi chú trong bảng gần như không dùng được. Khi mở
    // menu, chuyển .menu-body sang position:fixed theo toạ độ nút; đóng khi
    // bấm ra ngoài, cuộn, đổi cỡ cửa sổ hoặc nhấn Escape.
    var openMenu = null;
    function menuClipper(el) {
        var node = el.parentNode;
        while (node && node !== document.body) {
            if (node.classList && (node.classList.contains("table-wrap") ||
                node.classList.contains("grid-wrap") ||
                node.classList.contains("zb-chart-box"))) {
                return node;
            }
            node = node.parentNode;
        }
        return null;
    }
    function placeMenu(menu) {
        var body = menu.querySelector(".menu-body");
        var summary = menu.querySelector("summary");
        if (!body || !summary) return;
        var r = summary.getBoundingClientRect();
        var vw = document.documentElement.clientWidth;
        var vh = document.documentElement.clientHeight;
        body.classList.add("menu-fixed");
        body.style.right = "";
        body.style.left = "0px";
        var mw = body.offsetWidth;
        var bh = body.offsetHeight;
        var left = Math.max(8, Math.min(r.left, vw - mw - 8));
        var top = r.bottom + 6;
        if (top + bh > vh - 8 && r.top - bh - 6 > 8) {
            top = r.top - bh - 6;
        }
        body.style.left = left + "px";
        body.style.top = top + "px";
    }
    function closeMenu() {
        if (!openMenu) return;
        openMenu.open = false;
        var body = openMenu.querySelector(".menu-body");
        if (body) {
            body.classList.remove("menu-fixed");
            body.style.left = "";
            body.style.top = "";
        }
        openMenu = null;
    }
    document.addEventListener("toggle", function (ev) {
        var menu = ev.target;
        if (!menu.matches || !menu.matches("details.menu")) return;
        if (menu.open) {
            if (openMenu && openMenu !== menu) closeMenu();
            if (menuClipper(menu)) {
                openMenu = menu;
                placeMenu(menu);
            } else {
                openMenu = menu;
            }
        } else if (openMenu === menu) {
            openMenu = null;
        }
    }, true);
    document.addEventListener("scroll", function () {
        if (openMenu && openMenu.querySelector(".menu-body.menu-fixed")) {
            placeMenu(openMenu);
        }
    }, true);
    window.addEventListener("resize", function () {
        if (openMenu && openMenu.querySelector(".menu-body.menu-fixed")) {
            placeMenu(openMenu);
        }
    });
    document.addEventListener("click", function (ev) {
        if (openMenu && !openMenu.contains(ev.target)) closeMenu();
    });
    document.addEventListener("keydown", function (ev) {
        if (ev.key === "Escape" && openMenu) closeMenu();
    });
})();
