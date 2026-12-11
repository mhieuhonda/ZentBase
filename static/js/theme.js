// G12: chọn chủ đề Sáng / Tối / Theo hệ thống. Lưu localStorage, áp ngay
// trên <html> trước khi trang vẽ (đặt trong <head> để tránh chớp trắng).
// CSP chỉ cho script từ /static — không inline.
(function () {
    "use strict";
    var KEY = "zb_theme";
    var VALID = ["auto", "light", "dark"];

    function apply(saved) {
        var theme = VALID.indexOf(saved) >= 0 ? saved : "auto";
        var root = document.documentElement;
        if (theme === "auto") {
            root.removeAttribute("data-theme");
        } else {
            root.setAttribute("data-theme", theme);
        }
        return theme;
    }

    function current() {
        var saved = null;
        try { saved = localStorage.getItem(KEY); } catch (e) { /* riêng tư: bỏ qua */ }
        return apply(saved);
    }

    current();

    // Vòng: auto → light → dark → auto. Nút nằm trong shell; đăng ký ủy quyền
    // để trang HTMX thay đổi nội dung vẫn giữ được nút.
    window.zbTheme = {
        cycle: function (btn) {
            var order = ["auto", "light", "dark"];
            var root = document.documentElement;
            var now = root.getAttribute("data-theme");
            var idx = now === "dark" ? 2 : (now === "light" ? 1 : 0);
            var next = order[(idx + 1) % 3];
            try { localStorage.setItem(KEY, next); } catch (e) { /* riêng tư */ }
            apply(next);
            if (btn) { btn.textContent = window.zbTheme.label(); }
        },
        label: function () {
            var now = document.documentElement.getAttribute("data-theme");
            var en = document.documentElement.lang.indexOf("en") === 0;
            if (now === "dark") return en ? "Dark" : "Tối";
            if (now === "light") return en ? "Light" : "Sáng";
            return en ? "System" : "Hệ thống";
        }
    };

    document.addEventListener("DOMContentLoaded", function () {
        var btn = document.getElementById("theme-toggle");
        if (btn) { btn.textContent = window.zbTheme.label(); }
        document.addEventListener("click", function (ev) {
            var t = ev.target && ev.target.closest ? ev.target.closest("#theme-toggle") : null;
            if (t) { ev.preventDefault(); window.zbTheme.cycle(t); }
        });
    });
})();
