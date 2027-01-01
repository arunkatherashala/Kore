//! KORE Layer 56 — Cloud Object Store Abstraction
//!
//! A unified `ObjectStore` trait that works identically for:
//! - Local filesystem (for development / on-prem)
//! - Amazon S3 / MinIO (s3://bucket/key)
//! - Google Cloud Storage (gs://bucket/key)
//! - Azure Blob Storage (az://container/blob)
//!
//! All I/O uses KORE's native binary format, so DataBlocks can be written
//! to cloud storage and read back transparently.
//!
//! When the `s3` feature is enabled, the `S3Store` uses the official `aws-sdk-s3`
//! crate with proper credential resolution. Without the feature, a raw-HTTP stub
//! is compiled instead (suitable only for unauthenticated / development use).

#[cfg(not(feature = "s3"))]
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use serde::{Deserialize, Serialize};
use kore_core::{DataBlock, KoreError};

// ─── Object store abstraction ────────────────────────────────────────────────

pub trait ObjectStore: Send + Sync {
    /// Write bytes to `path`.
    fn put(&self, path: &str, data: &[u8]) -> Result<(), KoreError>;
    /// Read bytes from `path`.
    fn get(&self, path: &str) -> Result<Vec<u8>, KoreError>;
    /// Delete object at `path`.
    fn delete(&self, path: &str) -> Result<(), KoreError>;
    /// List objects with a given prefix.
    fn list(&self, prefix: &str) -> Result<Vec<ObjectMeta>, KoreError>;
    /// Check if an object exists.
    fn exists(&self, path: &str) -> bool {
        self.get(path).is_ok()
    }
    fn store_name(&self) -> &str;

    /// Read `len` bytes of `path` starting at byte `start`.
    ///
    /// Default impl: fetch the whole object, then slice (so every existing
    /// store works unchanged). Stores that can do better (local file seek,
    /// S3 HTTP `Range`) override it. Errors if the range runs past the end.
    fn get_range(&self, path: &str, start: u64, len: usize) -> Result<Vec<u8>, KoreError> {
        let all = self.get(path)?;
        slice_range(&all, path, start, len)
    }

    /// Size of the object in bytes.
    /// Default impl: fetch the whole object and measure it.
    fn object_size(&self, path: &str) -> Result<u64, KoreError> {
        Ok(self.get(path)?.len() as u64)
    }
}

fn slice_range(all: &[u8], path: &str, start: u64, len: usize) -> Result<Vec<u8>, KoreError> {
    let s = usize::try_from(start)
        .map_err(|_| KoreError::InvalidArgument(format!("range start too large: {start}")))?;
    let e = s.checked_add(len)
        .ok_or_else(|| KoreError::InvalidArgument("range overflow".into()))?;
    if e > all.len() {
        return Err(KoreError::InvalidArgument(format!(
            "range {s}..{e} past end of {path} ({} bytes)", all.len())));
    }
    Ok(all[s..e].to_vec())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObjectMeta {
    pub path:       String,
    pub size_bytes: usize,
    pub modified:   Option<u64>,
}

// ─── DataBlock helpers ───────────────────────────────────────────────────────

/// Write a DataBlock to any ObjectStore using KORE binary format.
pub fn write_block(store: &dyn ObjectStore, path: &str, block: &DataBlock) -> Result<(), KoreError> {
    let bytes = kore_store::KoreWriter::to_bytes(block);
    store.put(path, &bytes)
}

/// Read a DataBlock from any ObjectStore.
pub fn read_block(store: &dyn ObjectStore, path: &str) -> Result<DataBlock, KoreError> {
    let bytes = store.get(path)?;
    kore_store::KoreReader::from_bytes(&bytes)
}

// ─── Local filesystem store ──────────────────────────────────────────────────

pub struct LocalStore {
    root: PathBuf,
}

impl LocalStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        std::fs::create_dir_all(&root).ok();
        Self { root }
    }

    fn resolve(&self, path: &str) -> PathBuf {
        // `list` returns full paths. One inside an absolute root is already resolved; on Unix, stripping its
        // leading slash would look for it under the root a second time.
        let full = Path::new(path);
        if full.is_absolute() && full.starts_with(&self.root) {
            return full.to_path_buf();
        }
        // Strip any leading slashes to make it relative
        let clean = path.trim_start_matches('/');
        self.root.join(clean)
    }
}

