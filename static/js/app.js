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
(function () {
    "use strict";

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
    });
})();
