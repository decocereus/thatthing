use super::*;
use axum::http::Request;
use std::{fs, os::unix::fs::PermissionsExt};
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
    (dir, router(Ingress::new(HOST.into(), file, port).unwrap()))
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
