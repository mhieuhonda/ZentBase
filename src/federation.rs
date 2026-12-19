//! G18 — chia sẻ liên máy chủ (federation): hai ZentBase chia sẻ tệp / bảng
//! cho nhau không qua dịch vụ trung gian nào.
//!
//! Mô hình tin cậy:
//!
//! * Mỗi máy chủ có một cặp khoá **Ed25519** sinh lần đầu dùng và lưu duy nhất
//!   một hàng trong `fed_node_key`. Khoá công khai công bố tại
//!   `/.well-known/zentbase` cùng phiên bản và định danh nút.
//! * Chỉ hoạt động với **máy chủ đã khai báo lẫn nhau** (`fed_peers`): khoá
//!   công khai bên kia được ghim ngay khi khai báo; mọi yêu cầu liên máy chủ
//!   phải kèm chữ ký Ed25519 khớp khoá đã ghim và có dấu thời gian còn tươi —
//!   không máy chủ lạ tự kết nối được.
//! * Chia sẻ qua **liên kết có chữ ký**: bên phát sinh ký payload mời (bảng
//!   hoặc tệp, chế độ chỉ đọc) bằng khoá riêng của mình; bên nhận kiểm tra
//!   chữ ký trước khi chấp nhận, rồi mới dựng bản sao lưu (mirror) chỉ đọc.
//! * **Phiên bản lớn phải khớp** — khác major từ chối kèm thông báo rõ, ở cả
//!   hai chiều: khi chấp nhận mời và ở mọi đầu API liên máy chủ.
//! * **Nội dung E2EE không federate**: bảng trong base E2EE và tệp trong
//!   không gian E2EE bị từ chối ngay khi tạo share; payload mời cũng khai
//!   đích danh `e2ee: false`.
//! * **Đồng bộ trạng thái hai chiều** trên worker nền: bên nhận kéo delta
//!   bản ghi mỗi vòng quét; thu hồi bên phát sinh lan tới bên nhận trong ~1
//!   phút (gỡ mirror + thông báo); bên nhận tự gỡ thì báo ngược cho bên phát
//!   sinh qua `/fed/v1/shares/{id}/unsubscribe`.
//! * Mọi giao dịch (khai báo, tạo / thu hồi / chấp nhận / gỡ share, lần đồng
//!   bộ lỗi) đều ghi **audit log ở cả hai đầu**.
//!
//! Bảng mirror là bảng cục bộ bình thường nhưng bị khoá ghi: tồn tại của hàng
//! `fed_inbound_shares` chính là dấu chỉ đọc — mọi đường ghi dữ liệu tra
//! trước khi chạm bảng (xem `ensure_table_writable` / `ensure_file_writable`).

use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::request::Parts;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Redirect, Response};
use axum::routing::{delete, get, post};
use axum::Router;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use sqlx::AssertSqlSafe;
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::audit;
use crate::authz::{self, CurrentUser};
use crate::error::AppError;
use crate::state::AppState;
use crate::templates::{
    FedInboundView, FedInviteTemplate, FedPeerView, FedShareView, HtmlTemplate, UserView,
};

/// Phiên bản giao thức liên máy chủ — tăng khi đổi hình dạng wire API.
const WIRE_VERSION: u8 = 1;
/// Mã mời sống 7 ngày; quá hạn bên nhận phải xin mời mới.
const INVITE_TTL_DAYS: i64 = 7;
/// Chữ ký request hợp lệ trong ±5 phút — chống replay, dung sai lệch đồng hồ.
const SIGNATURE_FRESHNESS_SECS: i64 = 300;
/// Worker quét mỗi 20 giây — thu hồi lan tới trong ~1 phút như tiêu chí G18.
pub const SYNC_INTERVAL_SECS: u64 = 20;
/// Số bản ghi mỗi lần kéo delta (phân trang theo (modified_at, id)).
const SYNC_BATCH: i64 = 200;
/// Trần tổng bản ghi mỗi vòng đồng bộ — bảng rất lớn tự chia thành nhiều vòng.
const SYNC_MAX_PER_ROUND: usize = 5000;
/// Mốc con trỏ "chưa đồng bộ gì" — epoch an toàn cho timestamptz PG.
const EPOCH_CURSOR: chrono::DateTime<chrono::Utc> = chrono::DateTime::<chrono::Utc>::UNIX_EPOCH;

/// Một dòng delta bản ghi: id + hai mốc thời gian + trạng thái thùng rác +
/// toàn bộ giá trị trường đã gộp (cột riêng + JSONB) thành một JSON.
type DeltaRow = (
    Uuid,
    chrono::DateTime<chrono::Utc>,
    chrono::DateTime<chrono::Utc>,
    Option<chrono::DateTime<chrono::Utc>>,
    Option<chrono::DateTime<chrono::Utc>>,
    Value,
);

// ---------- base64 (RFC 4648, bảng URL-safe, không đệm) ----------

const B64_URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Mã hoá bytes thành base64 URL-safe không đệm — an toàn cho URL và form.
pub fn b64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(B64_URL_ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(B64_URL_ALPHABET[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(B64_URL_ALPHABET[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(B64_URL_ALPHABET[n as usize & 63] as char);
        }
    }
    out
}

/// Đổi ngược base64 URL-safe; None khi chuỗi chứa ký tự lạ.
pub fn unb64(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits = 0u32;
    for ch in s.bytes() {
        if ch == b'=' {
            break;
        }
        let v = B64_URL_ALPHABET.iter().position(|&a| a == ch)? as u32;
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

// ---------- khoá nút ----------

/// Cặp khoá Ed25519 của máy chủ này, nạp từ DB (sinh lần đầu nếu chưa có).
pub struct NodeKey {
    pub instance_id: Uuid,
    key: SigningKey,
}

impl NodeKey {
    /// Khoá công khai dạng base64 — công bố ở well-known và dùng để bên kia ghim.
    pub fn public_b64(&self) -> String {
        b64(&self.key.verifying_key().to_bytes())
    }
}

/// Nạp (hoặc sinh lần đầu) khoá nút. Singleton `fed_node_key` chỉ có một hàng.
/// Seed lưu DB dưới dạng đã bọc khi có ZB_FED_SEED_KEY (mặc định khi dựng mới)
/// — hex thô chỉ đọc lại được khi đó là bản cũ chưa nâng cấp; gặp bản cũ thì
/// nâng cấp sang dạng bọc ngay trong lần đọc đầu tiên.
pub async fn node_key(pool: &PgPool) -> Result<NodeKey, AppError> {
    let wrap_key = fed_wrap_key();
    let row: Option<(Uuid, String)> =
        sqlx::query_as("select instance_id, seed from fed_node_key where id = 1")
            .fetch_optional(pool)
            .await?;
    if let Some((instance_id, seed_hex)) = row {
        // Dạng bọc: "wrapped:" + hex(HMAC(k, seed)) — tách khoá bằng khoá
        // môi trường; dump DB một mình không tái tạo được khoá ký.
        let seed = if let Some(ct) = seed_hex.strip_prefix("wrapped:") {
            let key = wrap_key.ok_or_else(|| {
                AppError(anyhow::anyhow!(
                    "seed khoá nút đã bọc nhưng ZB_FED_SEED_KEY không được cấu hình"
                ))
            })?;
            let raw = hex_to_32(ct).ok_or_else(|| {
                AppError(anyhow::anyhow!("seed khoá nút federation không đọc được"))
            })?;
            unwrap_seed(&key, &raw)?
        } else {
            // Bản cũ chưa bọc: đọc thô (như trước) và nâng cấp sang dạng bọc
            // nếu giờ đã có khoá — một lần duy nhất rồi hết lưu thô.
            let seed = hex_to_32(&seed_hex).ok_or_else(|| {
                AppError(anyhow::anyhow!("seed khoá nút federation không đọc được"))
            })?;
            if let Some(key) = wrap_key {
                let wrapped = wrap_seed(&key, &seed);
                let _ = sqlx::query("update fed_node_key set seed = $2 where id = 1")
                    .bind(format!("wrapped:{}", to_hex(&wrapped)))
                    .execute(pool)
                    .await;
            }
            seed
        };
        return Ok(NodeKey {
            instance_id,
            key: SigningKey::from_bytes(&seed),
        });
    }
    // Lần đầu: sinh định danh nút + cặp khoá, ghi đúng một hàng.
    let instance_id = Uuid::new_v4();
    let key = new_signing_key();
    let stored = match wrap_key {
        Some(k) => format!("wrapped:{}", to_hex(&wrap_seed(&k, &key.to_bytes()))),
        None => {
            tracing::warn!(
                "ZB_FED_SEED_KEY chưa cấu hình — seed khoá federation lưu thô trong DB \
                 (đặt biến này để bọc khoá, mất biến sau khi bọc sẽ không đọc lại được)"
            );
            to_hex(&key.to_bytes())
        }
    };
    sqlx::query(
        "insert into fed_node_key (id, instance_id, public_key, seed) values (1, $1, $2, $3)
         on conflict (id) do nothing",
    )
    .bind(instance_id)
    .bind(b64(&key.verifying_key().to_bytes()))
    .bind(&stored)
    .execute(pool)
    .await?;
    Ok(NodeKey { instance_id, key })
}

/// Khoá bọc từ môi trường (hex 32 byte); None khi chưa cấu hình.
fn fed_wrap_key() -> Option<[u8; 32]> {
    let v = std::env::var("ZB_FED_SEED_KEY").ok()?;
    let v = v.trim().to_owned();
    hex_to_32(&v)
}

/// Bọc seed: XOR với HMAC-SHA256(k, "zb-fed-seed") — đảo được, không cần
/// nonce vì mỗi nút chỉ có đúng một seed và khoá bọc dài bằng seed.
fn wrap_seed(key: &[u8; 32], seed: &[u8; 32]) -> [u8; 32] {
    use hmac::{Mac, SimpleHmac};
    let mut mac = <SimpleHmac<sha2::Sha256> as Mac>::new_from_slice(key).expect("khoá 32 byte");
    mac.update(b"zb-fed-seed");
    let pad = mac.finalize().into_bytes();
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = seed[i] ^ pad[i];
    }
    out
}

/// Mở seed đã bọc — cùng phép XOR với cùng pad.
fn unwrap_seed(key: &[u8; 32], wrapped: &[u8; 32]) -> Result<[u8; 32], AppError> {
    Ok(wrap_seed(key, wrapped))
}

/// mảng byte → hex thường.
fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Đổi 64 ký tự hex thành mảng 32 byte.
fn hex_to_32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// Dựng khoá công khai từ base64 (như đã ghim trong fed_peers).
fn verifying_key(public_b64: &str) -> Option<VerifyingKey> {
    let bytes = unb64(public_b64)?;
    let arr: [u8; 32] = bytes.try_into().ok()?;
    VerifyingKey::from_bytes(&arr).ok()
}

// ---------- chữ ký ----------

/// Ký bytes bằng khoá riêng, trả chữ ký base64.
fn sign_bytes(key: &SigningKey, msg: &[u8]) -> String {
    b64(&key.sign(msg).to_bytes())
}

/// Kiểm tra chữ ký base64 trên bytes bằng khoá công khai base64.
fn verify_bytes(public_b64: &str, msg: &[u8], sig_b64: &str) -> bool {
    let (Some(vk), Some(sig)) = (verifying_key(public_b64), unb64(sig_b64)) else {
        return false;
    };
    let Ok(sig) = Signature::from_slice(&sig) else {
        return false;
    };
    vk.verify(msg, &sig).is_ok()
}

/// Nội dung được ký của một yêu cầu liên máy chủ: định danh + dấu thời gian +
/// phương thức + đường dẫn (kèm query) + SHA-256 của body. Bên nhận dựng lại
/// đúng chuỗi này rồi mới kiểm tra — mọi phần của request đều nằm trong chữ ký.
fn request_signing_input(
    instance_id: &str,
    timestamp: &str,
    method: &str,
    path_query: &str,
    body: &[u8],
) -> Vec<u8> {
    let mut msg = format!("zentbase-fed-v1\n{instance_id}\n{timestamp}\n{method}\n{path_query}\n")
        .into_bytes();
    msg.extend_from_slice(Sha256::digest(body).as_slice());
    msg
}

// ---------- phiên bản ----------

/// Phiên bản ZentBase của binary này (từ Cargo.toml).
pub fn our_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Số phiên bản lớn (major) của chuỗi semver; None khi không đọc được.
pub fn major_of(version: &str) -> Option<i64> {
    version.split('.').next()?.parse().ok()
}

/// Hai phiên bản có federate được với nhau: major phải khớp.
pub fn compatible(their_version: &str) -> bool {
    match (major_of(their_version), major_of(our_version())) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// Thông báo từ chối rõ ràng theo tiêu chí "khác major từ chối kèm thông báo rõ".
pub fn version_error(their_version: &str) -> String {
    format!(
        "không khớp phiên bản lớn: máy chủ kia chạy ZentBase {their_version}, máy chủ này chạy {} — từ chối chia sẻ",
        our_version()
    )
}

// ---------- payload mời (liên kết có chữ ký) ----------

/// Nội dung mời federation: JSON được ký Ed25519, mã hoá base64 phân cách
/// bằng dấu chấm như JWT — `<b64 payload>.<b64 chữ ký>`.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct InvitePayload {
    pub v: u8,
    /// URL gốc máy chủ phát sinh (để bên nhận gọi API federation).
    pub origin_url: String,
    /// Định danh nút máy chủ phát sinh.
    pub origin_instance: String,
    /// Tên hiển thị máy chủ phát sinh.
    pub origin_name: String,
    /// Định danh nút bên nhận được mời — chỉ đúng máy chủ đó chấp nhận được.
    pub peer_instance: String,
    /// Id share phía máy chủ phát sinh.
    pub share_id: String,
    /// 'table' hoặc 'file'.
    pub kind: String,
    /// Tên bảng / tệp được chia sẻ (hiển thị cho quản trị bên nhận).
    pub name: String,
    /// Luôn 'read' trong G18.
    pub mode: String,
    /// Đích danh nội dung không thuộc không gian E2EE (bên phát sinh đã chặn).
    pub e2ee: bool,
    pub issued_at: String,
    pub expires_at: String,
}

/// Ký payload mời, trả về mã mời `<b64>.<b64 chữ ký>`.
pub fn encode_invite(key: &SigningKey, payload: &InvitePayload) -> String {
    let body = serde_json::to_vec(payload).expect("serialize payload mời");
    format!("{}.{}", b64(&body), sign_bytes(key, &body))
}

/// Giải mã + kiểm tra chữ ký mã mời bằng khoá công khai đã ghim của peer.
/// Sai chữ ký, sai định dạng, hoặc quá hạn đều bị từ chối.
pub fn decode_invite(code: &str, peer_public_b64: &str) -> Result<InvitePayload, String> {
    let (payload_b64, sig_b64) = code.split_once('.').ok_or("mã mời sai định dạng")?;
    let payload = unb64(payload_b64).ok_or("mã mời sai định dạng")?;
    if !verify_bytes(peer_public_b64, &payload, sig_b64) {
        return Err("chữ ký mã mời không khớp — từ chối".into());
    }
    let payload: InvitePayload = serde_json::from_slice(&payload)
        .map_err(|_| "nội dung mã mời không đọc được".to_owned())?;
    if payload.v != WIRE_VERSION {
        return Err(format!(
            "mã mời dùng giao thức v{}, máy chủ này hỗ trợ v{WIRE_VERSION}",
            payload.v
        ));
    }
    let expires = chrono::DateTime::parse_from_rfc3339(&payload.expires_at)
        .map_err(|_| "mã mời sai thời hạn".to_owned())?;
    if chrono::Utc::now() > expires {
        return Err("mã mời đã hết hạn — hãy xin mã mới".into());
    }
    Ok(payload)
}

// ---------- guard chỉ đọc (mirror) ----------

/// Thông báo chặn ghi lên bảng mirror — mọi đường ghi dữ liệu dùng chung.
pub const READONLY_TABLE_MSG: &str =
    "bảng liên máy chủ chỉ đọc (chia sẻ federation G18 chỉ cho phép đọc)";

/// Thông báo chặn đổi tệp mirror.
pub const READONLY_FILE_MSG: &str =
    "tệp liên máy chủ chỉ đọc (chia sẻ federation G18 chỉ cho phép đọc)";

/// Khoá ghi bảng mirror: tồn tại fed_inbound_shares trỏ tới bảng là từ chối.
/// Worker đồng bộ ghi trực tiếp qua SQL riêng nên không đi qua guard này.
pub async fn ensure_table_writable(pool: &PgPool, table_id: Uuid) -> Result<(), AppError> {
    let fed: Option<Uuid> = sqlx::query_scalar(
        "select id from fed_inbound_shares where local_table_id = $1
           and status in ('active', 'suspended') limit 1",
    )
    .bind(table_id)
    .fetch_optional(pool)
    .await?;
    if fed.is_some() {
        return Err(AppError(anyhow::anyhow!("{}", READONLY_TABLE_MSG)));
    }
    Ok(())
}

/// Khoá ghi tệp mirror: tồn tại fed_inbound_shares trỏ tới tệp là từ chối.
pub async fn ensure_file_writable(pool: &PgPool, file_id: Uuid) -> Result<(), AppError> {
    let fed: Option<Uuid> = sqlx::query_scalar(
        "select id from fed_inbound_shares where local_file_id = $1
           and status in ('active', 'suspended') limit 1",
    )
    .bind(file_id)
    .fetch_optional(pool)
    .await?;
    if fed.is_some() {
        return Err(AppError(anyhow::anyhow!("{}", READONLY_FILE_MSG)));
    }
    Ok(())
}

// ---------- well-known ----------

/// Metadata liên máy chủ công bố tại /.well-known/zentbase.
pub async fn well_known(State(state): State<AppState>) -> Response {
    let key = match node_key(&state.pool).await {
        Ok(k) => k,
        Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    };
    Json(json!({
        "name": state.config.server_name,
        "instance_id": key.instance_id,
        "version": our_version(),
        "wire_version": WIRE_VERSION,
        "public_key": key.public_b64(),
    }))
    .into_response()
}

/// Đọc well-known của một máy chủ federation khác.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteWellKnown {
    pub name: String,
    pub instance_id: String,
    pub version: String,
    #[serde(default)]
    pub wire_version: u8,
    pub public_key: String,
}

/// HTTP client dùng chung cho mọi cuộc gọi ra liên máy chủ — timeout ngắn
/// như webhook G8: peer quá chậm không kéo theo worker.
pub fn fed_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        // Không theo redirect: URL peer được guard lúc khai báo, redirect
        // không kiểm soát có thể kéo request signed đi endpoint khác.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("không dựng được HTTP client federation")
}

/// Chuẩn hoá URL gốc: bắt buộc http(s), bỏ dấu / cuối, giới hạn độ dài.
fn normalize_base_url(url: &str) -> Result<String, String> {
    let url = url.trim().trim_end_matches('/');
    if !(url.starts_with("http://") || url.starts_with("https://")) || url.len() > 300 {
        return Err("URL máy chủ cần bắt đầu bằng http:// hoặc https://".into());
    }
    Ok(url.to_owned())
}

/// Tải well-known từ một URL gốc; trả lỗi tiếng Việt rõ ràng khi không nối được.
async fn fetch_well_known(
    client: &reqwest::Client,
    base_url: &str,
) -> Result<RemoteWellKnown, String> {
    let url = format!("{base_url}/.well-known/zentbase");
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|_| format!("không nối được máy chủ {base_url}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "máy chủ {base_url} trả HTTP {} cho .well-known/zentbase",
            resp.status()
        ));
    }
    let text = resp
        .text()
        .await
        .map_err(|e| format!("không đọc được metadata của {base_url}: {e}"))?;
    serde_json::from_str::<RemoteWellKnown>(&text)
        .map_err(|_| format!("máy chủ {base_url} không công bố metadata federation hợp lệ"))
}