impl ObjectStore for LocalStore {
    fn store_name(&self) -> &str { "local" }

    fn put(&self, path: &str, data: &[u8]) -> Result<(), KoreError> {
        let p = self.resolve(path);
        if let Some(parent) = p.parent() { std::fs::create_dir_all(parent).ok(); }
        std::fs::write(&p, data).map_err(|e| KoreError::InvalidArgument(e.to_string()))
    }

    fn get(&self, path: &str) -> Result<Vec<u8>, KoreError> {
        std::fs::read(self.resolve(path))
            .map_err(|e| KoreError::InvalidArgument(e.to_string()))
    }

    fn get_range(&self, path: &str, start: u64, len: usize) -> Result<Vec<u8>, KoreError> {
        use std::io::{Read as _, Seek as _, SeekFrom};
        let p = self.resolve(path);
        let mut f = std::fs::File::open(&p)
            .map_err(|e| KoreError::InvalidArgument(e.to_string()))?;
        let size = f.metadata().map_err(|e| KoreError::InvalidArgument(e.to_string()))?.len();
        if start.checked_add(len as u64).map_or(true, |e| e > size) {
            return Err(KoreError::InvalidArgument(format!(
                "range {start}+{len} past end of {path} ({size} bytes)")));
        }
        f.seek(SeekFrom::Start(start)).map_err(|e| KoreError::InvalidArgument(e.to_string()))?;
        let mut buf = vec![0u8; len];
        f.read_exact(&mut buf).map_err(|e| KoreError::InvalidArgument(e.to_string()))?;
        Ok(buf)
    }

    fn object_size(&self, path: &str) -> Result<u64, KoreError> {
        std::fs::metadata(self.resolve(path))
            .map(|m| m.len())
            .map_err(|e| KoreError::InvalidArgument(e.to_string()))
    }

    fn delete(&self, path: &str) -> Result<(), KoreError> {
        std::fs::remove_file(self.resolve(path))
            .map_err(|e| KoreError::InvalidArgument(e.to_string()))
    }

    fn list(&self, prefix: &str) -> Result<Vec<ObjectMeta>, KoreError> {
        let dir = self.resolve(prefix);
        let dir = if dir.is_dir() { dir } else { dir.parent().unwrap_or(&self.root).to_path_buf() };
        let mut results = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.to_string_lossy().contains(prefix) {
                    let size = entry.metadata().map(|m| m.len() as usize).unwrap_or(0);
                    results.push(ObjectMeta {
                        path: p.to_string_lossy().to_string(),
                        size_bytes: size,
                        modified: None,
                    });
                }
            }
        }
        Ok(results)
    }
}

// ─── S3-compatible store (real AWS SDK) ──────────────────────────────────────

#[cfg(feature = "s3")]
pub struct S3Store {
    client: aws_sdk_s3::Client,
    pub bucket: String,
}

#[cfg(feature = "s3")]
impl S3Store {
    /// Create from an existing `aws_sdk_s3::Client`.
    pub fn new(client: aws_sdk_s3::Client, bucket: impl Into<String>) -> Self {
        Self { client, bucket: bucket.into() }
    }

    /// Load credentials from the environment / IAM role / `~/.aws/` profile.
    pub async fn from_env(bucket: impl Into<String>) -> Self {
        let cfg = aws_config::load_defaults(aws_config::BehaviorVersion::latest()).await;
        let client = aws_sdk_s3::Client::new(&cfg);
        Self { client, bucket: bucket.into() }
    }

