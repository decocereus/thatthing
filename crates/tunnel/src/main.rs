//! Private, loopback-only ingress for the macOS app. It reads the daemon's MCP token from the vault
//! config and nothing else in the vault.
use anyhow::{Context, Result, ensure};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::any,
};
use engram_core::{VaultPaths, default_vault_dir, load_config};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{
    net::TcpListener,
    process::Command,
    signal::unix::{SignalKind, signal},
};

#[derive(Clone)]
struct Ingress {
    host: String,
    token: PathBuf,
    vault: VaultPaths,
    daemon_port: u16,
    client: reqwest::Client,
}

impl Ingress {
    fn new(host: String, token: PathBuf, vault: VaultPaths, daemon_port: u16) -> Result<Self> {
        ensure!(
            !host.is_empty()
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-'),
            "invalid public host"
        );
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .build()?;
        Ok(Self {
            host,
            token,
            vault,
            daemon_port,
            client,
        })
    }

    async fn authorized(&self, headers: &HeaderMap) -> bool {
        let mut values = headers.get_all(header::AUTHORIZATION).iter();
        let Some((scheme, token)) = values
            .next()
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split_once(' '))
        else {
            return false;
        };
        if values.next().is_some() || !scheme.eq_ignore_ascii_case("bearer") {
            return false;
        }
        let Ok(secret) = read_token(&self.token).await else {
            return false;
        };
        bool::from(secret.as_bytes().ct_eq(token.as_bytes()))
    }

    fn daemon_token(&self) -> Result<Option<String>> {
        if !self.vault.config_file.exists() {
            return Ok(None);
        }
        Ok(load_config(&self.vault)?
            .mcp_http_token
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty()))
    }
}

async fn read_token(path: &Path) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    let meta = tokio::fs::symlink_metadata(path).await?;
    ensure!(
        meta.is_file() && meta.mode() & 0o077 == 0 && meta.len() <= 256,
        "invalid token file permissions or size"
    );
    let raw = tokio::fs::read_to_string(path).await?;
    let token = raw.trim();
    ensure!(
        token
            .strip_prefix("eng_mcp_")
            .is_some_and(|s| s.len() >= 32 && s.bytes().all(|b| b.is_ascii_hexdigit())),
        "invalid MCP token"
    );
    Ok(token.to_owned())
}

fn error(status: StatusCode, code: &str, message: &str) -> Response {
    let body = serde_json::json!({ "error": code, "message": message });
    (
        status,
        [(header::CACHE_CONTROL, "private, no-store")],
        axum::Json(body),
    )
        .into_response()
}

fn unauthorized(headers: &HeaderMap) -> Response {
    let (challenge, code, message) = if headers.contains_key(header::AUTHORIZATION) {
        (
            "Bearer error=\"invalid_token\"",
            "invalid_token",
            "The bearer token is not valid. Copy the current token from Settings, Agents, Remote MCP.",
        )
    } else {
        (
            "Bearer",
            "missing_token",
            "Send an Authorization: Bearer header.",
        )
    };
    let mut response = error(StatusCode::UNAUTHORIZED, code, message);
    response.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static(challenge),
    );
    response
}

fn router(state: Ingress) -> Router {
    Router::new().route("/mcp", any(forward)).with_state(state)
}