// ---------- peer (whitelist hai chiều) ----------

#[derive(sqlx::FromRow, Clone)]
pub struct PeerRow {
    pub id: Uuid,
    pub instance_id: Uuid,
    pub name: String,
    pub base_url: String,
    pub public_key: String,
    pub their_version: String,
    pub last_ok_at: Option<chrono::DateTime<chrono::Utc>>,
    pub last_error: String,
}

/// Đọc JSON từ phản hồi liên máy chủ (reqwest không bật feature json).
async fn fed_json<T: serde::de::DeserializeOwned>(resp: reqwest::Response) -> Result<T, String> {
    let text = resp
        .text()
        .await
        .map_err(|e| format!("không đọc được phản hồi: {e}"))?;
    serde_json::from_str(&text).map_err(|_| "phản hồi không phải JSON hợp lệ".into())
}

/// Sinh cặp khoá Ed25519 từ OsRng.
fn new_signing_key() -> SigningKey {
    let mut seed = [0u8; 32];
    OsRng.fill_bytes(&mut seed);
    SigningKey::from_bytes(&seed)
}

/// Lỗi trả về JSON có thông báo tiếng Việt.
fn err_json(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "error": msg.into() }))).into_response()
}

/// Khai báo một máy chủ peer: tải well-known, ghim khoá công khai + phiên bản.
/// Peer chưa từng khai báo lại máy chủ này thì mới bắt tay một chiều — trang
/// quản trị hiển thị trạng thái để quản trị tự đối chiếu.
pub async fn add_peer(state: &AppState, actor: Uuid, raw_url: &str) -> Result<PeerRow, String> {
    let base_url = normalize_base_url(raw_url)?;
    // 2.16: khai báo peer cũng đi qua guard SSRF như webhook — admin khai URL
    // nội bộ (db, metadata, RFC1918) bị chặn; thông báo lỗi của fetch không
    // kèm chi tiết nối inner để không thành oracle dò quét mạng nội bộ.
    crate::api::guard_outbound_url(&format!("{base_url}/.well-known/zentbase"))?;
    let client = fed_client();
    let remote = fetch_well_known(&client, &base_url).await?;
    if remote.instance_id.is_empty() || remote.public_key.is_empty() {
        return Err("metadata máy chủ không đủ định danh / khoá công khai".into());
    }
    let instance_id = Uuid::parse_str(&remote.instance_id)
        .map_err(|_| "định danh nút (instance_id) không phải UUID".to_owned())?;
    let me = node_key(&state.pool)
        .await
        .map_err(|e| format!("không nạp được khoá nút máy chủ này: {e:#}"))?;
    if instance_id == me.instance_id {
        return Err("không khai báo chính máy chủ này làm peer".into());
    }
    // Khoá ghim một lần: peer quay khoá thì phải xoá khai báo cũ rồi khai báo
    // lại — không âm thầm tin khoá mới (fail closed).
    let pinned: Option<String> =
        sqlx::query_scalar("select public_key from fed_peers where instance_id = $1")
            .bind(instance_id)
            .fetch_optional(&state.pool)
            .await
            .map_err(|e| format!("không tra được khai báo cũ: {e}"))?;
    if let Some(old) = pinned {
        if old != remote.public_key {
            return Err(
                "khoá công khai máy chủ kia đã đổi — xoá khai báo cũ rồi khai báo lại".into(),
            );
        }
    }
    let row = sqlx::query_as::<_, PeerRow>(
        "insert into fed_peers (instance_id, name, base_url, public_key, their_version, created_by)
         values ($1, $2, $3, $4, $5, $6)
         on conflict (instance_id) do update
             set name = excluded.name, base_url = excluded.base_url,
                 their_version = excluded.their_version
         returning id, instance_id, name, base_url, public_key, their_version, last_ok_at, last_error",
    )
    .bind(instance_id)
    .bind(&remote.name)
    .bind(&base_url)
    .bind(&remote.public_key)
    .bind(&remote.version)
    .bind(actor)
    .fetch_one(&state.pool)
    .await
    .map_err(|e| format!("không ghi được máy chủ đã khai báo: {e}"))?;
    let _ = audit(
        &state.pool,
        Some(actor),
        "fed.peer_added",
        &remote.name,
        json!({ "peer_id": row.id, "instance_id": instance_id, "url": base_url }),
        None,
    )
    .await;
    Ok(row)
}

/// Xoá một peer khỏi whitelist; share hai chiều liên quan cũng gỡ sạch mirror
/// (fed_shares / fed_inbound_shares cascade theo peer_id).
pub async fn remove_peer(state: &AppState, actor: Uuid, peer_id: Uuid) -> Result<(), String> {
    // Mirror của mọi share nhận từ peer này phải gỡ thủ công (không cascade
    // vào bảng vật lý rec_*), nên dọn trước khi xoá peer.
    let inbounds: Vec<(Uuid, Option<Uuid>, Option<Uuid>)> = sqlx::query_as(
        "select id, local_table_id, local_file_id from fed_inbound_shares
         where origin_peer_id = $1 and status in ('active', 'suspended')",
    )
    .bind(peer_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|e| format!("không liệt kê được share nhận của peer: {e}"))?;
    for (inbound_id, table_id, file_id) in inbounds {
        drop_mirror(&state.pool, table_id, file_id).await;
        let _ = sqlx::query("update fed_inbound_shares set status = 'revoked' where id = $1")
            .bind(inbound_id)
            .execute(&state.pool)
            .await;
    }
    let rows = sqlx::query("delete from fed_peers where id = $1")
        .bind(peer_id)
        .execute(&state.pool)
        .await
        .map_err(|e| format!("không xoá được peer: {e}"))?;
    if rows.rows_affected() == 0 {
        return Err("không có máy chủ như vậy trong danh sách khai báo".into());
    }
    let _ = audit(
        &state.pool,
        Some(actor),
        "fed.peer_removed",
        "",
        json!({ "peer_id": peer_id }),
        None,
    )
    .await;
    Ok(())
}

/// Gọi API federation của một peer, tự ký bằng khoá nút máy chủ này.
/// `path_query` phải khớp chính xác chuỗi bên nhận dựng lại (path + query).
async fn signed_call(
    state: &AppState,
    peer: &PeerRow,
    method: &str,
    path_query: &str,
    body: Vec<u8>,
) -> Result<reqwest::Response, String> {
    let me = node_key(&state.pool)
        .await
        .map_err(|e| format!("không nạp được khoá nút: {e:#}"))?;
    let ts = chrono::Utc::now().timestamp().to_string();
    let msg = request_signing_input(&me.instance_id.to_string(), &ts, method, path_query, &body);
    let sig = sign_bytes(&me.key, &msg);
    let url = format!("{}{}", peer.base_url, path_query);
    let client = fed_client();
    let req = client
        .request(
            reqwest::Method::from_bytes(method.as_bytes()).expect("method hợp lệ"),
            &url,
        )
        .header("X-ZentBase-Fed-Instance", me.instance_id.to_string())
        .header("X-ZentBase-Fed-Timestamp", &ts)
        .header("X-ZentBase-Fed-Signature", sig)
        .header("X-ZentBase-Fed-Version", our_version());
    let req = if body.is_empty() {
        req
    } else {
        req.header("Content-Type", "application/json").body(body)
    };
    req.send()
        .await
        .map_err(|e| format!("không gọi được máy chủ {}: {e}", peer.base_url))
}

/// Bắt tay hai chiều với một peer: POST /fed/v1/ping có chữ ký.
/// Thành công → cập nhật last_ok_at; thất bại → ghi last_error để trang quản
/// trị hiển thị ("một chiều", "không nối được"...).
pub async fn ping_peer(state: &AppState, peer: &PeerRow) -> Result<(), String> {
    let resp = signed_call(state, peer, "POST", "/fed/v1/ping", Vec::new()).await;
    match resp {
        Ok(r) if r.status().is_success() => {
            // V2-38: cập nhật their_version từ response — trước đây ghim
            // lúc add_peer khiến gate major chạy trên dữ liệu cũ vô hạn.
            let new_ver = match fed_json::<serde_json::Value>(r).await {
                Ok(v) => v["version"].as_str().map(str::to_owned),
                Err(_) => None,
            };
            if let Some(v) = new_ver {
                if v != peer.their_version {
                    let _ = sqlx::query("update fed_peers set their_version = $2 where id = $1")
                        .bind(peer.id)
                        .bind(&v)
                        .execute(&state.pool)
                        .await;
                }
            }
            sqlx::query("update fed_peers set last_ok_at = now(), last_error = '' where id = $1")
                .bind(peer.id)
                .execute(&state.pool)
                .await
                .map_err(|e| format!("không ghi trạng thái peer: {e}"))?;
            Ok(())
        }
        Ok(r) => {
            let status = r.status().as_u16();
            // 403 = peer chưa khai báo máy chủ này (một chiều); còn lại lỗi khác.
            let msg = if status == 403 {
                "máy chủ kia chưa khai báo bạn — kết nối đang một chiều".to_owned()
            } else {
                format!("máy chủ kia trả HTTP {status}")
            };
            sqlx::query("update fed_peers set last_error = $2 where id = $1")
                .bind(peer.id)
                .bind(&msg)
                .execute(&state.pool)
                .await
                .map_err(|e| format!("không ghi trạng thái peer: {e}"))?;
            Err(msg)
        }
        Err(e) => {
            sqlx::query("update fed_peers set last_error = $2 where id = $1")
                .bind(peer.id)
                .bind(&e)
                .execute(&state.pool)
                .await
                .map_err(|e2| format!("không ghi trạng thái peer: {e2}"))?;
            Err(e)
        }
    }
}