    /// Point at a custom endpoint (MinIO, LocalStack, etc.).
    pub async fn with_endpoint(
        bucket: impl Into<String>,
        endpoint: impl Into<String>,
        region: impl Into<String>,
    ) -> Self {
        let cfg = aws_config::defaults(aws_config::BehaviorVersion::latest())
            .endpoint_url(endpoint)
            .region(aws_config::Region::new(region.into()))
            .load()
            .await;
        let client = aws_sdk_s3::Client::new(&cfg);
        Self { client, bucket: bucket.into() }
    }

    /// Convenience constructor matching the old raw-HTTP signature (for `from_url`).
    /// For AWS itself, credentials and region come from the default chain
    /// (env, `AWS_PROFILE` incl. SSO, IAM role); `region` is used only when the
    /// chain has none.
    pub async fn from_parts(
        endpoint: &str,
        bucket: &str,
        region: &str,
        _access_key: &str,
        _secret_key: &str,
    ) -> Self {
        if endpoint == "https://s3.amazonaws.com" {
            let chain = aws_config::meta::region::RegionProviderChain::default_provider()
                .or_else(aws_config::Region::new(region.to_string()));
            let cfg = aws_config::defaults(aws_config::BehaviorVersion::latest())
                .region(chain)
                .timeout_config(scan_timeouts())
                .load()
                .await;
            Self { client: aws_sdk_s3::Client::new(&cfg), bucket: bucket.into() }
        } else {
            Self::with_endpoint(bucket, endpoint, region).await
        }
    }

    /// Blocking constructor for sync callers (FFI, Python, CLI): see [`from_parts`].
    pub fn connect(endpoint: &str, bucket: &str, region: &str) -> Self {
        block_on_s3(Self::from_parts(endpoint, bucket, region, "", ""))
    }
}

/// The runtime the blocking `ObjectStore` methods of [`S3Store`] run on.
#[cfg(feature = "s3")]
fn s3_runtime() -> &'static tokio::runtime::Runtime {
    static RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(std::env::var("KORE_S3_WORKERS").ok().and_then(|v| v.parse().ok())
                .unwrap_or_else(|| std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).max(4)))
            .thread_name("kore-s3")
            .enable_all()
            .build()
            .expect("kore-s3: cannot build tokio runtime")
    })
}

/// Run `fut` to completion from sync code. Works with no runtime at all (FFI,
/// Python) and from inside one (where `Handle::block_on` would panic): there
/// the future runs on a scoped helper thread.
#[cfg(feature = "s3")]
pub fn block_on_s3<F>(fut: F) -> F::Output
where
    F: std::future::Future + Send,
    F::Output: Send,
{
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|s| {
            s.spawn(|| s3_runtime().block_on(fut))
                .join()
                .expect("kore-s3 helper thread panicked")
        })
    } else {
        s3_runtime().block_on(fut)
    }
}

#[cfg(feature = "s3")]
impl S3Store {
    fn put_once(&self, path: &str, data: &[u8]) -> Result<(), KoreError> {
        let body = aws_sdk_s3::primitives::ByteStream::from(data.to_vec());
        block_on_s3(async {
            self.client
                .put_object()
                .bucket(&self.bucket)
                .key(path)
                .body(body)
                .send()
                .await
                .map_err(|e| KoreError::InvalidArgument(format!("S3 put: {}", aws_sdk_s3::error::DisplayErrorContext(&e))))?;
            Ok(())
        })
    }

    fn get_once(&self, path: &str) -> Result<Vec<u8>, KoreError> {
        block_on_s3(async {
            let resp = self.client
                .get_object()
                .bucket(&self.bucket)
                .key(path)
                .send()
                .await
                .map_err(|e| KoreError::InvalidArgument(format!("S3 get: {}", aws_sdk_s3::error::DisplayErrorContext(&e))))?;
            let bytes = resp.body.collect().await
                .map_err(|e| KoreError::InvalidArgument(format!("S3 read body: {}", aws_sdk_s3::error::DisplayErrorContext(&e))))?;
            Ok(bytes.into_bytes().to_vec())
        })
    }

