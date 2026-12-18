//! G16 — xuất dashboard: gom số liệu mọi widget thành một canvas PNG vẽ
//! tay bằng image crate (không thư viện chart ngoài), PDF là bao bọc
//! tối giản chứa đúng canvas đó — số liệu khớp thời điểm xuất.
//!
//! Chữ vẽ bằng micro-font 3x5 tự nhúng (đủ A–Z, 0–9, dấu thường dùng);
//! tiếng Việt bỏ dấu về ASCII bằng unicode-normalization trước khi vẽ.

use crate::dashboards::Point;

pub struct ChartSpec {
    pub kind: String,
    pub title: String,
    pub stat: f64,
    pub points: Vec<Point>,
    /// Bảng top-N đã format: (nhãn, giá trị hiển thị).
    pub rows: Vec<(String, String)>,
}

// Canvas + bảng màu giống SVG server.
const W: i32 = 1000;
const ROW_H: i32 = 250;
const PAD: i32 = 24;
const INK: [u8; 3] = [24, 26, 32];
const MUTED: [u8; 3] = [110, 116, 128];
const LINE: [u8; 3] = [222, 226, 232];
const BG: [u8; 3] = [255, 255, 255];
const ACCENT: [u8; 3] = [37, 99, 235];
const COLORS: [[u8; 3]; 10] = [
    [225, 29, 72],
    [217, 119, 6],
    [202, 138, 4],
    [22, 163, 74],
    [13, 148, 136],
    [8, 145, 178],
    [37, 99, 235],
    [124, 58, 237],
    [219, 39, 119],
    [101, 163, 13],
];

// ---- micro font 3x5: mỗi glyph là 5 hàng, 3 bit (bit trái = cột trái) ----
fn glyph(c: char) -> Option<[u8; 5]> {
    Some(match c {
        ' ' => [0, 0, 0, 0, 0],
        'A' => [0b010, 0b101, 0b111, 0b101, 0b101],
        'B' => [0b110, 0b101, 0b110, 0b101, 0b110],
        'C' => [0b011, 0b100, 0b100, 0b100, 0b011],
        'D' => [0b110, 0b101, 0b101, 0b101, 0b110],
        'E' => [0b111, 0b100, 0b110, 0b100, 0b111],
        'F' => [0b111, 0b100, 0b110, 0b100, 0b100],
        'G' => [0b011, 0b100, 0b101, 0b101, 0b011],
        'H' => [0b101, 0b101, 0b111, 0b101, 0b101],
        'I' => [0b111, 0b010, 0b010, 0b010, 0b111],
        'J' => [0b001, 0b001, 0b001, 0b101, 0b010],
        'K' => [0b101, 0b101, 0b110, 0b101, 0b101],
        'L' => [0b100, 0b100, 0b100, 0b100, 0b111],
        'M' => [0b101, 0b111, 0b111, 0b101, 0b101],
        'N' => [0b110, 0b101, 0b101, 0b101, 0b101],
        'O' => [0b010, 0b101, 0b101, 0b101, 0b010],
        'P' => [0b110, 0b101, 0b110, 0b100, 0b100],
        'Q' => [0b010, 0b101, 0b101, 0b111, 0b011],
        'R' => [0b110, 0b101, 0b110, 0b101, 0b101],
        'S' => [0b011, 0b100, 0b010, 0b001, 0b110],
        'T' => [0b111, 0b010, 0b010, 0b010, 0b010],
        'U' => [0b101, 0b101, 0b101, 0b101, 0b011],
        'V' => [0b101, 0b101, 0b101, 0b101, 0b010],
        'W' => [0b101, 0b101, 0b111, 0b111, 0b101],
        'X' => [0b101, 0b101, 0b010, 0b101, 0b101],
        'Y' => [0b101, 0b101, 0b010, 0b010, 0b010],
        'Z' => [0b111, 0b001, 0b010, 0b100, 0b111],
        '0' => [0b111, 0b101, 0b101, 0b101, 0b111],
        '1' => [0b010, 0b110, 0b010, 0b010, 0b111],
        '2' => [0b110, 0b001, 0b010, 0b100, 0b111],
        '3' => [0b111, 0b001, 0b011, 0b001, 0b111],
        '4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        '5' => [0b111, 0b100, 0b110, 0b001, 0b111],
        '6' => [0b011, 0b100, 0b111, 0b101, 0b111],
        '7' => [0b111, 0b001, 0b010, 0b010, 0b010],
        '8' => [0b111, 0b101, 0b111, 0b101, 0b111],
        '9' => [0b111, 0b101, 0b111, 0b001, 0b110],
        '.' => [0, 0, 0, 0, 0b010],
        ',' => [0, 0, 0, 0b010, 0b100],
        ':' => [0, 0b010, 0, 0b010, 0],
        '-' => [0, 0, 0b111, 0, 0],
        '/' => [0b001, 0b001, 0b010, 0b100, 0b100],
        '%' => [0b101, 0b001, 0b010, 0b100, 0b101],
        '(' => [0b001, 0b010, 0b010, 0b010, 0b001],
        ')' => [0b100, 0b010, 0b010, 0b010, 0b100],
        '+' => [0, 0b010, 0b111, 0b010, 0],
        '#' => [0b101, 0b111, 0b101, 0b111, 0b101],
        _ => return None,
    })
}