pub async fn list_peers(pool: &PgPool) -> Result<Vec<PeerRow>, AppError> {
    let rows = sqlx::query_as::<_, PeerRow>(
        "select id, instance_id, name, base_url, public_key, their_version, last_ok_at, last_error
         from fed_peers order by created_at",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

// ---------- share phát sinh (outbound) ----------

#[derive(sqlx::FromRow, Clone)]
pub struct ShareRow {
    pub id: Uuid,
    pub peer_id: Uuid,
    pub kind: String,
    pub table_id: Option<Uuid>,
    pub file_id: Option<Uuid>,
    pub mode: String,
    pub status: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// Tạo share chỉ đọc cho một bảng hoặc một tệp tới đúng một peer đã khai báo.
/// Nội dung E2EE bị từ chối ngay tại đây (nguyên tắc: riêng tư không federate).
pub async fn create_share(
    state: &AppState,
    actor: Uuid,
    kind: &str,
    table_id: Option<Uuid>,
    file_id: Option<Uuid>,
    peer_id: Uuid,
) -> Result<(ShareRow, String), String> {
    if kind != "table" && kind != "file" {
        return Err("loại chia sẻ chỉ hỗ trợ 'table' hoặc 'file'".into());
    }
    let peer: Option<PeerRow> = sqlx::query_as(
        "select id, instance_id, name, base_url, public_key, their_version, last_ok_at, last_error
         from fed_peers where id = $1",
    )
    .bind(peer_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| format!("không tra được peer: {e}"))?;
    let Some(peer) = peer else {
        return Err("máy chủ nhận chưa được khai báo".into());
    };
    let (name, e2ee_err) = if let Some(tid) = table_id.filter(|_| kind == "table") {
        let row: Option<(String, bool)> =
            sqlx::query_as("select t.name, t.e2ee_base from db_tables t where t.id = $1")
                .bind(tid)
                .fetch_optional(&state.pool)
                .await
                .map_err(|e| format!("không tra được bảng: {e}"))?;
        match row {
            Some((name, e2ee)) => (
                name,
                e2ee.then(|| "bảng trong base E2EE không federate được".to_owned()),
            ),
            None => return Err("bảng không tồn tại".into()),
        }
    } else if let Some(fid) = file_id.filter(|_| kind == "file") {
        let row: Option<(String, Option<Uuid>)> = sqlx::query_as(
            "select name, e2ee_space from files where id = $1 and deleted_at is null",
        )
        .bind(fid)
        .fetch_optional(&state.pool)
        .await
        .map_err(|e| format!("không tra được tệp: {e}"))?;
        match row {
            Some((name, space)) => (
                name,
                space.map(|_| "tệp trong không gian E2EE không federate được".to_owned()),
            ),
            None => return Err("tệp không tồn tại (hoặc đang trong thùng rác)".into()),
        }
    } else {
        return Err("cần chỉ định bảng hoặc tệp để chia sẻ".into());
    };
    if let Some(msg) = e2ee_err {
        return Err(msg);
    }
    let share = sqlx::query_as::<_, ShareRow>(
        "insert into fed_shares (peer_id, kind, table_id, file_id, created_by)
         values ($1, $2, $3, $4, $5)
         returning id, peer_id, kind, table_id, file_id, mode, status, created_at",
    )
    .bind(peer_id)
    .bind(kind)
    .bind(table_id.filter(|_| kind == "table"))
    .bind(file_id.filter(|_| kind == "file"))
    .bind(actor)
    .fetch_one(&state.pool)
    .await
    .map_err(|e| format!("không tạo được share: {e}"))?;
    let _ = audit(
        &state.pool,
        Some(actor),
        "fed.share_created",
        &name,
        json!({ "share_id": share.id, "kind": kind, "peer": peer.name, "mode": "read" }),
        None,
    )
    .await;
    let code = invitation_code(state, &share, &peer, &name).await;
    Ok((share, code))
}

/// Dựng lại mã mời của một share — tất cả trường lấy từ DB và issued_at cố
/// định theo created_at nên cùng một share luôn ra cùng một mã (Ed25519
/// deterministic), quản trị xem lại được bất cứ lúc nào.
async fn invitation_code(state: &AppState, share: &ShareRow, peer: &PeerRow, name: &str) -> String {
    let key = match node_key(&state.pool).await {
        Ok(k) => k,
        Err(_) => return String::new(),
    };
    let payload = InvitePayload {
        v: WIRE_VERSION,
        origin_url: state.config.public_url.clone(),
        origin_instance: key.instance_id.to_string(),
        origin_name: state.config.server_name.clone(),
        peer_instance: peer.instance_id.to_string(),
        share_id: share.id.to_string(),
        kind: share.kind.clone(),
        name: name.to_owned(),
        mode: share.mode.clone(),
        e2ee: false,
        issued_at: share.created_at.to_rfc3339(),
        expires_at: (share.created_at + chrono::Duration::days(INVITE_TTL_DAYS)).to_rfc3339(),
    };
    encode_invite(&key.key, &payload)
}

/// Thu hồi share phía máy chủ phát sinh: trạng thái đổi ngay, lần đồng bộ kế
/// tiếp của bên nhận (~1 phút) sẽ gỡ mirror của họ.
pub async fn revoke_share(state: &AppState, actor: Uuid, share_id: Uuid) -> Result<(), String> {
    let rows = sqlx::query(
        "update fed_shares set status = 'revoked', revoked_at = now()
         where id = $1 and status in ('pending', 'accepted')",
    )
    .bind(share_id)
    .execute(&state.pool)
    .await
    .map_err(|e| format!("không thu hồi được share: {e}"))?;
    if rows.rows_affected() == 0 {
        return Err("share không tồn tại hoặc đã đóng".into());
    }
    let _ = audit(
        &state.pool,
        Some(actor),
        "fed.share_revoked",
        "",
        json!({ "share_id": share_id }),
        None,
    )
    .await;
    Ok(())
}

/// Bên nhận tự gỡ → share bên phát sinh chuyển 'closed' (đồng bộ hai chiều).
async fn close_share(pool: &PgPool, share_id: Uuid, peer_name: &str) {
    let _ = sqlx::query(
        "update fed_shares set status = 'closed', closed_at = now()
         where id = $1 and status = 'accepted'",
    )
    .bind(share_id)
    .execute(pool)
    .await;
    let _ = audit(
        pool,
        None,
        "fed.share_closed",
        peer_name,
        json!({ "share_id": share_id, "by": "peer" }),
        None,
    )
    .await;
}

// ---------- chấp nhận mời (inbound) ----------

#[derive(sqlx::FromRow, Clone)]
pub struct InboundRow {
    pub id: Uuid,
    /// V2-41: peer bị xoá → set null nhưng hàng lịch sử share ở lại.
    pub origin_peer_id: Option<Uuid>,
    pub origin_share_id: Uuid,
    pub kind: String,
    pub local_table_id: Option<Uuid>,
    pub local_file_id: Option<Uuid>,
    pub origin_name: String,
    pub item_name: String,
    pub schema_hash: String,
    pub status: String,
    pub last_sync_at: Option<chrono::DateTime<chrono::Utc>>,
    pub last_error: String,
    pub sync_cursor: chrono::DateTime<chrono::Utc>,
    pub accepted_by: Option<Uuid>,
}

/// Chấp nhận mã mời: kiểm tra chữ ký + whitelist + phiên bản lớn + E2EE đích
/// danh, rồi dựng mirror chỉ đọc và kéo toàn bộ dữ liệu ban đầu.
pub async fn accept_invitation(
    state: &AppState,
    actor: Uuid,
    code: &str,
) -> Result<InboundRow, String> {
    // Đọc tối thiểu để biết peer nào phát sinh (chỉ một trường), mọi nhánh lỗi
    // sau đây trả CÙNG một câu — kẻ ngoài không dò được peer nào có trong
    // whitelist qua sự khác biệt của thông báo.
    const GENERIC: &str = "mã mời không đọc được hoặc máy chủ nguồn chưa được khai báo";
    let payload_b64 = code.split('.').next().unwrap_or("");
    let probe: Option<serde_json::Value> =
        unb64(payload_b64).and_then(|b| serde_json::from_slice(&b).ok());
    let Some(probe) = probe else {
        return Err(GENERIC.into());
    };
    let Some(origin) = probe.get("origin_instance").and_then(|v| v.as_str()) else {
        return Err(GENERIC.into());
    };
    let Ok(oid) = Uuid::parse_str(origin) else {
        return Err(GENERIC.into());
    };
    let peer: Option<PeerRow> = sqlx::query_as(
        "select id, instance_id, name, base_url, public_key, their_version, last_ok_at, last_error
         from fed_peers where instance_id = $1",
    )
    .bind(oid)
    .fetch_optional(&state.pool)
    .await
    .map_err(|_| GENERIC.to_owned())?;
    let Some(peer) = peer else {
        return Err(GENERIC.into());
    };
    // Chữ ký hợp lệ mới được parse phần còn lại của payload.
    let payload = decode_invite(code, &peer.public_key).map_err(|_| GENERIC.to_owned())?;
    let me = node_key(&state.pool)
        .await
        .map_err(|e| format!("không nạp được khoá nút: {e:#}"))?;
    if payload.peer_instance != me.instance_id.to_string() {
        return Err("mã mời này dành cho máy chủ khác — không chấp nhận được".into());
    }
    if payload.e2ee {
        return Err(
            "mã mời khai báo nội dung E2EE — federation không chia sẻ nội dung riêng tư".into(),
        );
    }
    if !compatible(&peer.their_version) {
        return Err(version_error(&peer.their_version));
    }
    let share_id =
        Uuid::parse_str(&payload.share_id).map_err(|_| "mã mời sai id share".to_owned())?;
    // Đã có share này chưa: một share chỉ nhận một lần.
    let exists: Option<Uuid> = sqlx::query_scalar(
        "select id from fed_inbound_shares where origin_peer_id = $1 and origin_share_id = $2",
    )
    .bind(peer.id)
    .bind(share_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| format!("không tra được share đã nhận: {e}"))?;
    if exists.is_some() {
        return Err("mã mời đã được chấp nhận trước đó".into());
    }

    match payload.kind.as_str() {
        "table" => accept_table(state, actor, &peer, &payload, share_id).await,
        "file" => accept_file(state, actor, &peer, &payload, share_id).await,
        other => Err(format!("loại chia sẻ lạ: {other}")),
    }
}

/// Dựng mirror bảng: base riêng + bảng clone cấu trúc, rồi kéo toàn bộ bản
/// ghi ban đầu và báo bên phát sinh biết share đã được nhận.
async fn accept_table(
    state: &AppState,
    actor: Uuid,
    peer: &PeerRow,
    payload: &InvitePayload,
    share_id: Uuid,
) -> Result<InboundRow, String> {
    // Cấu trúc gốc: lấy qua API federation của bên phát sinh (đã có chữ ký).
    let schema_resp = signed_call(
        state,
        peer,
        "GET",
        &format!("/fed/v1/shares/{share_id}/schema"),
        Vec::new(),
    )
    .await?;
    if !schema_resp.status().is_success() {
        let status = schema_resp.status().as_u16();
        let body: Value = schema_resp
            .text()
            .await
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null);
        let msg = body["error"].as_str().unwrap_or("không rõ lỗi").to_owned();
        return Err(format!(
            "không tải được cấu trúc bảng (HTTP {status}): {msg}"
        ));
    }
    let schema: FedSchema = fed_json(schema_resp)
        .await
        .map_err(|_| "cấu trúc bảng bên phát sinh không đọc được".to_owned())?;
    // Base + bảng mirror: tên giữ nguyên để người dùng nhận ra, base mang dấu
    // nguồn federation trong phần mô tả.
    let base_id = crate::data::create_base(
        &state.pool,
        actor,
        &format!("{} · {}", payload.origin_name, schema.name),
        &format!(
            "Bảng chỉ đọc chia sẻ liên máy chủ từ {} ({}). Share {}.",
            payload.origin_name, payload.origin_url, share_id
        ),
    )
    .await
    .map_err(|e| format!("không tạo được base mirror: {e:#}"))?;
    // create_table chặn trường tự sinh; mirror thêm lại các trường đó sau
    // bằng insert thẳng (chúng đọc từ cột hệ thống đã copy theo bản ghi).
    let (auto_defs, normal_defs) = split_field_defs(&schema);
    let table_id = crate::data::create_table(&state.pool, base_id, &schema.name, &normal_defs)
        .await
        .map_err(|e| format!("không tạo được bảng mirror: {e:#}"))?;
    for (i, def) in auto_defs.iter().enumerate() {
        let _ = sqlx::query(
            "insert into fields (table_id, key, name, field_type, config, is_primary, required, position)
             values ($1, $2, $3, $4, $5::jsonb, false, false, $6)",
        )
        .bind(table_id)
        .bind(&def.key)
        .bind(&def.name)
        .bind(&def.field_type)
        .bind(&def.config)
        .bind(100 + i as i32)
        .execute(&state.pool)
        .await;
    }
    let hash = schema_hash_of(&schema.fields);
    let inbound = sqlx::query_as::<_, InboundRow>(
        "insert into fed_inbound_shares
             (origin_peer_id, origin_share_id, kind, local_table_id, origin_name, item_name, schema_hash, accepted_by)
         values ($1, $2, 'table', $3, $4, $5, $6, $7)
         returning *",
    )
    .bind(peer.id)
    .bind(share_id)
    .bind(table_id)
    .bind(&payload.origin_name)
    .bind(&schema.name)
    .bind(&hash)
    .bind(actor)
    .fetch_one(&state.pool)
    .await
    .map_err(|e| format!("không ghi được share nhận: {e}"))?;
    // Kéo toàn bộ bản ghi ban đầu vào bảng mirror vừa tạo.
    let mirror_schema = crate::data::load_schema(&state.pool, table_id)
        .await
        .map_err(|e| format!("không nạp được schema mirror: {e:#}"))?
        .ok_or_else(|| "bảng mirror không tồn tại".to_owned())?;
    let synced = sync_records(state, &inbound, &mirror_schema).await;
    if let Err(e) = synced {
        let _ = sqlx::query("update fed_inbound_shares set last_error = $2 where id = $1")
            .bind(inbound.id)
            .bind(&e)
            .execute(&state.pool)
            .await;
    }
    // Báo bên phát sinh: share đã được nhận (audit hai đầu).
    let _ = signed_call(
        state,
        peer,
        "POST",
        &format!("/fed/v1/shares/{share_id}/accept"),
        Vec::new(),
    )
    .await;
    let _ = audit(
        &state.pool,
        Some(actor),
        "fed.share_accepted",
        &schema.name,
        json!({ "share_id": share_id, "peer": peer.name, "table_id": table_id, "kind": "table" }),
        None,
    )
    .await;
    Ok(inbound)
}

/// Dựng mirror tệp: tải nội dung một lần về kho blob cục bộ, tạo tệp bản sao
/// chỉ đọc cho đúng người chấp nhận.
async fn accept_file(
    state: &AppState,
    actor: Uuid,
    peer: &PeerRow,
    payload: &InvitePayload,
    share_id: Uuid,
) -> Result<InboundRow, String> {
    let resp = signed_call(
        state,
        peer,
        "GET",
        &format!("/fed/v1/shares/{share_id}/file"),
        Vec::new(),
    )
    .await?;
    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        return Err(format!("không tải được tệp bên phát sinh (HTTP {status})"));
    }
    let checksum = resp
        .headers()
        .get("X-ZentBase-Fed-Checksum")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_owned();
    if checksum.is_empty() {
        return Err("tệp bên phát sinh không kèm checksum — từ chối".into());
    }
    // V2-15: stream thẳng response vào object store (không bytes() cả tệp
    // vào RAM); write_streamed trả checksum + size thật sau khi gộp.
    let stream = futures_util::StreamExt::map(resp.bytes_stream(), |chunk| {
        chunk.map_err(|e| std::io::Error::other(e.to_string()))
    });
    let blob_key = crate::files::blob_key(&checksum);
    let (_written_checksum, size) = state
        .files
        .write_streamed(&blob_key, stream)
        .await
        .map_err(|e| format!("không ghi kho tệp cục bộ: {e}"))?;
    let bytes_len = size as i64;
    let _ = sqlx::query(
        "insert into file_blobs (checksum, size, content_type) values ($1, $2, $3)
         on conflict (checksum) do nothing",
    )
    .bind(&checksum)
    .bind(bytes_len)
    .bind(&content_type)
    .execute(&state.pool)
    .await;
    sqlx::query("update file_blobs set refcount = refcount + 1 where checksum = $1")
        .bind(&checksum)
        .execute(&state.pool)
        .await
        .map_err(|e| format!("không đếm tham chiếu blob: {e}"))?;
    let file_id: Uuid = sqlx::query_scalar(
        "insert into files (name, owner_id, size, checksum, content_type)
         values ($1, $2, $3, $4, $5) returning id",
    )
    .bind(&payload.name)
    .bind(actor)
    .bind(bytes_len)
    .bind(&checksum)
    .bind(&content_type)
    .fetch_one(&state.pool)
    .await
    .map_err(|e| format!("không tạo được tệp mirror: {e}"))?;
    let _ = sqlx::query(
        "insert into file_versions (file_id, version, checksum, size, content_type, created_by)
         values ($1, 1, $2, $3, $4, $5)",
    )
    .bind(file_id)
    .bind(&checksum)
    .bind(bytes_len)
    .bind(&content_type)
    .bind(actor)
    .execute(&state.pool)
    .await;
    let inbound = sqlx::query_as::<_, InboundRow>(
        "insert into fed_inbound_shares
             (origin_peer_id, origin_share_id, kind, local_file_id, origin_name, item_name, accepted_by)
         values ($1, $2, 'file', $3, $4, $5, $6)
         returning *",
    )
    .bind(peer.id)
    .bind(share_id)
    .bind(file_id)
    .bind(&payload.origin_name)
    .bind(&payload.name)
    .bind(actor)
    .fetch_one(&state.pool)
    .await
    .map_err(|e| format!("không ghi được share nhận: {e}"))?;
    let _ = sqlx::query("update fed_inbound_shares set last_sync_at = now() where id = $1")
        .bind(inbound.id)
        .execute(&state.pool)
        .await;
    let _ = signed_call(
        state,
        peer,
        "POST",
        &format!("/fed/v1/shares/{share_id}/accept"),
        Vec::new(),
    )
    .await;
    let _ = audit(
        &state.pool,
        Some(actor),
        "fed.share_accepted",
        &payload.name,
        json!({ "share_id": share_id, "peer": peer.name, "file_id": file_id, "kind": "file" }),
        None,
    )
    .await;
    Ok(inbound)
}

/// Gỡ share đã nhận: xoá mirror (bảng hoặc tệp), báo bên phát sinh qua
/// unsubscribe, ghi audit. Trạng thái chuyển 'closed' — bên kia thấy 'closed'.
pub async fn remove_inbound(state: &AppState, actor: Uuid, inbound_id: Uuid) -> Result<(), String> {
    let inbound: Option<InboundRow> = sqlx::query_as(
        "select * from fed_inbound_shares where id = $1 and status in ('active', 'suspended')",
    )
    .bind(inbound_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| format!("không tra được share nhận: {e}"))?;
    let Some(inbound) = inbound else {
        return Err("share nhận không tồn tại hoặc đã gỡ".into());
    };
    let peer: Option<PeerRow> = sqlx::query_as(
        "select id, instance_id, name, base_url, public_key, their_version, last_ok_at, last_error
         from fed_peers where id = $1",
    )
    .bind(inbound.origin_peer_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| format!("không tra được máy chủ nguồn: {e}"))?;
    drop_mirror(&state.pool, inbound.local_table_id, inbound.local_file_id).await;
    sqlx::query("update fed_inbound_shares set status = 'closed', last_error = '' where id = $1")
        .bind(inbound_id)
        .execute(&state.pool)
        .await
        .map_err(|e| format!("không đóng được share nhận: {e}"))?;
    if let Some(peer) = peer {
        let _ = signed_call(
            state,
            &peer,
            "POST",
            &format!("/fed/v1/shares/{}/unsubscribe", inbound.origin_share_id),
            Vec::new(),
        )
        .await;
    }
    let _ = audit(
        &state.pool,
        Some(actor),
        "fed.inbound_removed",
        &inbound.item_name,
        json!({ "share_id": inbound.origin_share_id }),
        None,
    )
    .await;
    Ok(())
}

/// Xoá vật lý mirror: drop bảng rec_* + hàng db_tables + base rỗng của nó,
/// hoặc tệp mirror + blob. Dùng cho cả thu hồi lẫn người nhận tự gỡ.
async fn drop_mirror(pool: &PgPool, table_id: Option<Uuid>, file_id: Option<Uuid>) {
    if let Some(tid) = table_id {
        let row: Option<(String, Uuid)> =
            sqlx::query_as("select physical_name, base_id from db_tables where id = $1")
                .bind(tid)
                .fetch_optional(pool)
                .await
                .ok()
                .flatten();
        if let Some((physical, base_id)) = row {
            let _ = sqlx::query(AssertSqlSafe(format!("drop table if exists {physical}")))
                .execute(pool)
                .await;
            let _ = sqlx::query("delete from db_tables where id = $1")
                .bind(tid)
                .execute(pool)
                .await;
            // 2.15: chỉ xoá base khi nó không còn bảng nào khác — base mirror
            // là base cục bộ bình thường, người nhận có thể tự tạo thêm bảng
            // trong đó; xoá cả base = mất dữ liệu không liên quan federation.
            let _ = sqlx::query(
                "delete from bases where id = $1 and not exists (
                     select 1 from db_tables where base_id = $1
                 )",
            )
            .bind(base_id)
            .execute(pool)
            .await;
        }
    }
    if let Some(fid) = file_id {
        let checksum: Option<String> =
            sqlx::query_scalar("select checksum from files where id = $1")
                .bind(fid)
                .fetch_optional(pool)
                .await
                .ok()
                .flatten();
        let _ = sqlx::query("delete from files where id = $1")
            .bind(fid)
            .execute(pool)
            .await;
        if let Some(checksum) = checksum {
            // Giảm refcount chứ không xoá hẳn: blob dedup dùng chung giữa nhiều
            // tệp — xoá thẳng làm tệp khác mất nội dung, và object store bị leak.
            let _ =
                sqlx::query("update file_blobs set refcount = refcount - 1 where checksum = $1")
                    .bind(&checksum)
                    .execute(pool)
                    .await;
        }
    }
}