    fn get_range_once(&self, path: &str, start: u64, len: usize) -> Result<Vec<u8>, KoreError> {
        if len == 0 { return Ok(Vec::new()); }
        // HTTP Range is inclusive on both ends: bytes=a-b.
        let range = format!("bytes={}-{}", start, start + len as u64 - 1);
        block_on_s3(async {
            let resp = self.client
                .get_object()
                .bucket(&self.bucket)
                .key(path)
                .range(range)
                .send()
                .await
                .map_err(|e| KoreError::InvalidArgument(format!("S3 range get: {}", aws_sdk_s3::error::DisplayErrorContext(&e))))?;
            let bytes = resp.body.collect().await
                .map_err(|e| KoreError::InvalidArgument(format!("S3 read body: {}", aws_sdk_s3::error::DisplayErrorContext(&e))))?;
            let v = bytes.into_bytes().to_vec();
            if v.len() != len {
                return Err(KoreError::InvalidArgument(format!(
                    "S3 range get: asked {len} bytes at {start} of {path}, got {}", v.len())));
            }
            Ok(v)
        })
    }

    fn object_size_once(&self, path: &str) -> Result<u64, KoreError> {
        block_on_s3(async {
            let resp = self.client
                .head_object()
                .bucket(&self.bucket)
                .key(path)
                .send()
                .await
                .map_err(|e| KoreError::InvalidArgument(format!("S3 head: {}", aws_sdk_s3::error::DisplayErrorContext(&e))))?;
            resp.content_length()
                .and_then(|n| u64::try_from(n).ok())
                .ok_or_else(|| KoreError::InvalidArgument(format!("S3 head: no content length for {path}")))
        })
    }

    fn delete_once(&self, path: &str) -> Result<(), KoreError> {
        block_on_s3(async {
            self.client
                .delete_object()
                .bucket(&self.bucket)
                .key(path)
                .send()
                .await
                .map_err(|e| KoreError::InvalidArgument(format!("S3 delete: {}", aws_sdk_s3::error::DisplayErrorContext(&e))))?;
            Ok(())
        })
    }

    fn list_once(&self, prefix: &str) -> Result<Vec<ObjectMeta>, KoreError> {
        // S3 returns at most 1,000 keys per call: follow the continuation token,
        // otherwise a larger prefix is silently cut short.
        block_on_s3(async {
            let mut items = Vec::new();
            let mut token: Option<String> = None;
            loop {
                let mut req = self.client
                    .list_objects_v2()
                    .bucket(&self.bucket)
                    .prefix(prefix);
                if let Some(t) = &token { req = req.continuation_token(t); }
                let resp = req
                    .send()
                    .await
                    .map_err(|e| KoreError::InvalidArgument(format!("S3 list: {}", aws_sdk_s3::error::DisplayErrorContext(&e))))?;
                items.extend(resp.contents().iter().map(|obj| {
                    ObjectMeta {
                        path: obj.key().unwrap_or("").to_string(),
                        size_bytes: obj.size().unwrap_or(0) as usize,
                        modified: obj.last_modified()
                            .and_then(|t| t.secs().try_into().ok()),
                    }
                }));
                match (resp.is_truncated(), resp.next_continuation_token()) {
                    (Some(true), Some(t)) => token = Some(t.to_string()),
                    _ => break,
                }
            }
            Ok(items)
        })
    }
}