/// Bỏ dấu tiếng Việt → ASCII (đuppercase) trước khi vẽ.
fn to_drawable(s: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    s.chars()
        .map(|c| match c {
            'đ' => 'd',
            'Đ' => 'D',
            other => other,
        })
        .collect::<String>()
        .nfd()
        .filter(|c| c.is_ascii())
        .flat_map(|c| c.to_uppercase())
        .collect()
}

struct Canvas {
    buf: image::RgbImage,
}

impl Canvas {
    fn new(h: i32) -> Self {
        Canvas {
            buf: image::RgbImage::from_pixel(W as u32, h as u32, BG.into()),
        }
    }
    fn px(&mut self, x: i32, y: i32, c: [u8; 3]) {
        if x >= 0 && y >= 0 && x < W && y < self.buf.height() as i32 {
            self.buf.put_pixel(x as u32, y as u32, c.into());
        }
    }
    fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: [u8; 3]) {
        for dy in 0..h.max(0) {
            for dx in 0..w.max(0) {
                self.px(x + dx, y + dy, c);
            }
        }
    }
    fn hline(&mut self, x0: i32, x1: i32, y: i32, c: [u8; 3]) {
        for x in x0..=x1 {
            self.px(x, y, c);
            self.px(x, y + 1, c);
        }
    }
    /// Vẽ chuỗi 3x5 phóng 2x (6x10/ ký tự), trả vị trí x tiếp theo.
    fn text(&mut self, x: i32, y: i32, s: &str, c: [u8; 3]) -> i32 {
        let mut cx = x;
        for ch in to_drawable(s).chars() {
            if let Some(g) = glyph(ch) {
                for (row, bits) in g.iter().enumerate() {
                    for col in 0..3 {
                        if bits & (0b100 >> col) != 0 {
                            self.rect(cx + col * 2, y + row as i32 * 2, 2, 2, c);
                        }
                    }
                }
            }
            cx += 8;
        }
        cx
    }
    fn text_width(s: &str) -> i32 {
        to_drawable(s).chars().count() as i32 * 8
    }
}

fn strip_diacritics_in(s: &str) -> String {
    to_drawable(s)
}

fn title_line(c: &mut Canvas, y: i32, name: &str) {
    c.text(PAD, y + 6, &format!("ZENTBASE - {name}"), INK);
    c.hline(PAD, W - PAD, y + 34, LINE);
}