// ---------- wire API federation (/fed/v1) ----------

/// Cấu trúc bảng bên phát sinh gửi qua /fed/v1/shares/{id}/schema.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FedFieldDef {
    pub key: String,
    pub name: String,
    pub field_type: String,
    #[serde(default)]
    pub config: Value,
    #[serde(default)]
    pub is_primary: bool,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub position: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FedSchema {
    pub name: String,
    pub fields: Vec<FedFieldDef>,
    /// Vân cấu trúc — đổi khi fields đổi, bên nhận so để biết cần áp lại.
    pub hash: String,
}

/// Vân cấu trúc: SHA-256 trên JSON các trường sắp theo key — ổn định khi
/// thứ tự gửi khác nhau nhưng nội dung giống nhau.
fn schema_hash_of(fields: &[FedFieldDef]) -> String {
    let mut canonical: Vec<String> = fields
        .iter()
        .map(|f| {
            format!(
                "{}|{}|{}|{}|{}|{}",
                f.key, f.field_type, f.is_primary, f.required, f.position, f.config
            )
        })
        .collect();
    canonical.sort();
    let joined = canonical.join("\n");
    Sha256::digest(joined.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Tách định nghĩa trường gốc thành (tự sinh, thường) — create_table từ chối
/// trường tự sinh nên mirror thêm chúng bằng insert thẳng sau khi tạo bảng.
fn split_field_defs(
    schema: &FedSchema,
) -> (Vec<crate::data::FieldDef>, Vec<crate::data::FieldDef>) {
    let mut auto = vec![];
    let mut normal = vec![];
    for f in &schema.fields {
        let def = crate::data::FieldDef {
            key: f.key.clone(),
            name: f.name.clone(),
            field_type: f.field_type.clone(),
            config: f.config.clone(),
            is_primary: f.is_primary,
            required: f.required,
        };
        if crate::fields::AUTO_TYPES.contains(&f.field_type.as_str()) {
            auto.push(def);
        } else {
            normal.push(def);
        }
    }
    (auto, normal)
}

/// Xác thực yêu cầu liên máy chủ: đúng peer đã khai báo + chữ ký Ed25519 hợp
/// lệ + dấu thời gian còn tươi. Lỗi trả JSON 401/403 — không chìa chi tiết.
pub struct FedAuth {
    pub peer: PeerRow,
}

impl FromRequestParts<AppState> for FedAuth {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let missing = || {
            err_json(
                StatusCode::UNAUTHORIZED,
                "thiếu header xác thực liên máy chủ",
            )
        };
        let Some(instance) = parts
            .headers
            .get("x-zentbase-fed-instance")
            .and_then(|v| v.to_str().ok())
        else {
            return Err(missing());
        };
        let Some(timestamp) = parts
            .headers
            .get("x-zentbase-fed-timestamp")
            .and_then(|v| v.to_str().ok())
        else {
            return Err(missing());
        };
        let Some(signature) = parts
            .headers
            .get("x-zentbase-fed-signature")
            .and_then(|v| v.to_str().ok())
        else {
            return Err(missing());
        };
        let Ok(instance_id) = Uuid::parse_str(instance) else {
            return Err(err_json(
                StatusCode::UNAUTHORIZED,
                "định danh máy chủ không hợp lệ",
            ));
        };
        // Chỉ peer đã khai báo mới được chạm vào API federation.
        let Ok(Some(peer)) = sqlx::query_as::<_, PeerRow>(
            "select id, instance_id, name, base_url, public_key, their_version, last_ok_at, last_error
             from fed_peers where instance_id = $1",
        )
        .bind(instance_id)
        .fetch_optional(&state.pool)
        .await
        else {
            return Err(err_json(StatusCode::UNAUTHORIZED, "máy chủ chưa được khai báo"));
        };
        // Dấu thời gian: chống replay — quá ±5 phút là từ chối.
        let Ok(ts) = timestamp.parse::<i64>() else {
            return Err(err_json(
                StatusCode::UNAUTHORIZED,
                "dấu thời gian không đọc được",
            ));
        };
        let now = chrono::Utc::now().timestamp();
        if (now - ts).abs() > SIGNATURE_FRESHNESS_SECS {
            return Err(err_json(StatusCode::UNAUTHORIZED, "dấu thời gian đã cũ"));
        }
        // Đường dẫn + query phải khớp chính xác phía bên nhận dựng lại.
        let path_query = parts
            .uri
            .path_and_query()
            .map(|p| p.as_str().to_owned())
            .unwrap_or_default();
        let method = parts.method.as_str().to_owned();
        // Wire API federation chỉ có GET và POST không body — chữ ký phủ toàn
        // bộ request (method + path + query + sha256 của body rỗng).
        let msg = request_signing_input(instance, timestamp, &method, &path_query, &[]);
        if !verify_bytes(&peer.public_key, &msg, signature) {
            return Err(err_json(StatusCode::UNAUTHORIZED, "chữ ký không hợp lệ"));
        }
        // Chống replay thật sự: mỗi (peer, chữ ký) chỉ được chấp nhận một lần.
        // Cửa sổ ±5 phút chỉ chặn thư cũ; nonce store chặn bắn lại trong cửa sổ.
        let seen: Option<(String,)> = sqlx::query_as(
            "insert into fed_nonces (instance_id, signature) values ($1, $2)
             on conflict (instance_id, signature) do nothing
             returning signature",
        )
        .bind(instance_id)
        .bind(signature)
        .fetch_optional(&state.pool)
        .await
        .map_err(|_| err_json(StatusCode::INTERNAL_SERVER_ERROR, "lỗi kiểm replay"))?;
        if seen.is_none() {
            return Err(err_json(
                StatusCode::UNAUTHORIZED,
                "yêu cầu đã được xử lý trước đó",
            ));
        }
        // Dọn nonce quá cửa sổ chữ ký: bảng giữ kích thước nhỏ.
        let _ = sqlx::query("delete from fed_nonces where seen_at < now() - interval '30 minutes'")
            .execute(&state.pool)
            .await;
        Ok(FedAuth { peer })
    }
}

/// Toàn bộ wire API: mỗi handler tự kiểm version gate rồi mới đụng dữ liệu.
pub fn fed_router() -> Router<AppState> {
    Router::new()
        .route("/fed/v1/ping", post(fed_ping))
        .route("/fed/v1/shares/{id}/accept", post(fed_share_accept))
        .route("/fed/v1/shares/{id}/status", get(fed_share_status))
        .route("/fed/v1/shares/{id}/schema", get(fed_share_schema))
        .route("/fed/v1/shares/{id}/records", get(fed_share_records))
        .route("/fed/v1/shares/{id}/file", get(fed_share_file))
        .route(
            "/fed/v1/shares/{id}/unsubscribe",
            post(fed_share_unsubscribe),
        )
}

/// Nạp share phía máy chủ phát sinh: phải tồn tại, thuộc đúng peer gọi, và
/// bảng / tệp còn sống. 410 khi đã thu hồi hoặc đã bị xoá nội dung.
async fn load_share_for_peer(
    state: &AppState,
    share_id: Uuid,
    peer: &PeerRow,
) -> Result<ShareRow, Response> {
    let gone = |msg: &str| err_json(StatusCode::GONE, msg);
    let row: Option<ShareRow> = sqlx::query_as(
        "select id, peer_id, kind, table_id, file_id, mode, status, created_at
         from fed_shares where id = $1",
    )
    .bind(share_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| err_json(StatusCode::INTERNAL_SERVER_ERROR, format!("{e}")))?;
    let Some(row) = row else {
        return Err(gone("share không tồn tại hoặc đã bị xoá"));
    };
    if row.peer_id != peer.id {
        // Share này không dành cho máy chủ gọi — trả như không tồn tại.
        return Err(gone("share không tồn tại hoặc đã bị xoá"));
    }
    if row.status == "revoked" {
        return Err(gone("share đã bị thu hồi"));
    }
    if row.status == "closed" {
        return Err(gone("share đã đóng"));
    }
    // Nội dung gốc đã bị xoá (cascade xoá bảng / tệp) coi như đã thu hồi.
    let alive: Option<i64> = if let Some(tid) = row.table_id {
        sqlx::query_scalar::<_, i64>("select count(*) from db_tables where id = $1")
            .bind(tid)
            .fetch_optional(&state.pool)
            .await
            .ok()
            .flatten()
    } else if let Some(fid) = row.file_id {
        sqlx::query_scalar::<_, i64>(
            "select count(*) from files where id = $1 and deleted_at is null",
        )
        .bind(fid)
        .fetch_optional(&state.pool)
        .await
        .ok()
        .flatten()
    } else {
        None
    };
    if alive == Some(0) {
        return Err(gone("nội dung được chia sẻ đã bị xoá"));
    }
    Ok(row)
}

async fn fed_ping(State(state): State<AppState>, auth: FedAuth) -> Response {
    if let Err(e) = fed_version_gate_from(&state, &auth.peer).await {
        return e;
    }
    let me = match node_key(&state.pool).await {
        Ok(k) => k,
        Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    };
    Json(json!({
        "ok": true,
        "instance_id": me.instance_id,
        "name": state.config.server_name,
        "version": our_version(),
        "wire_version": WIRE_VERSION,
    }))
    .into_response()
}

/// Version gate dùng cho wire API: đọc phiên bản peer đã ghim trong fed_peers
/// (đối chiếu khi peer gọi không kèm header).
async fn fed_version_gate_from(_state: &AppState, peer: &PeerRow) -> Result<(), Response> {
    if !compatible(&peer.their_version) {
        return Err(err_json(
            StatusCode::CONFLICT,
            version_error(&peer.their_version),
        ));
    }
    Ok(())
}

async fn fed_share_accept(
    State(state): State<AppState>,
    auth: FedAuth,
    Path(share_id): Path<Uuid>,
) -> Response {
    if let Err(e) = fed_version_gate_from(&state, &auth.peer).await {
        return e;
    }
    let share = match load_share_for_peer(&state, share_id, &auth.peer).await {
        Ok(s) => s,
        Err(e) => return e,
    };
    let _ = sqlx::query(
        "update fed_shares set status = 'accepted', accepted_at = now()
         where id = $1 and status = 'pending'",
    )
    .bind(share.id)
    .execute(&state.pool)
    .await;
    let _ = audit(
        &state.pool,
        None,
        "fed.share_accepted",
        &auth.peer.name,
        json!({ "share_id": share.id, "by": "peer", "peer": auth.peer.name }),
        None,
    )
    .await;
    Json(json!({ "status": "accepted" })).into_response()
}

async fn fed_share_status(
    State(state): State<AppState>,
    auth: FedAuth,
    Path(share_id): Path<Uuid>,
) -> Response {
    if let Err(e) = fed_version_gate_from(&state, &auth.peer).await {
        return e;
    }
    let share = match load_share_for_peer(&state, share_id, &auth.peer).await {
        Ok(s) => s,
        Err(e) => return e,
    };
    let mut out = json!({
        "status": share.status,
        "kind": share.kind,
        "mode": share.mode,
    });
    if share.kind == "table" {
        if let Some(tid) = share.table_id {
            let schema = match crate::data::load_schema(&state.pool, tid).await {
                Ok(Some(s)) => s,
                _ => return err_json(StatusCode::GONE, "bảng được chia sẻ đã bị xoá"),
            };
            let hash = schema_hash_of(
                &schema
                    .fields
                    .iter()
                    .map(fed_field_from_row)
                    .collect::<Vec<_>>(),
            );
            out["name"] = json!(schema.table.name);
            out["schema_hash"] = json!(hash);
        }
    } else if let Some(fid) = share.file_id {
        let row: Option<(String, i64, String)> = sqlx::query_as(
            "select name, size, checksum from files where id = $1 and deleted_at is null",
        )
        .bind(fid)
        .fetch_optional(&state.pool)
        .await
        .ok()
        .flatten();
        let Some((name, size, checksum)) = row else {
            return err_json(StatusCode::GONE, "tệp được chia sẻ đã bị xoá");
        };
        out["name"] = json!(name);
        out["size"] = json!(size);
        out["checksum"] = json!(checksum);
    }
    out["server_now"] = json!(chrono::Utc::now().to_rfc3339());
    Json(out).into_response()
}

fn fed_field_from_row(f: &crate::data::FieldRow) -> FedFieldDef {
    FedFieldDef {
        key: f.key.clone(),
        name: f.name.clone(),
        field_type: f.field_type.clone(),
        config: f.config.clone(),
        is_primary: f.is_primary,
        required: f.required,
        position: f.position,
    }
}

async fn fed_share_schema(
    State(state): State<AppState>,
    auth: FedAuth,
    Path(share_id): Path<Uuid>,
) -> Response {
    if let Err(e) = fed_version_gate_from(&state, &auth.peer).await {
        return e;
    }
    let share = match load_share_for_peer(&state, share_id, &auth.peer).await {
        Ok(s) => s,
        Err(e) => return e,
    };
    let Some(tid) = share.table_id else {
        return err_json(StatusCode::NOT_FOUND, "share này không phải bảng");
    };
    let schema = match crate::data::load_schema(&state.pool, tid).await {
        Ok(Some(s)) => s,
        _ => return err_json(StatusCode::GONE, "bảng được chia sẻ đã bị xoá"),
    };
    let fields: Vec<FedFieldDef> = schema.fields.iter().map(fed_field_from_row).collect();
    let hash = schema_hash_of(&fields);
    Json(json!({ "name": schema.table.name, "fields": fields, "hash": hash })).into_response()
}

#[derive(Deserialize)]
struct RecordsQuery {
    /// Con trỏ (modified_at, id) — chỉ lấy các dòng đứng sau con trỏ.
    since: Option<String>,
    after_id: Option<String>,
    limit: Option<i64>,
}

async fn fed_share_records(
    State(state): State<AppState>,
    auth: FedAuth,
    Path(share_id): Path<Uuid>,
    Query(q): Query<RecordsQuery>,
) -> Response {
    if let Err(e) = fed_version_gate_from(&state, &auth.peer).await {
        return e;
    }
    let share = match load_share_for_peer(&state, share_id, &auth.peer).await {
        Ok(s) => s,
        Err(e) => return e,
    };
    let Some(tid) = share.table_id else {
        return err_json(StatusCode::NOT_FOUND, "share này không phải bảng");
    };
    // Phòng sâu: bảng trong base E2EE không bao giờ được gửi federation.
    let e2ee: bool = sqlx::query_scalar("select e2ee_base from db_tables where id = $1")
        .bind(tid)
        .fetch_optional(&state.pool)
        .await
        .ok()
        .flatten()
        .unwrap_or(true);
    if e2ee {
        return err_json(StatusCode::FORBIDDEN, "bảng E2EE không federate được");
    }
    let schema = match crate::data::load_schema(&state.pool, tid).await {
        Ok(Some(s)) => s,
        _ => return err_json(StatusCode::GONE, "bảng được chia sẻ đã bị xoá"),
    };
    let since = match q.since.as_deref().map(chrono::DateTime::parse_from_rfc3339) {
        Some(Ok(t)) => Some(t.with_timezone(&chrono::Utc)),
        Some(Err(_)) => {
            return err_json(
                StatusCode::UNPROCESSABLE_ENTITY,
                "tham số since sai định dạng",
            )
        }
        None => None,
    };
    let after_id = match q.after_id.as_deref().map(Uuid::parse_str) {
        Some(Ok(u)) => Some(u),
        Some(Err(_)) => return err_json(StatusCode::UNPROCESSABLE_ENTITY, "tham số after_id sai"),
        None => None,
    };
    let limit = q.limit.unwrap_or(SYNC_BATCH).clamp(1, 1000);
    let physical = &schema.table.physical_name;
    // Gộp giá trị thành một JSON theo key trường: cột riêng (f_<key>) qua
    // jsonb_build_object rồi || cột data (các trường JSONB). Không dùng
    // to_jsonb(t) vì key ở đó là tên cột vật lý, không phải key trường.
    let mut scalar_pairs: Vec<String> = vec![];
    for f in &schema.fields {
        if crate::fields::ddl_for(&f.key, &f.field_type).is_some() {
            scalar_pairs.push(format!(
                "'{}', {}",
                f.key,
                crate::fields::column_name(&f.key)
            ));
        }
    }
    // Delta theo con trỏ khoá (modified_at, id): bắt mọi thay đổi kể cả
    // trash / restore vì cả hai đều chạm modified_at (bổ sung của G18).
    // Không có con trỏ thì lấy từ epoch — đủ cho lần kéo toàn bộ đầu tiên.
    let sql = format!(
        "select id, created_at, modified_at, deleted_at, purged_at,
                jsonb_build_object({}) || t.data as fields
         from {physical} t
         where (t.modified_at, t.id) > ($1::timestamptz, $2::uuid)
         order by t.modified_at, t.id
         limit $3",
        scalar_pairs.join(", "),
    );
    let rows: Vec<DeltaRow> = match sqlx::query_as(AssertSqlSafe(sql))
        .bind(since.unwrap_or(EPOCH_CURSOR))
        .bind(after_id.unwrap_or(Uuid::nil()))
        .bind(limit + 1)
        .fetch_all(&state.pool)
        .await
    {
        Ok(r) => r,
        Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, format!("{e}")),
    };
    let has_more = rows.len() as i64 > limit;
    let rows = if has_more {
        rows[..rows.len() - 1].to_vec()
    } else {
        rows
    };
    let records: Vec<Value> = rows
        .iter()
        .map(|(id, created, modified, deleted, purged, fields)| {
            json!({
                "id": id,
                "data": fields,
                "created_at": created.to_rfc3339(),
                "modified_at": modified.to_rfc3339(),
                // 3.19: gửi mốc xoá THẬT — mirror trước đây fallback giờ nhận,
                // làm "Xoá lúc" sai ngữ nghĩa.
                "deleted_at": deleted.map(|d| d.to_rfc3339()),
                "deleted": deleted.is_some(),
                // V2-10: purged = xoá hẳn phía gốc — mirror gỡ dòng thật.
                "purged": purged.is_some(),
            })
        })
        .collect();
    Json(json!({ "records": records, "has_more": has_more })).into_response()
}

