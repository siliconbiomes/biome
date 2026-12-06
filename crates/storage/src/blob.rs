use async_trait::async_trait;
use biome_core::{BiomeError, BiomeResult};
use std::collections::HashMap;
use std::path::PathBuf;
use tokio::sync::RwLock;
use uuid::Uuid;

#[async_trait]
pub trait BlobStore: Send + Sync {
    fn bucket_name(&self) -> &str;
    async fn put_object(&self, key: &str, data: &[u8], content_type: &str) -> BiomeResult<String>;
    async fn get_object(&self, uri: &str) -> BiomeResult<Vec<u8>>;
    async fn delete_object(&self, uri: &str) -> BiomeResult<()>;

    async fn put_team_object(&self, team_id: Uuid, rel_path: &str, data: &[u8], content_type: &str) -> BiomeResult<String> {
        let key = build_team_blob_key(team_id, rel_path)?;
        self.put_object(&key, data, content_type).await
    }

    async fn get_team_object(&self, team_id: Uuid, uri: &str) -> BiomeResult<Vec<u8>> {
        verify_team_blob_uri(self.bucket_name(), team_id, uri)?;
        self.get_object(uri).await
    }

    async fn delete_team_object(&self, team_id: Uuid, uri: &str) -> BiomeResult<()> {
        verify_team_blob_uri(self.bucket_name(), team_id, uri)?;
        self.delete_object(uri).await
    }
}

pub fn team_bucket_prefix(team_id: Uuid) -> String {
    format!("teams/{}/", team_id)
}

pub fn build_team_blob_key(team_id: Uuid, rel_path: &str) -> BiomeResult<String> {
    if rel_path.is_empty()
        || rel_path.starts_with('/')
        || rel_path.contains('\\')
        || rel_path.contains('\0')
        || rel_path.split('/').any(|s| s.is_empty() || s == "." || s == "..")
    {
        return Err(BiomeError::Forbidden(format!("invalid team blob relative path: `{}`", rel_path)));
    }
    Ok(format!("{}{}", team_bucket_prefix(team_id), rel_path))
}

pub fn verify_team_blob_uri(expected_bucket: &str, team_id: Uuid, uri: &str) -> BiomeResult<()> {
    let (bucket, key) = parse_gs_uri(uri)?;
    if bucket != expected_bucket {
        return Err(BiomeError::Forbidden(format!(
            "blob URI bucket `{}` does not match expected bucket `{}`",
            bucket, expected_bucket
        )));
    }
    let required_prefix = team_bucket_prefix(team_id);
    if !key.starts_with(&required_prefix)
        || key.len() == required_prefix.len()
        || key.contains('\\')
        || key.contains('\0')
        || key.split('/').any(|s| s.is_empty() || s == "." || s == "..")
    {
        return Err(BiomeError::Forbidden(format!(
            "blob URI `{}` is outside isolated team prefix `gs://{}/{}`",
            uri, expected_bucket, required_prefix
        )));
    }
    Ok(())
}

pub fn parse_gs_uri(uri: &str) -> BiomeResult<(&str, &str)> {
    let stripped = uri.strip_prefix("gs://").ok_or_else(|| BiomeError::Storage(format!("invalid gs:// URI: {}", uri)))?;
    stripped.split_once('/').ok_or_else(|| BiomeError::Storage(format!("missing object key in gs:// URI: {}", uri)))
}

pub struct MemoryBlobStore {
    bucket: String,
    objects: RwLock<HashMap<String, Vec<u8>>>,
}

impl MemoryBlobStore {
    pub fn new(bucket: impl Into<String>) -> Self {
        Self { bucket: bucket.into(), objects: RwLock::new(HashMap::new()) }
    }

    pub async fn count(&self) -> usize {
        self.objects.read().await.len()
    }
}

#[async_trait]
impl BlobStore for MemoryBlobStore {
    fn bucket_name(&self) -> &str {
        &self.bucket
    }

    async fn put_object(&self, key: &str, data: &[u8], _content_type: &str) -> BiomeResult<String> {
        validate_safe_rel_key(key)?;
        let uri = format!("gs://{}/{}", self.bucket, key);
        self.objects.write().await.insert(uri.clone(), data.to_vec());
        Ok(uri)
    }

    async fn get_object(&self, uri: &str) -> BiomeResult<Vec<u8>> {
        let (bucket, key) = parse_gs_uri(uri)?;
        if bucket != self.bucket {
            return Err(BiomeError::Forbidden(format!("blob bucket `{}` does not match `{}`", bucket, self.bucket)));
        }
        validate_safe_rel_key(key)?;
        self.objects.read().await.get(uri).cloned().ok_or_else(|| BiomeError::NotFound(format!("blob not found: {}", uri)))
    }

    async fn delete_object(&self, uri: &str) -> BiomeResult<()> {
        let (bucket, key) = parse_gs_uri(uri)?;
        if bucket != self.bucket {
            return Err(BiomeError::Forbidden(format!("blob bucket `{}` does not match `{}`", bucket, self.bucket)));
        }
        validate_safe_rel_key(key)?;
        self.objects.write().await.remove(uri);
        Ok(())
    }
}

pub struct LocalFsBlobStore {
    bucket: String,
    root: PathBuf,
}

fn validate_safe_rel_key(key: &str) -> BiomeResult<()> {
    if key.is_empty()
        || key.starts_with('/')
        || key.ends_with('/')
        || key.contains('\\')
        || key.contains('\0')
        || key.split('/').any(|s| s.is_empty() || s == "." || s == "..")
    {
        return Err(BiomeError::Forbidden(format!("invalid blob object key: `{}`", key)));
    }
    Ok(())
}

