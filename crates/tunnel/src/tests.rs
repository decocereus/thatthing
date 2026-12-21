use super::*;
use axum::http::Request;
use std::{fs, os::unix::fs::PermissionsExt};
use thatthing_core::{create_remote_client, init_vault, revoke_remote_client, save_config};
use tower::ServiceExt;

const HOST: &str = "mcp.example.org";
const TOKEN: &str = "eng_mcp_0123456789abcdef0123456789abcdef";

fn request(method: Method, path: &str, token: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header("host", HOST)
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap()
}

fn app(port: u16) -> (tempfile::TempDir, Router) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("mcp.token");
    fs::write(&file, TOKEN).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    let vault = VaultPaths::from_root(dir.path().join("vault"));
    let ingress = Ingress::new(HOST.into(), file, vault, port).unwrap();
    (dir, router(ingress))
}

#[tokio::test]
async fn every_method_is_authenticated_and_only_mcp_is_routed() {
    let (_dir, app) = app(1);
    for method in [Method::GET, Method::POST, Method::DELETE] {
        for variant in ["missing", "invalid", "duplicate", "origin", "host"] {
            let mut req = request(method.clone(), "/mcp", TOKEN);
            let h = req.headers_mut();
            match variant {
                "missing" => {
                    h.remove(header::AUTHORIZATION);
                }
                "invalid" => {
                    h.insert(header::AUTHORIZATION, "Bearer wrong".parse().unwrap());
                }
                "duplicate" => {
                    h.append(header::AUTHORIZATION, "Bearer wrong".parse().unwrap());
                }
                "host" => {
                    h.insert(header::HOST, "localhost".parse().unwrap());
                }
                _ => {
                    h.insert(header::ORIGIN, "https://wrong.example".parse().unwrap());
                }
            }
            let response = app.clone().oneshot(req).await.unwrap();
            assert_eq!(
                response.status(),
                if matches!(variant, "host" | "origin") {
                    403
                } else {
                    401
                }
            );
        }
    }
    for (method, path, status) in [
        (Method::GET, "/api/status", 404),
        (Method::POST, "/mcp/other", 404),
        (Method::PUT, "/mcp", 405),
    ] {
        assert_eq!(
            app.clone()
                .oneshot(request(method, path, TOKEN))
                .await
                .unwrap()
                .status(),
            status
        );
    }
}

#[tokio::test]
async fn sessions_stream_and_rotation_revokes_old_credentials() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (dir, app) = app(listener.local_addr().unwrap().port());
    let upstream = Router::new().route(
        "/mcp",
        any(|req: Request<Body>| async move {
            assert!(!req.headers().contains_key("authorization"));
            assert!(!req.headers().contains_key("cookie"));
            assert!(req.uri().query().is_none());
            assert_eq!(req.headers()["mcp-session-id"], "session");
            Response::builder()
                .header("mcp-session-id", "returned")
                .header("content-type", "text/event-stream")
                .header("set-cookie", "no")
                .body(Body::from(": ok\n\n"))
                .unwrap()
        }),
    );
    let task = tokio::spawn(axum::serve(listener, upstream).into_future());
    let call = |token: &str| {
        let mut req = request(Method::GET, "/mcp?agent=admin", token);
        req.headers_mut()
            .insert("mcp-session-id", "session".parse().unwrap());
        req.headers_mut()
            .insert("cookie", "ignored".parse().unwrap());
        app.clone().oneshot(req)
    };
    let reply = call(TOKEN).await.unwrap();
    assert_eq!(reply.headers()["mcp-session-id"], "returned");
    assert_eq!(reply.headers()["content-type"], "text/event-stream");
    assert!(reply.headers().get("set-cookie").is_none());
    assert_eq!(to_bytes(reply.into_body(), 64).await.unwrap(), ": ok\n\n");
    let file = dir.path().join("mcp.token");
    let rotated = format!("{TOKEN}abba");
    fs::write(&file, &rotated).unwrap();
    assert_eq!(call(TOKEN).await.unwrap().status(), 401);
    assert_eq!(call(&rotated).await.unwrap().status(), 200);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(call(&rotated).await.unwrap().status(), 401);
    fs::remove_file(file).unwrap();
    assert_eq!(call(&rotated).await.unwrap().status(), 401);
    task.abort();
}

async fn json(response: Response) -> serde_json::Value {
    serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap()
}

#[tokio::test]
async fn rejected_clients_get_a_bearer_challenge_and_a_json_error() {
    let (_dir, app) = app(1);
    let mut missing = request(Method::POST, "/mcp", TOKEN);
    missing.headers_mut().remove(header::AUTHORIZATION);
    let wrong = request(Method::POST, "/mcp", "wrong");
    for (req, challenge, code) in [
        (missing, "Bearer", "missing_token"),
        (wrong, "Bearer error=\"invalid_token\"", "invalid_token"),
    ] {
        let response = app.clone().oneshot(req).await.unwrap();
        assert_eq!(response.status(), 401);
        assert_eq!(response.headers()[header::WWW_AUTHENTICATE], challenge);
        assert_eq!(json(response).await["error"], code);
    }
}

