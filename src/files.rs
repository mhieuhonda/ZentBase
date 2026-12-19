//! Lõi tệp G5: lưu trữ, cây thư mục, phiên bản, chia sẻ và thùng rác.
//!
//! Thiết kế:
//! - `FileStore` trừu tượng hai backend: `LocalStore` (thư mục trên đĩa) và
//!   `S3Store` (S3 / S3-compatible qua object_store). Khóa đối tượng do hệ thống
//!   sinh (checksum hex, uuid, chỉ số mảnh) nên không có đường dẫn người dùng.
//! - Nội dung lưu theo checksum sha256 (`blobs/xx/<sha256>`); nhiều tệp cùng
//!   nội dung dùng chung một blob, refcount đếm số phiên bản đang trỏ tới.
//! - Mảnh upload đang dở nằm ở `staging/<upload_id>/<idx>`; khi hoàn tất, các
//!   mảnh được nối thành blob với checksum xác nhận rồi dọn staging.
//! - Thumbnail ở `thumbs/xx/<sha256>.png`, sinh bởi worker nền.

use std::path::PathBuf;

use bytes::Bytes;
use futures_util::stream::BoxStream;
use futures_util::StreamExt;
use image::ImageDecoder as _;
use object_store::{MultipartUpload as _, ObjectStoreExt as _};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::error::AppError;

/// Luồng bytes từ backend (download) hoặc từ request (upload).
pub type ByteStream = BoxStream<'static, Result<Bytes, std::io::Error>>;

// ---------- backend lưu trữ ----------

/// Backend kho trên đĩa: mỗi object là một tệp, ghi qua tệp tạm + rename (atomic).
pub struct LocalStore {
    root: PathBuf,
}

impl LocalStore {
    /// Đường dẫn vật lý của object. Khóa chỉ chứa [a-z0-9_/.-] do hệ thống
    /// sinh; chặn leo thư mục bằng lỗi thật — debug_assert biến mất ở release.
    fn path_of(&self, key: &str) -> PathBuf {
        debug_assert!(!key.contains(".."));
        if key.contains("..") {
            // Không bao giờ nối key có ".." vào đường dẫn thật: rơi về root an toàn.
            return self.root.clone();
        }
        self.root.join(key)
    }
}

/// Backend S3 / S3-compatible, dựng trên object_store.
pub struct S3Store {
    inner: std::sync::Arc<dyn object_store::ObjectStore>,
}

/// Kho tệp: mọi thao tác lưu trữ đi qua enum này (không dùng dyn vì async).
pub enum FileStore {
    Local(LocalStore),
    S3(S3Store),
}

impl FileStore {
    /// Dựng kho từ cấu hình: local (mặc định) hoặc s3.
    pub fn from_config(cfg: &crate::config::Config) -> Result<Self, String> {
        match cfg.storage.as_str() {
            "s3" => {
                let mut builder = object_store::aws::AmazonS3Builder::from_env()
                    .with_bucket_name(&cfg.s3_bucket)
                    .with_region(&cfg.s3_region)
                    .with_access_key_id(&cfg.s3_access_key)
                    .with_secret_access_key(&cfg.s3_secret_key)
                    .with_allow_http(cfg.s3_endpoint.starts_with("http://"));
                if !cfg.s3_endpoint.is_empty() {
                    builder = builder.with_endpoint(&cfg.s3_endpoint);
                }
                let inner = builder
                    .build()
                    .map_err(|e| format!("không dựng được kho S3: {e}"))?;
                Ok(FileStore::S3(S3Store {
                    inner: std::sync::Arc::from(inner),
                }))
            }
            _ => Ok(FileStore::Local(LocalStore {
                root: PathBuf::from(&cfg.storage_dir),
            })),
        }
    }

    /// Ghi trọn object từ bytes trong bộ nhớ (mảnh upload, thumbnail).
    pub async fn put(&self, key: &str, bytes: Bytes) -> Result<(), String> {
        match self {
            FileStore::Local(s) => {
                let path = s.path_of(key);
                if let Some(parent) = path.parent() {
                    tokio::fs::create_dir_all(parent)
                        .await
                        .map_err(|e| format!("không tạo được thư mục lưu trữ: {e}"))?;
                }
                let tmp = path.with_extension("tmp");
                tokio::fs::write(&tmp, &bytes)
                    .await
                    .map_err(|e| format!("không ghi được {key}: {e}"))?;
                tokio::fs::rename(&tmp, &path)
                    .await
                    .map_err(|e| format!("không chốt được {key}: {e}"))?;
                Ok(())
            }
            FileStore::S3(s) => {
                let payload = object_store::PutPayload::from_bytes(bytes.clone());
                s.inner
                    .put(&object_store::path::Path::from(key), payload)
                    .await
                    .map(|_| ())
                    .map_err(|e| format!("không ghi được {key}: {e}"))
            }
        }
    }

    /// Đọc trọn object vào bộ nhớ (thumbnail, mảnh nhỏ).
    pub async fn get(&self, key: &str) -> Result<Bytes, String> {
        match self {
            FileStore::Local(s) => tokio::fs::read(s.path_of(key))
                .await
                .map(Bytes::from)
                .map_err(|e| format!("không đọc được {key}: {e}")),
            FileStore::S3(s) => {
                let result = s
                    .inner
                    .get(&object_store::path::Path::from(key))
                    .await
                    .map_err(|e| format!("không đọc được {key}: {e}"))?;
                result
                    .bytes()
                    .await
                    .map_err(|e| format!("không đọc được {key}: {e}"))
            }
        }
    }

    /// Mở object dưới dạng luồng để tải xuống / ghép blob.
    pub async fn get_stream(&self, key: &str) -> Result<ByteStream, String> {
        match self {
            FileStore::Local(s) => {
                let file = tokio::fs::File::open(s.path_of(key))
                    .await
                    .map_err(|e| format!("không mở được {key}: {e}"))?;
                Ok(tokio_util::io::ReaderStream::new(file).boxed())
            }
            FileStore::S3(s) => {
                let result = s
                    .inner
                    .get(&object_store::path::Path::from(key))
                    .await
                    .map_err(|e| format!("không mở được {key}: {e}"))?;
                Ok(result
                    .into_stream()
                    .map(|r| r.map_err(|e| std::io::Error::other(e.to_string())))
                    .boxed())
            }
        }
    }

    /// Object có tồn tại không (kiểm tra thumbnail đã sinh chưa).
    pub async fn exists(&self, key: &str) -> bool {
        match self {
            FileStore::Local(s) => tokio::fs::metadata(s.path_of(key)).await.is_ok(),
            FileStore::S3(s) => s
                .inner
                .head(&object_store::path::Path::from(key))
                .await
                .is_ok(),
        }
    }

    /// Xoá object; không có cũng coi là thành công (idempotent).
    pub async fn delete(&self, key: &str) -> Result<(), String> {
        match self {
            FileStore::Local(s) => match tokio::fs::remove_file(s.path_of(key)).await {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(format!("không xoá được {key}: {e}")),
            },
            FileStore::S3(s) => match s.inner.delete(&object_store::path::Path::from(key)).await {
                Ok(()) => Ok(()),
                Err(e) if e.to_string().contains("not found") => Ok(()),
                Err(e) => Err(format!("không xoá được {key}: {e}")),
            },
        }
    }

    /// Nối một luồng thành object mới, tính sha256 và kích thước khi ghi.
    /// Ghi qua tệp tạm (local) hoặc multipart upload (S3) — hỏng giữa chừng
    /// không để lại object rác mang tên đích.
    /// Generic theo luồng để nhận cả luồng mượn lifetime từ multipart field.
    pub async fn write_streamed<S>(&self, key: &str, stream: S) -> Result<(String, u64), String>
    where
        S: futures_util::Stream<Item = Result<Bytes, std::io::Error>> + Send,
    {
        let mut stream = std::pin::pin!(stream);
        let mut hasher = Sha256::new();
        let mut size: u64 = 0;
        match self {
            FileStore::Local(s) => {
                let path = s.path_of(key);
                if let Some(parent) = path.parent() {
                    tokio::fs::create_dir_all(parent)
                        .await
                        .map_err(|e| format!("không tạo được thư mục lưu trữ: {e}"))?;
                }
                let tmp = path.with_extension("part");
                let mut file = tokio::io::BufWriter::new(
                    tokio::fs::File::create(&tmp)
                        .await
                        .map_err(|e| format!("không ghi được {key}: {e}"))?,
                );
                use tokio::io::AsyncWriteExt;
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk.map_err(|e| format!("lỗi đọc luồng: {e}"))?;
                    hasher.update(&chunk);
                    size += chunk.len() as u64;
                    file.write_all(&chunk)
                        .await
                        .map_err(|e| format!("không ghi được {key}: {e}"))?;
                }
                file.flush()
                    .await
                    .map_err(|e| format!("không chốt được {key}: {e}"))?;
                drop(file);
                tokio::fs::rename(&tmp, &path)
                    .await
                    .map_err(|e| format!("không chốt được {key}: {e}"))?;
            }
            FileStore::S3(s) => {
                let mut upload = s
                    .inner
                    .put_multipart(&object_store::path::Path::from(key))
                    .await
                    .map_err(|e| format!("không mở được luồng ghi S3 {key}: {e}"))?;
                while let Some(chunk) = stream.next().await {
                    let chunk = match chunk {
                        Ok(c) => c,
                        Err(e) => {
                            let _ = upload.abort().await;
                            return Err(format!("lỗi đọc luồng: {e}"));
                        }
                    };
                    hasher.update(&chunk);
                    size += chunk.len() as u64;
                    let part = upload.put_part(chunk.into());
                    match part.await {
                        Ok(_) => {}
                        Err(e) => {
                            let _ = upload.abort().await;
                            return Err(format!("không ghi được {key}: {e}"));
                        }
                    }
                }
                upload
                    .complete()
                    .await
                    .map(|_| ())
                    .map_err(|e| format!("không chốt được {key}: {e}"))?;
            }
        }
        Ok((hex_digest(&hasher.finalize()), size))
    }
}

/// Ghi xong ở khóa tạm, chốt về khóa blob theo checksum: đã có thì dùng lại
/// (dedup), chưa có thì copy nguyên tử sang rồi xoá tạm.
pub async fn finalize_blob(store: &FileStore, tmp_key: &str, checksum: &str) -> Result<(), String> {
    let final_key = blob_key(checksum);
    if store.exists(&final_key).await {
        store.delete(tmp_key).await?;
        return Ok(());
    }
    let tmp_path = object_store::path::Path::from(tmp_key);
    let final_path = object_store::path::Path::from(final_key.as_str());
    match store_s3_copy(store, &tmp_path, &final_path).await {
        Ok(()) => {
            store.delete(tmp_key).await?;
            Ok(())
        }
        Err(e) => {
            let _ = store.delete(tmp_key).await;
            Err(e)
        }
    }
}

/// Copy object trong cùng kho cho cả hai backend.
async fn store_s3_copy(
    store: &FileStore,
    from: &object_store::path::Path,
    to: &object_store::path::Path,
) -> Result<(), String> {
    match store {
        FileStore::Local(_) => {
            // local: copy_if_not_exists của LocalFileSystem là rename — cần copy
            // thật, và copy bằng luồng để blob lớn (đến cả TB) không phi cả vào RAM.
            let stream = store
                .get_stream(from.as_ref())
                .await
                .map_err(|e| format!("không mở được blob nguồn: {e}"))?;
            store
                .write_streamed(to.as_ref(), stream)
                .await
                .map(|_| ())
                .map_err(|e| format!("không copy được blob: {e}"))
        }
        FileStore::S3(s) => s
            .inner
            .copy_if_not_exists(from, to)
            .await
            .map_err(|e| format!("không copy được blob: {e}")),
    }
}

