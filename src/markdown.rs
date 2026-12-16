//! G15 — renderer Markdown thuần Rust, an toàn CSP cho mọi nội dung.
//!
//! Một nguồn duy nhất cho ba nơi: trang xem trước tệp `.md` (xem được khi
//! tắt JS), ô "xem" khi mở trình soạn thảo, và fragment `/doc/preview` khi
//! đang gõ (tệp thường). Tệp E2EE không gửi plaintext lên server nên ô xem
//! khi gõ dùng bản mirror JS trong `doc.js` — cùng tập quy tắc.
//!
//! Nguyên tắc an toàn: **không cho HTML gốc đi qua** — mọi ký tự của nội
//! dung được escape, chỉ các thẻ do chính renderer sinh ra tồn tại. Link /
//! ảnh chỉ nhận `http:`, `https:` hoặc đường dẫn nội bộ bắt đầu `/`; CSP
//! giữ nguyên (script-src 'self') nên nội dung không chạy được script.

use std::fmt::Write as _;

/// Escape một đoạn text cho HTML.
fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

/// URL hợp lệ: http/https, hoặc đường dẫn nội bộ bắt đầu bằng "/" (không
/// chứa scheme). Chặn javascript:, data: và mọi scheme lạ.
fn safe_url(url: &str) -> Option<String> {
    let u = url.trim();
    if u.is_empty() || u.len() > 2048 || u.starts_with('#') {
        return if u.starts_with('#') {
            Some(u.to_owned())
        } else {
            None
        };
    }
    if let Some((scheme, _)) = u.split_once(':') {
        if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
            return Some(u.to_owned());
        }
        return None;
    }
    // Không có scheme: cho phép đường dẫn tương đối / tuyệt đối nội bộ.
    if u.starts_with('/') && !u.starts_with("//") {
        return Some(u.to_owned());
    }
    None
}

/// Render Markdown thành HTML. Đầu vào không tin được — luôn escape.
pub fn render(src: &str) -> String {
    let lines: Vec<&str> = src.lines().collect();
    let mut out = String::with_capacity(src.len() * 2);
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }
        // Hàng rào code: ``` hoặc ~~~.
        if let Some(fence) = fence_marker(trimmed) {
            i += 1;
            let mut code = String::new();
            while i < lines.len() && fence_marker(lines[i].trim()) != Some(fence) {
                code.push_str(lines[i]);
                code.push('\n');
                i += 1;
            }
            i += 1; // bỏ dòng đóng (hoặc hết file)
            let _ = writeln!(
                out,
                "<pre><code>{}</code></pre>",
                esc(code.trim_end_matches('\n'))
            );
            continue;
        }
        // Tiêu đề # … ######.
        if let Some(rest) = heading_of(trimmed) {
            let level = rest.0;
            let _ = writeln!(out, "<h{level}>{}</h{level}>", inline(rest.1));
            i += 1;
            continue;
        }
        // Đường ngang ---, ***, ___.
        if is_hr(trimmed) {
            out.push_str("<hr>\n");
            i += 1;
            continue;
        }
        // Trích dẫn >.
        if trimmed.starts_with('>') {
            let mut inner: Vec<&str> = vec![];
            while i < lines.len() {
                let t = lines[i].trim();
                if let Some(rest) = t.strip_prefix('>') {
                    inner.push(rest.trim_start());
                    i += 1;
                } else {
                    break;
                }
            }
            let _ = writeln!(
                out,
                "<blockquote>{}</blockquote>",
                render(&inner.join("\n"))
            );
            continue;
        }
        // Bảng: dòng có | và dòng kế là |---|---|.
        if trimmed.contains('|') && i + 1 < lines.len() && is_table_sep(lines[i + 1].trim()) {
            i = render_table(&lines, i, &mut out);
            continue;
        }
        // Danh mục -, *, + hoặc 1. 2. …
        if list_marker(trimmed).is_some() {
            i = render_list(&lines, i, &mut out);
            continue;
        }
        // Đoạn văn: gom đến khi gặp dòng trống hoặc đầu khối khác.
        let mut para: Vec<&str> = vec![trimmed];
        i += 1;
        while i < lines.len() {
            let t = lines[i].trim();
            if t.is_empty()
                || fence_marker(t).is_some()
                || heading_of(t).is_some()
                || is_hr(t)
                || t.starts_with('>')
                || list_marker(t).is_some()
                || (t.contains('|') && i + 1 < lines.len() && is_table_sep(lines[i + 1].trim()))
            {
                break;
            }
            para.push(t);
            i += 1;
        }
        let _ = writeln!(out, "<p>{}</p>", inline(&para.join("\n")));
    }
    out
}

