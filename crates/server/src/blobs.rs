use anyhow::{Context, Result, bail};
use chrono::Utc;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use url::Url;

type HmacSha256 = Hmac<Sha256>;

/// Validate a vault identifier before using it in filesystem or R2 object keys.
/// Strictly `[A-Za-z0-9_-]{1,128}` so `.` and `..` path escapes are impossible.
pub fn validate_vault_id(s: &str) -> Result<()> {
    if s.is_empty() || s.len() > 128 {
        bail!("invalid vault_id length");
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        bail!("invalid vault_id characters");
    }
    Ok(())
}

/// Validate a blob key (`<blake3>.enc`) before using it in filesystem or R2 object keys.
/// Strictly `[A-Za-z0-9_.-]{1,128}`, never starting with `.` and never containing `..`.
pub fn validate_blob_key(s: &str) -> Result<()> {
    if s.is_empty() || s.len() > 128 || s.starts_with('.') || s.contains("..") {
        bail!("invalid blob_key");
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        bail!("invalid blob_key characters");
    }
    Ok(())
}

/// S3-compatible Cloudflare R2 configuration for presigned PUT/GET URLs.
#[derive(Debug, Clone)]
pub struct R2Config {
    pub endpoint: String, // e.g. https://<account_id>.r2.cloudflarestorage.com
    pub bucket: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub region: String, // "auto" for Cloudflare R2
}

impl R2Config {
    pub fn from_env() -> Option<Self> {
        let non_empty = |k: &str| {
            std::env::var(k)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let endpoint = non_empty("R2_ENDPOINT")?;
        let bucket = non_empty("R2_BUCKET")?;
        let access_key_id = non_empty("R2_ACCESS_KEY_ID")?;
        let secret_access_key = non_empty("R2_SECRET_ACCESS_KEY")?;
        let region = non_empty("R2_REGION").unwrap_or_else(|| "auto".into());
        Some(Self {
            endpoint: endpoint.trim_end_matches('/').to_string(),
            bucket,
            access_key_id,
            secret_access_key,
            region,
        })
    }

    /// Generate an AWS Signature Version 4 presigned URL (PUT or GET) for Cloudflare R2.
    pub fn presign_url(&self, method: &str, object_key: &str, expires_secs: u64) -> Result<String> {
        self.presign_url_at(method, object_key, expires_secs, Utc::now())
    }

    pub(crate) fn presign_url_at(
        &self,
        method: &str,
        object_key: &str,
        expires_secs: u64,
        now: chrono::DateTime<Utc>,
    ) -> Result<String> {
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();

        let parsed = Url::parse(&self.endpoint).context("invalid R2_ENDPOINT URL")?;
        if !matches!(parsed.scheme(), "http" | "https") {
            bail!("R2_ENDPOINT must use http or https");
        }
        let host = parsed
            .host_str()
            .context("R2_ENDPOINT missing host")?
            .to_string();
        // `parsed.port()` omits default ports (443/80), matching SigV4 host header rules.
        let host_header = match parsed.port() {
            Some(p) => format!("{host}:{p}"),
            None => host,
        };

        let canonical_uri = format!(
            "/{}/{}",
            uri_encode_segment(&self.bucket),
            object_key
                .split('/')
                .map(uri_encode_segment)
                .collect::<Vec<_>>()
                .join("/")
        );

        let credential_scope = format!("{}/{}/s3/aws4_request", date_stamp, self.region);
        let credential = format!("{}/{}", self.access_key_id, credential_scope);

        let mut query_params = vec![
            ("X-Amz-Algorithm", "AWS4-HMAC-SHA256".to_string()),
            ("X-Amz-Credential", credential),
            ("X-Amz-Date", amz_date.clone()),
            ("X-Amz-Expires", expires_secs.to_string()),
            ("X-Amz-SignedHeaders", "host".to_string()),
        ];
        query_params.sort_by(|a, b| a.0.cmp(b.0));

        let canonical_querystring = query_params
            .iter()
            .map(|(k, v)| format!("{}={}", uri_encode_segment(k), uri_encode_segment(v)))
            .collect::<Vec<_>>()
            .join("&");

        let canonical_headers = format!("host:{host_header}\n");
        let signed_headers = "host";
        let payload_hash = "UNSIGNED-PAYLOAD";

        let canonical_request = format!(
            "{method}\n{canonical_uri}\n{canonical_querystring}\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
        );
        let canonical_hash = hex::encode(Sha256::digest(canonical_request.as_bytes()));

        let string_to_sign =
            format!("AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{canonical_hash}");

        let k_date = hmac_sha256(
            format!("AWS4{}", self.secret_access_key).as_bytes(),
            date_stamp.as_bytes(),
        );
        let k_region = hmac_sha256(&k_date, self.region.as_bytes());
        let k_service = hmac_sha256(&k_region, b"s3");
        let k_signing = hmac_sha256(&k_service, b"aws4_request");
        let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));

        Ok(format!(
            "{}{}?{}&X-Amz-Signature={}",
            self.endpoint, canonical_uri, canonical_querystring, signature
        ))
    }
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC can take key of any size");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn uri_encode_segment(input: &str) -> String {
    let mut out = String::new();
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

#[derive(Debug, Clone)]
pub enum BlobBackend {
    Local { root: PathBuf },
    R2(R2Config),
}

impl BlobBackend {
    pub fn local(root: impl AsRef<Path>) -> Result<Self> {
        fs::create_dir_all(root.as_ref())?;
        Ok(Self::Local {
            root: root.as_ref().to_path_buf(),
        })
    }

    pub fn local_blob_path(&self, vault_id: &str, blob_key: &str) -> Result<PathBuf> {
        let Self::Local { root } = self else {
            bail!("not using local blob backend");
        };
        validate_vault_id(vault_id)?;
        validate_blob_key(blob_key)?;
        let dir = root.join(vault_id);
        fs::create_dir_all(&dir)?;
        Ok(dir.join(blob_key))
    }

    /// Atomically write a local blob using a sibling temp file + rename.
    pub fn write_local_blob(&self, vault_id: &str, blob_key: &str, bytes: &[u8]) -> Result<()> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dest = self.local_blob_path(vault_id, blob_key)?;
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = dest.with_file_name(format!(".{blob_key}.tmp-{}-{n}", std::process::id()));
        if let Err(e) = fs::write(&tmp, bytes).and_then(|()| fs::rename(&tmp, &dest)) {
            let _ = fs::remove_file(&tmp);
            return Err(e.into());
        }
        Ok(())
    }

    pub fn read_local_blob(&self, vault_id: &str, blob_key: &str) -> Result<Vec<u8>> {
        let Self::Local { root } = self else {
            bail!("not using local blob backend");
        };
        validate_vault_id(vault_id)?;
        validate_blob_key(blob_key)?;
        let path = root.join(vault_id).join(blob_key);
        Ok(fs::read(path)?)
    }
}