/// Vẽ một widget vào hàng `row` của canvas.
fn draw_chart(c: &mut Canvas, row: i32, ch: &ChartSpec) {
    let y0 = PAD + 46 + row * ROW_H;
    if y0 + ROW_H > c.buf.height() as i32 {
        return;
    }
    let title = if ch.title.is_empty() {
        ch.kind.clone()
    } else {
        ch.title.clone()
    };
    c.text(PAD, y0, &strip_diacritics_in(&title), INK);
    let body = y0 + 26;
    let plot_w = W - PAD * 2 - 8;
    let plot_h = ROW_H - 60;
    match ch.kind.as_str() {
        "stat" => {
            let big = crate::dashboards::fmt_num(ch.stat);
            // số to: vẽ chuỗi 3x5 phóng 6x (18x30/ký tự)
            let mut cx = PAD + 8;
            for gch in to_drawable(&big).chars() {
                if let Some(g) = glyph(gch) {
                    for (r, bits) in g.iter().enumerate() {
                        for col in 0..3 {
                            if bits & (0b100 >> col) != 0 {
                                c.rect(cx + col * 6, body + r as i32 * 6, 6, 6, ACCENT);
                            }
                        }
                    }
                }
                cx += 24;
            }
        }
        "bar" => {
            let max = ch
                .points
                .iter()
                .map(|p| p.value)
                .fold(0.0f64, f64::max)
                .max(1.0);
            let n = ch.points.len().max(1) as i32;
            let slot = plot_w / n;
            let bw = (slot * 2 / 3).max(8);
            c.hline(PAD, W - PAD, body + plot_h, LINE);
            for (i, p) in ch.points.iter().enumerate() {
                let x = PAD + 8 + i as i32 * slot + (slot - bw) / 2;
                let h = ((p.value / max) * plot_h as f64).max(3.0) as i32;
                c.rect(x, body + plot_h - h, bw, h, COLORS[i % 10]);
                let lbl = truncate_ascii(&p.label, (slot / 8).max(4) as usize);
                c.text(x, body + plot_h + 8, &lbl, MUTED);
            }
        }
        "hbar" => {
            let max = ch
                .points
                .iter()
                .map(|p| p.value)
                .fold(0.0f64, f64::max)
                .max(1.0);
            let lh = 18;
            for (i, p) in ch.points.iter().enumerate() {
                let y = body + i as i32 * (lh + 8);
                if y + lh > body + plot_h {
                    break;
                }
                let lbl = truncate_ascii(&p.label, 22);
                let tw = Canvas::text_width(&lbl) + 8;
                c.text(PAD, y + 4, &lbl, INK);
                let bw = ((p.value / max) * (plot_w - tw - 100) as f64).max(4.0) as i32;
                c.rect(PAD + tw, y, bw, lh, COLORS[i % 10]);
                c.text(
                    PAD + tw + bw + 8,
                    y + 4,
                    &crate::dashboards::fmt_num(p.value),
                    MUTED,
                );
            }
        }
        "time" => {
            let max = ch
                .points
                .iter()
                .map(|p| p.value)
                .fold(0.0f64, f64::max)
                .max(1.0);
            let n = ch.points.len().max(2);
            let step = plot_w as f64 / (n - 1) as f64;
            c.hline(PAD, W - PAD, body + plot_h, LINE);
            let mut prev: Option<(i32, i32)> = None;
            for (i, p) in ch.points.iter().enumerate() {
                let x = (PAD + 8) as f64 + i as f64 * step;
                let y = (body + plot_h) as f64 - ((p.value / max) * plot_h as f64).max(3.0);
                if let Some((px, py)) = prev {
                    draw_line(c, px, py, x as i32, y as i32, ACCENT);
                }
                c.rect(x as i32 - 4, y as i32 - 4, 8, 8, ACCENT);
                if i == 0 || i == n - 1 || n <= 8 {
                    let lbl = truncate_ascii(&p.label, 8);
                    c.text(
                        x as i32 - Canvas::text_width(&lbl) / 2,
                        body + plot_h + 8,
                        &lbl,
                        MUTED,
                    );
                }
                prev = Some((x as i32, y as i32));
            }
        }
        "pie" => {
            let total = ch.stat.max(1.0);
            let cx = PAD + 110;
            let cy = body + plot_h / 2;
            let r = (plot_h / 2 - 6).max(20);
            let mut a0 = -std::f64::consts::FRAC_PI_2;
            for (i, p) in ch.points.iter().enumerate() {
                let frac = (p.value / total).clamp(0.0, 1.0);
                let a1 = a0 + frac * std::f64::consts::TAU;
                fill_sector(c, cx, cy, r, a0, a1, COLORS[i % 10]);
                let ly = body + 8 + i as i32 * 22;
                if ly + 12 > body + plot_h {
                    break;
                }
                c.rect(PAD + 240, ly, 12, 12, COLORS[i % 10]);
                let pct = format!(
                    "{} - {} ({}%)",
                    truncate_ascii(&p.label, 18),
                    crate::dashboards::fmt_num(p.value),
                    (frac * 100.0).round() as i64
                );
                c.text(PAD + 260, ly + 2, &pct, INK);
                a0 = a1;
            }
        }
        "table" => {
            c.hline(PAD, W - PAD, body + 4, LINE);
            for (i, (lbl, val)) in ch.rows.iter().enumerate() {
                let y = body + 14 + i as i32 * 24;
                if y + 16 > body + plot_h {
                    break;
                }
                let rank = format!("{}.", i + 1);
                c.text(PAD, y, &rank, MUTED);
                c.text(PAD + 40, y, &truncate_ascii(lbl, 40), INK);
                let vx = W - PAD - 8 - Canvas::text_width(val);
                c.text(vx, y, val, INK);
            }
        }
        _ => {}
    }
}

