//! G16 — worker nền: tổng hợp tính sẵn cho bảng lớn + báo cáo định kỳ.
//!
//! aggregate_loop: mỗi 30 giây quét widget trên bảng lớn (theo
//! dash_table_stats), tính lại và lưu dash_aggregates — mở trang chỉ đọc
//! kết quả sẵn, không widget nào quét trực tiếp bảng lớn. Widget trên base
//! E2EE bị bỏ qua: server không tổng hợp nội dung riêng tư.
//!
//! report_loop: mỗi 20 giây nhặt báo cáo đến hạn (đúng giờ UTC của lịch),
//! dựng lại số liệu tại thời điểm gửi, vẽ PNG rồi gửi qua SMTP đã cấu hình.
//! SMTP là relay plaintext (internal postfix / MailHog trong dev) — không
//! thêm dependency TLS; tài liệu nêu rõ giới hạn này.

use anyhow::anyhow;
use chrono::Utc;
use uuid::Uuid;

use crate::dashboards;
use crate::dashboards_export::{self, ChartSpec};
use crate::state::AppState;

/// Ngưỡng lặp của từng worker.
const AGG_INTERVAL: u64 = 30;
const REPORT_INTERVAL: u64 = 20;

pub async fn aggregate_loop(state: AppState) {
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(AGG_INTERVAL)).await;
        if let Err(e) = aggregate_round(&state).await {
            tracing::warn!(%e, "vòng tổng hợp dashboard lỗi");
        }
    }
}

/// Đếm dòng sống và ghi lại `dash_table_stats` cho một bảng (3.11) —
/// dùng đúng `table_live_count` của dashboards (hàm ghi stats từng bị coi
/// dead_code vì chỉ trang web gọi).
async fn refresh_table_stats(state: &AppState, table_id: Uuid) {
    let schema = match state.meta.schema(&state.pool, table_id).await {
        Ok(Some(s)) => s,
        _ => return,
    };
    if let Err(e) = dashboards::table_live_count(&state.pool, &schema).await {
        tracing::warn!(%e, "làm mới stats bảng {table_id} lỗi");
    }
}

async fn aggregate_round(state: &AppState) -> anyhow::Result<()> {
    let widgets = sqlx::query_as::<_, (Uuid, Uuid, serde_json::Value)>(
        "select w.id, t.base_id, w.config from dash_widgets w
         join db_tables t on t.id = (w.config->>'table_id')::uuid
         where w.config ? 'table_id'",
    )
    .fetch_all(&state.pool)
    .await?;
    for (widget_id, base_id, config) in widgets {
        // Base E2EE: server không bao giờ tổng hợp nội dung riêng tư.
        // V2-23: lỗi tra cứu E2EE của một widget không hủy mẻ tổng hợp.
        match crate::e2ee::space_of(&state.pool, "base", base_id).await {
            Ok(Some(_)) => continue,
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(%e, "tra E2EE widget {widget_id} lỗi");
                continue;
            }
        }
        let wc = dashboards::WidgetConfig::parse(&config);
        let Some(tid) = wc.table_id else { continue };
        // 3.11: stats chỉ được ai đó mở trang bảng đó mới refresh —
        // dashboard bảng lớn không ai mở → cached_live_count None vô hạn →
        // widget stale/mất job. Worker tự làm mới khi quá hạn 10 phút.
        let live = match dashboards::cached_live_count(&state.pool, tid).await {
            Ok(Some(n)) => n,
            Ok(None) => {
                refresh_table_stats(&state, tid).await;
                match dashboards::cached_live_count(&state.pool, tid).await {
                    Ok(Some(n)) => n,
                    _ => continue,
                }
            }
            Err(e) => {
                tracing::warn!(%e, "tra stats widget lỗi");
                continue;
            }
        };
        if live < dashboards::LARGE_TABLE {
            continue;
        }
        let row = match dashboards::load_widget(&state.pool, widget_id).await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(%e, "nạp widget {widget_id} lỗi");
                continue;
            }
        };
        let Some(w) = row else { continue };
        match dashboards::compute_widget(&state.pool, &w).await {
            Ok(wd) => {
                if let Err(e) = dashboards::store_aggregates(&state.pool, widget_id, &wd).await {
                    tracing::warn!(%e, "lưu tổng hợp widget {widget_id} lỗi");
                }
            }
            Err(e) => tracing::warn!(%e, "tính widget {widget_id} lỗi"),
        }
    }
    Ok(())
}

