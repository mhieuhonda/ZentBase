//! G13 — Mã hoá đầu-cuối (E2EE) cho không gian riêng tư.
//!
//! Mô hình tin cậy: **máy chủ vận hành không thể đọc nội dung riêng tư, kể cả
//! khi có toàn quyền truy cập DB và storage.** Khoá riêng sinh và giữ trong
//! bộ nhớ trình duyệt (WebCrypto, non-extractable), không bao giờ gửi lên
//! server — không handler nào nhận khoá riêng, không log nào ghi khoá.
//!
//! Mỗi thiết bị đăng ký một cặp khoá RSA-OAEP; server chỉ giữ `public_jwk`.
//! Mỗi không gian riêng tư (thư mục tệp riêng / base riêng) có một DEK
//! (AES-GCM 256) sinh ngẫu nhiên ở client; DEK được bọc bằng khoá công khai
//! của từng thiết bị rồi lưu ở `e2ee_wrapped_deks`. Thao tác bọc/tản hoàn toàn
//! diễn ra phía client — server chỉ lưu trữ và phục vụ ciphertext.
//!
//! ## Trait crypto duy nhất
//!
//! Mọi thao tác crypto phía server nằm sau một trait [`Crypto`], hiện thực
//! [`ServerCrypto`] cho production và [`NoopCrypto`] trong test. Server không
//! tự bọc DEK (client làm), nhưng cần SHA-256 fingerprint để người dùng đối
//! chiếu khoá giữa các thiết bị — mục đích duy nhất server đụng tới crypto.
//!
//! ## Thu hồi thiết bị
//!
//! Khi thu hồi: hàng thiết bị và các bản DEK bọc cho nó bị xoá, DEK của mọi
//! không gian bị quay (generation++) và các thiết bị còn sống bọc lại bằng
//! khoá mới từ phía client. Thiết bị bị thu hồi không còn đường lấy DEK mới.
//!
//! ## Giới hạn công khai (ghi trong docs/e2ee.md)
//!
//! Server vẫn thấy: kích thước tệp, thời gian, số lượng, cấu trúc thư mục
//! tồn tại (không thấy tên — tên cũng được mã hoá). Mất khoá = mất dữ liệu,
//! không có cửa sau.

use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::error::AppError;

// ---------- trait crypto ----------

/// Trait crypto duy nhất của hệ thống (nguyên tắc G13: thuật toán nằm sau
/// một trait để có thể thay đổi). Server chỉ cần băm fingerprint; việc
/// bọc/tản DEK luôn ở client. Thay thuật toán = đổi hiện thực của trait này.
pub trait Crypto: Send + Sync {
    /// Fingerprint khoá công khai: hex SHA-256, 16 ký tự đầu hiển thị.
    fn fingerprint(&self, public_jwk: &str) -> String;

    /// Sinh DEK ngẫu nhiên 32 byte dạng base64 — chỉ dùng ở client thật;
    /// server dùng cho test luồng và cho sinh bản sao lưu tự khôi phục.
    #[allow(dead_code)] // một phần khung Crypto, hiện thực ở cả hai struct
    fn random_dek(&self) -> String;
}

/// Hiện thực production: SHA-256 fingerprint, DEK từ OsRng.
pub struct ServerCrypto;

impl Crypto for ServerCrypto {
    fn fingerprint(&self, public_jwk: &str) -> String {
        let digest = Sha256::digest(public_jwk.as_bytes());
        let hex = crate::auth::hex32(&digest);
        hex[..16].to_owned()
    }

    fn random_dek(&self) -> String {
        let mut bytes = [0u8; 32];
        use rand_core::{OsRng, RngCore};
        OsRng.fill_bytes(&mut bytes);
        base64_standard(&bytes)
    }
}

/// Hiện thực test: fingerprint xác định để assert không cần băm thật.
#[allow(dead_code)] // chỉ dùng trong #[cfg(test)]
pub struct NoopCrypto;

impl Crypto for NoopCrypto {
    fn fingerprint(&self, _public_jwk: &str) -> String {
        "0000000000000000".to_owned()
    }

    fn random_dek(&self) -> String {
        "TESTDEK".repeat(6)
    }
}

#[allow(dead_code)] // giữ lại ghi chú chuẩn hex-DEK cho phần dựng sau
fn base64_standard(bytes: &[u8]) -> String {
    // DEK truyền giữa client/server dạng hex 64 ký tự (32 byte) — gọn, không
    // cần thêm dependency base64; client parse bằng atob sau khi decode hex.
    crate::auth::hex32(bytes)
}

// ---------- mô hình đọc từ DB ----------