fn draw_line(c: &mut Canvas, x0: i32, y0: i32, x1: i32, y1: i32, color: [u8; 3]) {
    let dx = (x1 - x0).abs();
    let dy = (y1 - y0).abs();
    let steps = dx.max(dy).max(1);
    for s in 0..=steps {
        let t = s as f32 / steps as f32;
        let x = x0 as f32 + (x1 - x0) as f32 * t;
        let y = y0 as f32 + (y1 - y0) as f32 * t;
        c.rect(x as i32 - 1, y as i32 - 1, 3, 3, color);
    }
}

fn fill_sector(c: &mut Canvas, cx: i32, cy: i32, r: i32, a0: f64, a1: f64, color: [u8; 3]) {
    // Quét từng pixel trong bounding box — đủ nhanh cho một lần xuất.
    let steps = ((a1 - a0).abs() * 180.0 / std::f64::consts::PI).ceil() as i32;
    for s in 0..steps.max(1) {
        let a = a0 + (a1 - a0) * s as f64 / steps.max(1) as f64;
        for rr in (r / 3).max(1)..=r {
            let x = cx as f64 + rr as f64 * a.cos();
            let y = cy as f64 + rr as f64 * a.sin();
            c.rect(x as i32 - 1, y as i32 - 1, 3, 3, color);
        }
    }
}

fn truncate_ascii(s: &str, max: usize) -> String {
    let t = strip_diacritics_in(s);
    if t.chars().count() <= max {
        t
    } else {
        let cut: String = t.chars().take(max.saturating_sub(1)).collect();
        format!("{cut}-")
    }
}

/// Vẽ toàn bộ dashboard thành PNG bytes.
pub fn compose_png(name: &str, charts: &[ChartSpec]) -> Vec<u8> {
    let h = PAD * 2 + 46 + (charts.len().max(1) as i32) * ROW_H;
    let mut c = Canvas::new(h);
    title_line(&mut c, PAD, name);
    for (i, ch) in charts.iter().enumerate() {
        draw_chart(&mut c, i as i32, ch);
    }
    let mut out = Vec::new();
    image::DynamicImage::ImageRgb8(c.buf)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("encode PNG dashboard");
    out
}

