// ZentBase — script chung của ứng dụng.
// Xác nhận trước khi submit các biểu mẫu nguy hiểm: chuyển từ onsubmit inline
// (bị CSP chặn từ G11) sang listener ủy quyền theo thuộc tính data-confirm.
// Không eval, không inline — mọi script nằm trong tệp tĩnh của chính hệ thống.
(function () {
    "use strict";
    document.addEventListener("submit", function (ev) {
        var form = ev.target && ev.target.closest ? ev.target.closest("form[data-confirm]") : null;
        if (form && !window.confirm(form.getAttribute("data-confirm"))) {
            ev.preventDefault();
        }
    });
})();
