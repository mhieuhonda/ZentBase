// G12: chọn chủ đề Sáng / Tối / Theo hệ thống bằng Alpine.js (bản CSP).
//
// File này tải thường (không defer) ngay trong <head> để hai việc xảy ra trước
// khi trang vẽ: áp chủ đề lên <html> tránh chớp trắng, và đăng ký kịp listener
// "alpine:init" — phải chạy trước khi alpine.min.js được eval, vì bản CSP
// tự start() trong microtask ngay sau khi load.
//
// CSP chỉ cho script từ /static — không inline, không eval: mọi hành vi nằm
// trong component đăng ký bằng Alpine.data(), HTML chỉ tham chiếu tên.
(function () {
    "use strict";
    var KEY = "zb_theme";
    var VALID = ["auto", "light", "dark"];
    var ORDER = ["auto", "light", "dark"];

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

    function saved() {
        var value = null;
        try { value = localStorage.getItem(KEY); } catch (e) { /* riêng tư: bỏ qua */ }
        return value;
    }

    function store(theme) {
        try { localStorage.setItem(KEY, theme); } catch (e) { /* riêng tư */ }
    }

    // Nhãn theo ngôn ngữ của trang — html lang="vi" / "en" do server render.
    function labelFor(theme) {
        var en = document.documentElement.lang.indexOf("en") === 0;
        if (theme === "dark") return en ? "Dark" : "Tối";
        if (theme === "light") return en ? "Light" : "Sáng";
        return en ? "System" : "Hệ thống";
    }

    // Áp chủ đề đã lưu trước khi trang vẽ.
    apply(saved());

    // Component Alpine cho nút ở topbar: x-data="zbTheme" x-text="label"
    // @click="cycle". Bản CSP không cho biểu thức tự do trong HTML, nên toàn
    // bộ vòng lặp auto → sáng → tối → auto sống ở đây.
    document.addEventListener("alpine:init", function () {
        window.Alpine.data("zbTheme", function () {
            return {
                label: "",
                init: function () {
                    this.sync();
                },
                sync: function () {
                    var root = document.documentElement.getAttribute("data-theme");
                    var theme = root === "dark" || root === "light" ? root : "auto";
                    this.label = labelFor(theme);
                },
                cycle: function () {
                    var root = document.documentElement.getAttribute("data-theme");
                    var idx = root === "dark" ? 2 : (root === "light" ? 1 : 0);
                    var next = ORDER[(idx + 1) % 3];
                    store(next);
                    apply(next);
                    this.sync();
                }
            };
        });
    });
})();