impl LocalFsBlobStore {
    pub fn new(bucket: impl Into<String>, root: impl Into<PathBuf>) -> Self {
        Self { bucket: bucket.into(), root: root.into() }
    }

    fn key_path(&self, bucket: &str, key: &str) -> BiomeResult<PathBuf> {
        if bucket != self.bucket
            || bucket.is_empty()
            || bucket == "."
            || bucket == ".."
            || bucket.contains('/')
            || bucket.contains('\\')
            || bucket.contains('\0')
            || bucket.contains("..")
        {
            return Err(BiomeError::Forbidden(format!("blob bucket `{}` does not match `{}`", bucket, self.bucket)));
        }
        validate_safe_rel_key(key)?;
        if let Ok(meta) = std::fs::symlink_metadata(&self.root) {
            if meta.file_type().is_symlink() {
                return Err(BiomeError::Forbidden("symlinks are not permitted in local blob store".into()));
            }
        }
        let mut path = self.root.join(&self.bucket);
        if let Ok(meta) = std::fs::symlink_metadata(&path) {
            if meta.file_type().is_symlink() {
                return Err(BiomeError::Forbidden("symlinks are not permitted in local blob store".into()));
            }
        }
        for seg in key.split('/') {
            path.push(seg);
            if let Ok(meta) = std::fs::symlink_metadata(&path) {
                if meta.file_type().is_symlink() {
                    return Err(BiomeError::Forbidden("symlinks are not permitted in local blob store".into()));
                }
            }
        }
        Ok(path)
    }

    fn uri_path(&self, uri: &str) -> BiomeResult<PathBuf> {
        let (bucket, key) = parse_gs_uri(uri)?;
        self.key_path(bucket, key)
    }
}

#[async_trait]
impl BlobStore for LocalFsBlobStore {
    fn bucket_name(&self) -> &str {
        &self.bucket
    }

    async fn put_object(&self, key: &str, data: &[u8], _content_type: &str) -> BiomeResult<String> {
        let root = self.root.clone();
        let bucket = self.bucket.clone();
        let key_owned = key.to_string();
        let bytes = data.to_vec();
        tokio::task::spawn_blocking({
            let store_root = root.clone();
            let store_bucket = bucket.clone();
            let k = key_owned.clone();
            move || -> BiomeResult<()> {
                let s = LocalFsBlobStore::new(store_bucket, store_root);
                let p = s.key_path(&s.bucket, &k)?;
                if let Some(parent) = p.parent() {
                    let mut db = std::fs::DirBuilder::new();
                    db.recursive(true);
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::DirBuilderExt;
                        db.mode(0o700);
                    }
                    db.create(parent).map_err(|e| BiomeError::Storage(format!("mkdir failed: {}", e)))?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = std::fs::set_permissions(&s.root, std::fs::Permissions::from_mode(0o700));
                    }
                }
                let tmp_name = format!(".tmp-{}-{}", std::process::id(), Uuid::new_v4());
                let tmp_path = p.parent().unwrap_or(&s.root).join(tmp_name);
                let res = (|| -> std::io::Result<()> {
                    use std::io::Write;
                    let mut opts = std::fs::OpenOptions::new();
                    opts.write(true).create_new(true);
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::OpenOptionsExt;
                        opts.mode(0o600);
                    }
                    let mut f = opts.open(&tmp_path)?;
                    f.write_all(&bytes)?;
                    f.sync_all()?;
                    std::fs::rename(&tmp_path, &p)?;
                    Ok(())
                })();
                if let Err(e) = res {
                    let _ = std::fs::remove_file(&tmp_path);
                    return Err(BiomeError::Storage(format!("write blob failed: {}", e)));
                }
                Ok(())
            }
        })
        .await
        .map_err(|e| BiomeError::Storage(format!("blob write join failed: {}", e)))??;
        Ok(format!("gs://{}/{}", self.bucket, key))
    }

    async fn get_object(&self, uri: &str) -> BiomeResult<Vec<u8>> {
        let store_root = self.root.clone();
        let store_bucket = self.bucket.clone();
        let uri_owned = uri.to_string();
        tokio::task::spawn_blocking(move || -> BiomeResult<Vec<u8>> {
            let s = LocalFsBlobStore::new(store_bucket, store_root);
            let path = s.uri_path(&uri_owned)?;
            std::fs::read(&path).map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    BiomeError::NotFound(format!("blob not found for {}", uri_owned))
                } else {
                    BiomeError::Storage(format!("blob read failed for {}: {}", uri_owned, e))
                }
            })
        })
        .await
        .map_err(|e| BiomeError::Storage(format!("blob read join failed: {}", e)))?
    }

    async fn delete_object(&self, uri: &str) -> BiomeResult<()> {
        let store_root = self.root.clone();
        let store_bucket = self.bucket.clone();
        let uri_owned = uri.to_string();
        tokio::task::spawn_blocking(move || -> BiomeResult<()> {
            let s = LocalFsBlobStore::new(store_bucket, store_root);
            let path = s.uri_path(&uri_owned)?;
            match std::fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(BiomeError::Storage(format!("delete blob failed for {}: {}", uri_owned, e))),
            }
        })
        .await
        .map_err(|e| BiomeError::Storage(format!("blob delete join failed: {}", e)))?
    }
}