/// Marker hàng rào nếu dòng bắt đầu bằng ≥3 dấu ``` / ~~~ (dòng mở có thể
/// kèm tên ngôn ngữ, bị bỏ qua khi render).
fn fence_marker(t: &str) -> Option<char> {
    let c = t.chars().next()?;
    let n = t.chars().take_while(|x| *x == c).count();
    if (c == '`' || c == '~') && n >= 3 {
        Some(c)
    } else {
        None
    }
}

/// (mức + 1, nội dung) nếu là tiêu đề.
fn heading_of(t: &str) -> Option<(usize, &str)> {
    let hashes = t.chars().take_while(|c| *c == '#').count();
    if (1..=6).contains(&hashes) && t[hashes..].starts_with(' ') {
        Some((hashes, t[hashes..].trim()))
    } else {
        None
    }
}

fn is_hr(t: &str) -> bool {
    let c = t.chars().next().unwrap_or(' ');
    (c == '-' || c == '*' || c == '_') && t.chars().count() >= 3 && t.chars().all(|x| x == c)
}

/// ("-", nội dung) cho dòng danh mục; None nếu không phải.
fn list_marker(t: &str) -> Option<(&'static str, &str)> {
    if let Some(rest) = t
        .strip_prefix("- ")
        .or_else(|| t.strip_prefix("* "))
        .or_else(|| t.strip_prefix("+ "))
    {
        return Some(("-", rest.trim()));
    }
    for sep in [". ", ") "] {
        if let Some(digits_end) = t.find(sep) {
            let digits = &t[..digits_end];
            if !digits.is_empty() && digits.len() <= 9 && digits.chars().all(|c| c.is_ascii_digit())
            {
                return Some(("1.", t[digits_end + sep.len()..].trim()));
            }
        }
    }
    None
}

fn is_table_sep(t: &str) -> bool {
    let inner = t.trim_start_matches('|').trim_end_matches('|');
    if inner.trim().is_empty() {
        return false;
    }
    inner.split('|').all(|c| {
        c.trim().chars().all(|x| x == '-' || x == ':' || x == ' ') && c.trim().contains('-')
    })
}

/// Tách một dòng bảng thành ô; bỏ | đầu / cuối.
fn table_cells(t: &str) -> Vec<String> {
    let s = t.trim().trim_start_matches('|').trim_end_matches('|');
    s.split('|').map(|c| c.trim().to_owned()).collect()
}

fn render_table(lines: &[&str], start: usize, out: &mut String) -> usize {
    let head = table_cells(lines[start]);
    let mut i = start + 2; // bỏ dòng phân tách
    let mut rows: Vec<Vec<String>> = vec![];
    while i < lines.len() {
        let t = lines[i].trim();
        if t.is_empty() || !t.contains('|') {
            break;
        }
        rows.push(table_cells(t));
        i += 1;
    }
    let _ = write!(out, "<div class=\"md-table\"><table><thead><tr>");
    for h in &head {
        let _ = write!(out, "<th>{}</th>", inline(h));
    }
    let _ = write!(out, "</tr></thead><tbody>");
    for r in &rows {
        let _ = write!(out, "<tr>");
        for c in r {
            let _ = write!(out, "<td>{}</td>", inline(c));
        }
        let _ = write!(out, "</tr>");
    }
    let _ = writeln!(out, "</tbody></table></div>");
    i
}