/// Connect timeout of the blocking constructor: the SDK default (3.1 s) fails over slow links when a long scan
/// opens many connections at once. `KORE_S3_CONNECT_TIMEOUT_MS` overrides the 10 s default.
#[cfg(feature = "s3")]
fn scan_timeouts() -> aws_config::timeout::TimeoutConfig {
    let ms = std::env::var("KORE_S3_CONNECT_TIMEOUT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(10_000u64);
    aws_config::timeout::TimeoutConfig::builder().connect_timeout(std::time::Duration::from_millis(ms)).build()
}

/// Run `f` again (up to 5 more times, 100 ms to 3.2 s apart, about 6 s in all) when it fails: over a long scan,
/// S3 drops some connections, throttles some requests ("streaming error", "slow down") and a slow link times out
/// some connects, which a later retry fixes.
#[cfg(feature = "s3")]
fn with_retry<T>(mut f: impl FnMut() -> Result<T, KoreError>) -> Result<T, KoreError> {
    let mut wait = 100u64;
    for _ in 0..5 {
        match f() {
            Ok(v) => return Ok(v),
            Err(_) => { std::thread::sleep(std::time::Duration::from_millis(wait)); wait *= 2; }
        }
    }
    f()
}

#[cfg(feature = "s3")]
impl ObjectStore for S3Store {
    fn store_name(&self) -> &str { "s3" }
    fn put(&self, path: &str, data: &[u8]) -> Result<(), KoreError> { with_retry(|| self.put_once(path, data)) }
    fn get(&self, path: &str) -> Result<Vec<u8>, KoreError> { with_retry(|| self.get_once(path)) }
    fn get_range(&self, path: &str, start: u64, len: usize) -> Result<Vec<u8>, KoreError> {
        with_retry(|| self.get_range_once(path, start, len))
    }
    fn object_size(&self, path: &str) -> Result<u64, KoreError> { with_retry(|| self.object_size_once(path)) }
    fn delete(&self, path: &str) -> Result<(), KoreError> { with_retry(|| self.delete_once(path)) }
    fn list(&self, prefix: &str) -> Result<Vec<ObjectMeta>, KoreError> { with_retry(|| self.list_once(prefix)) }
}
// ─── S3-compatible store (raw-HTTP stub, no SDK) ─────────────────────────────

#[cfg(not(feature = "s3"))]
pub struct S3Store {
    pub endpoint:   String,
    pub bucket:     String,
    pub region:     String,
    pub access_key: String,
    pub secret_key: String,
}

#[cfg(not(feature = "s3"))]
impl S3Store {
    pub fn new(endpoint: &str, bucket: &str, region: &str, access_key: &str, secret_key: &str) -> Self {
        Self {
            endpoint:   endpoint.to_string(),
            bucket:     bucket.to_string(),
            region:     region.to_string(),
            access_key: access_key.to_string(),
            secret_key: secret_key.to_string(),
        }
    }

    pub fn minio(endpoint: &str, bucket: &str, access: &str, secret: &str) -> Self {
        Self::new(endpoint, bucket, "us-east-1", access, secret)
    }

    fn object_url(&self, key: &str) -> String {
        let clean = key.trim_start_matches('/');
        format!("{}/{}/{}", self.endpoint, self.bucket, clean)
    }
}

#[cfg(not(feature = "s3"))]
impl ObjectStore for S3Store {
    fn store_name(&self) -> &str { "s3" }

    fn put(&self, path: &str, data: &[u8]) -> Result<(), KoreError> {
        use std::net::TcpStream;
        let url = self.object_url(path);
        let (host, path_part) = parse_http_url(&url)?;
        let mut stream = TcpStream::connect(&host)
            .map_err(|e| KoreError::InvalidArgument(format!("S3 connect: {e}")))?;
        let host_name = host.split(':').next().unwrap_or(&host);
        let req = format!(
            "PUT {} HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\n\r\n",
            path_part, host_name, data.len()
        );
        stream.write_all(req.as_bytes()).ok();
        stream.write_all(data).ok();
        Ok(())
    }

    fn get(&self, path: &str) -> Result<Vec<u8>, KoreError> {
        use std::net::TcpStream;
        let url = self.object_url(path);
        let (host, path_part) = parse_http_url(&url)?;
        let mut stream = TcpStream::connect(&host)
            .map_err(|e| KoreError::InvalidArgument(format!("S3 connect: {e}")))?;
        let host_name = host.split(':').next().unwrap_or(&host);
        let req = format!("GET {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n", path_part, host_name);
        stream.write_all(req.as_bytes()).ok();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).ok();
        let body_start = raw.windows(4).position(|w| w == b"\r\n\r\n")
            .map(|i| i + 4)
            .unwrap_or(0);
        Ok(raw[body_start..].to_vec())
    }

    fn delete(&self, path: &str) -> Result<(), KoreError> {
        use std::net::TcpStream;
        let url = self.object_url(path);
        let (host, path_part) = parse_http_url(&url)?;
        let mut stream = TcpStream::connect(&host)
            .map_err(|e| KoreError::InvalidArgument(format!("S3 connect: {e}")))?;
        let host_name = host.split(':').next().unwrap_or(&host);
        let req = format!("DELETE {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n", path_part, host_name);
        stream.write_all(req.as_bytes()).ok();
        Ok(())
    }

    fn list(&self, _prefix: &str) -> Result<Vec<ObjectMeta>, KoreError> {
        Ok(vec![])
    }
}