async fn fed_share_file(
    State(state): State<AppState>,
    auth: FedAuth,
    Path(share_id): Path<Uuid>,
) -> Response {
    if let Err(e) = fed_version_gate_from(&state, &auth.peer).await {
        return e;
    }
    let share = match load_share_for_peer(&state, share_id, &auth.peer).await {
        Ok(s) => s,
        Err(e) => return e,
    };
    let Some(fid) = share.file_id else {
        return err_json(StatusCode::NOT_FOUND, "share này không phải tệp");
    };
    // Phòng sâu: tệp E2EE không bao giờ gửi federation.
    let row: Option<(String, String, String)> = sqlx::query_as(
        "select checksum, content_type, name from files where id = $1 and deleted_at is null and e2ee_space is null",
    )
    .bind(fid)
    .fetch_optional(&state.pool)
    .await
    .ok()
    .flatten();
    let Some((checksum, content_type, name)) = row else {
        return err_json(
            StatusCode::GONE,
            "tệp được chia sẻ đã bị xoá hoặc là tệp riêng tư",
        );
    };
    // V2-15: stream blob trực tiếp — trước đây nạp trọn blob (tới 1 TB theo
    // MAX_FILE_SIZE) vào RAM chỉ để trả response, OOM cả hai đầu instance.
    match state
        .files
        .get_stream(&crate::files::blob_key(&checksum))
        .await
    {
        Ok(stream) => {
            let mut res = Response::new(axum::body::Body::from_stream(stream));
            let h = res.headers_mut();
            if let Ok(v) = axum::http::HeaderValue::from_str(&checksum) {
                h.insert("X-ZentBase-Fed-Checksum", v);
            }
            if let Ok(v) = axum::http::HeaderValue::from_str(&name) {
                h.insert("X-ZentBase-Fed-Name", v);
            }
            if let Ok(v) = axum::http::HeaderValue::from_str(&content_type) {
                h.insert(reqwest::header::CONTENT_TYPE.as_str(), v);
            }
            res.into_response()
        }
        Err(e) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("không đọc được blob: {e}"),
        ),
    }
}

async fn fed_share_unsubscribe(
    State(state): State<AppState>,
    auth: FedAuth,
    Path(share_id): Path<Uuid>,
) -> Response {
    if let Err(e) = fed_version_gate_from(&state, &auth.peer).await {
        return e;
    }
    // Chấp nhận cả share đã thu hồi: bên nhận gỡ dọn của họ vẫn hợp lệ.
    let row: Option<ShareRow> = sqlx::query_as(
        "select id, peer_id, kind, table_id, file_id, mode, status, created_at
         from fed_shares where id = $1",
    )
    .bind(share_id)
    .fetch_optional(&state.pool)
    .await
    .ok()
    .flatten();
    let Some(share) = row.filter(|s| s.peer_id == auth.peer.id) else {
        return err_json(StatusCode::NOT_FOUND, "share không tồn tại");
    };
    close_share(&state.pool, share.id, &auth.peer.name).await;
    Json(json!({ "status": "closed" })).into_response()
}

// ---------- worker đồng bộ ----------

/// Vòng quét: mỗi 20 giây bắt tay mọi peer (cập nhật trạng thái hiển thị)
/// rồi đồng bộ từng share đang nhận. Thu hồi bên phát sinh lan tới đây trong
/// đúng một vòng quét — đúng tiêu chí ~1 phút của G18.
pub async fn sync_loop(state: AppState) {
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(SYNC_INTERVAL_SECS)).await;
        if let Ok(peers) = list_peers(&state.pool).await {
            // V2-51: ping song song — tuần tự 10s/peer khiến K peer chết
            // hoãn K×10s+20s, phá SLO lan thu hồi ~1 phút (nhánh share đã
            // song song từ 2.14).
            let futs: Vec<_> = peers
                .into_iter()
                .map(|peer| {
                    let state = state.clone();
                    async move {
                        // Bắt tay thầm lặng: kết quả ghi vào last_ok_at /
                        // last_error để trang quản trị hiển thị, không log ồn.
                        let _ = ping_peer(&state, &peer).await;
                    }
                })
                .collect();
            futures_util::future::join_all(futs).await;
        }
        // 2.14: share suspended KHÔNG vào vòng sync — mỗi 20 giây lại gặp
        // 409 lại INSERT notification/audit là spam không dừng (~4.320/ngày).
        // Suspended chờ admin gỡ share hoặc nguồn nâng cấp; ping peer vẫn chạy
        // để last_error cập nhật khi nguồn đã lên major mới.
        let inbounds: Vec<InboundRow> =
            match sqlx::query_as("select * from fed_inbound_shares where status = 'active'")
                .fetch_all(&state.pool)
                .await
            {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!(%e, "vòng đồng bộ federation không đọc được share nhận");
                    continue;
                }
            };
        // Đồng bộ từng share song song: một peer chết chậm không làm trễ
        // lan truyền thu hồi của các share còn lại.
        let futs: Vec<_> = inbounds
            .into_iter()
            .map(|inbound| {
                let state = state.clone();
                async move {
                    if let Err(e) = sync_one(&state, &inbound).await {
                        tracing::warn!(%e, share = %inbound.origin_share_id, "đồng bộ federation lỗi");
                        // V2-42: 401/5xx trước đây chỉ return Err — không set
                        // last_error, không notification: federation đứt hoàn
                        // toàn im lặng. Ghi vào hàng share + báo người nhận
                        // một lần khi last_error đổi (không spam mỗi vòng).
                        let _ = sqlx::query(
                            "update fed_inbound_shares
                             set last_error = $2,
                                 last_error_at = now()
                             where id = $1 and (last_error is distinct from $2 or last_error_at < now() - interval '1 hour')",
                        )
                        .bind(inbound.id)
                        .bind(&e)
                        .execute(&state.pool)
                        .await;
                        if let Some(owner) = inbound.accepted_by {
                            let changed: bool = sqlx::query_scalar(
                                "select last_error = $2 from fed_inbound_shares where id = $1",
                            )
                            .bind(inbound.id)
                            .bind(&e)
                            .fetch_one(&state.pool)
                            .await
                            .unwrap_or(true);
                            if changed {
                                let _ = sqlx::query(
                                    "insert into notifications (user_id, kind, body, link)
                                     values ($1, 'federation', $2, '/app/federation')",
                                )
                                .bind(owner)
                                .bind(format!(
                                    "Đồng bộ chia sẻ “{}” lỗi: {e}",
                                    inbound.item_name
                                ))
                                .execute(&state.pool)
                                .await;
                            }
                        }
                    }
                }
            })
            .collect();
        futures_util::future::join_all(futs).await;
    }
}

