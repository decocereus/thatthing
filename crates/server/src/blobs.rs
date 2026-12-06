use anyhow::{Context, Result};
use chrono::Utc;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use url::Url;

type HmacSha256 = Hmac<Sha256>;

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
        let endpoint = std::env::var("R2_ENDPOINT").ok()?;
        let bucket = std::env::var("R2_BUCKET").ok()?;
        let access_key_id = std::env::var("R2_ACCESS_KEY_ID").ok()?;
        let secret_access_key = std::env::var("R2_SECRET_ACCESS_KEY").ok()?;
        let region = std::env::var("R2_REGION").unwrap_or_else(|_| "auto".into());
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
        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();

        let parsed = Url::parse(&self.endpoint).context("invalid R2_ENDPOINT URL")?;
        let host = parsed
            .host_str()
            .context("R2_ENDPOINT missing host")?
            .to_string();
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
            anyhow::bail!("not using local blob backend");
        };
        let safe_vault = sanitize_segment(vault_id);
        let safe_key = sanitize_segment(blob_key);
        let dir = root.join(safe_vault);
        fs::create_dir_all(&dir)?;
        Ok(dir.join(safe_key))
    }
}

fn sanitize_segment(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}