pub async fn report_loop(state: AppState) {
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(REPORT_INTERVAL)).await;
        if let Err(e) = report_round(&state).await {
            tracing::warn!(%e, "vòng báo cáo dashboard lỗi");
        }
    }
}

async fn report_round(state: &AppState) -> anyhow::Result<()> {
    let due = dashboards::due_reports(&state.pool, Utc::now())
        .await
        .map_err(|e| anyhow!(e))?;
    for r in due {
        // V2-23: lỗi build của một dashboard không được hủy cả mẻ — trước đây
        // `?` thoát vòng đầu tiên, các báo cáo sau không gửi, và lỗi build lặp
        // mỗi 20 giây không backoff (mark_report chỉ gọi sau SMTP).
        let charts = match build_charts(state, r.dashboard_id).await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(report = %r.id, %e, "build biểu đồ báo cáo lỗi");
                // Ghi lỗi + mốc thử lại: vòng sau chừa ra theo lịch báo cáo.
                mark_report(state, r.id, false, &format!("{e:#}")).await;
                continue;
            }
        };
        let dash_name: String =
            match sqlx::query_scalar::<_, String>("select name from dashboards where id = $1")
                .bind(r.dashboard_id)
                .fetch_optional(&state.pool)
                .await
            {
                Ok(Some(n)) => n,
                Ok(None) => continue,
                Err(e) => {
                    tracing::warn!(report = %r.id, %e, "đọc tên dashboard lỗi");
                    continue;
                }
            };
        let png = dashboards_export::compose_png(&dash_name, &charts);
        let subject = format!("Báo cáo ZentBase — {dash_name}");
        let recipients: Vec<String> = r
            .recipients
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let cfg_host = state.config.smtp_host.clone();
        let cfg_port = state.config.smtp_port;
        let cfg_user = state.config.smtp_user.clone();
        let cfg_pass = state.config.smtp_pass.clone();
        let cfg_from = state.config.smtp_from.clone();
        let rcpt = recipients.clone();
        let subj = subject.clone();
        let dn = dash_name.clone();
        let png2 = png.clone();
        let send: Result<(), String> = tokio::task::spawn_blocking(move || {
            smtp_send(
                &cfg_host, cfg_port, &cfg_user, &cfg_pass, &cfg_from, &rcpt, &subj, &dn, &png2,
            )
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
        match send {
            Ok(()) => {
                mark_report(state, r.id, true, "").await;
            }
            Err(e) => {
                tracing::warn!("gửi báo cáo {dash_name} lỗi: {e}");
                mark_report(state, r.id, false, &e).await;
            }
        }
    }
    Ok(())
}

/// Dựng số liệu mọi widget của dashboard tại thời điểm gửi báo cáo.
/// Bảng lớn dùng kết quả tính sẵn; base E2EE bỏ qua (chú thích trong thư).
async fn build_charts(state: &AppState, dashboard_id: Uuid) -> anyhow::Result<Vec<ChartSpec>> {
    let widgets = dashboards::list_widgets(&state.pool, dashboard_id)
        .await
        .map_err(|e| anyhow!(e))?;
    let dash = dashboards::load_dashboard(&state.pool, dashboard_id)
        .await
        .map_err(|e| anyhow!(e))?
        .ok_or_else(|| anyhow::anyhow!("dashboard không tồn tại"))?;
    let is_e2ee = crate::e2ee::space_of(&state.pool, "base", dash.base_id)
        .await
        .map_err(|e| anyhow!(e))?
        .is_some();
    let mut charts = Vec::new();
    for w in &widgets {
        if is_e2ee {
            continue;
        }
        let wc = dashboards::WidgetConfig::parse(&w.config);
        let mut wd = match dashboards::compute_widget(&state.pool, w).await {
            Ok(wd) => wd,
            // Một widget lỗi không được làm hỏng cả bản báo cáo.
            Err(e) => {
                tracing::warn!(%e, "widget {} tính lỗi", w.id);
                Default::default()
            }
        };
        if let Some(tid) = wc.table_id {
            if let Some(n) = dashboards::cached_live_count(&state.pool, tid)
                .await
                .map_err(|e| anyhow!(e))?
            {
                if n >= dashboards::LARGE_TABLE {
                    if let Some(pre) = dashboards::load_aggregates(&state.pool, w.id)
                        .await
                        .map_err(|e| anyhow!(e))?
                    {
                        wd = pre;
                    }
                }
            }
        }
        let title = if wc.title.is_empty() {
            w.kind.clone()
        } else {
            wc.title.clone()
        };
        charts.push(ChartSpec {
            kind: w.kind.clone(),
            title,
            stat: wd.stat,
            points: wd.points.clone(),
            rows: wd
                .rows
                .iter()
                .map(|p| (p.label.clone(), dashboards::fmt_num(p.value)))
                .collect(),
        });
    }
    Ok(charts)
}