#[tokio::test]
async fn a_daemon_with_its_own_token_accepts_requests_from_the_tunnel() {
    const DAEMON_TOKEN: &str = "eng_mcp_fedcba9876543210fedcba9876543210";
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (dir, app) = app(listener.local_addr().unwrap().port());
    let upstream = Router::new().route(
        "/mcp",
        any(|headers: HeaderMap| async move {
            let expected = format!("Bearer {DAEMON_TOKEN}");
            match headers.get(header::AUTHORIZATION) {
                Some(value) if value.as_bytes() == expected.as_bytes() => StatusCode::OK,
                _ => StatusCode::UNAUTHORIZED,
            }
        }),
    );
    let task = tokio::spawn(axum::serve(listener, upstream).into_future());
    let call = |token: &str| app.clone().oneshot(request(Method::POST, "/mcp", token));

    let rejected = call(TOKEN).await.unwrap();
    assert_eq!(rejected.status(), 502);
    assert!(!rejected.headers().contains_key(header::WWW_AUTHENTICATE));
    assert_eq!(json(rejected).await["error"], "daemon_rejected_tunnel");

    let vault = VaultPaths::from_root(dir.path().join("vault"));
    let mut cfg = init_vault(&vault.root).unwrap();
    cfg.mcp_http_token = Some(DAEMON_TOKEN.into());
    save_config(&vault, &cfg).unwrap();
    assert_eq!(call(TOKEN).await.unwrap().status(), 200);
    assert_eq!(call(DAEMON_TOKEN).await.unwrap().status(), 401);

    fs::write(&vault.config_file, "not = [toml").unwrap();
    let unreadable = call(TOKEN).await.unwrap();
    assert_eq!(unreadable.status(), 502);
    assert_eq!(json(unreadable).await["error"], "daemon_config_unreadable");
    task.abort();
}

#[tokio::test]
async fn named_tokens_reach_the_daemon_and_stop_working_when_revoked() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (dir, app) = app(listener.local_addr().unwrap().port());
    let upstream = Router::new().route(
        "/mcp",
        any(|headers: HeaderMap| async move {
            let text = |name: &str| {
                headers
                    .get(name)
                    .map(|v| v.to_str().unwrap().to_owned())
                    .unwrap_or_default()
            };
            format!("{}|{}", text(REMOTE_CLIENT_HEADER), text("authorization"))
        }),
    );
    let task = tokio::spawn(axum::serve(listener, upstream).into_future());
    let call = async |token: &str| {
        let mut req = request(Method::POST, "/mcp", token);
        // A client can't choose its own name.
        req.headers_mut()
            .insert(REMOTE_CLIENT_HEADER, "admin".parse().unwrap());
        let response = app.clone().oneshot(req).await.unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    };

    let vault = VaultPaths::from_root(dir.path().join("vault"));
    let zuko = create_remote_client(&vault, "zuko").unwrap();
    assert_eq!(
        call(&zuko).await,
        (StatusCode::OK, format!("zuko|Bearer {zuko}"))
    );
    assert_eq!(call(TOKEN).await, (StatusCode::OK, "default|".into()));
    revoke_remote_client(&vault, "zuko").unwrap();
    assert_eq!(call(&zuko).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(call(TOKEN).await.0, StatusCode::OK);
    task.abort();
}

#[tokio::test]
async fn api_v1_routes_require_auth_and_forward_query_and_cursor() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (_dir, app) = app(listener.local_addr().unwrap().port());
    let upstream = Router::new().route(
        "/api/v1/captures",
        any(|req: Request<Body>| async move {
            let q = req.uri().query().unwrap_or("");
            Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "application/json")
                .header("x-next-cursor", "cur-42")
                .body(Body::from(format!("{{\"q\":\"{q}\"}}")))
                .unwrap()
        }),
    );
    let task = tokio::spawn(axum::serve(listener, upstream).into_future());

    // Unauthenticated API request is rejected.
    let mut unauth = request(Method::GET, "/api/v1/captures?limit=10", TOKEN);
    unauth.headers_mut().remove(header::AUTHORIZATION);
    assert_eq!(
        app.clone().oneshot(unauth).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );

    // Traversal or unknown API subpaths stay 404.
    for bad in [
        "/api/v1/../mcp",
        "/api/v1/unknown",
        "/api/v1/harnesses/status",
    ] {
        assert_eq!(
            app.clone()
                .oneshot(request(Method::GET, bad, TOKEN))
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND,
            "path {bad} should be 404"
        );
    }

    // Authenticated allowlisted API request forwards query string and x-next-cursor.
    let reply = app
        .clone()
        .oneshot(request(Method::GET, "/api/v1/captures?limit=10", TOKEN))
        .await
        .unwrap();
    assert_eq!(reply.status(), StatusCode::OK);
    assert_eq!(reply.headers()["x-next-cursor"], "cur-42");
    assert_eq!(json(reply).await["q"], "limit=10");
    task.abort();
}