/// Danh mục: hỗ trợ lồng nhau theo thụt lề (mỗi cấp 2 khoảng trắng, tối đa
/// 3 cấp). Duyệt bằng stack để không đệ quy quá sâu với văn bản dài; đóng
/// `<li>` trước khi mở danh mục con và khi chuyển mục cùng cấp.
fn render_list(lines: &[&str], start: usize, out: &mut String) -> usize {
    struct Item {
        indent: usize,
        marker: &'static str,
        text: String,
    }
    let mut items: Vec<Item> = vec![];
    let mut i = start;
    while i < lines.len() {
        let raw = lines[i];
        let t = raw.trim_start();
        if t.is_empty() {
            // Dòng trống giữa danh mục: dừng nếu dòng sau không còn là mục.
            if i + 1 < lines.len() && list_marker(lines[i + 1].trim_start()).is_none() {
                break;
            }
            i += 1;
            continue;
        }
        let Some((marker, text)) = list_marker(t) else {
            break;
        };
        items.push(Item {
            indent: raw.len() - t.len(),
            marker,
            text: text.to_owned(),
        });
        i += 1;
    }
    let mut open: Vec<(usize, &'static str)> = vec![]; // (indent, tag)
    let mut li_open = false;
    for it in &items {
        // Lùi cấp: đóng danh mục con, trở về trong <li> của cấp cha.
        while let Some((top, _)) = open.last() {
            if *top > it.indent {
                let (_, tag) = open.pop().unwrap();
                out.push_str("</li>");
                out.push_str(&format!("</{tag}>"));
                li_open = true;
            } else {
                break;
            }
        }
        match open.last() {
            Some((top, _)) if *top == it.indent => {
                if li_open {
                    out.push_str("</li>");
                }
                out.push_str("<li>");
                li_open = true;
                out.push_str(&inline(&it.text));
            }
            _ => {
                // Sâu hơn: danh mục con nằm trong <li> đang mở.
                let tag = if it.marker == "-" { "ul" } else { "ol" };
                out.push_str(&format!("<{tag}><li>"));
                li_open = true;
                out.push_str(&inline(&it.text));
                open.push((it.indent, tag));
            }
        }
    }
    while let Some((_, tag)) = open.pop() {
        out.push_str(&format!("</li></{tag}>"));
    }
    out.push('\n');
    i
}

/// Định dạng nội tuyến: `code`, **đậm**, *nghiêng*, ~~gạch~~, [link](url),
/// ![ảnh](url). Duyệt một lượt, đệ quy cho phần bên trong.
fn inline(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        // `code` — không xử lý gì bên trong.
        if c == '`' {
            if let Some(end) = bytes[i + 1..].iter().position(|x| *x == '`') {
                let code: String = bytes[i + 1..i + 1 + end].iter().collect();
                out.push_str(&format!("<code>{}</code>", esc(&code)));
                i += end + 2;
                continue;
            }
        }
        // ![alt](url)
        if c == '!' && bytes.get(i + 1) == Some(&'[') {
            if let Some((alt, url, next)) = match_link(&bytes, i + 1) {
                if let Some(u) = safe_url(&url) {
                    out.push_str(&format!(
                        "<img src=\"{}\" alt=\"{}\" loading=\"lazy\">",
                        esc(&u),
                        esc(&alt)
                    ));
                    i = next;
                    continue;
                }
            }
        }
        // [text](url)
        if c == '[' {
            if let Some((text, url, next)) = match_link(&bytes, i) {
                if let Some(u) = safe_url(&url) {
                    out.push_str(&format!(
                        "<a href=\"{}\" rel=\"noopener noreferrer\">{}</a>",
                        esc(&u),
                        inline(&text)
                    ));
                    i = next;
                    continue;
                }
            }
        }
        // **đậm**, ~~gạch xoá~~ (dấu kép); *nghiêng* (dấu đơn).
        if c == '*' || c == '~' {
            if bytes.get(i + 1) == Some(&c) {
                if let Some(end) = find_double(&bytes, i + 2, c) {
                    let inner: String = bytes[i + 2..end].iter().collect();
                    let tag = if c == '*' { "strong" } else { "del" };
                    out.push_str(&format!("<{tag}>{}</{tag}>", inline(&inner)));
                    i = end + 2;
                    continue;
                }
            }
            // *nghiêng* — chỉ với dấu * đơn.
            if c == '*' && bytes.get(i + 1).is_some_and(|x| *x != '*') {
                if let Some(end) = find_single(&bytes, i + 1) {
                    let inner: String = bytes[i + 1..end].iter().collect();
                    if !inner.trim().is_empty() {
                        out.push_str(&format!("<em>{}</em>", inline(&inner)));
                        i = end + 1;
                        continue;
                    }
                }
            }
        }
        out.push_str(&esc(&c.to_string()));
        i += 1;
    }
    out
}

/// Tìm cặp đóng ** ~~ bắt đầu từ `from`; trả index của dấu đầu trong cặp.
fn find_double(bytes: &[char], from: usize, delim: char) -> Option<usize> {
    let mut j = from;
    while j + 1 < bytes.len() {
        if bytes[j] == delim && bytes[j + 1] == delim {
            return Some(j);
        }
        j += 1;
    }
    None
}

/// Tìm dấu * đóng (dấu đơn) từ `from`.
fn find_single(bytes: &[char], from: usize) -> Option<usize> {
    let mut j = from;
    while j < bytes.len() {
        if bytes[j] == '*' {
            return Some(j);
        }
        j += 1;
    }
    None
}