async fn mark_report(state: &AppState, id: Uuid, sent: bool, err: &str) {
    // last_attempt_at ghi ở cả hai nhánh: due_reports dùng nó để chặn thử lại
    // dồn dập khi gửi lỗi (mỗi 20 giây một lần trước đây).
    let sql = if sent {
        "update dash_reports
         set last_sent_at = now(), last_attempt_at = now(), last_error = $2 where id = $1"
    } else {
        "update dash_reports
         set last_attempt_at = now(), last_error = $2 where id = $1"
    };
    let _ = sqlx::query(sql)
        .bind(id)
        .bind(err)
        .execute(&state.pool)
        .await;
}

// ---------- SMTP tối giản (relay plaintext) ----------

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

fn wrap76(s: &str) -> String {
    let mut out = String::new();
    let mut line = 0;
    for c in s.chars() {
        if line == 76 {
            out.push('\n');
            line = 0;
        }
        out.push(c);
        line += 1;
    }
    out
}

pub fn strip_diacritics(s: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    s.nfd().filter(|c| c.is_ascii()).collect()
}

/// Giá trị an toàn cho header thư (From/To/Subject): CR/LF bị chèn lệnh SMTP
/// hoặc tách header — lọc trước khi đưa vào thân thư DATA. Lệnh MAIL/RCPT
/// đã lọc ở smtp_session; đây là lớp thứ hai cho phần header của DATA.
pub fn smtp_header_value(s: &str) -> String {
    s.chars().filter(|c| *c != '\r' && *c != '\n').collect()
}

/// Gửi báo cáo dashboard: body multipart (thư giới thiệu + ảnh PNG) qua đúng
/// phiên SMTP dùng chung ở dưới. Trả Err với chuỗi lỗi hiển thị được.
#[allow(clippy::too_many_arguments)] // tham số SMTP rõ nghĩa hơn struct một lần dùng
pub fn smtp_send(
    host: &str,
    port: u16,
    user: &str,
    pass: &str,
    from: &str,
    to: &[String],
    subject: &str,
    dash_name: &str,
    png: &[u8],
) -> Result<(), String> {
    let boundary = "zb16-report";
    let subject_ascii = strip_diacritics(subject);
    let date = Utc::now().to_rfc2822();
    let from_hdr = smtp_header_value(from);
    let to_hdr = smtp_header_value(&to.join(", "));
    let mut body = String::new();
    body.push_str(&format!("From: ZentBase <{from_hdr}>\r\n"));
    body.push_str(&format!("To: {to_hdr}\r\n"));
    body.push_str(&format!("Subject: {subject_ascii}\r\n"));
    body.push_str(&format!("Date: {date}\r\n"));
    body.push_str("MIME-Version: 1.0\r\n");
    body.push_str(&format!(
        "Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\r\n"
    ));
    body.push_str(&format!(
        "--{boundary}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n"
    ));
    body.push_str(&format!(
        "Báo cáo dashboard \"{dash_name}\" với số liệu tại thời điểm gửi ({date}).\r\n\
         Ảnh đính kèm là toàn bộ widget ở thời điểm đó.\r\n\
         Bảng riêng tư (E2EE) không kèm số liệu ở server.\r\n\r\n"
    ));
    body.push_str(&format!(
        "--{boundary}\r\nContent-Type: image/png; name=\"dashboard.png\"\r\n"
    ));
    body.push_str("Content-Transfer-Encoding: base64\r\n");
    body.push_str("Content-Disposition: attachment; filename=\"dashboard.png\"\r\n\r\n");
    body.push_str(&wrap76(&b64(png)));
    body.push_str(&format!("\r\n\r\n--{boundary}--\r\n"));
    smtp_session(host, port, user, pass, from, to, &body)
}