/// Mã hoá chuỗi cho tham số URL / header (dùng cho filename*).
pub fn url_encode(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    for b in v.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// sha256 → hex.
pub fn hex_digest(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// 8 ký tự hex đầu của sha256 — dùng làm phần phân biệt trong placeholder tên
/// E2EE (checksum blob có thể trùng do dedup, name_enc thì luôn khác).
fn hex8_of(s: &str) -> String {
    hex_digest(&Sha256::digest(s.as_bytes()))[..8].to_owned()
}

// ---------- tên tệp an toàn đa ngôn ngữ ----------

/// Chuẩn hoá tên tệp / thư mục: NFC, cắt khoảng trắng, chặn ký tự điều khiển
/// và dấu gạch chéo; giữ nguyên chữ tiếng Việt. Trả về lỗi nếu rỗng hoặc quá dài.
pub fn sanitize_name(input: &str) -> Result<String, String> {
    use unicode_normalization::UnicodeNormalization;
    let nfc: String = input.nfc().collect();
    let cleaned: String = nfc
        .chars()
        .map(|c| if c == '\\' { ' ' } else { c })
        .collect::<String>()
        .chars()
        .filter(|c| !c.is_control() && *c != '/')
        .collect::<String>()
        .trim()
        .to_owned();
    if cleaned.is_empty() {
        return Err("tên không được để trống".into());
    }
    if cleaned == "." || cleaned == ".." {
        return Err("tên không hợp lệ".into());
    }
    if cleaned.chars().count() > 180 {
        return Err("tên tối đa 180 ký tự".into());
    }
    Ok(cleaned)
}

// ---------- dòng DB ----------

#[derive(sqlx::FromRow, Clone)]
#[allow(dead_code)]
pub struct FolderRow {
    pub id: Uuid,
    pub parent_id: Option<Uuid>,
    pub name: String,
    pub owner_id: Uuid,
    pub deleted_at: Option<chrono::DateTime<chrono::Utc>>,
    pub deleted_by: Option<Uuid>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

#[derive(sqlx::FromRow, Clone)]
#[allow(dead_code)]
pub struct FileRow {
    pub id: Uuid,
    pub folder_id: Option<Uuid>,
    pub name: String,
    pub owner_id: Uuid,
    pub current_version: i32,
    pub size: i64,
    pub checksum: String,
    pub content_type: String,
    /// Không gian E2EE của tệp (G13); null = tệp thường.
    pub e2ee_space: Option<Uuid>,
    /// Tên tệp đã mã hoá (G13); server không đọc được — client mới giải.
    pub e2ee_name_enc: Option<String>,
    pub deleted_at: Option<chrono::DateTime<chrono::Utc>>,
    pub deleted_by: Option<Uuid>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

#[derive(sqlx::FromRow, Clone)]
#[allow(dead_code)]
pub struct ShareRow {
    pub id: Uuid,
    pub token_hash: String,
    pub file_id: Option<Uuid>,
    pub folder_id: Option<Uuid>,
    pub created_by: Uuid,
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
    pub password_hash: Option<String>,
    pub access_key_hash: Option<String>,
    pub download_only: bool,
    pub revoked_at: Option<chrono::DateTime<chrono::Utc>>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

#[derive(sqlx::FromRow)]
#[allow(dead_code)]
pub struct UploadRow {
    pub id: Uuid,
    pub user_id: Uuid,
    pub folder_id: Option<Uuid>,
    pub name: String,
    pub size: i64,
    pub checksum: String,
    pub chunk_size: i64,
    pub received: i64,
    pub state: String,
    /// Content-type phiên upload (V2-20) — hoàn tất sẽ ghi cho bản ghi tệp.
    #[sqlx(default)]
    pub content_type: String,
}

// ---------- khóa object ----------

pub fn blob_key(checksum: &str) -> String {
    format!("blobs/{}/{}", &checksum[..2.min(checksum.len())], checksum)
}

pub fn thumb_key(checksum: &str) -> String {
    format!(
        "thumbs/{}/{}.png",
        &checksum[..2.min(checksum.len())],
        checksum
    )
}

fn staging_key(upload_id: Uuid, idx: i32) -> String {
    format!("staging/{upload_id}/{idx:08}")
}

// ---------- blob ----------

/// Đảm bảo blob đã được ghi nhận trong DB (dùng chung giữa các tệp trùng nội dung).
async fn ensure_blob(
    pool: &PgPool,
    checksum: &str,
    size: i64,
    content_type: &str,
) -> Result<(), String> {
    sqlx::query(
        "insert into file_blobs (checksum, size, content_type) values ($1, $2, $3)
         on conflict (checksum) do nothing",
    )
    .bind(checksum)
    .bind(size)
    .bind(content_type)
    .execute(pool)
    .await
    .map_err(|e| format!("lỗi ghi blob: {e}"))?;
    Ok(())
}

/// Tăng / giảm refcount. Không tự xoá dòng đếm khi về 0: file_versions vẫn
/// có thể trỏ checksum này (FK không có on delete), việc dọn chỉ được thực
/// hiện ở `cleanup_blob` sau khi đếm số version thật sự còn sót.
async fn bump_blob(pool: &PgPool, checksum: &str, delta: i32) -> Result<i32, String> {
    let n: i32 = sqlx::query_scalar(
        "update file_blobs set refcount = refcount + $2 where checksum = $1 returning refcount",
    )
    .bind(checksum)
    .bind(delta)
    .fetch_optional(pool)
    .await
    .map_err(|e| format!("lỗi đếm tham chiếu blob: {e}"))?
    .unwrap_or(0);
    Ok(n)
}

/// Dọn object khi không còn phiên bản nào trỏ tới. Đây là nơi duy nhất được
/// xoá dòng `file_blobs` — sau khi đã xác nhận không còn version tham chiếu.
async fn cleanup_blob(store: &FileStore, pool: &PgPool, checksum: &str) -> Result<(), String> {
    let n: i64 = sqlx::query_scalar("select count(*) from file_versions where checksum = $1")
        .bind(checksum)
        .fetch_one(pool)
        .await
        .map_err(|e| format!("lỗi đếm blob: {e}"))?;
    if n == 0 {
        store.delete(&blob_key(checksum)).await?;
        store.delete(&thumb_key(checksum)).await?;
        sqlx::query("delete from file_blobs where checksum = $1 and refcount <= 0")
            .bind(checksum)
            .execute(pool)
            .await
            .map_err(|e| format!("lỗi dọn blob: {e}"))?;
    }
    Ok(())
}

// ---------- thư mục ----------

pub async fn folder_of(pool: &PgPool, id: Uuid) -> Result<Option<FolderRow>, AppError> {
    let row = sqlx::query_as::<_, FolderRow>(
        "select id, parent_id, name, owner_id, deleted_at, deleted_by, created_at, updated_at
         from folders where id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Thư mục cha hợp lệ: tồn tại, còn sống và thuộc về người yêu cầu.
async fn check_parent(pool: &PgPool, owner: Uuid, parent_id: Option<Uuid>) -> Result<(), String> {
    if let Some(pid) = parent_id {
        let f = folder_of(pool, pid)
            .await
            .map_err(|e| format!("lỗi tra cứu thư mục: {e}"))?
            .ok_or_else(|| "thư mục cha không tồn tại".to_owned())?;
        if f.owner_id != owner {
            return Err("thư mục cha không thuộc về bạn".into());
        }
        if f.deleted_at.is_some() {
            return Err("thư mục cha đang ở trong thùng rác".into());
        }
    }
    Ok(())
}

pub async fn create_folder(
    pool: &PgPool,
    owner: Uuid,
    parent_id: Option<Uuid>,
    name: &str,
) -> Result<FolderRow, String> {
    let name = sanitize_name(name)?;
    check_parent(pool, owner, parent_id).await?;
    let id: Uuid = sqlx::query_scalar(
        "insert into folders (parent_id, name, owner_id) values ($1, $2, $3) returning id",
    )
    .bind(parent_id)
    .bind(&name)
    .bind(owner)
    .fetch_one(pool)
    .await
    .map_err(name_conflict)?;
    folder_of(pool, id)
        .await
        .map_err(|e| format!("{e}"))?
        .ok_or_else(|| "thư mục vừa tạo không tìm thấy".into())
}

/// Đổi lỗi unique của Postgres thành thông báo tiếng Việt rõ ràng.
fn name_conflict(e: sqlx::Error) -> String {
    if e.to_string().contains("folders_unique_name") {
        "thư mục đã có tên này trong thư mục cha".into()
    } else if e.to_string().contains("files_unique_name") {
        "đã có tệp trùng tên trong thư mục".into()
    } else {
        format!("lỗi cơ sở dữ liệu: {e}")
    }
}

pub async fn child_folders(
    pool: &PgPool,
    parent_id: Option<Uuid>,
    owner: Uuid,
) -> Result<Vec<FolderRow>, AppError> {
    let rows = sqlx::query_as::<_, FolderRow>(
        "select id, parent_id, name, owner_id, deleted_at, deleted_by, created_at, updated_at
         from folders
         where owner_id = $1 and parent_id is not distinct from $2 and deleted_at is null
         order by name",
    )
    .bind(owner)
    .bind(parent_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn files_in(
    pool: &PgPool,
    folder_id: Option<Uuid>,
    owner: Uuid,
    trash: bool,
) -> Result<Vec<FileRow>, AppError> {
    let rows = sqlx::query_as::<_, FileRow>(
        "select id, folder_id, name, owner_id, current_version, size, checksum, content_type,
                deleted_at, deleted_by, created_at, updated_at, e2ee_space, e2ee_name_enc
         from files
         where owner_id = $1 and folder_id is not distinct from $2
           and (deleted_at is null) = not $3
         order by name",
    )
    .bind(owner)
    .bind(folder_id)
    .bind(trash)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Tệp bị xoá trực tiếp (kho gốc hoặc trong thư mục còn sống) — khôi phục
/// từng tệp một; tệp trong thư mục đã xoá đi cùng thư mục của nó.
pub async fn directly_trashed_files(pool: &PgPool, owner: Uuid) -> Result<Vec<FileRow>, AppError> {
    let rows = sqlx::query_as::<_, FileRow>(
        "select id, folder_id, name, owner_id, current_version, size, checksum, content_type,
                deleted_at, deleted_by, created_at, updated_at, e2ee_space, e2ee_name_enc
         from files f
         where f.owner_id = $1 and f.deleted_at is not null
           and (f.folder_id is null or not exists (
                select 1 from folders d where d.id = f.folder_id and d.deleted_at is not null))
         order by f.deleted_at desc",
    )
    .bind(owner)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Danh sách thư mục đang ở thùng rác (chỉ các thư mục bị xoá trực tiếp,
/// con của chúng được khôi phục theo lô cùng cha).
pub async fn trashed_folders(pool: &PgPool, owner: Uuid) -> Result<Vec<FolderRow>, AppError> {
    let rows = sqlx::query_as::<_, FolderRow>(
        "select f.id, f.parent_id, f.name, f.owner_id, f.deleted_at, f.deleted_by, f.created_at, f.updated_at
         from folders f
         where f.owner_id = $1 and f.deleted_at is not null
           and (f.parent_id is null or not exists (
                select 1 from folders p where p.id = f.parent_id and p.deleted_at is not null))
         order by f.deleted_at desc",
    )
    .bind(owner)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn rename_folder(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    name: &str,
    is_admin: bool,
) -> Result<(), String> {
    let f = owned_folder(pool, owner, id, is_admin).await?;
    let name = sanitize_name(name)?;
    sqlx::query("update folders set name = $2, updated_at = now() where id = $1")
        .bind(f.id)
        .bind(name)
        .execute(pool)
        .await
        .map_err(name_conflict)?;
    Ok(())
}

/// Di chuyển thư mục; chặn dời vào chính nó hoặc con của nó.
pub async fn move_folder(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    new_parent: Option<Uuid>,
    is_admin: bool,
) -> Result<(), String> {
    let f = owned_folder(pool, owner, id, is_admin).await?;
    if let Some(np) = new_parent {
        if np == f.id {
            return Err("không thể dời thư mục vào chính nó".into());
        }
        if is_descendant(pool, f.id, np).await? {
            return Err("không thể dời thư mục vào con của chính nó".into());
        }
    }
    check_parent(pool, f.owner_id, new_parent).await?;
    sqlx::query("update folders set parent_id = $2, updated_at = now() where id = $1")
        .bind(f.id)
        .bind(new_parent)
        .execute(pool)
        .await
        .map_err(name_conflict)?;
    Ok(())
}

/// `ancestor` có phải tổ tiên của `id` không (đệ quy trong DB).
async fn is_descendant(pool: &PgPool, ancestor: Uuid, id: Uuid) -> Result<bool, String> {
    let n: i64 = sqlx::query_scalar(
        "with recursive up as (
             select id, parent_id from folders where id = $2
             union all
             select f.id, f.parent_id from folders f join up u on f.id = u.parent_id
         )
         select count(*) from up where id = $1",
    )
    .bind(ancestor)
    .bind(id)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("{e}"))?;
    Ok(n > 0)
}

async fn owned_folder(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    is_admin: bool,
) -> Result<FolderRow, String> {
    let f = folder_of(pool, id)
        .await
        .map_err(|e| format!("{e}"))?
        .ok_or_else(|| "thư mục không tồn tại".to_owned())?;
    if f.owner_id != owner && !is_admin {
        return Err("thư mục không thuộc về bạn".into());
    }
    Ok(f)
}

/// Toàn bộ thư mục con cháu của một thư mục (kể cả chính nó).
async fn subtree_ids(pool: &PgPool, id: Uuid) -> Result<Vec<Uuid>, String> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "with recursive sub as (
             select id from folders where id = $1
             union all
             select f.id from folders f join sub s on f.parent_id = s.id
         )
         select id from sub",
    )
    .bind(id)
    .fetch_all(pool)
    .await
    .map_err(|e| format!("{e}"))?;
    Ok(ids)
}

/// Xoá mềm thư mục: thư mục + con cháu + tệp bên trong cùng một mốc thời gian
/// để khôi phục được nguyên lô.
pub async fn trash_folder(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    is_admin: bool,
) -> Result<chrono::DateTime<chrono::Utc>, String> {
    let f = owned_folder(pool, owner, id, is_admin).await?;
    if f.deleted_at.is_some() {
        return Err("thư mục đã ở trong thùng rác".into());
    }
    let ids = subtree_ids(pool, id).await?;
    let ts: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
        "update folders set deleted_at = now(), deleted_by = $1, updated_at = now()
         where id = any($2) and deleted_at is null
         returning deleted_at",
    )
    .bind(owner)
    .bind(&ids)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("{e}"))?;
    // tệp trực thuộc các thư mục trong cây cùng bị đóng dấu mốc đã xoá
    sqlx::query(
        "update files set deleted_at = $1, deleted_by = $2
         where folder_id = any($3) and deleted_at is null",
    )
    .bind(ts)
    .bind(owner)
    .bind(&ids)
    .execute(pool)
    .await
    .map_err(|e| format!("{e}"))?;
    Ok(ts)
}

/// Khôi phục thư mục: đưa lại các thư mục / tệp bị xoá cùng lô.
pub async fn restore_folder(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    is_admin: bool,
) -> Result<(), String> {
    let f = owned_folder(pool, owner, id, is_admin).await?;
    let ts = f.deleted_at.ok_or("thư mục không ở trong thùng rác")?;
    // Cha đã bị xoá thì dời lên gốc để không treo lơ lửng.
    sqlx::query(
        "update folders set parent_id = null
         where id = $1 and parent_id is not null
           and exists (select 1 from folders p where p.id = folders.parent_id and p.deleted_at is not null)",
    )
    .bind(f.id)
    .execute(pool)
    .await
    .map_err(|e| format!("{e}"))?;
    let ids = subtree_ids(pool, f.id).await?;
    sqlx::query(
        "update folders set deleted_at = null, deleted_by = null
         where id = any($2) and deleted_at = $1",
    )
    .bind(ts)
    .bind(&ids)
    .execute(pool)
    .await
    .map_err(|e| format!("{e}"))?;
    sqlx::query(
        "update files set deleted_at = null, deleted_by = null
         where folder_id = any($2) and deleted_at = $1",
    )
    .bind(ts)
    .bind(&ids)
    .execute(pool)
    .await
    .map_err(|e| format!("{e}"))?;
    Ok(())
}

/// Xoá hẳn thư mục: dọn refcount blob của mọi phiên bản trước khi cascade.
pub async fn purge_folder(
    store: &FileStore,
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    is_admin: bool,
) -> Result<usize, String> {
    let f = owned_folder(pool, owner, id, is_admin).await?;
    if f.deleted_at.is_none() {
        return Err("hãy đưa thư mục vào thùng rác trước khi xoá vĩnh viễn".into());
    }
    let ids = subtree_ids(pool, f.id).await?;
    let checksums: Vec<String> = sqlx::query_scalar(
        "select distinct v.checksum from file_versions v
         join files fl on fl.id = v.file_id
         where fl.folder_id = any($1)",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await
    .map_err(|e| format!("{e}"))?;
    let mut removed = 0;
    // Giảm refcount trước khi cascade xoá file_versions (cùng lý do purge_file).
    for checksum in &checksums {
        let _ = bump_blob(pool, checksum, -1).await?;
    }
    let res = sqlx::query("delete from folders where id = $1")
        .bind(f.id)
        .execute(pool)
        .await
        .map_err(|e| format!("{e}"))?;
    removed += res.rows_affected() as usize;
    for checksum in &checksums {
        cleanup_blob(store, pool, checksum).await?;
    }
    Ok(removed)
}

/// Sao chép thư mục (đệ quy): tệp trong bản sao dùng chung blob với bản gốc.
pub async fn copy_folder(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    new_parent: Option<Uuid>,
    is_admin: bool,
    quota_mb: i64,
) -> Result<Uuid, String> {
    let f = owned_folder(pool, owner, id, is_admin).await?;
    if f.deleted_at.is_some() {
        return Err("không thể sao chép thư mục đang ở thùng rác".into());
    }
    check_parent(pool, f.owner_id, new_parent).await?;
    if let Some(np) = new_parent {
        if np == f.id || is_descendant(pool, f.id, np).await? {
            return Err("không thể sao chép vào chính nó hoặc con của nó".into());
        }
    }
    // V2-17: nhân bản thư mục nhân đôi usage theo kích thước cả cây — kiểm
    // quota trước khi bắt đầu, không đợi người dùng lặp lại 5 lần 9 GB.
    let bytes: i64 = sqlx::query_scalar(
        "with recursive tree(fid) as (
             select $1::uuid
             union all
             select f.id from folders f join tree t on f.parent_id = t.fid
         )
         select coalesce(sum(fl.size), 0)::bigint from files fl
         where fl.folder_id in (select fid from tree) and fl.deleted_at is null",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("{e}"))?;
    check_quota(pool, f.owner_id, bytes, quota_mb).await?;
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| format!("không mở được giao dịch: {e}"))?;
    let new_id = copy_folder_inner(&mut tx, &f, new_parent).await?;
    tx.commit().await.map_err(|e| format!("{e}"))?;
    Ok(new_id)
}

/// Dựng tên bản sao: "Tên (bản sao)" hoặc "Tên (bản sao 2)"…
async fn copy_name(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, folder: &FolderRow) -> String {
    let base = format!("{} (bản sao)", folder.name);
    if !folder_name_taken(tx, folder.parent_id, &base).await {
        return base;
    }
    for i in 2..100 {
        let candidate = format!("{} (bản sao {i})", folder.name);
        if !folder_name_taken(tx, folder.parent_id, &candidate).await {
            return candidate;
        }
    }
    format!(
        "{} (bản sao {})",
        folder.name,
        chrono::Utc::now().timestamp()
    )
}

async fn folder_name_taken(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    parent: Option<Uuid>,
    name: &str,
) -> bool {
    sqlx::query_scalar::<_, i64>(
        "select count(*) from folders where parent_id is not distinct from $1 and name = $2 and deleted_at is null",
    )
    .bind(parent)
    .bind(name)
    .fetch_one(&mut **tx)
    .await
    .map(|n| n > 0)
    .unwrap_or(true)
}

/// Chép một cây thư mục trong giao dịch, dùng ngăn xếp thay vì đệ quy async;
/// tệp trong bản sao dùng chung blob với bản gốc.
async fn copy_folder_inner(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    folder: &FolderRow,
    new_parent: Option<Uuid>,
) -> Result<Uuid, String> {
    let name = copy_name(tx, folder).await;
    let new_root: Uuid = sqlx::query_scalar(
        "insert into folders (parent_id, name, owner_id) values ($1, $2, $3) returning id",
    )
    .bind(new_parent)
    .bind(&name)
    .bind(folder.owner_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(|e| format!("{e}"))?;
    // (thư mục nguồn, thư mục đích tương ứng) — duyệt theo chiều sâu.
    let mut stack: Vec<(Uuid, Uuid)> = vec![(folder.id, new_root)];
    while let Some((src, dst)) = stack.pop() {
        let files: Vec<(String, i64, String, String)> = sqlx::query_as(
            "select f.name, f.size, f.checksum, f.content_type
             from files f where f.folder_id = $1 and f.deleted_at is null",
        )
        .bind(src)
        .fetch_all(&mut **tx)
        .await
        .map_err(|e| format!("{e}"))?;
        for (fname, size, checksum, content_type) in files {
            clone_file_record(
                tx,
                Some(dst),
                &folder.owner_id,
                &fname,
                &checksum,
                size,
                &content_type,
                1,
            )
            .await?;
        }
        let children: Vec<(Uuid, String)> = sqlx::query_as(
            "select id, name from folders where parent_id = $1 and deleted_at is null",
        )
        .bind(src)
        .fetch_all(&mut **tx)
        .await
        .map_err(|e| format!("{e}"))?;
        for (child_id, child_name) in children {
            let new_child: Uuid = sqlx::query_scalar(
                "insert into folders (parent_id, name, owner_id) values ($1, $2, $3) returning id",
            )
            .bind(dst)
            .bind(&child_name)
            .bind(folder.owner_id)
            .fetch_one(&mut **tx)
            .await
            .map_err(|e| format!("{e}"))?;
            stack.push((child_id, new_child));
        }
    }
    Ok(new_root)
}

/// Chèn một bản ghi tệp mới trỏ tới blob đã có (bản sao / copy), tăng refcount.
#[allow(clippy::too_many_arguments)]
async fn clone_file_record(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    folder_id: Option<Uuid>,
    owner: &Uuid,
    name: &str,
    checksum: &str,
    size: i64,
    content_type: &str,
    _original_version: i32,
) -> Result<Uuid, String> {
    let id: Uuid = sqlx::query_scalar(
        "insert into files (folder_id, name, owner_id, current_version, size, checksum, content_type)
         values ($1, $2, $3, 1, $4, $5, $6) returning id",
    )
    .bind(folder_id)
    .bind(name)
    .bind(owner)
    .bind(size)
    .bind(checksum)
    .bind(content_type)
    .fetch_one(&mut **tx)
    .await
    .map_err(|e| format!("{e}"))?;
    sqlx::query(
        "insert into file_versions (file_id, version, checksum, size, content_type, created_by)
         values ($1, 1, $2, $3, $4, $5)",
    )
    .bind(id)
    .bind(checksum)
    .bind(size)
    .bind(content_type)
    .bind(owner)
    .execute(&mut **tx)
    .await
    .map_err(|e| format!("{e}"))?;
    sqlx::query("update file_blobs set refcount = refcount + 1 where checksum = $1")
        .bind(checksum)
        .execute(&mut **tx)
        .await
        .map_err(|e| format!("{e}"))?;
    Ok(id)
}

// ---------- tệp ----------

/// Ghi dòng thời gian cho tệp (G6); lỗi ghi không chặn thao tác chính.
async fn note_file(
    pool: &PgPool,
    actor: Uuid,
    file_id: Uuid,
    action: &str,
    detail: serde_json::Value,
) {
    crate::activity::log_file(pool, Some(actor), file_id, action, detail).await;
}

pub async fn file_of(pool: &PgPool, id: Uuid) -> Result<Option<FileRow>, AppError> {
    let row = sqlx::query_as::<_, FileRow>(
        "select id, folder_id, name, owner_id, current_version, size, checksum, content_type,
                deleted_at, deleted_by, created_at, updated_at, e2ee_space, e2ee_name_enc
         from files where id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Tra nhiều tệp theo id (G6: hiện tên / kích thước của attachment trong
/// bản ghi); tệp đã xoá hẳn không quay về.
pub async fn files_by_ids(pool: &PgPool, ids: &[Uuid]) -> Result<Vec<FileRow>, AppError> {
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let rows = sqlx::query_as::<_, FileRow>(
        "select id, folder_id, name, owner_id, current_version, size, checksum, content_type,
                deleted_at, deleted_by, created_at, updated_at, e2ee_space, e2ee_name_enc
         from files where id = any($1)",
    )
    .bind(ids)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Tệp của một người dùng còn sống, mới cập nhật trước — cho bộ chọn tệp
/// đính kèm của G6.
pub async fn recent_files_of(
    pool: &PgPool,
    owner: Uuid,
    limit: i64,
) -> Result<Vec<FileRow>, AppError> {
    let rows = sqlx::query_as::<_, FileRow>(
        "select id, folder_id, name, owner_id, current_version, size, checksum, content_type,
                deleted_at, deleted_by, created_at, updated_at, e2ee_space, e2ee_name_enc
         from files
         where owner_id = $1 and deleted_at is null
         order by updated_at desc limit $2",
    )
    .bind(owner)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

async fn owned_file(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    is_admin: bool,
) -> Result<FileRow, String> {
    let f = file_of(pool, id)
        .await
        .map_err(|e| format!("{e}"))?
        .ok_or_else(|| "tệp không tồn tại".to_owned())?;
    if f.owner_id != owner && !is_admin {
        return Err("tệp không thuộc về bạn".into());
    }
    Ok(f)
}

/// Kết quả của một lần ghi nội dung: tệp mới hoặc phiên bản mới của tệp cũ.
pub enum StoreOutcome {
    Created(FileRow),
    NewVersion(FileRow),
}

/// Ghi tệp trong không gian E2EE (G13): nội dung blob đã là ciphertext do
/// client mã hoá; `name` hiển thị ở DB là placeholder không đọc được, tên
/// thật nằm ở `e2ee_name_enc` (AES-GCM của DEK không gian). Không đánh chỉ
/// mục tìm kiếm nội dung — server không thể trích được gì từ ciphertext.
#[allow(clippy::too_many_arguments)] // cột tệp E2EE, đủ tham số tự mô tả
pub async fn store_e2ee_content(
    pool: &PgPool,
    owner: Uuid,
    folder_id: Option<Uuid>,
    e2ee_space: Uuid,
    name_enc: &str,
    checksum: &str,
    size: i64,
    content_type: &str,
) -> Result<FileRow, String> {
    check_parent(pool, owner, folder_id).await?;
    ensure_blob(pool, checksum, size, content_type).await?;
    // Mỗi upload E2EE là một tệp riêng: bản mã của tên dùng nonce ngẫu nhiên
    // nên hai lần mã hoá cùng tên không trùng nhau — "trùng tên" không tồn
    // tại ở đây. Cách cũ ghép vào tệp E2EE đầu tiên của thư mục làm hỏng
    // integrity (ghi đè tệp người khác) — bỏ hẳn.
    // Placeholder tên: dùng đầu checksum của blob để phân biệt bằng mắt khi
    // soi DB mà không lộ tên thật; kèm ngắn của name_enc cho dễ đối chiếu.
    let stub = format!(
        "e2ee-{}-{}",
        &checksum[..8.min(checksum.len())],
        hex8_of(name_enc)
    );
    let id: Uuid = sqlx::query_scalar(
        "insert into files (folder_id, name, owner_id, size, checksum, content_type, e2ee_space, e2ee_name_enc)
         values ($1, $2, $3, $4, $5, $6, $7, $8) returning id",
    )
    .bind(folder_id)
    .bind(&stub)
    .bind(owner)
    .bind(size)
    .bind(checksum)
    .bind(content_type)
    .bind(e2ee_space)
    .bind(name_enc)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("{e}"))?;
    sqlx::query(
        "insert into file_versions (file_id, version, checksum, size, content_type, created_by)
         values ($1, 1, $2, $3, $4, $5)",
    )
    .bind(id)
    .bind(checksum)
    .bind(size)
    .bind(content_type)
    .bind(owner)
    .execute(pool)
    .await
    .map_err(|e| format!("{e}"))?;
    sqlx::query("update file_blobs set refcount = refcount + 1 where checksum = $1")
        .bind(checksum)
        .execute(pool)
        .await
        .map_err(|e| format!("{e}"))?;
    file_of(pool, id)
        .await
        .map_err(|e| format!("{e}"))?
        .ok_or_else(|| "tệp vừa tạo không tìm thấy".to_owned())
}

/// Ghi nội dung đã có blob: trùng tên trong thư mục thì thành phiên bản mới,
/// không thì tạo tệp mới — đúng hành vi "ghi lại giữ phiên bản" của Nextcloud.
#[allow(clippy::too_many_arguments)]
pub async fn store_content(
    pool: &PgPool,
    owner: Uuid,
    folder_id: Option<Uuid>,
    name: &str,
    checksum: &str,
    size: i64,
    content_type: &str,
    keep_versions: i32,
) -> Result<StoreOutcome, String> {
    let name = sanitize_name(name)?;
    check_parent(pool, owner, folder_id).await?;
    ensure_blob(pool, checksum, size, content_type).await?;
    let existing: Option<Uuid> = sqlx::query_scalar(
        "select id from files
         where owner_id = $1 and folder_id is not distinct from $2 and name = $3
           and deleted_at is null",
    )
    .bind(owner)
    .bind(folder_id)
    .bind(&name)
    .fetch_optional(pool)
    .await
    .map_err(|e| format!("{e}"))?;
    match existing {
        Some(fid) => {
            let row = add_version(
                pool,
                fid,
                owner,
                checksum,
                size,
                content_type,
                keep_versions,
            )
            .await?;
            Ok(StoreOutcome::NewVersion(row))
        }
        None => {
            let id: Uuid = sqlx::query_scalar(
                "insert into files (folder_id, name, owner_id, size, checksum, content_type)
                 values ($1, $2, $3, $4, $5, $6) returning id",
            )
            .bind(folder_id)
            .bind(&name)
            .bind(owner)
            .bind(size)
            .bind(checksum)
            .bind(content_type)
            .fetch_one(pool)
            .await
            .map_err(|e| format!("{e}"))?;
            sqlx::query(
                "insert into file_versions (file_id, version, checksum, size, content_type, created_by)
                 values ($1, 1, $2, $3, $4, $5)",
            )
            .bind(id)
            .bind(checksum)
            .bind(size)
            .bind(content_type)
            .bind(owner)
            .execute(pool)
            .await
            .map_err(|e| format!("{e}"))?;
            sqlx::query("update file_blobs set refcount = refcount + 1 where checksum = $1")
                .bind(checksum)
                .execute(pool)
                .await
                .map_err(|e| format!("{e}"))?;
            let row = file_of(pool, id)
                .await
                .map_err(|e| format!("{e}"))?
                .ok_or("tệp vừa tạo không tìm thấy")?;
            note_file(
                pool,
                owner,
                id,
                "file.uploaded",
                serde_json::json!({ "name": name, "size": size }),
            )
            .await;
            Ok(StoreOutcome::Created(row))
        }
    }
}

/// Thêm phiên bản mới cho tệp, tự cắt bớt về N bản gần nhất. Ghi activity
/// `file.version_added` cho dòng thời gian tệp (G6).
pub async fn add_version(
    pool: &PgPool,
    file_id: Uuid,
    actor: Uuid,
    checksum: &str,
    size: i64,
    content_type: &str,
    keep_versions: i32,
) -> Result<FileRow, String> {
    let row = add_version_opt(
        pool,
        file_id,
        actor,
        checksum,
        size,
        content_type,
        keep_versions,
    )
    .await?;
    note_file(
        pool,
        actor,
        file_id,
        "file.version_added",
        serde_json::json!({ "version": row.current_version, "size": size }),
    )
    .await;
    Ok(row)
}

/// G15 — thêm phiên bản cho lần tự lưu của trình soạn thảo: không ghi
/// activity (lưu 2 giây một lần sẽ tràn dòng thời gian), bản ghi phiên bản
/// trong `file_versions` vẫn đầy đủ như mọi lần lưu thủ công.
pub async fn add_version_quiet(
    pool: &PgPool,
    file_id: Uuid,
    actor: Uuid,
    checksum: &str,
    size: i64,
    content_type: &str,
    keep_versions: i32,
) -> Result<FileRow, String> {
    add_version_opt(
        pool,
        file_id,
        actor,
        checksum,
        size,
        content_type,
        keep_versions,
    )
    .await
}

/// Phần chung của hai biến thể trên.
async fn add_version_opt(
    pool: &PgPool,
    file_id: Uuid,
    actor: Uuid,
    checksum: &str,
    size: i64,
    content_type: &str,
    keep_versions: i32,
) -> Result<FileRow, String> {
    ensure_blob(pool, checksum, size, content_type).await?;
    let next: i32 = sqlx::query_scalar(
        "insert into file_versions (file_id, version, checksum, size, content_type, created_by)
         values ($1, (select coalesce(max(version), 0) + 1 from file_versions where file_id = $1),
                 $2, $3, $4, $5)
         returning version",
    )
    .bind(file_id)
    .bind(checksum)
    .bind(size)
    .bind(content_type)
    .bind(actor)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("{e}"))?;
    sqlx::query(
        "update files set current_version = $2, size = $3, checksum = $4, content_type = $5,
                updated_at = now()
         where id = $1",
    )
    .bind(file_id)
    .bind(next)
    .bind(size)
    .bind(checksum)
    .bind(content_type)
    .execute(pool)
    .await
    .map_err(|e| format!("{e}"))?;
    sqlx::query("update file_blobs set refcount = refcount + 1 where checksum = $1")
        .bind(checksum)
        .execute(pool)
        .await
        .map_err(|e| format!("{e}"))?;
    prune_versions(pool, file_id, keep_versions).await?;
    file_of(pool, file_id)
        .await
        .map_err(|e| format!("{e}"))?
        .ok_or_else(|| "tệp không tìm thấy sau khi thêm phiên bản".into())
}

/// Cắt bớt các phiên bản cũ, chỉ giữ `keep` bản gần nhất (phiên bản số lớn nhất).
pub async fn prune_versions(pool: &PgPool, file_id: Uuid, keep: i32) -> Result<(), String> {
    let dropped: Vec<String> = sqlx::query_scalar(
        "delete from file_versions
         where file_id = $1 and version <= (
             select max(version) - $2 from file_versions where file_id = $1
         )
         returning checksum",
    )
    .bind(file_id)
    .bind(keep)
    .fetch_all(pool)
    .await
    .map_err(|e| format!("{e}"))?;
    for checksum in &dropped {
        let _ = bump_blob(pool, checksum, -1).await?;
    }
    Ok(())
}

pub async fn rename_file(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    name: &str,
    is_admin: bool,
) -> Result<(), String> {
    let f = owned_file(pool, owner, id, is_admin).await?;
    // G18: tệp mirror federation chỉ đọc.
    crate::federation::ensure_file_writable(pool, f.id)
        .await
        .map_err(|e| format!("{:#}", e.0))?;
    let name = sanitize_name(name)?;
    sqlx::query("update files set name = $2, updated_at = now() where id = $1")
        .bind(f.id)
        .bind(name.clone())
        .execute(pool)
        .await
        .map_err(name_conflict)?;
    note_file(
        pool,
        owner,
        f.id,
        "file.renamed",
        serde_json::json!({ "from": f.name, "to": name }),
    )
    .await;
    Ok(())
}

pub async fn move_file(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    new_folder: Option<Uuid>,
    is_admin: bool,
) -> Result<(), String> {
    let f = owned_file(pool, owner, id, is_admin).await?;
    // G18: tệp mirror federation chỉ đọc.
    crate::federation::ensure_file_writable(pool, f.id)
        .await
        .map_err(|e| format!("{:#}", e.0))?;
    if f.deleted_at.is_some() {
        return Err("tệp đang ở trong thùng rác".into());
    }
    check_parent(pool, f.owner_id, new_folder).await?;
    sqlx::query("update files set folder_id = $2, updated_at = now() where id = $1")
        .bind(f.id)
        .bind(new_folder)
        .execute(pool)
        .await
        .map_err(name_conflict)?;
    note_file(
        pool,
        owner,
        f.id,
        "file.moved",
        serde_json::json!({ "folder_id": new_folder }),
    )
    .await;
    Ok(())
}

/// Sao chép tệp: bản ghi mới dùng chung blob với bản gốc (không tốn thêm chỗ).
pub async fn copy_file(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    new_folder: Option<Uuid>,
    is_admin: bool,
    quota_mb: i64,
) -> Result<FileRow, String> {
    let f = owned_file(pool, owner, id, is_admin).await?;
    if f.deleted_at.is_some() {
        return Err("không thể sao chép tệp đang ở thùng rác".into());
    }
    check_parent(pool, f.owner_id, new_folder).await?;
    // V2-17: bản sao tăng usage đúng kích thước gốc — phải qua quota như upload.
    check_quota(pool, f.owner_id, f.size, quota_mb).await?;
    let mut name = format!("{} (bản sao)", f.name);
    for i in 2..100 {
        let clash: i64 = sqlx::query_scalar(
            "select count(*) from files
             where owner_id = $1 and folder_id is not distinct from $2 and name = $3
               and deleted_at is null",
        )
        .bind(f.owner_id)
        .bind(new_folder)
        .bind(&name)
        .fetch_one(pool)
        .await
        .map_err(|e| format!("{e}"))
        .unwrap_or(1);
        if clash == 0 {
            break;
        }
        name = format!("{} (bản sao {i})", f.name);
        if i == 99 {
            return Err("quá nhiều bản sao trùng tên".into());
        }
    }
    let mut tx = pool.begin().await.map_err(|e| format!("{e}"))?;
    let new_id = clone_file_record(
        &mut tx,
        new_folder,
        &f.owner_id,
        &name,
        &f.checksum,
        f.size,
        &f.content_type,
        f.current_version,
    )
    .await?;
    tx.commit().await.map_err(|e| format!("{e}"))?;
    note_file(
        pool,
        owner,
        f.id,
        "file.copied",
        serde_json::json!({ "copy_id": new_id }),
    )
    .await;
    file_of(pool, new_id)
        .await
        .map_err(|e| format!("{e}"))?
        .ok_or_else(|| "bản sao không tìm thấy".into())
}

pub async fn trash_file(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    is_admin: bool,
) -> Result<(), String> {
    let f = owned_file(pool, owner, id, is_admin).await?;
    // G18: tệp mirror federation chỉ đọc — gỡ qua federation thay vì thùng rác.
    crate::federation::ensure_file_writable(pool, f.id)
        .await
        .map_err(|e| format!("{:#}", e.0))?;
    if f.deleted_at.is_some() {
        return Err("tệp đã ở trong thùng rác".into());
    }
    sqlx::query("update files set deleted_at = now(), deleted_by = $2 where id = $1")
        .bind(f.id)
        .bind(owner)
        .execute(pool)
        .await
        .map_err(|e| format!("{e}"))?;
    note_file(pool, owner, f.id, "file.trashed", serde_json::json!({})).await;
    Ok(())
}

/// Khôi phục tệp; nếu chỗ cũ đã có tệp trùng tên thì đổi tên kèm hậu tố.
pub async fn restore_file(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    is_admin: bool,
) -> Result<(), String> {
    let f = owned_file(pool, owner, id, is_admin).await?;
    // G18: tệp mirror federation chỉ đọc.
    crate::federation::ensure_file_writable(pool, f.id)
        .await
        .map_err(|e| format!("{:#}", e.0))?;
    if f.deleted_at.is_none() {
        return Err("tệp không ở trong thùng rác".into());
    }
    // thư mục cha đã bị xoá thì đưa về gốc
    let orphaned: bool = match f.folder_id {
        Some(pid) => folder_of(pool, pid)
            .await
            .map_err(|e| format!("{e}"))?
            .map(|p| p.deleted_at.is_some())
            .unwrap_or(true),
        None => false,
    };
    // V2-55: thư mục đích thực sự sau orphan-handling (kho gốc khi mồ côi)
    // — clash query trước đây cầm f.folder_id CŨ (thư mục đã xoá, không còn
    // tệp sống) → clash=0, bỏ đổi tên rồi vi phạm unique index → 500, tệp
    // kẹt thùng rác vĩnh viễn.
    let target_folder: Option<Uuid> = if orphaned { None } else { f.folder_id };
    if orphaned {
        sqlx::query("update files set folder_id = null where id = $1")
            .bind(f.id)
            .execute(pool)
            .await
            .map_err(|e| format!("{e}"))?;
    }
    let clash: i64 = sqlx::query_scalar(
        "select count(*) from files
         where owner_id = $1 and folder_id is not distinct from $2 and name = $3
           and deleted_at is null and id <> $4",
    )
    .bind(f.owner_id)
    .bind(target_folder)
    .bind(&f.name)
    .bind(f.id)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("{e}"))?;
    if clash > 0 {
        let ts = chrono::Utc::now().format("%Y%m%d%H%M%S");
        sqlx::query("update files set name = $2 || ' (' || $3 || ')' where id = $1")
            .bind(f.id)
            .bind(&f.name)
            .bind(ts.to_string())
            .execute(pool)
            .await
            .map_err(|e| format!("{e}"))?;
    }
    sqlx::query("update files set deleted_at = null, deleted_by = null where id = $1")
        .bind(f.id)
        .execute(pool)
        .await
        .map_err(|e| format!("{e}"))?;
    note_file(pool, owner, f.id, "file.restored", serde_json::json!({})).await;
    Ok(())
}

/// Xoá hẳn tệp: mọi phiên bản dọn refcount, blob cuối cùng bị dọn object.
pub async fn purge_file(
    store: &FileStore,
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    is_admin: bool,
) -> Result<(), String> {
    let f = owned_file(pool, owner, id, is_admin).await?;
    // G18: tệp mirror federation chỉ đọc.
    crate::federation::ensure_file_writable(pool, f.id)
        .await
        .map_err(|e| format!("{:#}", e.0))?;
    if f.deleted_at.is_none() {
        return Err("hãy đưa tệp vào thùng rác trước khi xoá vĩnh viễn".into());
    }
    let checksums: Vec<String> =
        sqlx::query_scalar("select distinct checksum from file_versions where file_id = $1")
            .bind(f.id)
            .fetch_all(pool)
            .await
            .map_err(|e| format!("{e}"))?;
    // Giảm refcount TRƯỚC khi xoá file: lúc này file_versions vẫn còn trỏ
    // blob nên bump_blob không dọn file_blobs sớm — cleanup_blob chỉ xoá
    // dòng đếm khi đã không còn version nào trỏ tới (FK không vi phạm).
    for checksum in &checksums {
        let _ = bump_blob(pool, checksum, -1).await?;
    }
    sqlx::query("delete from files where id = $1")
        .bind(f.id)
        .execute(pool)
        .await
        .map_err(|e| format!("{e}"))?;
    for checksum in &checksums {
        cleanup_blob(store, pool, checksum).await?;
    }
    Ok(())
}

#[derive(sqlx::FromRow)]
#[allow(dead_code)]
pub struct VersionRow {
    pub version: i32,
    pub checksum: String,
    pub size: i64,
    pub content_type: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

pub async fn versions_of(pool: &PgPool, file_id: Uuid) -> Result<Vec<VersionRow>, AppError> {
    let rows = sqlx::query_as::<_, VersionRow>(
        "select version, checksum, size, content_type, created_at
         from file_versions where file_id = $1 order by version desc",
    )
    .bind(file_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Đưa một phiên bản cũ làm phiên bản hiện tại (thêm bản ghi mới, không mất gì).
pub async fn restore_version(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    version: i32,
    is_admin: bool,
    keep_versions: i32,
) -> Result<FileRow, String> {
    let f = owned_file(pool, owner, id, is_admin).await?;
    // G18: tệp mirror federation chỉ đọc.
    crate::federation::ensure_file_writable(pool, f.id)
        .await
        .map_err(|e| format!("{:#}", e.0))?;
    let old: Option<(String, i64, String)> = sqlx::query_as(
        "select checksum, size, content_type from file_versions
         where file_id = $1 and version = $2",
    )
    .bind(f.id)
    .bind(version)
    .fetch_optional(pool)
    .await
    .map_err(|e| format!("{e}"))?;
    let Some((checksum, size, content_type)) = old else {
        return Err(format!("không có phiên bản {version}"));
    };
    note_file(
        pool,
        owner,
        f.id,
        "file.version_restored",
        serde_json::json!({ "version": version }),
    )
    .await;
    add_version(
        pool,
        f.id,
        owner,
        &checksum,
        size,
        &content_type,
        keep_versions,
    )
    .await
}

// ---------- quota ----------

/// Tổng dung lượng người dùng đang chiếm: tính theo mọi phiên bản còn giữ
/// của mọi tệp chưa bị xoá hẳn (kể cả trong thùng rác).
pub async fn user_usage(pool: &PgPool, user: Uuid) -> Result<i64, AppError> {
    let n: i64 = sqlx::query_scalar(
        "select coalesce(sum(v.size), 0)::bigint from file_versions v
         join files f on f.id = v.file_id
         where f.owner_id = $1",
    )
    .bind(user)
    .fetch_one(pool)
    .await?;
    Ok(n)
}

/// Quota có hiệu lực: cột riêng của người dùng, thiếu thì lấy mặc định cấu hình.
pub async fn effective_quota(pool: &PgPool, user: Uuid, default_mb: i64) -> Result<i64, AppError> {
    let q: Option<Option<i64>> = sqlx::query_scalar("select quota_bytes from users where id = $1")
        .bind(user)
        .fetch_optional(pool)
        .await?;
    Ok(q.flatten().unwrap_or_else(|| default_mb * 1024 * 1024))
}

/// Kiểm tra quota trước khi nhận thêm `extra` bytes; lỗi kèm con số dễ hiểu.
/// Dùng advisory lock theo user để hai upload song song không cùng vượt quota
/// (cửa sổ TOCTOU giữa SELECT usage và ghi file_versions).
pub async fn check_quota(
    pool: &PgPool,
    user: Uuid,
    extra: i64,
    default_mb: i64,
) -> Result<(), String> {
    // V2-16: pg_advisory_xact_lock chỉ có ý nghĩa trong transaction — gọi qua
    // pool tự do thì khoá tự nhả ngay trong cùng câu lệnh (chống TOCTOU
    // giả). Giờ khoá + đọc usage + so quota nằm trong một tx ngắn, commit
    // để nhả khoá.
    let lock: i64 = i64::from_le_bytes(*user.as_bytes().first_chunk::<8>().unwrap_or(&[0; 8]));
    let mut tx = pool.begin().await.map_err(|e| format!("{e}"))?;
    sqlx::query("select pg_advisory_xact_lock($1)")
        .bind(lock)
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("{e}"))?;
    let usage = user_usage_tx(&mut tx, user).await?;
    let quota = effective_quota_tx(&mut tx, user, default_mb).await?;
    if usage + extra > quota {
        // rollback cũng nhả advisory lock — dùng Err như cũ.
        let _ = tx.rollback().await;
        return Err(format!(
            "vượt quota: đang dùng {}, thêm {} vượt giới hạn {}",
            human_bytes(usage),
            human_bytes(extra),
            human_bytes(quota)
        ));
    }
    tx.commit().await.map_err(|e| format!("{e}"))?;
    Ok(())
}

/// user_usage trên một transaction đang giữ advisory lock (V2-16).
async fn user_usage_tx(tx: &mut sqlx::PgConnection, user: Uuid) -> Result<i64, String> {
    let n: i64 = sqlx::query_scalar(
        "select coalesce(sum(v.size), 0)::bigint from file_versions v
         join files f on f.id = v.file_id
         where f.owner_id = $1",
    )
    .bind(user)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| format!("{e}"))?;
    Ok(n)
}

/// effective_quota trên một transaction đang giữ advisory lock (V2-16) —
/// cùng logic hàm gốc: cột quota_bytes (bytes) hoặc mặc định theo MB.
async fn effective_quota_tx(
    tx: &mut sqlx::PgConnection,
    user: Uuid,
    default_mb: i64,
) -> Result<i64, String> {
    let q: Option<Option<i64>> = sqlx::query_scalar("select quota_bytes from users where id = $1")
        .bind(user)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| format!("{e}"))?;
    Ok(q.flatten().unwrap_or_else(|| default_mb * 1024 * 1024))
}

/// Định dạng dung lượng thân thiện: KB / MB / GB.
pub fn human_bytes(n: i64) -> String {
    let f = n as f64;
    if n >= 1024 * 1024 * 1024 {
        format!("{:.2} GB", f / 1_073_741_824.0)
    } else if n >= 1024 * 1024 {
        format!("{:.1} MB", f / 1_048_576.0)
    } else if n >= 1024 {
        format!("{:.0} KB", f / 1024.0)
    } else {
        format!("{n} B")
    }
}

// ---------- tìm kiếm ----------

/// Tìm theo tên (chứa chuỗi) và nội dung đã trích xuất (FTS của PostgreSQL).
pub async fn search_files(pool: &PgPool, owner: Uuid, q: &str) -> Result<Vec<FileRow>, AppError> {
    let rows = sqlx::query_as::<_, FileRow>(
        "select id, folder_id, name, owner_id, current_version, size, checksum, content_type,
                deleted_at, deleted_by, created_at, updated_at, e2ee_space, e2ee_name_enc
         from files
         where owner_id = $1 and deleted_at is null
           and (name ilike $2 or content_tsv @@ websearch_to_tsquery('simple', $3))
         order by updated_at desc
         limit 100",
    )
    .bind(owner)
    .bind(format!("%{}", crate::search::escape_like(q)))
    .bind(q)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

// ---------- upload chia khối ----------

const MAX_FILE_SIZE: i64 = 1024 * 1024 * 1024 * 1024; // trần cứng 1 TB
const MIN_CHUNK: i64 = 256 * 1024;
const MAX_CHUNK: i64 = 64 * 1024 * 1024;

#[allow(clippy::too_many_arguments)]
pub async fn init_upload(
    pool: &PgPool,
    cfg: &crate::config::Config,
    owner: Uuid,
    folder_id: Option<Uuid>,
    name: &str,
    size: i64,
    checksum: &str,
    chunk_size: i64,
    content_type: &str,
) -> Result<UploadRow, String> {
    let name = sanitize_name(name)?;
    if checksum.len() != 64 || !checksum.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("checksum cần là sha256 hex 64 ký tự".into());
    }
    if !(1..=MAX_FILE_SIZE).contains(&size) {
        return Err(format!(
            "kích thước tệp cần 1 byte..{}",
            human_bytes(MAX_FILE_SIZE)
        ));
    }
    if !(MIN_CHUNK..=MAX_CHUNK).contains(&chunk_size) {
        return Err(format!(
            "kích thước mảnh cần {}..{}",
            human_bytes(MIN_CHUNK),
            human_bytes(MAX_CHUNK)
        ));
    }
    check_parent(pool, owner, folder_id).await?;
    // Quota kiểm tra ngay từ đầu để không nhận rác đã hỏng cấu hình.
    // 2.6: usage đếm CẢ các phiên upload active khác của user — N phiên
    // init song song không còn lọt qua cửa sổ "usage chưa tăng".
    let pending: i64 = sqlx::query_scalar(
        "select coalesce(sum(size), 0)::bigint from file_uploads
         where user_id = $1 and state = 'active' and id <> $2",
    )
    .bind(owner)
    .bind(Uuid::nil())
    .fetch_one(pool)
    .await
    .map_err(|e| format!("{e}"))?;
    check_quota(pool, owner, size + pending, cfg.file_quota_mb).await?;
    let id: Uuid = sqlx::query_scalar(
        "insert into file_uploads (user_id, folder_id, name, size, checksum, chunk_size, content_type)
         values ($1, $2, $3, $4, $5, $6, $7) returning id",
    )
    .bind(owner)
    .bind(folder_id)
    .bind(&name)
    .bind(size)
    .bind(checksum)
    .bind(chunk_size)
    .bind(content_type)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("lỗi tạo phiên upload: {e}"))?;
    Ok(UploadRow {
        id,
        user_id: owner,
        folder_id,
        name,
        size,
        checksum: checksum.to_owned(),
        chunk_size,
        received: 0,
        state: "active".into(),
        content_type: content_type.to_owned(),
    })
}

pub async fn upload_of(pool: &PgPool, id: Uuid) -> Result<Option<UploadRow>, AppError> {
    let row = sqlx::query_as::<_, UploadRow>(
        "select id, user_id, folder_id, name, size, checksum, chunk_size, received, state,
                content_type
         from file_uploads where id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// Nhận một mảnh: ghi vào staging, đếm lại tổng đã nhận (idempotent với mảnh trùng).
pub async fn put_chunk(
    store: &FileStore,
    pool: &PgPool,
    owner: Uuid,
    upload_id: Uuid,
    idx: i32,
    bytes: Bytes,
) -> Result<(), String> {
    let u = upload_of(pool, upload_id)
        .await
        .map_err(|e| format!("{e}"))?
        .ok_or("phiên upload không tồn tại")?;
    if u.user_id != owner {
        return Err("phiên upload không thuộc về bạn".into());
    }
    if u.state != "active" {
        return Err(format!("phiên upload đã {}", u.state));
    }
    if idx < 0 {
        return Err("chỉ số mảnh không hợp lệ".into());
    }
    let start = idx as i64 * u.chunk_size;
    if start >= u.size {
        return Err("mảnh vượt quá kích thước tệp đã khai báo".into());
    }
    let max_len = (u.size - start).min(u.chunk_size) as usize;
    if bytes.len() > max_len || (bytes.len() < max_len && (start + max_len as i64) < u.size) {
        return Err(format!(
            "mảnh {idx} cần đúng {}",
            human_bytes(max_len as i64)
        ));
    }
    let checksum = hex_digest(&Sha256::digest(&bytes));
    let chunk_len = bytes.len() as i64;
    store.put(&staging_key(upload_id, idx), bytes).await?;
    sqlx::query(
        "insert into file_upload_chunks (upload_id, idx, size, checksum) values ($1, $2, $3, $4)
         on conflict (upload_id, idx) do update set size = $3, checksum = $4",
    )
    .bind(upload_id)
    .bind(idx)
    .bind(chunk_len)
    .bind(&checksum)
    .execute(pool)
    .await
    .map_err(|e| format!("{e}"))?;
    // Tổng đã nhận tính lại từ bảng mảnh — an toàn khi client gửi lại mảnh cũ.
    sqlx::query(
        "update file_uploads set received = (select coalesce(sum(size), 0)::bigint from file_upload_chunks where upload_id = $1), updated_at = now() where id = $1",
    )
    .bind(upload_id)
    .execute(pool)
    .await
    .map_err(|e| format!("{e}"))?;
    Ok(())
}

/// Trạng thái phiên upload: đã nhận bao nhiêu, thiếu mảnh nào (để tiếp tục).
pub async fn upload_status(
    pool: &PgPool,
    owner: Uuid,
    upload_id: Uuid,
) -> Result<(UploadRow, Vec<i32>), String> {
    let u = upload_of(pool, upload_id)
        .await
        .map_err(|e| format!("{e}"))?
        .ok_or("phiên upload không tồn tại")?;
    if u.user_id != owner {
        return Err("phiên upload không thuộc về bạn".into());
    }
    let chunks: Vec<i32> =
        sqlx::query_scalar("select idx from file_upload_chunks where upload_id = $1 order by idx")
            .bind(upload_id)
            .fetch_all(pool)
            .await
            .map_err(|e| format!("{e}"))?;
    Ok((u, chunks))
}

/// Hoàn tất: nối các mảnh thành blob, xác nhận checksum, tạo tệp / phiên bản mới.
/// Checksum không khớp → toàn bộ phiên bị huỷ, không để lại tệp rác.
pub async fn complete_upload(
    store: &FileStore,
    pool: &PgPool,
    cfg: &crate::config::Config,
    owner: Uuid,
    upload_id: Uuid,
) -> Result<StoreOutcome, String> {
    let u = upload_of(pool, upload_id)
        .await
        .map_err(|e| format!("{e}"))?
        .ok_or("phiên upload không tồn tại")?;
    if u.user_id != owner {
        return Err("phiên upload không thuộc về bạn".into());
    }
    if u.state != "active" {
        return Err(format!("phiên upload đã {}", u.state));
    }
    if u.received != u.size {
        return Err(format!(
            "chưa đủ mảnh: đã nhận {} / {}",
            human_bytes(u.received),
            human_bytes(u.size)
        ));
    }
    check_quota(pool, owner, 0, cfg.file_quota_mb).await?;
    // Nối các mảnh theo thứ tự thành blob tại khóa checksum đã khai báo.
    let n_chunks = ((u.size + u.chunk_size - 1) / u.chunk_size) as i32;
    let mut streams: Vec<ByteStream> = Vec::with_capacity(n_chunks as usize);
    for idx in 0..n_chunks {
        streams.push(
            store
                .get_stream(&staging_key(upload_id, idx))
                .await
                .map_err(|e| format!("mảnh {idx} bị thiếu: {e}"))?,
        );
    }
    let blob = blob_key(&u.checksum);
    let (computed, size_written) = if store.exists(&blob).await {
        // Nội dung này đã có sẵn (dedup) — PH4-6: trước đây chỉ so kích thước
        // rồi tin checksum khai báo của client; giờ tính lại SHA-256 từ
        // chính các mảnh nhận được trước khi dùng lại blob cũ (lỗi tính toàn
        // vẹn phải bị phát hiện, không được "xong" lặng lẽ).
        let known: i64 = sqlx::query_scalar("select size from file_blobs where checksum = $1")
            .bind(&u.checksum)
            .fetch_optional(pool)
            .await
            .map_err(|e| format!("{e}"))?
            .unwrap_or(-1);
        if known != u.size {
            return Err("checksum trùng nhưng kích thước khác — khai báo không nhất quán".into());
        }
        let mut hasher = Sha256::new();
        for idx in 0..n_chunks {
            let bytes = store
                .get(&staging_key(upload_id, idx))
                .await
                .map_err(|e| format!("mảnh {idx} bị thiếu khi xác nhận dedup: {e}"))?;
            hasher.update(&bytes);
        }
        let computed_checksum = hex_digest(&hasher.finalize());
        if computed_checksum != u.checksum {
            return Err(
                "checksum không khớp khi xác nhận dedup — tệp có thể hỏng khi truyền, hãy thử lại"
                    .into(),
            );
        }
        (u.checksum.clone(), u.size as u64)
    } else {
        let stream = futures_util::stream::iter(streams).flatten().boxed();
        match store.write_streamed(&blob, stream).await {
            Ok(r) => r,
            Err(e) => {
                let _ = store.delete(&blob).await;
                let _ = abort_upload(store, pool, owner, upload_id).await;
                return Err(e);
            }
        }
    };
    if computed != u.checksum || size_written != u.size as u64 {
        // Checksum không khớp: blob vừa ghi là rác → xoá ngay, huỷ phiên.
        let _ = store.delete(&blob).await;
        let _ = sqlx::query("delete from file_blobs where checksum = $1 and refcount <= 0")
            .bind(&computed)
            .execute(pool)
            .await;
        let _ = abort_upload(store, pool, owner, upload_id).await;
        return Err("checksum không khớp — tệp có thể hỏng khi truyền, hãy thử lại".into());
    }
    let outcome = store_content(
        pool,
        owner,
        u.folder_id,
        &u.name,
        &u.checksum,
        u.size,
        &u.content_type,
        cfg.file_versions,
    )
    .await;
    match outcome {
        Ok(o) => {
            cleanup_staging(store, pool, upload_id).await?;
            sqlx::query(
                "update file_uploads set state = 'completed', updated_at = now() where id = $1",
            )
            .bind(upload_id)
            .execute(pool)
            .await
            .map_err(|e| format!("{e}"))?;
            Ok(o)
        }
        Err(e) => Err(e),
    }
}

/// Huỷ phiên upload: dọn mảnh staging, đánh dấu aborted.
pub async fn abort_upload(
    store: &FileStore,
    pool: &PgPool,
    owner: Uuid,
    upload_id: Uuid,
) -> Result<(), String> {
    let u = upload_of(pool, upload_id)
        .await
        .map_err(|e| format!("{e}"))?
        .ok_or("phiên upload không tồn tại")?;
    if u.user_id != owner {
        return Err("phiên upload không thuộc về bạn".into());
    }
    cleanup_staging(store, pool, upload_id).await?;
    sqlx::query("update file_uploads set state = 'aborted', updated_at = now() where id = $1")
        .bind(upload_id)
        .execute(pool)
        .await
        .map_err(|e| format!("{e}"))?;
    Ok(())
}

async fn cleanup_staging(store: &FileStore, pool: &PgPool, upload_id: Uuid) -> Result<(), String> {
    let chunks: Vec<i32> =
        sqlx::query_scalar("select idx from file_upload_chunks where upload_id = $1")
            .bind(upload_id)
            .fetch_all(pool)
            .await
            .map_err(|e| format!("{e}"))?;
    for idx in chunks {
        store.delete(&staging_key(upload_id, idx)).await?;
    }
    sqlx::query("delete from file_upload_chunks where upload_id = $1")
        .bind(upload_id)
        .execute(pool)
        .await
        .map_err(|e| format!("{e}"))?;
    Ok(())
}

/// Dọn phiên upload treo quá lâu (sweeper nền gọi định kỳ).
pub async fn sweep_stale_uploads(
    store: &FileStore,
    pool: &PgPool,
    older_than_hours: i64,
) -> Result<usize, AppError> {
    let stale: Vec<Uuid> = sqlx::query_scalar(
        "select id from file_uploads
         where state = 'active' and updated_at < now() - ($1 || ' hours')::interval",
    )
    .bind(older_than_hours.to_string())
    .fetch_all(pool)
    .await?;
    let mut n = 0;
    for id in stale {
        let _ = cleanup_staging(store, pool, id).await;
        sqlx::query("update file_uploads set state = 'aborted', updated_at = now() where id = $1")
            .bind(id)
            .execute(pool)
            .await?;
        n += 1;
    }
    Ok(n)
}

// ---------- chia sẻ link ----------

/// Trần số ngày có hiệu lực của một link chia sẻ (10 năm). Chặn `days` khổng
/// lồ từ form làm `Utc::now() + Duration::days` tràn DateTime và panic.
pub const MAX_SHARE_DAYS: i64 = 3650;

/// Hạn của link chia sẻ từ số ngày người dùng nhập: 0 / âm = không hết hạn,
/// lớn hơn trần thì cắt về trần.
pub fn share_expiry(days: Option<i64>) -> Option<chrono::DateTime<chrono::Utc>> {
    days.filter(|d| *d > 0)
        .map(|d| chrono::Utc::now() + chrono::Duration::days(d.min(MAX_SHARE_DAYS)))
}

pub async fn create_share(
    pool: &PgPool,
    owner: Uuid,
    file_id: Option<Uuid>,
    folder_id: Option<Uuid>,
    expires_at: Option<chrono::DateTime<chrono::Utc>>,
    password: Option<&str>,
    download_only: bool,
) -> Result<(ShareRow, String), String> {
    // chỉ chia sẻ thứ mình sở hữu và còn sống
    if let Some(fid) = file_id {
        let f = owned_file(pool, owner, fid, false).await?;
        if f.deleted_at.is_some() {
            return Err("không thể chia sẻ tệp đang ở thùng rác".into());
        }
    }
    if let Some(fid) = folder_id {
        let f = owned_folder(pool, owner, fid, false).await?;
        if f.deleted_at.is_some() {
            return Err("không thể chia sẻ thư mục đang ở thùng rác".into());
        }
    }
    if let (None, None) = (file_id, folder_id) {
        return Err("cần chỉ định tệp hoặc thư mục để chia sẻ".into());
    }
    if let Some(p) = password {
        // 4 ký tự là quá ngắn để chịu bẻ khoá trực tuyến — nâng lên 8.
        if p.chars().count() < 8 {
            return Err("mật khẩu chia sẻ cần tối thiểu 8 ký tự".into());
        }
        if p.chars().count() > 200 {
            return Err("mật khẩu chia sẻ tối đa 200 ký tự".into());
        }
    }
    let token = crate::auth::new_session_token();
    let id: Uuid = sqlx::query_scalar(
        "insert into file_shares (token_hash, file_id, folder_id, created_by, expires_at, password_hash, download_only)
         values ($1, $2, $3, $4, $5, $6, $7) returning id",
    )
    .bind(crate::auth::token_hash(&token))
    .bind(file_id)
    .bind(folder_id)
    .bind(owner)
    .bind(expires_at)
    .bind(match password {
        Some(p) => Some(crate::auth::hash_password(p).map_err(|e| e.to_string())?),
        None => None,
    })
    .bind(download_only)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("lỗi tạo chia sẻ: {e}"))?;
    let row = sqlx::query_as::<_, ShareRow>(
        "select id, token_hash, file_id, folder_id, created_by, expires_at, password_hash,
                access_key_hash, download_only, revoked_at, created_at
         from file_shares where id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("{e}"))?;
    if let Some(fid) = file_id {
        note_file(
            pool,
            owner,
            fid,
            "file.shared",
            serde_json::json!({ "download_only": download_only }),
        )
        .await;
    }
    Ok((row, token))
}

pub async fn list_shares(pool: &PgPool, owner: Uuid) -> Result<Vec<(ShareRow, String)>, AppError> {
    use sqlx::Row as _;
    let rows = sqlx::query(
        "select s.id, s.token_hash, s.file_id, s.folder_id, s.created_by, s.expires_at,
                s.password_hash, s.access_key_hash, s.download_only, s.revoked_at, s.created_at,
                f.name as file_name, d.name as folder_name
         from file_shares s
         left join files f on f.id = s.file_id
         left join folders d on d.id = s.folder_id
         where s.created_by = $1 and s.revoked_at is null
         order by s.created_at desc",
    )
    .bind(owner)
    .fetch_all(pool)
    .await?;
    let out = rows
        .iter()
        .map(|r| {
            let share = ShareRow {
                id: r.get("id"),
                token_hash: r.get("token_hash"),
                file_id: r.get("file_id"),
                folder_id: r.get("folder_id"),
                created_by: r.get("created_by"),
                expires_at: r.get("expires_at"),
                password_hash: r.get("password_hash"),
                access_key_hash: r.get("access_key_hash"),
                download_only: r.get("download_only"),
                revoked_at: r.get("revoked_at"),
                created_at: r.get("created_at"),
            };
            let name = r
                .get::<Option<String>, _>("file_name")
                .or_else(|| r.get("folder_name"))
                .unwrap_or_default();
            (share, name)
        })
        .collect();
    Ok(out)
}

/// Thu hồi tức thì: link cùng token sẽ 404 ngay lập tức.
pub async fn revoke_share(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    is_admin: bool,
) -> Result<(), String> {
    // None ngoài = không có share nào khớp; None trong = share của thư mục.
    let target: Option<Option<Uuid>> = sqlx::query_scalar(
        "update file_shares set revoked_at = now()
         where id = $1 and (created_by = $2 or $3) and revoked_at is null
         returning file_id",
    )
    .bind(id)
    .bind(owner)
    .bind(is_admin)
    .fetch_optional(pool)
    .await
    .map_err(|e| format!("{e}"))?;
    if target.is_none() {
        return Err("chia sẻ không tồn tại hoặc đã thu hồi".into());
    }
    if let Some(Some(file_target)) = target {
        note_file(
            pool,
            owner,
            file_target,
            "file.unshared",
            serde_json::json!({}),
        )
        .await;
    }
    Ok(())
}

/// Tra link chia sẻ còn hiệu lực: token đúng + chưa thu hồi + chưa hết hạn.
pub async fn resolve_share(pool: &PgPool, token: &str) -> Option<ShareRow> {
    let row = sqlx::query_as::<_, ShareRow>(
        "select id, token_hash, file_id, folder_id, created_by, expires_at, password_hash,
                access_key_hash, download_only, revoked_at, created_at
         from file_shares where token_hash = $1",
    )
    .bind(crate::auth::token_hash(token))
    .fetch_optional(pool)
    .await
    .ok()??;
    if row.revoked_at.is_some() {
        return None;
    }
    if let Some(exp) = row.expires_at {
        if exp < chrono::Utc::now() {
            return None;
        }
    }
    Some(row)
}

/// Link có còn hiệu lực (không tính mật khẩu)?
#[allow(dead_code)]
pub fn share_alive(s: &ShareRow) -> bool {
    if s.revoked_at.is_some() {
        return false;
    }
    match s.expires_at {
        Some(exp) => exp > chrono::Utc::now(),
        None => true,
    }
}

/// Cấp mã truy cập sau khi nhập đúng mật khẩu; cookie giữ mã này.
pub async fn grant_share_access(pool: &PgPool, share: &ShareRow) -> Result<String, String> {
    // 2.3: người xem nào nhập đúng mật khẩu cũng nhận được key truy cập —
    // chia sẻ có mật khẩu giờ làm việc với nhiều người xem. Key mới nhất ghi
    // đè hash cũ (người giữ key cũ bị thay) đúng thiết kế "đổi mật khẩu đá
    // khoá cũ"; người xem trước vẫn mở lại bằng cách nhập mật khẩu lần nữa.
    let key = crate::auth::new_session_token();
    sqlx::query("update file_shares set access_key_hash = $2 where id = $1")
        .bind(share.id)
        .bind(crate::auth::token_hash(&key))
        .execute(pool)
        .await
        .map_err(|e| format!("{e}"))?;
    Ok(key)
}

/// Mã cookie có được cấp cho chia sẻ này không.
pub fn share_access_ok(share: &ShareRow, cookie_key: &str) -> bool {
    match &share.access_key_hash {
        Some(hash) => hash == &crate::auth::token_hash(cookie_key),
        None => false,
    }
}

/// Thư mục nằm trong phạm vi chia sẻ (chính nó hoặc con cháu của thư mục chia sẻ)?
pub async fn folder_in_share(
    pool: &PgPool,
    share: &ShareRow,
    folder_id: Option<Uuid>,
) -> Result<bool, AppError> {
    let Some(root) = share.folder_id else {
        return Ok(false);
    };
    let Some(fid) = folder_id else {
        return Ok(false);
    };
    let n: i64 = sqlx::query_scalar(
        "with recursive up as (
             select id, parent_id from folders where id = $1
             union all
             select f.id, f.parent_id from folders f join up u on f.id = u.parent_id
         )
         select count(*) from up where id = $2",
    )
    .bind(fid)
    .bind(root)
    .fetch_one(pool)
    .await?;
    Ok(n > 0)
}

// ---------- worker: trích xuất văn bản + thumbnail ----------

/// Pipeline chạy nền sau khi một tệp mới / phiên bản mới được ghi:
/// trích xuất văn bản cho FTS và sinh thumbnail ảnh.
pub async fn process_new_file(pool: sqlx::PgPool, store: std::sync::Arc<FileStore>, file_id: Uuid) {
    let f = match file_of(&pool, file_id).await {
        Ok(Some(f)) if f.deleted_at.is_none() => f,
        _ => return,
    };
    // PH4-8: tệp E2EE là ciphertext — không trích FTS, không thumbnail:
    // cả hai vi phạm cam kết "server không trích được gì" và thumbnail
    // ciphertext là oracle phân loại vô dụng.
    if f.e2ee_space.is_some() {
        return;
    }
    // 1. Thumbnail cho ảnh — làm trước vì nhẹ và hay được xem nhất.
    if f.content_type.starts_with("image/") && !store.exists(&thumb_key(&f.checksum)).await {
        {
            match store.get(&blob_key(&f.checksum)).await {
                Ok(bytes) => {
                    match tokio::task::spawn_blocking(move || make_thumbnail(&bytes)).await {
                        Ok(Some(thumb)) => {
                            if let Err(e) = store.put(&thumb_key(&f.checksum), thumb).await {
                                tracing::warn!(%e, "không ghi được thumbnail");
                            }
                        }
                        Ok(None) => {}
                        Err(e) => tracing::warn!(%e, "worker thumbnail lỗi"),
                    }
                }
                Err(e) => tracing::warn!(%e, "không đọc được blob để tạo thumbnail"),
            }
        }
    }
    // 2. Trích xuất văn bản cho tìm kiếm nội dung.
    match store.get(&blob_key(&f.checksum)).await {
        Ok(bytes) => {
            let ct = f.content_type.clone();
            let name = f.name.clone();
            let extracted =
                match tokio::task::spawn_blocking(move || extract_text(&ct, &name, &bytes)).await {
                    Ok(t) => t,
                    Err(e) => {
                        tracing::warn!(%e, "worker trích xuất lỗi");
                        None
                    }
                };
            if let Some(text) = extracted {
                let clipped: String = text.chars().take(200_000).collect();
                if let Err(e) = sqlx::query("update files set content_text = $2 where id = $1")
                    .bind(file_id)
                    .bind(clipped)
                    .execute(&pool)
                    .await
                {
                    tracing::warn!(%e, "không lưu được văn bản trích xuất");
                }
            }
        }
        Err(e) => tracing::warn!(%e, "không đọc được blob để trích xuất"),
    }
}

/// Trích xuất văn bản thuần từ nội dung tệp theo loại: text, PDF, docx/xlsx/pptx.
pub fn extract_text(content_type: &str, name: &str, bytes: &[u8]) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    let is_text = content_type.starts_with("text/")
        || content_type == "application/json"
        || matches!(
            lower.rsplit('.').next(),
            Some("txt" | "md" | "csv" | "log" | "json" | "xml" | "yaml" | "yml" | "sql")
        );
    if is_text {
        let s = String::from_utf8_lossy(bytes);
        return Some(s.into_owned());
    }
    if content_type == "application/pdf" || lower.ends_with(".pdf") {
        let data = bytes.to_vec();
        return pdf_extract::extract_text_from_mem(&data)
            .ok()
            .map(|s| s.trim().to_owned());
    }
    match lower.rsplit('.').next() {
        Some("docx") => extract_docx(bytes),
        Some("xlsx") => extract_xlsx(bytes),
        Some("pptx") => extract_pptx(bytes),
        _ => None,
    }
}

/// Đọc các node text của một XML (dùng chung cho docx/xlsx/pptx).
fn xml_text(xml: &[u8]) -> String {
    use quick_xml::events::Event;
    use quick_xml::Reader;
    let mut reader = Reader::from_reader(xml);
    let mut out = String::new();
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Text(t)) => {
                let txt: &str = &t;
                out.push_str(txt);
                out.push(' ');
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        buf.clear();
    }
    out
}

fn extract_docx(bytes: &[u8]) -> Option<String> {
    let cursor = std::io::Cursor::new(bytes);
    let mut zip = zip::ZipArchive::new(cursor).ok()?;
    let mut xml = zip.by_name("word/document.xml").ok()?;
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut xml, &mut buf).ok()?;
    Some(xml_text(&buf))
}

fn extract_xlsx(bytes: &[u8]) -> Option<String> {
    let cursor = std::io::Cursor::new(bytes);
    let mut zip = zip::ZipArchive::new(cursor).ok()?;
    let mut out = String::new();
    if let Ok(mut xml) = zip.by_name("xl/sharedStrings.xml") {
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut xml, &mut buf).ok()?;
        out.push_str(&xml_text(&buf));
    }
    if out.trim().is_empty() {
        None
    } else {
        Some(out)
    }
}

fn extract_pptx(bytes: &[u8]) -> Option<String> {
    let cursor = std::io::Cursor::new(bytes);
    let mut zip = zip::ZipArchive::new(cursor).ok()?;
    let mut out = String::new();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).ok()?;
        let name = entry.name().map(|n| n.to_string()).unwrap_or_default();
        if name.starts_with("ppt/slides/slide") && name.ends_with(".xml") {
            let mut buf = Vec::new();
            std::io::Read::read_to_end(&mut entry, &mut buf).ok()?;
            out.push_str(&xml_text(&buf));
        }
    }
    if out.trim().is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Sinh thumbnail PNG cạnh lớn nhất 512px từ bytes ảnh.
pub fn make_thumbnail(data: &[u8]) -> Option<bytes::Bytes> {
    // 3.1: giải mã có Limits — PNG bomb nhỏ (vài MB) không còn giải mã thành
    // hàng GB pixel trước khi tới bước thumbnail.
    let mut lim = image::io::Limits::default();
    lim.max_image_width = Some(20_000);
    lim.max_image_height = Some(20_000);
    lim.max_alloc = Some(256 * 1024 * 1024);
    let mut reader = image::ImageReader::new(std::io::Cursor::new(data))
        .with_guessed_format()
        .ok()?;
    reader.limits(lim);
    // V2-54: ảnh điện thoại lưu orientation trong EXIF chứ không xoay pixel —
    // đọc từ decoder rồi áp trước khi thumbnail kẻo xoay 90°/180° trong
    // photos/album/share (pattern theo doc image crate).
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut decoded = image::DynamicImage::from_decoder(decoder).ok()?;
    decoded.apply_orientation(orientation);
    let thumb = decoded.thumbnail(512, 512);
    let mut buf = Vec::new();
    image::DynamicImage::ImageRgb8(thumb.to_rgb8())
        .write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
        .ok()?;
    Some(bytes::Bytes::from(buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_keeps_vietnamese_and_blocks_paths() {
        assert_eq!(
            sanitize_name("  Báo cáo cuối năm.pdf ").unwrap(),
            "Báo cáo cuối năm.pdf"
        );
        // dấu gạch chéo thành ký tự bỏ đi → phần tên sau / bị dính
        assert!(sanitize_name("a/b/c.txt").unwrap().contains("c.txt"));
        assert!(sanitize_name("").is_err());
        assert!(sanitize_name("   ").is_err());
        assert!(sanitize_name("..").is_err());
        assert!(sanitize_name(".").is_err());
        // ký tự điều khiển bị lọc
        assert_eq!(sanitize_name("te\u{0000}xt").unwrap(), "text");
        // tên quá dài bị chặn
        let long = "x".repeat(181);
        assert!(sanitize_name(&long).is_err());
        let ok = "x".repeat(180);
        assert!(sanitize_name(&ok).is_ok());
        // NFC: e\u{0301} thành é
        assert!(sanitize_name("Cafe\u{0301}\u{0301}").unwrap().contains('é'));
    }

    #[test]
    fn keys_are_checksum_scoped() {
        assert_eq!(blob_key("ab12"), "blobs/ab/ab12");
        assert_eq!(thumb_key("cd34"), "thumbs/cd/cd34.png");
        assert_eq!(
            staging_key(Uuid::nil(), 3),
            "staging/00000000-0000-0000-0000-000000000000/00000003"
        );
    }

    #[test]
    fn human_bytes_formats() {
        assert_eq!(human_bytes(500), "500 B");
        assert_eq!(human_bytes(2048), "2 KB");
        assert_eq!(human_bytes(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(human_bytes(3 * 1024 * 1024 * 1024), "3.00 GB");
    }

    #[test]
    fn share_alive_respects_revocation_and_expiry() {
        let base = ShareRow {
            id: Uuid::nil(),
            token_hash: "h".into(),
            file_id: None,
            folder_id: Some(Uuid::nil()),
            created_by: Uuid::nil(),
            expires_at: None,
            password_hash: None,
            access_key_hash: None,
            download_only: false,
            revoked_at: None,
            created_at: chrono::Utc::now(),
        };
        assert!(share_alive(&base));
        let expired = ShareRow {
            expires_at: Some(chrono::Utc::now() - chrono::Duration::hours(1)),
            ..base.clone()
        };
        assert!(!share_alive(&expired));
        let future = ShareRow {
            expires_at: Some(chrono::Utc::now() + chrono::Duration::hours(1)),
            ..base.clone()
        };
        assert!(share_alive(&future));
        let revoked = ShareRow {
            revoked_at: Some(chrono::Utc::now()),
            ..base
        };
        assert!(!share_alive(&revoked));
    }

    #[test]
    fn extract_text_plain_and_docx() {
        assert_eq!(
            extract_text("text/plain", "a.txt", "xin chào".as_bytes()),
            Some("xin chào".to_owned())
        );
        // docx tối giản: zip chứa word/document.xml
        let docx: Vec<u8> = {
            let mut buf = Vec::new();
            {
                let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
                let opts: zip::write::SimpleFileOptions = Default::default();
                zip.start_file("word/document.xml", opts).unwrap();
                std::io::Write::write_all(
                    &mut zip,
                    "<w:p><w:r><w:t>Kế hoạch quý 4</w:t></w:r></w:p>".as_bytes(),
                )
                .unwrap();
                zip.finish().unwrap();
            }
            buf
        };
        let text = extract_text("application/octet-stream", "ke-hoach.docx", &docx);
        assert_eq!(text.unwrap().trim(), "Kế hoạch quý 4");
    }

    #[test]
    fn thumbnail_from_generated_png() {
        // tạo ảnh 1024x768 rồi thu về ≤512px
        let img = image::RgbImage::from_pixel(1024, 768, image::Rgb([10, 200, 30]));
        let mut buf = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
            .unwrap();
        let thumb = make_thumbnail(&buf).expect("phải tạo được thumbnail");
        let decoded = image::load_from_memory(&thumb).unwrap();
        assert!(decoded.width() <= 512 && decoded.height() <= 512);
    }
}