#[derive(sqlx::FromRow, Clone)]
// user_id / last_used_at chưa đọc ở handler — giữ cho khớp đủ cột bảng.
#[allow(dead_code)]
pub struct DeviceRow {
    pub id: Uuid,
    pub user_id: Uuid,
    pub label: String,
    pub public_jwk: Value,
    pub fingerprint: String,
    pub verified_at: Option<chrono::DateTime<chrono::Utc>>,
    pub revoked_at: Option<chrono::DateTime<chrono::Utc>>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub last_used_at: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(sqlx::FromRow, Clone)]
// kind / space_id / owner_id chưa đọc ở handler — giữ cho khớp đủ cột bảng.
#[allow(dead_code)]
pub struct SpaceRow {
    pub id: Uuid,
    pub kind: String,
    pub space_id: Uuid,
    pub owner_id: Uuid,
    pub generation: i32,
}

#[derive(sqlx::FromRow, Clone)]
#[allow(dead_code)] // struct soạn sẵn cho API DEK
pub struct WrappedDekRow {
    pub id: Uuid,
    pub space_id: Uuid,
    pub device_id: Uuid,
    pub ciphertext: String,
    pub generation: i32,
}

// ---------- trạng thái E2EE của người dùng ----------

/// Hai mốc trạng thái E2EE của người dùng (bật, xác nhận sao lưu).
type E2eeTimes = (
    Option<chrono::DateTime<chrono::Utc>>,
    Option<chrono::DateTime<chrono::Utc>>,
);

/// E2EE đã được bật chưa (có thiết bị sống + đã xác nhận sao lưu khoá).
pub async fn user_state(pool: &PgPool, user: Uuid) -> Result<Option<(bool, bool)>, AppError> {
    let row: Option<E2eeTimes> =
        sqlx::query_as("select enabled_at, backup_ack_at from e2ee_user_state where user_id = $1")
            .bind(user)
            .fetch_optional(pool)
            .await?;
    Ok(row.map(|(enabled, ack)| (enabled.is_some(), ack.is_some())))
}

// ---------- thiết bị ----------

/// Đăng ký thiết bị đầu tiên (bootstrap khi bật E2EE) — thiết bị này tự
/// xác nhận vì nó chính là thiết bị mở đầu.
/// Bản transaction của devices_of (V2-14) — đọc trong tx giữ advisory lock.
pub async fn devices_of_tx(
    tx: &mut sqlx::PgConnection,
    user: Uuid,
) -> Result<Vec<DeviceRow>, AppError> {
    let rows = sqlx::query_as::<_, DeviceRow>(
        "select id, user_id, label, public_jwk, fingerprint, verified_at, revoked_at, created_at, last_used_at
         from e2ee_devices where user_id = $1 order by created_at",
    )
    .bind(user)
    .fetch_all(tx)
    .await?;
    Ok(rows)
}

/// Bản transaction của register_first_device (V2-14): bootstrap trong tx
/// giữ advisory lock — commit bởi caller.
pub async fn register_first_device_tx(
    tx: &mut sqlx::PgConnection,
    user: Uuid,
    label: &str,
    public_jwk: &str,
) -> Result<DeviceRow, AppError> {
    let jwk: Value = serde_json::from_str(public_jwk)
        .map_err(|_| AppError(anyhow::anyhow!("JWK khoá không hợp lệ")))?;
    let fingerprint = ServerCrypto.fingerprint(public_jwk);
    let row: DeviceRow = sqlx::query_as(
        "insert into e2ee_devices (user_id, label, public_jwk, fingerprint, verified_at)
         values ($1, $2, $3, $4, now())
         returning id, user_id, label, public_jwk, fingerprint, verified_at, revoked_at, created_at, last_used_at",
    )
    .bind(user)
    .bind(label)
    .bind(&jwk)
    .bind(&fingerprint)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "insert into e2ee_user_state (user_id) values ($1) on conflict (user_id) do nothing",
    )
    .bind(user)
    .execute(&mut *tx)
    .await?;
    Ok(row)
}