// ─── Memory store (for testing) ───────────────────────────────────────────────

pub struct MemoryStore {
    data: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>>,
}

impl MemoryStore {
    pub fn new() -> Self { Self { data: Default::default() } }
}

impl Default for MemoryStore { fn default() -> Self { Self::new() } }

impl ObjectStore for MemoryStore {
    fn store_name(&self) -> &str { "memory" }

    fn put(&self, path: &str, data: &[u8]) -> Result<(), KoreError> {
        self.data.lock().unwrap().insert(path.to_string(), data.to_vec());
        Ok(())
    }
    fn get(&self, path: &str) -> Result<Vec<u8>, KoreError> {
        self.data.lock().unwrap().get(path).cloned()
            .ok_or_else(|| KoreError::InvalidArgument(format!("not found: {path}")))
    }
    fn get_range(&self, path: &str, start: u64, len: usize) -> Result<Vec<u8>, KoreError> {
        let guard = self.data.lock().unwrap();
        let all = guard.get(path)
            .ok_or_else(|| KoreError::InvalidArgument(format!("not found: {path}")))?;
        slice_range(all, path, start, len)
    }
    fn object_size(&self, path: &str) -> Result<u64, KoreError> {
        self.data.lock().unwrap().get(path).map(|v| v.len() as u64)
            .ok_or_else(|| KoreError::InvalidArgument(format!("not found: {path}")))
    }
    fn delete(&self, path: &str) -> Result<(), KoreError> {
        self.data.lock().unwrap().remove(path);
        Ok(())
    }
    fn list(&self, prefix: &str) -> Result<Vec<ObjectMeta>, KoreError> {
        let results = self.data.lock().unwrap().keys()
            .filter(|k| k.starts_with(prefix))
            .map(|k| ObjectMeta { path: k.clone(), size_bytes: 0, modified: None })
            .collect();
        Ok(results)
    }
}

// ─── Store factory ────────────────────────────────────────────────────────────

/// Parse a storage URL and return the appropriate store.
/// Formats:
///   `local:///path/to/dir`
///   `s3://bucket/key?endpoint=http://localhost:9000&access=...&secret=...`
///   `mem://`
pub fn from_url(url: &str) -> Result<Box<dyn ObjectStore>, KoreError> {
    if url.starts_with("mem://") {
        Ok(Box::new(MemoryStore::new()))
    } else if url.starts_with("local://") {
        let path = url.trim_start_matches("local://");
        Ok(Box::new(LocalStore::new(path)))
    } else if url.starts_with("s3://") {
        let rest = url.trim_start_matches("s3://");
        let (bucket_path, params) = rest.split_once('?').unwrap_or((rest, ""));
        let bucket = bucket_path.split('/').next().unwrap_or("default");

        #[cfg(feature = "s3")]
        {
            let endpoint = extract_param(params, "endpoint")
                .unwrap_or_else(|| "https://s3.amazonaws.com".into());
            let region = extract_param(params, "region")
                .unwrap_or_else(|| "us-east-1".into());
            let access = extract_param(params, "access").unwrap_or_default();
            let secret = extract_param(params, "secret").unwrap_or_default();
            let store = block_on_s3(S3Store::from_parts(&endpoint, bucket, &region, &access, &secret));
            Ok(Box::new(store))
        }

        #[cfg(not(feature = "s3"))]
        {
            let endpoint = extract_param(params, "endpoint")
                .unwrap_or_else(|| "https://s3.amazonaws.com".into());
            let access = extract_param(params, "access").unwrap_or_default();
            let secret = extract_param(params, "secret").unwrap_or_default();
            let region = extract_param(params, "region")
                .unwrap_or_else(|| "us-east-1".into());
            Ok(Box::new(S3Store::new(&endpoint, bucket, &region, &access, &secret)))
        }
    } else {
        Ok(Box::new(LocalStore::new(url)))
    }
}