/// Một phiên SMTP plaintext: EHLO → (AUTH PLAIN) → MAIL/RCTP/DATA → QUIT.
/// G17 dùng chung cho thư báo cáo và thư của hành động rule; `body` là nội
/// dung DATA đã dựng sẵn (header + thân thư).
pub fn smtp_session(
    host: &str,
    port: u16,
    user: &str,
    pass: &str,
    from: &str,
    to: &[String],
    body: &str,
) -> Result<(), String> {
    if host.is_empty() {
        return Err("SMTP chưa cấu hình (ZB_SMTP_HOST trống)".into());
    }
    if to.is_empty() {
        return Err("danh sách người nhận rỗng".into());
    }
    use std::io::{BufRead, Write};
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let stream = std::net::TcpStream::connect((host, port))
        .map_err(|e| format!("kết nối {host}:{port}: {e}"))?;
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(15)))
        .ok();
    stream
        .set_write_timeout(Some(std::time::Duration::from_secs(15)))
        .ok();
    let _ = stream.set_nodelay(true);
    let mut reader = std::io::BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
    let mut writer = stream;

    fn read_code(
        reader: &mut std::io::BufReader<std::net::TcpStream>,
        deadline: std::time::Instant,
    ) -> Result<u16, String> {
        let mut line = String::new();
        loop {
            line.clear();
            let n = match reader.read_line(&mut line) {
                Ok(n) => n,
                // EAGAIN (11): sink đang bận dây khác — thử lại sau chốc lát.
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if std::time::Instant::now() > deadline {
                        return Err("quá 20 giây chờ SMTP".into());
                    }
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    continue;
                }
                Err(e) => return Err(e.to_string()),
            };
            if n == 0 {
                return Err("server đóng kết nối".into());
            }
            let code: u16 = line
                .get(..3)
                .unwrap_or("")
                .parse()
                .map_err(|_| format!("phản hồi lạ: {line}"))?;
            if line.len() < 5 || !line[3..4].eq("-") {
                return Ok(code);
            }
        }
    }

    macro_rules! cmd {
        ($line:expr) => {{
            // Chuẩn SMTP: mọi lệnh kết thúc bằng CRLF.
            writer
                .write_all(format!("{}\r\n", $line).as_bytes())
                .map_err(|e| e.to_string())?;
            writer.flush().map_err(|e| e.to_string())?;
        }};
    }

    let greet = read_code(&mut reader, deadline)?;
    if greet != 220 {
        return Err(format!("chào SMTP mã {greet}"));
    }
    cmd!("EHLO zentbase");
    let ehlo = read_code(&mut reader, deadline)?;
    if ![250u16, 251].contains(&ehlo) {
        return Err(format!("EHLO mã {ehlo}"));
    }
    if !user.is_empty() {
        let creds = b64(format!("\0{user}\0{pass}").as_bytes());
        cmd!(format!("AUTH PLAIN {creds}"));
        let auth = read_code(&mut reader, deadline)?;
        if auth != 235 {
            return Err(format!("AUTH mã {auth}"));
        }
    }
    // Chặn SMTP command injection: CR/LF trong địa chỉ sẽ chèn lệnh extra.
    let from: String = from.chars().filter(|c| *c != '\r' && *c != '\n').collect();
    cmd!(format!("MAIL FROM:<{from}>"));
    let m = read_code(&mut reader, deadline)?;
    if m != 250 {
        return Err(format!("MAIL FROM mã {m}"));
    }
    for t in to {
        let t: String = t.chars().filter(|c| *c != '\r' && *c != '\n').collect();
        cmd!(format!("RCPT TO:<{t}>"));
        let r = read_code(&mut reader, deadline)?;
        if ![250u16, 251].contains(&r) {
            return Err(format!("RCPT {t} mã {r}"));
        }
    }
    cmd!("DATA");
    let d = read_code(&mut reader, deadline)?;
    if d != 354 {
        return Err(format!("DATA mã {d}"));
    }
    // SMTP dot-stuffing: dòng bắt đầu bằng '.' phải nhân đôi thành '..' để
    // server không nhầm là kết thúc DATA (base64 có thể rơi đúng chỗ đó).
    let stuffed: Vec<u8> = body
        .as_bytes()
        .iter()
        .copied()
        .scan(true, |bol, b| {
            let at_bol = *bol;
            *bol = b == b'\n';
            Some(if at_bol && b == b'.' {
                vec![b'.', b'.']
            } else {
                vec![b]
            })
        })
        .flatten()
        .collect();
    for chunk in stuffed.chunks(900) {
        writer.write_all(chunk).map_err(|e| e.to_string())?;
    }
    writer.write_all(b"\r\n.\r\n").map_err(|e| e.to_string())?;
    writer.flush().map_err(|e| e.to_string())?;
    let sent = read_code(&mut reader, deadline)?;
    if sent != 250 {
        return Err(format!("server từ chối DATA mã {sent}"));
    }
    let _ = writeln!(writer, "QUIT");
    let _ = writer.flush();
    Ok(())
}