/// PDF tối giản một trang chứa đúng canvas PNG đó (ảnh nhúng không nén).
pub fn compose_pdf(name: &str, charts: &[ChartSpec]) -> Vec<u8> {
    // Vẽ lại canvas để lấy raw RGB — PDF nhúng ảnh không nén cho đơn giản,
    // tránh thêm dependency nén; dung lượng chấp nhận được cho báo cáo.
    let h = PAD * 2 + 46 + (charts.len().max(1) as i32) * ROW_H;
    let mut c = Canvas::new(h);
    title_line(&mut c, PAD, name);
    for (i, ch) in charts.iter().enumerate() {
        draw_chart(&mut c, i as i32, ch);
    }
    let raw = c.buf.as_raw();
    let pw = c.buf.width();
    let ph = c.buf.height();

    let content = format!("q {pw} 0 0 {ph} 0 0 cm /Im0 Do Q");
    let mut objs: Vec<Vec<u8>> = vec![];
    objs.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    objs.push(b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec());
    objs.push(
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {pw} {ph}] \
             /Resources << /XObject << /Im0 4 0 R >> >> /Contents 5 0 R >>"
        )
        .into_bytes(),
    );
    let mut img = Vec::new();
    img.extend_from_slice(
        format!(
            "<< /Type /XObject /Subtype /Image /Width {pw} /Height {ph} \
             /ColorSpace /DeviceRGB /BitsPerComponent 8 /Length {} >>\nstream\n",
            raw.len()
        )
        .as_bytes(),
    );
    img.extend_from_slice(raw);
    img.extend_from_slice(b"\nendstream");
    objs.push(img);
    let mut cs = Vec::new();
    cs.extend_from_slice(format!("<< /Length {} >>\nstream\n", content.len()).as_bytes());
    cs.extend_from_slice(content.as_bytes());
    cs.extend_from_slice(b"\nendstream");
    objs.push(cs);

    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut byte_pos = vec![];
    for (i, o) in objs.iter().enumerate() {
        byte_pos.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        pdf.extend_from_slice(o);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let startxref = pdf.len();
    pdf.extend_from_slice(b"xref\n0 ");
    pdf.extend_from_slice(format!("{}\n", objs.len() + 1).as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for pos in byte_pos {
        pdf.extend_from_slice(format!("{pos:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{startxref}\n%%EOF\n",
            objs.len() + 1
        )
        .as_bytes(),
    );
    pdf
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(kind: &str, points: Vec<(String, f64)>) -> ChartSpec {
        ChartSpec {
            kind: kind.into(),
            title: format!("Bieu do {kind}"),
            stat: points.iter().map(|(_, v)| v).sum(),
            points: points
                .into_iter()
                .map(|(l, v)| Point { label: l, value: v })
                .collect(),
            rows: vec![("Nhom A".into(), "1.2".into())],
        }
    }

    #[test]
    fn png_khong_trang_va_co_muc() {
        let png = compose_png(
            "Bao cao tuan",
            &[
                spec("bar", vec![("A".into(), 3.0), ("B".into(), 9.0)]),
                spec("time", vec![("01".into(), 5.0), ("02".into(), 7.0)]),
                spec("stat", vec![]),
                spec("pie", vec![("X".into(), 60.0), ("Y".into(), 40.0)]),
                spec("table", vec![]),
                spec("hbar", vec![("Danh muc dai ten".into(), 12.0)]),
            ],
        );
        assert!(png.len() > 1000);
        // header PNG
        assert_eq!(&png[..8], &b"\x89PNG\r\n\x1a\n"[..]);
        let img = image::load_from_memory(&png).unwrap();
        let l = img.to_luma8();
        let mut hist = [0usize; 256];
        for p in l.pixels() {
            hist[p[0] as usize] += 1;
        }
        let non_white = 1.0 - hist[255] as f32 / (l.width() * l.height()) as f32;
        assert!(non_white > 0.02, "PNG gần như trắng: {non_white}");
    }

    #[test]
    fn pdf_co_cau_truc_dung() {
        let pdf = compose_pdf("Bao cao", &[spec("bar", vec![("A".into(), 2.0)])]);
        assert!(pdf.starts_with(b"%PDF-1.4"));
        assert!(pdf.windows(5).any(|w| w == b"%%EOF"));
        assert!(pdf.windows(10).any(|w| w == b"/Type /Cat"));
    }

    #[test]
    fn bo_dau_tieng_viet() {
        assert_eq!(to_drawable("Doanh thu quý"), "DOANH THU QUY");
        assert_eq!(to_drawable("Đà Nẵng"), "DA NANG");
    }
}