async fn forward(State(state): State<Ingress>, req: Request) -> Result<Response, StatusCode> {
    let (parts, body) = req.into_parts();
    let headers = parts.headers;
    if headers.get(header::HOST).and_then(|h| h.to_str().ok()) != Some(&state.host)
        || headers
            .get_all(header::ORIGIN)
            .iter()
            .any(|h| h.as_bytes() != format!("https://{}", state.host).as_bytes())
    {
        return Err(StatusCode::FORBIDDEN);
    }
    if !matches!(parts.method, Method::GET | Method::POST | Method::DELETE) {
        return Err(StatusCode::METHOD_NOT_ALLOWED);
    }
    if !state.authorized(&headers).await {
        return Ok(unauthorized(&headers));
    }
    let Ok(daemon_token) = state.daemon_token() else {
        return Ok(error(
            StatusCode::BAD_GATEWAY,
            "daemon_config_unreadable",
            "The tunnel could not read the local daemon's settings.",
        ));
    };

    // Never relay an arbitrary URL, forwarding header, cookie, or the public bearer to a local process.
    let mut upstream = state.client.request(
        parts.method.clone(),
        format!("http://127.0.0.1:{}/mcp", state.daemon_port),
    );
    if let Some(token) = daemon_token {
        upstream = upstream.bearer_auth(token);
    }
    for key in [
        "accept",
        "content-type",
        "mcp-session-id",
        "mcp-protocol-version",
        "last-event-id",
        "x-engram-agent",
    ] {
        if let Some(value) = headers.get(key) {
            upstream = upstream.header(key, value);
        }
    }
    if parts.method == Method::POST {
        let bytes = tokio::time::timeout(Duration::from_secs(30), to_bytes(body, 2 * 1024 * 1024))
            .await
            .map_err(|_| StatusCode::REQUEST_TIMEOUT)?
            .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
        upstream = upstream.body(bytes);
    }
    let reply = tokio::time::timeout(Duration::from_secs(180), upstream.send())
        .await
        .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    if matches!(
        reply.status(),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
    ) {
        return Ok(error(
            StatusCode::BAD_GATEWAY,
            "daemon_rejected_tunnel",
            "Your token is valid, but the local daemon rejected the tunnel's own credentials.",
        ));
    }
    let mut response = Response::builder()
        .status(reply.status())
        .header(header::CACHE_CONTROL, "private, no-store");
    for key in [
        "content-type",
        "mcp-session-id",
        "mcp-protocol-version",
        "allow",
    ] {
        if let Some(value) = reply.headers().get(key) {
            response = response.header(key, value);
        }
    }
    response
        .body(Body::from_stream(reply.bytes_stream()))
        .map_err(|_| StatusCode::BAD_GATEWAY)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let dir = PathBuf::from(args.next().context("missing settings directory")?);
    let host = args
        .next()
        .context("missing public hostname")?
        .into_string()
        .map_err(|_| anyhow::anyhow!("invalid hostname"))?;
    let port = |value: Option<std::ffi::OsString>, default: u16| -> Result<u16> {
        Ok(match value {
            Some(value) => value.to_str().context("invalid port")?.parse()?,
            None => default,
        })
    };
    let daemon_port = port(args.next(), 47821)?;
    let listen_port = port(args.next(), 53648)?;
    let metrics_port = port(args.next(), 53649)?;
    let ingress = Ingress::new(
        host,
        dir.join("mcp.token"),
        VaultPaths::from_root(default_vault_dir()),
        daemon_port,
    )?;
    read_token(&ingress.token).await?;
    let mut terminate = signal(SignalKind::terminate())?;
    let listener = TcpListener::bind(("127.0.0.1", listen_port)).await?;
    let binary = std::env::current_exe()?.with_file_name("cloudflared");
    let mut connector = Command::new(binary)
        .env_clear()
        .args([
            "tunnel",
            "--no-autoupdate",
            "--metrics",
            &format!("127.0.0.1:{metrics_port}"),
            "run",
            "--token-file",
        ])
        .arg(dir.join("connector.token"))
        .kill_on_drop(true)
        .spawn()
        .context("could not start bundled cloudflared")?;
    let result = tokio::select! {
        result = axum::serve(listener, router(ingress)).into_future() => result.context("MCP listener stopped"),
        _ = terminate.recv() => Ok(()),
        _ = tokio::signal::ctrl_c() => Ok(()),
        status = connector.wait() => anyhow::bail!("cloudflared exited: {}", status?),
    };
    let _ = connector.kill().await;
    result
}

#[cfg(test)]
mod tests;