/// Bắt cặp [text](url) tại vị trí mở ngoặc; trả (text, url, index sau).
fn match_link(bytes: &[char], open: usize) -> Option<(String, String, usize)> {
    let mut depth = 0;
    let mut close = None;
    for (j, b) in bytes.iter().enumerate().skip(open) {
        match b {
            '[' => depth += 1,
            ']' if depth == 1 => {
                close = Some(j);
                break;
            }
            ']' => depth -= 1,
            _ => {}
        }
    }
    let close = close?;
    if bytes.get(close + 1) != Some(&'(') {
        return None;
    }
    let mut paren = 0;
    let mut end = None;
    for (j, b) in bytes.iter().enumerate().skip(close + 1) {
        match b {
            '(' => paren += 1,
            ')' if paren == 1 => {
                end = Some(j);
                break;
            }
            ')' => paren -= 1,
            _ => {}
        }
    }
    let end = end?;
    let text: String = bytes[open + 1..close].iter().collect();
    let url: String = bytes[close + 2..end].iter().collect();
    if text.contains('[') || url.is_empty() {
        return None;
    }
    Some((text, url, end + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiêu_đề_đoạn_văn_và_đường_ngang() {
        let html = render("# Tiêu đề\n\nĐoạn **đậm** và *nghiêng*.\n\n---");
        assert!(html.contains("<h1>Tiêu đề</h1>"));
        assert!(html.contains("<strong>đậm</strong>"));
        assert!(html.contains("<em>nghiêng</em>"));
        assert!(html.contains("<hr>"));
    }

    #[test]
    fn html_trong_nội_dung_bị_escape_hết() {
        let html = render("<script>alert(1)</script>\n\n<img src=x onerror=alert(2)>");
        assert!(!html.contains("<script>"), "không có thẻ script: {html}");
        assert!(!html.contains("<img"), "không có thẻ img: {html}");
        assert!(html.contains("&lt;script&gt;"));
    }

    #[test]
    fn link_chỉ_nhận_scheme_an_toàn() {
        let html = render(
            "[an toàn](https://example.com) và [ẩn](javascript:alert(1)) và [trong](/app/files)",
        );
        assert!(html.contains("href=\"https://example.com\""));
        assert!(html.contains("href=\"/app/files\""));
        // javascript: không thành link — chỉ còn dạng chữ thoát, không có
        // thuộc tính href nguy hiểm.
        assert!(
            !html.contains("href=\"javascript"),
            "javascript: bị chặn: {html}"
        );
    }

    #[test]
    fn code_hàng_rào_giữ_nguyên_ký_tự() {
        let html = render("```rust\nlet x = \"<b>\";\n```\n");
        assert!(html.contains("<pre><code>let x = &quot;&lt;b&gt;&quot;;</code></pre>"));
        // Code nội tuyến cũng escape.
        assert!(render("dùng `a<b>` nè").contains("<code>a&lt;b&gt;</code>"));
    }

    #[test]
    fn danh_mục_và_lồng_cấp() {
        let html = render("- một\n- hai\n  - hai-một\n- ba\n");
        assert!(html.contains("<ul><li>một</li>"), "cấp đầu: {html}");
        assert!(
            html.contains("<li>hai<ul><li>hai-một</li></ul></li>"),
            "lồng cấp: {html}"
        );
        let ol = render("1. trước\n2. sau\n");
        assert!(ol.contains("<ol><li>trước</li><li>sau</li></ol>"));
    }

    #[test]
    fn trích_dẫn_và_bảng() {
        let html = render("> lời dẫn\n> nhiều dòng\n\n| Cột | Giá |\n| --- | --- |\n| a | 1 |\n");
        assert!(html.contains("<blockquote><p>lời dẫn"));
        assert!(html.contains("<table>"));
        assert!(html.contains("<th>Cột</th>"));
        assert!(html.contains("<td>1</td>"));
    }

    #[test]
    fn ảnh_và_gạch_xoá() {
        let html = render("![mô tả](https://example.com/a.png) và ~~cũ~~");
        assert!(html.contains("<img src=\"https://example.com/a.png\" alt=\"mô tả\""));
        assert!(html.contains("<del>cũ</del>"));
    }

    #[test]
    fn marker_hở_không_hỏng() {
        // ** không đóng, * đơn, [ hở — không panic, chữ vẫn hiện.
        let html = render("đôi ** hở và * đơn và [link hở");
        assert!(html.contains("link hở"));
        assert!(html.contains("đôi"));
        assert!(!html.contains("<strong>"));
        assert!(!html.contains("<a href"));
    }
}
