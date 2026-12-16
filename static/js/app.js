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
    // G18 — chọn toàn bộ mã mời federation khi bấm vào ô mã (bên ngoài
    // Alpine: listener ủy quyền một dòng, không cần component).
    document.addEventListener("click", function (ev) {
        var el = ev.target.closest("[data-select-all]");
        if (el) {
            el.focus();
            el.select();
        }
    });
})();