/// Đồng bộ một share nhận: hỏi trạng thái, áp cấu trúc mới nếu có, kéo delta
/// bản ghi. Lỗi 410 → gỡ mirror; 409 → treo chờ quản trị.
async fn sync_one(state: &AppState, inbound: &InboundRow) -> Result<(), String> {
    let peer: Option<PeerRow> = sqlx::query_as(
        "select id, instance_id, name, base_url, public_key, their_version, last_ok_at, last_error
         from fed_peers where id = $1",
    )
    .bind(inbound.origin_peer_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| format!("không tra được peer: {e}"))?;
    let Some(peer) = peer else {
        return Err("peer đã bị xoá khỏi whitelist".into());
    };
    let status_resp = signed_call(
        state,
        &peer,
        "GET",
        &format!("/fed/v1/shares/{}/status", inbound.origin_share_id),
        Vec::new(),
    )
    .await?;
    let status = status_resp.status();
    if status == StatusCode::GONE || status == StatusCode::NOT_FOUND {
        // Bên phát sinh đã thu hồi hoặc đã xoá nội dung — gỡ mirror.
        return revoke_inbound_mirror(state, inbound).await;
    }
    if !status.is_success() {
        let body: Value = status_resp
            .text()
            .await
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null);
        let msg = body["error"].as_str().unwrap_or("không rõ lỗi").to_owned();
        if status == StatusCode::CONFLICT {
            // Khác major: treo share, giữ mirror, báo quản trị xử lý.
            suspend_inbound(state, inbound, &msg).await;
            return Ok(());
        }
        return Err(format!("trạng thái share HTTP {status}: {msg}"));
    }
    let body: Value = fed_json(status_resp)
        .await
        .map_err(|_| "phản hồi trạng thái không đọc được".to_owned())?;
    if body["status"] == "revoked" || body["status"] == "closed" {
        return revoke_inbound_mirror(state, inbound).await;
    }
    // Hồi sinh nếu từng bị treo và giờ khớp phiên bản trở lại.
    if inbound.status == "suspended" {
        let _ = sqlx::query(
            "update fed_inbound_shares set status = 'active', last_error = '' where id = $1",
        )
        .bind(inbound.id)
        .execute(&state.pool)
        .await;
    }
    match inbound.kind.as_str() {
        "table" => sync_table(state, inbound, &peer, &body).await,
        "file" => sync_file(state, inbound, &peer, &body).await,
        other => Err(format!("loại share lạ: {other}")),
    }
}

/// Thu hồi đã lan tới: gỡ mirror, đổi trạng thái 'revoked', báo người chấp
/// nhận biết chia sẻ vừa bị máy chủ nguồn thu hồi.
async fn revoke_inbound_mirror(state: &AppState, inbound: &InboundRow) -> Result<(), String> {
    drop_mirror(&state.pool, inbound.local_table_id, inbound.local_file_id).await;
    sqlx::query("update fed_inbound_shares set status = 'revoked', last_error = '' where id = $1")
        .bind(inbound.id)
        .execute(&state.pool)
        .await
        .map_err(|e| format!("không đóng được share nhận: {e}"))?;
    if let Some(owner) = inbound.accepted_by {
        let _ = sqlx::query(
            "insert into notifications (user_id, kind, body, link)
             values ($1, 'federation', $2, '/app/federation')",
        )
        .bind(owner)
        .bind(format!(
            "Chia sẻ liên máy chủ “{}” đã bị {} thu hồi — bản sao chỉ đọc đã gỡ khỏi máy chủ này.",
            inbound.item_name, inbound.origin_name
        ))
        .execute(&state.pool)
        .await;
    }
    let _ = audit(
        &state.pool,
        None,
        "fed.inbound_revoked",
        &inbound.item_name,
        json!({ "share_id": inbound.origin_share_id, "peer": inbound.origin_name }),
        None,
    )
    .await;
    Ok(())
}

/// Treo share (khác major): giữ mirror, dừng đồng bộ, báo quản trị.
async fn suspend_inbound(state: &AppState, inbound: &InboundRow, msg: &str) {
    // rows_affected = 0 nghĩa là đã suspended từ trước — không lặp thông báo.
    let rows = sqlx::query(
        "update fed_inbound_shares set status = 'suspended', last_error = $2
         where id = $1 and status = 'active'",
    )
    .bind(inbound.id)
    .bind(msg)
    .execute(&state.pool)
    .await;
    if !matches!(&rows, Ok(r) if r.rows_affected() > 0) {
        return;
    }
    if let Some(owner) = inbound.accepted_by {
        let _ = sqlx::query(
            "insert into notifications (user_id, kind, body, link)
             values ($1, 'federation', $2, '/app/federation')",
        )
        .bind(owner)
        .bind(format!(
            "Đồng bộ chia sẻ “{}” tạm dừng: {msg}. Gỡ share hoặc chờ máy chủ nguồn nâng cấp cùng phiên bản lớn.",
            inbound.item_name
        ))
        .execute(&state.pool)
        .await;
    }
    let _ = audit(
        &state.pool,
        None,
        "fed.sync_suspended",
        &inbound.item_name,
        json!({ "share_id": inbound.origin_share_id, "error": msg }),
        None,
    )
    .await;
}

/// Đồng bộ bảng nhận: áp cấu trúc mới (nếu vân đổi) rồi kéo delta bản ghi.
async fn sync_table(
    state: &AppState,
    inbound: &InboundRow,
    peer: &PeerRow,
    status: &Value,
) -> Result<(), String> {
    let Some(table_id) = inbound.local_table_id else {
        return Err("share bảng không có bảng mirror".into());
    };
    let remote_hash = status["schema_hash"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    if remote_hash != inbound.schema_hash {
        let schema_resp = signed_call(
            state,
            peer,
            "GET",
            &format!("/fed/v1/shares/{}/schema", inbound.origin_share_id),
            Vec::new(),
        )
        .await?;
        if !schema_resp.status().is_success() {
            return Err(format!(
                "không tải được cấu trúc mới (HTTP {})",
                schema_resp.status()
            ));
        }
        let schema: FedSchema = fed_json(schema_resp)
            .await
            .map_err(|_| "cấu trúc mới không đọc được".to_owned())?;
        apply_schema(state, table_id, &schema).await?;
        sqlx::query("update fed_inbound_shares set schema_hash = $2 where id = $1")
            .bind(inbound.id)
            .bind(&schema.hash)
            .execute(&state.pool)
            .await
            .map_err(|e| format!("không ghi vân cấu trúc: {e}"))?;
    }
    let schema = crate::data::load_schema(&state.pool, table_id)
        .await
        .map_err(|e| format!("không nạp schema mirror: {e:#}"))?
        .ok_or_else(|| "bảng mirror không tồn tại".to_owned())?;
    sync_records(state, inbound, &schema).await?;
    sqlx::query(
        "update fed_inbound_shares set last_sync_at = now(), last_error = '' where id = $1",
    )
    .bind(inbound.id)
    .execute(&state.pool)
    .await
    .map_err(|e| format!("không ghi thời điểm đồng bộ: {e}"))?;
    Ok(())
}

/// Áp cấu trúc gốc mới lên mirror: thêm trường thiếu (kèm ALTER TABLE cột
/// riêng), bỏ trường thừa, cập nhật nhãn / cấu hình. Trường đổi kiểu được xử
/// lý như bỏ + thêm lại.
async fn apply_schema(state: &AppState, table_id: Uuid, schema: &FedSchema) -> Result<(), String> {
    let local = crate::data::load_schema(&state.pool, table_id)
        .await
        .map_err(|e| format!("không nạp schema mirror: {e:#}"))?
        .ok_or_else(|| "bảng mirror không tồn tại".to_owned())?;
    let physical = &local.table.physical_name;
    // Trường từ wire phải qua cùng bộ quy tắc như trường nội bộ: key hợp lệ và
    // kiểu thuộc danh sách cho phép — không tin tưởng anything peer gửi.
    for f in &schema.fields {
        if !crate::fields::valid_key(&f.key) {
            return Err(format!("trường mirror có key không hợp lệ: {}", f.key));
        }
        if !crate::fields::is_valid_type(&f.field_type) {
            return Err(format!(
                "trường mirror có kiểu không hỗ trợ: {}",
                f.field_type
            ));
        }
    }
    // Bỏ trường cục bộ không còn ở gốc (trừ hệ thống tự sinh luôn giữ).
    for f in &local.fields {
        if !schema.fields.iter().any(|rf| rf.key == f.key) {
            let _ = sqlx::query("delete from fields where id = $1")
                .bind(f.id)
                .execute(&state.pool)
                .await;
        }
    }
    // Thêm / cập nhật trường theo gốc.
    let mut position: i32 = 0;
    for f in &schema.fields {
        position += 1;
        match local.fields.iter().find(|lf| lf.key == f.key) {
            Some(lf) if lf.field_type == f.field_type => {
                let _ = sqlx::query(
                    "update fields set name = $2, config = $3::jsonb, is_primary = $4, required = $5, position = $6
                     where id = $1",
                )
                .bind(lf.id)
                .bind(&f.name)
                .bind(&f.config)
                .bind(f.is_primary)
                .bind(f.required)
                .bind(position)
                .execute(&state.pool)
                .await;
            }
            Some(lf) => {
                // Đổi kiểu: bỏ hàng cũ, THẢ cột vật lý cũ rồi thêm lại như
                // trường mới — `add column if not exists` với cột cũ còn sống
                // là no-op và share kẹt lỗi vĩnh viễn.
                let _ = sqlx::query("delete from fields where id = $1")
                    .bind(lf.id)
                    .execute(&state.pool)
                    .await;
                let had_own_column = crate::fields::ddl_for(&lf.key, &lf.field_type).is_some();
                if had_own_column {
                    let col = crate::fields::column_name(&lf.key);
                    let _ = sqlx::query(AssertSqlSafe(format!(
                        "alter table {physical} drop column if exists {col}"
                    )))
                    .execute(&state.pool)
                    .await;
                }
                insert_mirror_field(state, table_id, physical, f, position).await?;
                // V2-11: cột mới rỗng — dòng cũ không vào delta (modified_at
                // không đổi) nên giá trị mất vĩnh viễn. Chạm modified_at toàn
                // bảng để lần sync kế đẩy lại mọi dòng qua cột mới.
                if had_own_column || crate::fields::ddl_for(&f.key, &f.field_type).is_some() {
                    let _ = sqlx::query(AssertSqlSafe(format!(
                        "update {physical} set modified_at = now()"
                    )))
                    .execute(&state.pool)
                    .await;
                }
            }
            None => {
                insert_mirror_field(state, table_id, physical, f, position).await?;
            }
        }
    }
    Ok(())
}

/// Thêm một trường vào mirror: hàng fields + cột riêng khi kiểu có cột vật lý.
async fn insert_mirror_field(
    state: &AppState,
    table_id: Uuid,
    physical: &str,
    f: &FedFieldDef,
    position: i32,
) -> Result<(), String> {
    if let Some(ddl) = crate::fields::ddl_for(&f.key, &f.field_type) {
        sqlx::query(AssertSqlSafe(format!(
            "alter table {physical} add column if not exists {ddl}"
        )))
        .execute(&state.pool)
        .await
        .map_err(|e| format!("không thêm cột mirror: {e}"))?;
    }
    sqlx::query(
        "insert into fields (table_id, key, name, field_type, config, is_primary, required, position)
         values ($1, $2, $3, $4, $5::jsonb, $6, $7, $8)
         on conflict (table_id, key) do nothing",
    )
    .bind(table_id)
    .bind(&f.key)
    .bind(&f.name)
    .bind(&f.field_type)
    .bind(&f.config)
    .bind(f.is_primary)
    .bind(f.required)
    .bind(position)
    .execute(&state.pool)
    .await
    .map_err(|e| format!("không thêm trường mirror: {e}"))?;
    Ok(())
}

/// Kéo delta bản ghi theo con trỏ (modified_at, id) cho đến khi hết đợt;
/// upsert từng bản ghi vào bảng mirror. Con trỏ lưu về DB sau mỗi vòng.
async fn sync_records(
    state: &AppState,
    inbound: &InboundRow,
    schema: &crate::data::TableSchema,
) -> Result<(), String> {
    let peer: PeerRow = sqlx::query_as(
        "select id, instance_id, name, base_url, public_key, their_version, last_ok_at, last_error
         from fed_peers where id = $1",
    )
    .bind(inbound.origin_peer_id)
    .fetch_one(&state.pool)
    .await
    .map_err(|e| format!("không tra được peer: {e}"))?;
    let mut since = inbound.sync_cursor;
    let mut after_id = Uuid::nil();
    let mut total = 0usize;
    loop {
        let path = format!(
            "/fed/v1/shares/{}/records?since={}&after_id={}&limit={}",
            inbound.origin_share_id,
            urlencode(&since.to_rfc3339()),
            after_id,
            SYNC_BATCH,
        );
        let resp = signed_call(state, &peer, "GET", &path, Vec::new()).await?;
        if !resp.status().is_success() {
            return Err(format!("kéo bản ghi HTTP {}", resp.status()));
        }
        let body: Value = fed_json(resp)
            .await
            .map_err(|_| "phản hồi bản ghi không đọc được".to_owned())?;
        let records = body["records"].as_array().cloned().unwrap_or_default();
        let has_more = body["has_more"].as_bool().unwrap_or(false);
        for rec in &records {
            // V2-10: bản ghi đã purge phía gốc — gỡ thật khỏi mirror, không
            // upsert (upsert chỉ gắn deleted_at vẫn để dòng sống mãi).
            if rec["purged"].as_bool().unwrap_or(false) {
                let Some(rid) = Uuid::parse_str(rec["id"].as_str().unwrap_or("")).ok() else {
                    continue;
                };
                let physical = &schema.table.physical_name;
                let _ = sqlx::query(AssertSqlSafe(format!(
                    "delete from {physical} where id = $1::uuid"
                )))
                .bind(rid)
                .execute(&state.pool)
                .await;
                if let (Some(m), Some(id)) = (
                    chrono::DateTime::parse_from_rfc3339(rec["modified_at"].as_str().unwrap_or(""))
                        .ok(),
                    Uuid::parse_str(rec["id"].as_str().unwrap_or("")).ok(),
                ) {
                    since = m.with_timezone(&chrono::Utc);
                    after_id = id;
                }
                total += 1;
                continue;
            }
            upsert_mirror_record(state, schema, rec).await?;
            if let (Some(m), Some(id)) = (
                chrono::DateTime::parse_from_rfc3339(rec["modified_at"].as_str().unwrap_or(""))
                    .ok(),
                Uuid::parse_str(rec["id"].as_str().unwrap_or("")).ok(),
            ) {
                since = m.with_timezone(&chrono::Utc);
                after_id = id;
            }
            total += 1;
            if total >= SYNC_MAX_PER_ROUND {
                break;
            }
        }
        if !has_more || total >= SYNC_MAX_PER_ROUND {
            break;
        }
    }
    if total > 0 {
        sqlx::query("update fed_inbound_shares set sync_cursor = $2 where id = $1")
            .bind(inbound.id)
            .bind(since)
            .execute(&state.pool)
            .await
            .map_err(|e| format!("không lưu con trỏ đồng bộ: {e}"))?;
    }
    Ok(())
}

/// Mã hoá giá trị cho query string của đường dẫn chữ ký (chữ ký phải khớp
/// chính xác chuỗi query bên nhận — không để dấu '+' / ':' làm lệch).
fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Ghi một bản ghi gốc vào bảng mirror: INSERT ... ON CONFLICT (id) DO UPDATE
/// cho cả cột riêng lẫn JSONB — viết trực tiếp, không đi qua validate (mirror
/// theo đúng dữ liệu gốc, kể cả trạng thái thùng rác).
async fn upsert_mirror_record(
    state: &AppState,
    schema: &crate::data::TableSchema,
    rec: &Value,
) -> Result<(), String> {
    let Ok(id) = Uuid::parse_str(rec["id"].as_str().unwrap_or("")) else {
        return Err("bản ghi gốc thiếu id".into());
    };
    let fields = rec["data"].as_object().cloned().unwrap_or_default();
    // Phân tách như split_write của data.rs nhưng không validate: giữ đúng
    // giá trị gốc kể cả khi rule validate cục bộ sẽ khác.
    let mut cols: Vec<(&crate::data::FieldRow, Value)> = vec![];
    let mut json = Map::new();
    for f in &schema.fields {
        let Some(v) = fields.get(&f.key) else {
            continue;
        };
        if f.field_type == "link_to_record"
            || crate::fields::JSONB_TYPES.contains(&f.field_type.as_str())
        {
            json.insert(f.key.clone(), v.clone());
        } else if crate::fields::ddl_for(&f.key, &f.field_type).is_some() {
            cols.push((f, v.clone()));
        }
    }
    let physical = &schema.table.physical_name;
    let mut sets: Vec<String> = vec![
        "modified_at = excluded.modified_at".into(),
        "created_at = excluded.created_at".into(),
        "deleted_at = excluded.deleted_at".into(),
    ];
    for (f, _) in &cols {
        sets.push(format!(
            "{} = excluded.{}",
            crate::fields::column_name(&f.key),
            crate::fields::column_name(&f.key)
        ));
    }
    let mut col_list: Vec<String> = vec![
        "id".into(),
        "created_at".into(),
        "modified_at".into(),
        "deleted_at".into(),
        "data".into(),
    ];
    let mut casts: Vec<String> = vec![
        "$1::uuid".into(),
        "$2::timestamptz".into(),
        "$3::timestamptz".into(),
        "$4::timestamptz".into(),
        "$5::jsonb".into(),
    ];
    let mut binds: Vec<Value> = vec![
        Value::String(id.to_string()),
        Value::String(rec["created_at"].as_str().unwrap_or_default().to_owned()),
        Value::String(rec["modified_at"].as_str().unwrap_or_default().to_owned()),
        // Mốc xoá lấy từ phía phát sinh khi có (đồng hồ một nguồn); chỉ dùng
        // giờ máy nhận khi gốc không gắn kèm.
        if rec["deleted"].as_bool().unwrap_or(false) {
            Value::String(
                rec["deleted_at"]
                    .as_str()
                    .map(|s| s.to_owned())
                    .unwrap_or_else(|| chrono::Utc::now().to_rfc3339()),
            )
        } else {
            Value::Null
        },
        Value::Object(json),
    ];
    let mut n = 5;
    for (f, v) in &cols {
        n += 1;
        col_list.push(crate::fields::column_name(&f.key));
        casts.push(format!(
            "${n}::{}",
            crate::fields::column_pg_type(&f.field_type)
        ));
        binds.push(v.clone());
    }
    let sql = format!(
        "insert into {physical} ({}) values ({})
         on conflict (id) do update set {}",
        col_list.join(", "),
        casts.join(", "),
        sets.join(", "),
    );
    let mut query = sqlx::query(AssertSqlSafe(sql));
    for v in &binds {
        query = crate::data::bind_col(query, v);
    }
    query
        .execute(&state.pool)
        .await
        .map_err(|e| format!("không ghi bản ghi mirror {id}: {e}"))?;
    Ok(())
}

/// Đồng bộ tệp nhận: nếu nội dung gốc đổi checksum thì tải lại và tạo thêm
/// phiên bản cục bộ — mirror luôn là bản sao mới nhất của gốc.
async fn sync_file(
    state: &AppState,
    inbound: &InboundRow,
    peer: &PeerRow,
    status: &Value,
) -> Result<(), String> {
    let Some(file_id) = inbound.local_file_id else {
        return Err("share tệp không có tệp mirror".into());
    };
    let local: Option<String> = sqlx::query_scalar("select checksum from files where id = $1")
        .bind(file_id)
        .fetch_optional(&state.pool)
        .await
        .map_err(|e| format!("không tra được tệp mirror: {e}"))?;
    let Some(checksum) = local.filter(|c| !c.is_empty()) else {
        // Tệp mirror đã bị xoá cục bộ: người nhận chủ động gỡ — đóng share,
        // không để kẹt 'active' mãi với nguồn không bao giờ đồng bộ được.
        sqlx::query(
            "update fed_inbound_shares set status = 'closed', last_error = '' where id = $1",
        )
        .bind(inbound.id)
        .execute(&state.pool)
        .await
        .map_err(|e| format!("không đóng share tệp đã xoá: {e}"))?;
        return Ok(());
    };
    let remote_checksum = status["checksum"].as_str().unwrap_or_default().to_owned();
    if remote_checksum.is_empty() || remote_checksum == checksum {
        sqlx::query(
            "update fed_inbound_shares set last_sync_at = now(), last_error = '' where id = $1",
        )
        .bind(inbound.id)
        .execute(&state.pool)
        .await
        .ok();
        return Ok(());
    }
    let resp = signed_call(
        state,
        peer,
        "GET",
        &format!("/fed/v1/shares/{}/file", inbound.origin_share_id),
        Vec::new(),
    )
    .await?;
    if !resp.status().is_success() {
        return Err(format!("tải lại tệp HTTP {}", resp.status()));
    }
    let new_checksum = resp
        .headers()
        .get("X-ZentBase-Fed-Checksum")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_owned();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("không đọc được nội dung mới: {e}"))?;
    let size = bytes.len() as i64;
    if new_checksum != remote_checksum {
        return Err("checksum tệp gốc đổi giữa hai lần đọc — thử lại vòng sau".into());
    }
    state
        .files
        .put(&crate::files::blob_key(&new_checksum), bytes)
        .await
        .map_err(|e| format!("không ghi kho tệp: {e}"))?;
    let _ = sqlx::query(
        "insert into file_blobs (checksum, size, content_type) values ($1, $2, $3)
         on conflict (checksum) do nothing",
    )
    .bind(&new_checksum)
    .bind(size)
    .bind(&content_type)
    .execute(&state.pool)
    .await;
    sqlx::query("update file_blobs set refcount = refcount + 1 where checksum = $1")
        .bind(&new_checksum)
        .execute(&state.pool)
        .await
        .map_err(|e| format!("không đếm tham chiếu blob: {e}"))?;
    // V2-40: trừ refcount của blob CŨ — mỗi lần đổi nội dung là một blob rơi
    // khỏi tham chiếu; không trừ thì object store rò rỉ tuyến tính theo số
    // lần sửa.
    sqlx::query("update file_blobs set refcount = greatest(refcount - 1, 0) where checksum = $1")
        .bind(&checksum)
        .execute(&state.pool)
        .await
        .ok();
    let actor = inbound.accepted_by;
    sqlx::query(
        "update files set checksum = $2, size = $3, content_type = $4, updated_at = now()
         where id = $1",
    )
    .bind(file_id)
    .bind(&new_checksum)
    .bind(size)
    .bind(&content_type)
    .execute(&state.pool)
    .await
    .map_err(|e| format!("không cập nhật tệp mirror: {e}"))?;
    let _ = sqlx::query(
        "insert into file_versions (file_id, version, checksum, size, content_type, created_by)
         values ($1, (select coalesce(max(version), 0) + 1 from file_versions where file_id = $1), $2, $3, $4, $5)",
    )
    .bind(file_id)
    .bind(&new_checksum)
    .bind(size)
    .bind(&content_type)
    .bind(actor)
    .execute(&state.pool)
    .await;
    sqlx::query(
        "update fed_inbound_shares set last_sync_at = now(), last_error = '' where id = $1",
    )
    .bind(inbound.id)
    .execute(&state.pool)
    .await
    .ok();
    Ok(())
}