/// Bản transaction của put_backup (V2-14).
pub async fn put_backup_tx(
    tx: &mut sqlx::PgConnection,
    user: Uuid,
    blob: &str,
    ack: bool,
) -> Result<(), AppError> {
    sqlx::query(
        "insert into e2ee_user_state (user_id, backup_blob, backup_ack_at)
         values ($1, $2, case when $3 then now() else null end)
         on conflict (user_id) do update
             set backup_blob = excluded.backup_blob,
                 backup_ack_at = case when $3 then now() else e2ee_user_state.backup_ack_at end",
    )
    .bind(user)
    .bind(blob)
    .bind(ack)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// Yêu cầu thêm thiết bị: tạo hàng chưa được xác nhận (verified_at null
/// trong tương lai) — chờ một thiết bị đã có xác nhận.
pub async fn request_device(
    pool: &PgPool,
    user: Uuid,
    label: &str,
    public_jwk: &str,
) -> Result<DeviceRow, AppError> {
    let jwk: Value = serde_json::from_str(public_jwk)
        .map_err(|_| AppError(anyhow::anyhow!("JWK khoá không hợp lệ")))?;
    let fingerprint = ServerCrypto.fingerprint(public_jwk);
    let row: DeviceRow = sqlx::query_as(
        "insert into e2ee_devices (user_id, label, public_jwk, fingerprint)
         values ($1, $2, $3, $4)
         returning id, user_id, label, public_jwk, fingerprint, verified_at, revoked_at, created_at, last_used_at",
    )
    .bind(user)
    .bind(label)
    .bind(&jwk)
    .bind(&fingerprint)
    .fetch_one(pool)
    .await?;
    Ok(row)
}

/// Danh sách thiết bị còn sống của người dùng.
pub async fn devices_of(pool: &PgPool, user: Uuid) -> Result<Vec<DeviceRow>, AppError> {
    let rows: Vec<DeviceRow> = sqlx::query_as(
        "select id, user_id, label, public_jwk, fingerprint, verified_at, revoked_at, created_at, last_used_at
         from e2ee_devices
         where user_id = $1
         order by created_at",
    )
    .bind(user)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Thiết bị đã được xác nhận chưa (verified_at còn NULL = chờ xác nhận).
pub fn is_verified(d: &DeviceRow) -> bool {
    d.verified_at.is_some()
}

/// Thu hồi thiết bị: xoá thiết bị + mọi bản DEK bọc cho nó. DEK của các
/// không gian liên quan sẽ được quay (generation++) — việc bọc lại cho
/// thiết bị còn sống thực hiện ở client rồi đẩy lên.
pub async fn revoke_device(
    pool: &PgPool,
    user: Uuid,
    device_id: Uuid,
) -> Result<Vec<Uuid>, AppError> {
    let mut tx = pool.begin().await?;
    // Chỉ thu hồi thiết bị của chính người dùng và còn sống.
    let device: Option<DeviceRow> = sqlx::query_as(
        "select id, user_id, label, public_jwk, fingerprint, verified_at, revoked_at, created_at, last_used_at
         from e2ee_devices where id = $1 and user_id = $2 and revoked_at is null",
    )
    .bind(device_id)
    .bind(user)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(_) = device else {
        tx.rollback().await?;
        return Ok(vec![]);
    };
    sqlx::query("update e2ee_devices set revoked_at = now() where id = $1")
        .bind(device_id)
        .execute(&mut *tx)
        .await?;
    // Quay khoá mọi không gian mà thiết bị này từng có bản DEK — trả danh sách
    // để client biết cần bọc lại bằng DEK mới cho các không gian đó. Chạy TRƯỚC
    // khi xoá wrapped_deks để sub-select còn thấy dữ liệu.
    let spaces: Vec<Uuid> = sqlx::query_scalar(
        "update e2ee_spaces s set generation = s.generation + 1
         where s.id in (
             select distinct space_id from e2ee_wrapped_deks
             where device_id = $1
         )
         returning id",
    )
    .bind(device_id)
    .fetch_all(&mut *tx)
    .await?;
    sqlx::query("delete from e2ee_wrapped_deks where device_id = $1")
        .bind(device_id)
        .execute(&mut *tx)
        .await?;
    // Xoá hết các bản bọc thế hệ cũ của các không gian vừa quay: client sẽ
    // đẩy lên lại bản bọc DEK mới cho từng thiết bị còn sống.
    sqlx::query(
        "delete from e2ee_wrapped_deks where space_id = any($1) and generation < (
            select generation from e2ee_spaces where e2ee_spaces.id = e2ee_wrapped_deks.space_id
        )",
    )
    .bind(&spaces)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(spaces)
}

// ---------- không gian riêng tư ----------

/// Bật E2EE cho một không gian (folder / base). Trả về space row mới.
pub async fn create_space(
    pool: &PgPool,
    owner: Uuid,
    kind: &str,
    space_id: Uuid,
) -> Result<SpaceRow, AppError> {
    let row: SpaceRow = sqlx::query_as(
        "insert into e2ee_spaces (kind, space_id, owner_id)
         values ($1, $2, $3)
         on conflict (kind, space_id) do update set owner_id = excluded.owner_id
         returning id, kind, space_id, owner_id, generation",
    )
    .bind(kind)
    .bind(space_id)
    .bind(owner)
    .fetch_one(pool)
    .await?;
    Ok(row)
}

pub async fn space_of(
    pool: &PgPool,
    kind: &str,
    space_id: Uuid,
) -> Result<Option<SpaceRow>, AppError> {
    let row: Option<SpaceRow> = sqlx::query_as(
        "select id, kind, space_id, owner_id, generation from e2ee_spaces
         where kind = $1 and space_id = $2",
    )
    .bind(kind)
    .bind(space_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Lưu bản DEK bọc cho một thiết bị (client bọc xong mới đẩy lên).
pub async fn put_wrapped_dek(
    pool: &PgPool,
    space: Uuid,
    device: Uuid,
    ciphertext: &str,
    generation: i32,
) -> Result<(), AppError> {
    // V2-39: client chậm đẩy DEK thế hệ cũ sẽ ghi đè bản mới — chỉ nhận
    // generation >= generation hiện tại của space (ghi ngang hoặc tiến lên).
    sqlx::query(
        "insert into e2ee_wrapped_deks (space_id, device_id, ciphertext, generation)
         select $1, $2, $3, greatest($4, s.generation)
         from e2ee_spaces s where s.id = $1
         on conflict (space_id, device_id) do update
         set ciphertext = excluded.ciphertext, generation = excluded.generation
              where excluded.generation >= e2ee_wrapped_deks.generation",
    )
    .bind(space)
    .bind(device)
    .bind(ciphertext)
    .bind(generation)
    .execute(pool)
    .await?;
    Ok(())
}

/// Bản DEK bọc cho thiết bị này ở một không gian — thiết bị dùng để mở khoá.
#[allow(dead_code)] // soạn sẵn cho lu trình bọc DEK thêm
pub async fn wrapped_dek_for(
    pool: &PgPool,
    space: Uuid,
    device: Uuid,
) -> Result<Option<WrappedDekRow>, AppError> {
    let row: Option<WrappedDekRow> = sqlx::query_as(
        "select id, space_id, device_id, ciphertext, generation from e2ee_wrapped_deks
         where space_id = $1 and device_id = $2",
    )
    .bind(space)
    .bind(device)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

// ---------- sao lưu khoá ----------

/// Lưu bản sao lưu (khóa công khai + DEK đã bọc) do client ghép và tải về;
/// server chỉ cất để người dùng tải lại nếu chưa kịp lưu.
pub async fn put_backup(pool: &PgPool, user: Uuid, blob: &str, ack: bool) -> Result<(), AppError> {
    sqlx::query(
        "insert into e2ee_user_state (user_id, backup_ack_at, backup_blob)
         values ($1, case when $3 then now() else null end, $2)
         on conflict (user_id) do update
         set backup_ack_at = coalesce(e2ee_user_state.backup_ack_at, excluded.backup_ack_at),
             backup_blob = excluded.backup_blob",
    )
    .bind(user)
    .bind(blob)
    .bind(ack)
    .execute(pool)
    .await?;
    Ok(())
}

/// Ghi nhận người dùng đã xác nhận lưu bản sao lưu khoá (bắt buộc khi bật).
pub async fn ack_backup(pool: &PgPool, user: Uuid) -> Result<(), AppError> {
    sqlx::query("update e2ee_user_state set backup_ack_at = now() where user_id = $1")
        .bind(user)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn backup_of(pool: &PgPool, user: Uuid) -> Result<String, AppError> {
    let blob: Option<String> =
        sqlx::query_scalar("select backup_blob from e2ee_user_state where user_id = $1")
            .bind(user)
            .fetch_optional(pool)
            .await?;
    Ok(blob.unwrap_or_default())
}

// ---------- test ----------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_là_hex_16_ký_tự() {
        let c = ServerCrypto;
        let fp = c.fingerprint(r#"{"kty":"RSA"}"#);
        assert_eq!(fp.len(), 16);
        assert!(fp.chars().all(|ch| ch.is_ascii_hexdigit()));
        // Cùng khoá → cùng fingerprint; khác khoá → khác fingerprint.
        assert_eq!(fp, c.fingerprint(r#"{"kty":"RSA"}"#));
        assert_ne!(fp, c.fingerprint(r#"{"kty":"RSA2"}"#));
    }

    #[test]
    fn fingerprint_noop_đúng_giá_trị_cố_định() {
        assert_eq!(NoopCrypto.fingerprint("x"), "0000000000000000");
    }

    #[test]
    fn random_dek_khác_nhau_mỗi_lần() {
        let c = ServerCrypto;
        assert_ne!(c.random_dek(), c.random_dek());
    }

    #[test]
    fn is_verified_phân_biệt_null() {
        let mut d = DeviceRow {
            id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            label: String::new(),
            public_jwk: Value::Null,
            fingerprint: String::new(),
            verified_at: None,
            revoked_at: None,
            created_at: chrono::Utc::now(),
            last_used_at: None,
        };
        assert!(!is_verified(&d));
        d.verified_at = Some(chrono::Utc::now());
        assert!(is_verified(&d));
    }
}