// ─── Helpers ──────────────────────────────────────────────────────────────────

#[cfg(not(feature = "s3"))]
fn parse_http_url(url: &str) -> Result<(String, String), KoreError> {
    let url = url.trim_start_matches("http://").trim_start_matches("https://");
    let (host_part, path_part) = url.split_once('/').unwrap_or((url, ""));
    let host = if host_part.contains(':') { host_part.to_string() } else { format!("{host_part}:80") };
    Ok((host, format!("/{path_part}")))
}

fn extract_param(params: &str, key: &str) -> Option<String> {
    params.split('&')
        .find(|p| p.starts_with(&format!("{key}=")))
        .and_then(|p| p.split_once('='))
        .map(|(_, v)| v.to_string())
}

// ─── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use kore_core::{Column, ColumnData, DataBlock};

    fn sample() -> DataBlock {
        DataBlock {
            num_rows: 5,
            columns: vec![
                Column { name: "id".into(),  data: ColumnData::Int64((0..5i64).map(Some).collect()) },
                Column { name: "val".into(), data: ColumnData::Float64((0..5).map(|i| Some(i as f64)).collect()) },
            ],
        }
    }

    #[test]
    fn test_memory_store_roundtrip() {
        let store = MemoryStore::new();
        write_block(&store, "data/block1.kore", &sample()).unwrap();
        let back = read_block(&store, "data/block1.kore").unwrap();
        assert_eq!(back.num_rows, 5);
    }

    /// A path returned by `list` must be usable with every other method, also when the root is absolute.
    #[test]
    fn test_local_store_listed_paths_resolve() {
        let root = std::env::temp_dir().join(format!("kore_obj_store_list_{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let store = LocalStore::new(&root);
        store.put("/a.bin", b"hello").unwrap();
        let listed = store.list("").unwrap();
        assert_eq!(listed.len(), 1);
        let p = &listed[0].path;
        assert!(Path::new(p).is_absolute());
        assert_eq!(store.get(p).unwrap(), b"hello");
        assert_eq!(store.get_range(p, 1, 3).unwrap(), b"ell");
        assert_eq!(store.object_size(p).unwrap(), 5);
        // a leading slash on a plain key still means "relative to the root"
        assert_eq!(store.get("/a.bin").unwrap(), b"hello");
        store.delete(p).unwrap();
        assert!(store.get("a.bin").is_err());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn test_local_store_roundtrip() {
        let tmp = std::env::temp_dir().join("kore_obj_store_test");
        let store = LocalStore::new(&tmp);
        write_block(&store, "test/block.kore", &sample()).unwrap();
        let back = read_block(&store, "test/block.kore").unwrap();
        assert_eq!(back.num_rows, 5);
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn test_memory_store_list() {
        let store = MemoryStore::new();
        store.put("jobs/j1/part0.kore", b"data1").unwrap();
        store.put("jobs/j1/part1.kore", b"data2").unwrap();
        store.put("jobs/j2/part0.kore", b"data3").unwrap();
        let list = store.list("jobs/j1").unwrap();
        assert_eq!(list.len(), 2);
    }

    #[test]
    fn test_from_url_memory() {
        let store = from_url("mem://").unwrap();
        assert_eq!(store.store_name(), "memory");
        store.put("k", b"v").unwrap();
        assert_eq!(store.get("k").unwrap(), b"v");
    }

    #[test]
    fn test_from_url_local() {
        let tmp = std::env::temp_dir().join("kore_url_local");
        let url = format!("local://{}", tmp.to_string_lossy());
        let store = from_url(&url).unwrap();
        assert_eq!(store.store_name(), "local");
        write_block(store.as_ref(), "b.kore", &sample()).unwrap();
        let back = read_block(store.as_ref(), "b.kore").unwrap();
        assert_eq!(back.num_rows, 5);
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn test_memory_store_exists() {
        let store = MemoryStore::new();
        assert!(!store.exists("nope"));
        store.put("yep", b"1").unwrap();
        assert!(store.exists("yep"));
    }

    #[test]
    fn test_memory_store_delete() {
        let store = MemoryStore::new();
        store.put("del_me", b"x").unwrap();
        assert!(store.exists("del_me"));
        store.delete("del_me").unwrap();
        assert!(!store.exists("del_me"));
    }

    #[test]
    fn test_write_and_read_block_memory() {
        let store = MemoryStore::new();
        let blk = sample();
        write_block(&store, "blocks/b1.kore", &blk).unwrap();
        write_block(&store, "blocks/b2.kore", &blk).unwrap();
        let listed = store.list("blocks/").unwrap();
        assert_eq!(listed.len(), 2);
        let back = read_block(&store, "blocks/b1.kore").unwrap();
        assert_eq!(back.num_rows, blk.num_rows);
    }

    /// A store that only implements the required methods, to exercise the
    /// default `get_range` / `object_size`.
    struct PlainStore(MemoryStore);
    impl ObjectStore for PlainStore {
        fn store_name(&self) -> &str { "plain" }
        fn put(&self, p: &str, d: &[u8]) -> Result<(), KoreError> { self.0.put(p, d) }
        fn get(&self, p: &str) -> Result<Vec<u8>, KoreError> { self.0.get(p) }
        fn delete(&self, p: &str) -> Result<(), KoreError> { self.0.delete(p) }
        fn list(&self, p: &str) -> Result<Vec<ObjectMeta>, KoreError> { self.0.list(p) }
    }

    fn check_ranges(store: &dyn ObjectStore) {
        let data: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
        store.put("r/obj.bin", &data).unwrap();
        assert_eq!(store.object_size("r/obj.bin").unwrap(), 1000);
        assert_eq!(store.get_range("r/obj.bin", 0, 10).unwrap(), data[0..10].to_vec());
        assert_eq!(store.get_range("r/obj.bin", 990, 10).unwrap(), data[990..1000].to_vec());
        assert_eq!(store.get_range("r/obj.bin", 300, 0).unwrap(), Vec::<u8>::new());
        assert!(store.get_range("r/obj.bin", 995, 10).is_err());
        assert!(store.get_range("r/missing.bin", 0, 1).is_err());
    }

    #[test]
    fn test_get_range_default_impl() { check_ranges(&PlainStore(MemoryStore::new())); }

    #[test]
    fn test_get_range_memory() { check_ranges(&MemoryStore::new()); }

    #[test]
    fn test_get_range_local() {
        let tmp = std::env::temp_dir().join("kore_obj_store_range_test");
        check_ranges(&LocalStore::new(&tmp));
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[cfg(feature = "s3")]
    mod s3_tests {
        use super::*;

        #[test]
        #[ignore] // requires a live S3/MinIO endpoint
        fn test_s3_store_roundtrip() {
            let rt = tokio::runtime::Runtime::new().unwrap();
            let store = rt.block_on(S3Store::with_endpoint(
                "kore-test",
                "http://localhost:9000",
                "us-east-1",
            ));
            let _guard = rt.enter();

            store.put("test/hello.txt", b"world").unwrap();
            let got = store.get("test/hello.txt").unwrap();
            assert_eq!(got, b"world");

            let items = store.list("test/").unwrap();
            assert!(items.iter().any(|m| m.path == "test/hello.txt"));

            store.delete("test/hello.txt").unwrap();
            assert!(store.get("test/hello.txt").is_err());
        }
    }
}