// ---------- REST /api/v1/federation (API-first, UI gọi cùng tầng logic) ----------

pub fn api_router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/federation/peers",
            get(peers_list_api).post(peer_add_api),
        )
        .route("/api/v1/federation/peers/{id}", delete(peer_remove_api))
        .route("/api/v1/federation/peers/{id}/ping", post(peer_ping_api))
        .route(
            "/api/v1/federation/shares",
            get(shares_list_api).post(share_create_api),
        )
        .route(
            "/api/v1/federation/shares/{id}/revoke",
            post(share_revoke_api),
        )
        .route(
            "/api/v1/federation/inbound",
            get(inbound_list_api).post(inbound_accept_api),
        )
        .route(
            "/api/v1/federation/inbound/{id}",
            delete(inbound_remove_api),
        )
}

fn peer_json(p: &PeerRow) -> Value {
    json!({
        "id": p.id,
        "instance_id": p.instance_id,
        "name": p.name,
        "base_url": p.base_url,
        "public_key": p.public_key,
        "their_version": p.their_version,
        "last_ok_at": p.last_ok_at.map(|t| t.to_rfc3339()),
        "last_error": p.last_error,
    })
}

async fn peers_list_api(
    State(state): State<AppState>,
    _current: authz::Access<authz::ManageMembers>,
) -> Result<Response, AppError> {
    let peers = list_peers(&state.pool).await?;
    Ok(Json(json!({ "peers": peers.iter().map(peer_json).collect::<Vec<_>>() })).into_response())
}

#[derive(Deserialize)]
struct PeerAddBody {
    pub url: String,
}

async fn peer_add_api(
    State(state): State<AppState>,
    current: authz::Access<authz::ManageMembers>,
    axum::Json(body): axum::Json<PeerAddBody>,
) -> Result<Response, AppError> {
    match add_peer(&state, current.current.user.id, &body.url).await {
        Ok(p) => Ok((
            StatusCode::CREATED,
            Json(json!({ "peer": peer_json(&p), "ok": true })),
        )
            .into_response()),
        Err(e) => Ok(err_json(StatusCode::UNPROCESSABLE_ENTITY, e)),
    }
}

async fn peer_remove_api(
    State(state): State<AppState>,
    current: authz::Access<authz::ManageMembers>,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    match remove_peer(&state, current.current.user.id, id).await {
        Ok(()) => Ok(StatusCode::NO_CONTENT.into_response()),
        Err(e) => Ok(err_json(StatusCode::UNPROCESSABLE_ENTITY, e)),
    }
}

async fn peer_ping_api(
    State(state): State<AppState>,
    _current: authz::Access<authz::ManageMembers>,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    let peer: Option<PeerRow> = sqlx::query_as(
        "select id, instance_id, name, base_url, public_key, their_version, last_ok_at, last_error
         from fed_peers where id = $1",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await?;
    let Some(peer) = peer else {
        return Ok(err_json(StatusCode::NOT_FOUND, "không có máy chủ như vậy"));
    };
    match ping_peer(&state, &peer).await {
        Ok(()) => Ok(Json(json!({ "ok": true })).into_response()),
        Err(e) => Ok(err_json(StatusCode::BAD_GATEWAY, e)),
    }
}

#[derive(sqlx::FromRow)]
struct ShareListRow {
    id: Uuid,
    kind: String,
    mode: String,
    status: String,
    created_at: chrono::DateTime<chrono::Utc>,
    peer_id: Uuid,
    peer_name: String,
    item_name: String,
    table_id: Option<Uuid>,
    file_id: Option<Uuid>,
}

async fn outbound_rows(pool: &PgPool) -> Result<Vec<ShareListRow>, AppError> {
    let rows = sqlx::query_as::<_, ShareListRow>(
        "select s.id, s.kind, s.mode, s.status, s.created_at, s.peer_id,
                p.name as peer_name,
                coalesce(t.name, f.name, '') as item_name,
                s.table_id, s.file_id
         from fed_shares s
         join fed_peers p on p.id = s.peer_id
         left join db_tables t on t.id = s.table_id
         left join files f on f.id = s.file_id
         order by s.created_at desc",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

async fn share_json(state: &AppState, s: &ShareListRow) -> Value {
    let mut invite = String::new();
    if let Ok(peers) = list_peers(&state.pool).await {
        for p in peers.iter().filter(|p| p.id == s.peer_id) {
            invite = invitation_code(
                state,
                &ShareRow {
                    id: s.id,
                    peer_id: s.peer_id,
                    kind: s.kind.clone(),
                    table_id: s.table_id,
                    file_id: s.file_id,
                    mode: s.mode.clone(),
                    status: s.status.clone(),
                    created_at: s.created_at,
                },
                p,
                &s.item_name,
            )
            .await;
        }
    }
    json!({
        "id": s.id,
        "kind": s.kind,
        "mode": s.mode,
        "status": s.status,
        "peer": s.peer_name,
        "name": s.item_name,
        "created_at": s.created_at.to_rfc3339(),
        "invite": invite,
    })
}

async fn shares_list_api(
    State(state): State<AppState>,
    _current: authz::Access<authz::ManageMembers>,
) -> Result<Response, AppError> {
    let rows = outbound_rows(&state.pool).await?;
    let mut out = vec![];
    for s in &rows {
        out.push(share_json(&state, s).await);
    }
    Ok(Json(json!({ "shares": out })).into_response())
}

#[derive(Deserialize)]
struct ShareCreateBody {
    pub kind: String,
    pub table_id: Option<Uuid>,
    pub file_id: Option<Uuid>,
    pub peer_id: Uuid,
}

async fn share_create_api(
    State(state): State<AppState>,
    current: authz::Access<authz::ManageMembers>,
    axum::Json(body): axum::Json<ShareCreateBody>,
) -> Result<Response, AppError> {
    match create_share(
        &state,
        current.current.user.id,
        &body.kind,
        body.table_id,
        body.file_id,
        body.peer_id,
    )
    .await
    {
        Ok((share, invite)) => Ok((
            StatusCode::CREATED,
            Json(json!({ "id": share.id, "invite": invite, "status": share.status })),
        )
            .into_response()),
        Err(e) => Ok(err_json(StatusCode::UNPROCESSABLE_ENTITY, e)),
    }
}

async fn share_revoke_api(
    State(state): State<AppState>,
    current: authz::Access<authz::ManageMembers>,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    match revoke_share(&state, current.current.user.id, id).await {
        Ok(()) => Ok(StatusCode::NO_CONTENT.into_response()),
        Err(e) => Ok(err_json(StatusCode::UNPROCESSABLE_ENTITY, e)),
    }
}

async fn inbound_list_api(
    State(state): State<AppState>,
    _current: authz::Access<authz::ManageMembers>,
) -> Result<Response, AppError> {
    let rows = sqlx::query_as::<_, InboundRow>(
        "select * from fed_inbound_shares order by created_at desc",
    )
    .fetch_all(&state.pool)
    .await?;
    let out: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "id": r.id,
                "origin": r.origin_name,
                "name": r.item_name,
                "kind": r.kind,
                "status": r.status,
                "last_sync_at": r.last_sync_at.map(|t| t.to_rfc3339()),
                "last_error": r.last_error,
                "table_id": r.local_table_id,
                "file_id": r.local_file_id,
            })
        })
        .collect();
    Ok(Json(json!({ "inbound": out })).into_response())
}

#[derive(Deserialize)]
struct InboundAcceptBody {
    pub code: String,
}

async fn inbound_accept_api(
    State(state): State<AppState>,
    current: authz::Access<authz::ManageMembers>,
    axum::Json(body): axum::Json<InboundAcceptBody>,
) -> Result<Response, AppError> {
    match accept_invitation(&state, current.current.user.id, &body.code).await {
        Ok(row) => Ok((
            StatusCode::CREATED,
            Json(json!({
                "id": row.id,
                "status": row.status,
                "table_id": row.local_table_id,
                "file_id": row.local_file_id,
            })),
        )
            .into_response()),
        Err(e) => Ok(err_json(StatusCode::UNPROCESSABLE_ENTITY, e)),
    }
}

