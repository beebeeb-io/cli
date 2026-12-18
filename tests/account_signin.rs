//! `bb login` picks the shared sign-in only when the server's discovery has an `authorization_endpoint`, and
//! `device_revoked` is the only answer that signs this machine out (account-signin I6.5, I7).
//!
//! Drives the real `bb` binary against an in-process mock API under a scratch `HOME`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use axum::{Json, Router};
use serde_json::{Value, json};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn scratch_home() -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("account-signin-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_logged_in_config(home: &Path, api_url: &str) -> PathBuf {
    let dir = home.join(".config/beebeeb");
    std::fs::create_dir_all(&dir).unwrap();
    let config = json!({
        "api_url": api_url,
        "session_token": "stored-session-token",
        "email": "as22@beebeeb.io",
        "master_key": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    });
    let path = dir.join("config.json");
    std::fs::write(&path, serde_json::to_string_pretty(&config).unwrap()).unwrap();
    path
}

fn bb(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bb"))
        .args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("BB_CONFIG_DIR", home.join(".config").join("beebeeb"))
        .env("BB_NO_UPDATE", "1")
        .env("BB_STORE_SECRETS_IN_FILE", "1")
        .env("BB_LOGIN_HEADLESS", "1")
        .env("NO_COLOR", "1")
        .env_remove("INVOCATION_ID")
        .env_remove("XPC_SERVICE_NAME")
        .env_remove("BEEBEEB_SYNC_SERVICE")
        .env("BB_REFUSE_NON_LOOPBACK_API", "1")
        .output()
        .expect("run bb")
}

/// A mock API: `discovery` is what `/.well-known/oauth-authorization-server` answers, `other` the status and body of
/// every other route. Every path asked is recorded.
fn spawn_mock(discovery: Value, other: (StatusCode, Value)) -> (String, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen2 = seen.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async move {
            let app = Router::new().fallback(move |uri: axum::http::Uri| {
                let seen = seen2.clone();
                let discovery = discovery.clone();
                let other = other.clone();
                async move {
                    seen.lock().unwrap().push(uri.path().to_string());
                    if uri.path() == "/.well-known/oauth-authorization-server" {
                        (StatusCode::OK, Json(discovery))
                    } else {
                        (other.0, Json(other.1))
                    }
                }
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(listener.local_addr().unwrap()).unwrap();
            let _ = axum::serve(listener, app).await;
        });
    });
    (format!("http://{}", rx.recv().unwrap()), seen)
}

fn login_home(api: &str) -> PathBuf {
    let home = scratch_home();
    let dir = home.join(".config/beebeeb");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.json"), json!({ "api_url": api }).to_string()).unwrap();
    home
}

#[test]
fn login_uses_the_shared_flow_when_discovery_has_an_authorization_endpoint() {
    let (api, seen) = spawn_mock(
        json!({ "issuer": "x", "authorization_endpoint": "https://account.example/authorize" }),
        (StatusCode::BAD_REQUEST, json!({ "error": "invalid_request" })),
    );
    let home = login_home(&api);
    let out = bb(&home, &["login", "--headless"]);
    assert_eq!(out.status.code(), Some(1));
    let seen = seen.lock().unwrap().clone();
    assert!(seen.contains(&"/oauth/device_authorization".to_string()), "{seen:?}");
    assert!(
        !seen.iter().any(|p| p.contains("/auth/cli")),
        "old flow was used: {seen:?}"
    );
}

#[test]
fn login_falls_back_to_the_old_flow_only_without_an_authorization_endpoint() {
    let (api, seen) = spawn_mock(
        json!({ "issuer": "x", "device_authorization_endpoint": "https://x/oauth/device_authorization" }),
        (StatusCode::NOT_FOUND, json!({ "error": "not_found" })),
    );
    let home = login_home(&api);
    let out = bb(&home, &["login", "--headless"]);
    assert_eq!(out.status.code(), Some(1));
    let seen = seen.lock().unwrap().clone();
    assert!(
        seen.iter().any(|p| p.contains("/auth/cli")),
        "old flow not tried: {seen:?}"
    );
    assert!(!seen.contains(&"/oauth/device_authorization".to_string()), "{seen:?}");
}

#[test]
fn device_revoked_signs_this_machine_out() {
    let (api, _) = spawn_mock(
        json!({}),
        (StatusCode::UNAUTHORIZED, json!({ "error": "device_revoked" })),
    );
    let home = scratch_home();
    let cfg = write_logged_in_config(&home, &api);
    let out = bb(&home, &["quota"]);
    assert_eq!(out.status.code(), Some(1));
    let _ = &cfg;
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("removed from your account"), "no sign-out: {stderr}");
}

#[test]
fn any_other_401_keeps_the_sign_in() {
    let (api, _) = spawn_mock(
        json!({}),
        (StatusCode::UNAUTHORIZED, json!({ "error": "unauthorized" })),
    );
    let home = scratch_home();
    let cfg = write_logged_in_config(&home, &api);
    let out = bb(&home, &["quota"]);
    assert_eq!(out.status.code(), Some(1));
    let _ = &cfg;
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("removed from your account"),
        "a plain 401 signed out: {stderr}"
    );
}