async fn inbound_remove_api(
    State(state): State<AppState>,
    current: authz::Access<authz::ManageMembers>,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    match remove_inbound(&state, current.current.user.id, id).await {
        Ok(()) => Ok(StatusCode::NO_CONTENT.into_response()),
        Err(e) => Ok(err_json(StatusCode::UNPROCESSABLE_ENTITY, e)),
    }
}

// ---------- web UI ----------

/// Trang quản trị federation: khai báo peer, chia sẻ đi, chia sẻ nhận.
pub async fn page(
    State(state): State<AppState>,
    current: authz::Access<authz::ManageMembers>,
) -> Result<Response, AppError> {
    render_page(&state, &current.current, String::new()).await
}

async fn render_page(
    state: &AppState,
    current: &CurrentUser,
    error: String,
) -> Result<Response, AppError> {
    let peers = list_peers(&state.pool).await?;
    let peer_views: Vec<FedPeerView> = peers
        .iter()
        .map(|p| {
            let status = if !p.last_error.is_empty() {
                p.last_error.clone()
            } else if p.last_ok_at.is_some() {
                "đã kết nối".into()
            } else {
                "chưa bắt tay".into()
            };
            FedPeerView {
                id: p.id.to_string(),
                name: p.name.clone(),
                base_url: p.base_url.clone(),
                version: p.their_version.clone(),
                key: p.public_key.chars().take(12).collect(),
                status,
            }
        })
        .collect();
    // Danh sách bảng / tệp còn sống cho form chia sẻ đi.
    let tables: Vec<(String, String)> = sqlx::query_as(
        "select t.id::text, t.name from db_tables t where t.e2ee_base = false order by t.created_at desc limit 200",
    )
    .fetch_all(&state.pool)
    .await?;
    let files: Vec<(String, String)> = sqlx::query_as(
        "select f.id::text, f.name from files f where f.deleted_at is null and f.e2ee_space is null
         order by f.created_at desc limit 200",
    )
    .fetch_all(&state.pool)
    .await?;
    // Share đi kèm mã mời dựng lại từ dữ liệu hiện tại.
    let rows = outbound_rows(&state.pool).await?;
    let mut outbound = vec![];
    for s in &rows {
        // fed_shares chỉ có pending/accepted/revoked/closed — mã mời chỉ có
        // ý nghĩa khi share còn pending (chờ bên nhận) hoặc accepted.
        let invite = match peers
            .iter()
            .find(|p| p.id == s.peer_id)
            .filter(|_| s.status == "pending" || s.status == "accepted")
        {
            Some(p) => {
                invitation_code(
                    state,
                    &ShareRow {
                        id: s.id,
                        peer_id: s.peer_id,
                        kind: s.kind.clone(),
                        table_id: s.table_id,
                        file_id: s.file_id,
                        mode: s.mode.clone(),
                        status: s.status.clone(),
                        created_at: s.created_at,
                    },
                    p,
                    &s.item_name,
                )
                .await
            }
            None => String::new(),
        };
        outbound.push(FedShareView {
            id: s.id.to_string(),
            kind: s.kind.clone(),
            name: s.item_name.clone(),
            peer: s.peer_name.clone(),
            status: s.status.clone(),
            invite,
        });
    }
    let inbound_rows = sqlx::query_as::<_, InboundRow>(
        "select * from fed_inbound_shares order by created_at desc",
    )
    .fetch_all(&state.pool)
    .await?;
    let inbound: Vec<FedInboundView> = inbound_rows
        .iter()
        .map(|r| FedInboundView {
            id: r.id.to_string(),
            origin: r.origin_name.clone(),
            name: r.item_name.clone(),
            kind: r.kind.clone(),
            status: r.status.clone(),
            last_sync: r
                .last_sync_at
                .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
                .unwrap_or_else(|| "chưa đồng bộ".into()),
            mirror_link: match (r.kind.as_str(), r.local_table_id, r.local_file_id) {
                ("table", Some(t), _) => format!("/app/tables/{t}"),
                ("file", _, Some(f)) => format!("/app/files/{f}"),
                _ => "/app/federation".into(),
            },
        })
        .collect();
    Ok(HtmlTemplate(crate::templates::FederationTemplate {
        user: user_view(current),
        peers: peer_views,
        outbound,
        inbound,
        tables,
        files,
        error,
    })
    .into_response())
}

fn user_view(current: &CurrentUser) -> UserView {
    let u = &current.user;
    UserView {
        username: u.username.clone(),
        email: u.email.clone(),
        display_name: u.display_name.clone(),
        role_name: u
            .role_name
            .clone()
            .unwrap_or_else(|| "Thành viên".to_owned()),
        role_key: u.role_key.clone().unwrap_or_else(|| "member".to_owned()),
        can_manage_members: current.can(crate::authz::MEMBER_MANAGE),
        can_read_audit: current.can(crate::authz::AUDIT_READ),
        csrf: current.user.csrf_secret.clone(),
        locale: current.user.locale.clone().unwrap_or_else(|| "vi".into()),
    }
}

pub async fn peer_add_submit(
    State(state): State<AppState>,
    current: authz::Access<authz::ManageMembers>,
    axum::extract::RawForm(raw): axum::extract::RawForm,
) -> Result<Response, AppError> {
    let form: std::collections::HashMap<String, String> = form_urlencoded::parse(raw.as_ref())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let url = form.get("url").cloned().unwrap_or_default();
    match add_peer(&state, current.current.user.id, &url).await {
        Ok(_) => Ok(Redirect::to("/app/federation").into_response()),
        Err(e) => render_page(&state, &current.current, e).await,
    }
}

pub async fn peer_remove_submit(
    State(state): State<AppState>,
    current: authz::Access<authz::ManageMembers>,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    if let Err(e) = remove_peer(&state, current.current.user.id, id).await {
        return render_page(&state, &current.current, e).await;
    }
    Ok(Redirect::to("/app/federation").into_response())
}

pub async fn peer_ping_submit(
    State(state): State<AppState>,
    _current: authz::Access<authz::ManageMembers>,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    let peer: Option<PeerRow> = sqlx::query_as(
        "select id, instance_id, name, base_url, public_key, their_version, last_ok_at, last_error
         from fed_peers where id = $1",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await?;
    if let Some(peer) = peer {
        // Kết quả hiển thị qua trạng thái trên trang sau khi redirect.
        let _ = ping_peer(&state, &peer).await;
    }
    Ok(Redirect::to("/app/federation").into_response())
}

pub async fn share_create_submit(
    State(state): State<AppState>,
    current: authz::Access<authz::ManageMembers>,
    axum::extract::RawForm(raw): axum::extract::RawForm,
) -> Result<Response, AppError> {
    let form: std::collections::HashMap<String, String> = form_urlencoded::parse(raw.as_ref())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let kind = form.get("kind").cloned().unwrap_or_default();
    let table_id = form
        .get("table_id")
        .and_then(|s| Uuid::parse_str(s).ok())
        .filter(|s| !s.is_nil());
    let file_id = form
        .get("file_id")
        .and_then(|s| Uuid::parse_str(s).ok())
        .filter(|s| !s.is_nil());
    let peer_id = form
        .get("peer_id")
        .and_then(|s| Uuid::parse_str(s).ok())
        .unwrap_or(Uuid::nil());
    match create_share(
        &state,
        current.current.user.id,
        &kind,
        table_id,
        file_id,
        peer_id,
    )
    .await
    {
        Ok(_) => Ok(Redirect::to("/app/federation").into_response()),
        Err(e) => render_page(&state, &current.current, e).await,
    }
}

pub async fn share_revoke_submit(
    State(state): State<AppState>,
    current: authz::Access<authz::ManageMembers>,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    if let Err(e) = revoke_share(&state, current.current.user.id, id).await {
        return render_page(&state, &current.current, e).await;
    }
    Ok(Redirect::to("/app/federation").into_response())
}

pub async fn inbound_accept_submit(
    State(state): State<AppState>,
    current: authz::Access<authz::ManageMembers>,
    axum::extract::RawForm(raw): axum::extract::RawForm,
) -> Result<Response, AppError> {
    let form: std::collections::HashMap<String, String> = form_urlencoded::parse(raw.as_ref())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let code = form.get("code").cloned().unwrap_or_default();
    match accept_invitation(&state, current.current.user.id, &code).await {
        Ok(_) => Ok(Redirect::to("/app/federation").into_response()),
        Err(e) => render_page(&state, &current.current, e).await,
    }
}

pub async fn inbound_remove_submit(
    State(state): State<AppState>,
    current: authz::Access<authz::ManageMembers>,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    if let Err(e) = remove_inbound(&state, current.current.user.id, id).await {
        return render_page(&state, &current.current, e).await;
    }
    Ok(Redirect::to("/app/federation").into_response())
}

// ---------- trang mời công khai ----------

/// Trang mời federation tại /fed/invite/<code>: hiển thị nội dung được chia sẻ
/// kèm mã mời để quản trị máy chủ nhận dán vào trang federation của họ.
/// Chữ ký được kiểm tra bằng chính khoá công khai của máy chủ này — mã giả
/// mạo không có trang.
pub async fn invite_page(State(state): State<AppState>, Path(code): Path<String>) -> Response {
    let key = match node_key(&state.pool).await {
        Ok(k) => k,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    let public = key.public_b64();
    let payload = decode_invite(&code, &public).ok();
    let Some(p) = payload else {
        return (
            StatusCode::NOT_FOUND,
            HtmlTemplate(FedInviteTemplate {
                valid: false,
                origin_name: String::new(),
                kind: String::new(),
                name: String::new(),
                expires: String::new(),
                code: String::new(),
            }),
        )
            .into_response();
    };
    let expires = chrono::DateTime::parse_from_rfc3339(&p.expires_at)
        .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_default();
    (
        StatusCode::OK,
        HtmlTemplate(FedInviteTemplate {
            valid: true,
            origin_name: p.origin_name.clone(),
            kind: p.kind.clone(),
            name: p.name.clone(),
            expires,
            code,
        }),
    )
        .into_response()
}

// ---------- unit test ----------

#[cfg(test)]
mod tests {
    use super::*;

    fn payload() -> InvitePayload {
        InvitePayload {
            v: WIRE_VERSION,
            origin_url: "http://127.0.0.1:8080".into(),
            origin_instance: Uuid::new_v4().to_string(),
            origin_name: "ZentBase A".into(),
            peer_instance: Uuid::new_v4().to_string(),
            share_id: Uuid::new_v4().to_string(),
            kind: "table".into(),
            name: "Đơn hàng".into(),
            mode: "read".into(),
            e2ee: false,
            issued_at: "2026-12-16T00:00:00+00:00".into(),
            expires_at: "2099-01-01T00:00:00+00:00".into(),
        }
    }

    #[test]
    fn b64_roundtrip_url_safe() {
        for len in 0..40 {
            let bytes: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            let enc = b64(&bytes);
            assert!(!enc.contains('+') && !enc.contains('/') && !enc.contains('='));
            assert_eq!(unb64(&enc).unwrap(), bytes, "độ dài {len}");
        }
    }

    #[test]
    fn b64_rejects_garbage() {
        assert!(unb64("??!").is_none());
        assert!(unb64("").unwrap().is_empty());
    }

    #[test]
    fn request_signing_input_is_deterministic() {
        let a = request_signing_input("i1", "100", "GET", "/fed/v1/ping", b"");
        let b = request_signing_input("i1", "100", "GET", "/fed/v1/ping", b"");
        assert_eq!(a, b);
        let c = request_signing_input("i2", "100", "GET", "/fed/v1/ping", b"");
        assert_ne!(a, c);
        let d = request_signing_input("i1", "100", "POST", "/fed/v1/ping", b"");
        assert_ne!(a, d);
    }

    #[test]
    fn ed25519_sign_verify_roundtrip() {
        let key = new_signing_key();
        let public = b64(&key.verifying_key().to_bytes());
        let msg = b"noi dung kiem tra chu ky";
        let sig = sign_bytes(&key, msg);
        assert!(verify_bytes(&public, msg, &sig));
        assert!(!verify_bytes(&public, b"bi doi", &sig));
        assert!(!verify_bytes(&public, msg, "AAAA"));
    }

    #[test]
    fn invite_roundtrip_and_tamper() {
        let key = new_signing_key();
        let public = b64(&key.verifying_key().to_bytes());
        let code = encode_invite(&key, &payload());
        let decoded = decode_invite(&code, &public).expect("mã đúng phải giải được");
        assert_eq!(decoded.name, "Đơn hàng");
        assert_eq!(decoded.kind, "table");

        // Sửa một ký tự payload → chữ ký không khớp.
        let (p, s) = code.split_once('.').unwrap();
        let tampered = format!("{}A.{}", p, s);
        assert!(decode_invite(&tampered, &public).is_err());

        // Khoá công khai khác → không tin được.
        let other = b64(&new_signing_key().verifying_key().to_bytes());
        assert!(decode_invite(&code, &other).is_err());
    }

    #[test]
    fn expired_invite_is_rejected() {
        let key = new_signing_key();
        let public = b64(&key.verifying_key().to_bytes());
        let mut p = payload();
        p.expires_at = "2020-01-01T00:00:00+00:00".into();
        let code = encode_invite(&key, &p);
        assert!(decode_invite(&code, &public)
            .err()
            .unwrap()
            .contains("hết hạn"));
    }

    #[test]
    fn invite_wrong_wire_version_rejected() {
        let key = new_signing_key();
        let public = b64(&key.verifying_key().to_bytes());
        let mut p = payload();
        p.v = WIRE_VERSION + 1;
        let code = encode_invite(&key, &p);
        assert!(decode_invite(&code, &public).is_err());
    }

    #[test]
    fn major_version_matching() {
        assert!(major_of("0.1.0").is_some());
        assert_eq!(major_of("2.5.1"), Some(2));
        assert!(major_of("khong-phai").is_none());
        // Bản 2.0: cùng major 2 tương thích, khác major từ chối.
        assert!(compatible("2.0.0"));
        assert!(compatible("2.9.1"));
        assert!(compatible(our_version()));
        assert!(!compatible("0.1.0"));
        assert!(!compatible("1.0.0"));
        assert!(!compatible("rác"));
        assert!(version_error("1.2.3").contains("không khớp phiên bản lớn"));
    }

    #[test]
    fn hex32_roundtrip() {
        let seed = new_signing_key().to_bytes();
        let hex: String = seed.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex_to_32(&hex).unwrap(), seed);
        assert!(hex_to_32("abc").is_none());
        assert!(hex_to_32(&hex[..63]).is_none());
    }

    #[test]
    fn schema_hash_stable_under_reorder() {
        let f = |key: &str| FedFieldDef {
            key: key.into(),
            name: key.into(),
            field_type: "single_line".into(),
            config: Value::Null,
            is_primary: false,
            required: false,
            position: 0,
        };
        let a = vec![f("x"), f("y"), f("z")];
        let mut b = a.clone();
        b.reverse();
        assert_eq!(schema_hash_of(&a), schema_hash_of(&b));
        let mut c = a.clone();
        c[0].field_type = "number".into();
        assert_ne!(schema_hash_of(&a), schema_hash_of(&c));
    }

    #[test]
    fn urlencode_percent_encodes_specials() {
        assert_eq!(urlencode("a b"), "a%20b");
        assert_eq!(
            urlencode("1970-01-01T00:00:00+00:00"),
            "1970-01-01T00%3A00%3A00%2B00%3A00"
        );
        assert_eq!(urlencode("abc-DEF_1.~"), "abc-DEF_1.~");
    }
}
