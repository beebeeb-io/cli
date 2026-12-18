//! `bb login` on the OLD WebSocket flow against a REAL server that has no account-signin routes (server main), end to
//! end: the test plays the signed-in browser (signup, step-up, cli-session, cli-authorize) and `bb` must finish.
//!
//! Ignored by default: it needs a running `beebeeb-api` on loopback, started by the caller. Scratch HOME, loopback only.
//!   BB_REAL_SERVER_URL=http://127.0.0.1:3001 cargo test --test legacy_login_real_server -- --ignored --nocapture
//! It refuses to run without its environment (never a vacuous pass).

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use base64::{Engine, engine::general_purpose::STANDARD as B64};
use serde_json::{Value, json};

const PASSWORD: &str = "legacy-login-22b-Passw0rd!";

fn scratch() -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("legacy-login-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".config/beebeeb")).unwrap();
    dir
}

#[test]
#[ignore = "needs a running server main on loopback (BB_REAL_SERVER_URL)"]
fn legacy_login_completes_against_a_server_without_account_signin() {
    let api =
        std::env::var("BB_REAL_SERVER_URL").expect("BB_REAL_SERVER_URL must be set; this test never passes vacuously");
    assert!(
        api.starts_with("http://127.0.0.1") || api.starts_with("http://localhost"),
        "loopback only"
    );
    let home = scratch();
    std::fs::write(
        home.join(".config/beebeeb/config.json"),
        json!({ "api_url": api }).to_string(),
    )
    .unwrap();

    // BB_REAL_BLOCKING_OPENER=1: a desktop whose "open this URL" helper never returns (a browser that stays in
    // the foreground), so `bb login` is NOT headless and meets it.
    let blocking = std::env::var("BB_REAL_BLOCKING_OPENER").is_ok();
    let bin_dir = home.join("fakebin");
    if blocking {
        std::fs::create_dir_all(&bin_dir).unwrap();
        for name in ["xdg-open", "gio", "gnome-open", "kde-open", "wslview"] {
            let p = bin_dir.join(name);
            std::fs::write(&p, "#!/bin/sh\nsleep 300\n").unwrap();
            let mut perm = std::fs::metadata(&p).unwrap().permissions();
            std::os::unix::fs::PermissionsExt::set_mode(&mut perm, 0o755);
            std::fs::set_permissions(&p, perm).unwrap();
        }
    }
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bb"));
    cmd.arg("login");
    if blocking {
        let path = format!("{}:{}", bin_dir.display(), std::env::var("PATH").unwrap_or_default());
        cmd.env("PATH", path).env("DISPLAY", ":99");
    } else {
        cmd.arg("--headless").env("BB_LOGIN_HEADLESS", "1");
    }
    let mut child = cmd
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("BB_CONFIG_DIR", home.join(".config/beebeeb"))
        .env("BB_NO_UPDATE", "1")
        .env("BB_STORE_SECRETS_IN_FILE", "1")
        .env("NO_COLOR", "1")
        .env("BB_REFUSE_NON_LOOPBACK_API", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn bb");
    let stdout = child.stdout.take().unwrap();
    let mut lines = BufReader::new(stdout);
    let mut code = None;
    let mut seen = String::new();
    let mut line = String::new();
    while code.is_none() && lines.read_line(&mut line).unwrap() > 0 {
        seen.push_str(&line);
        if let Some(rest) = line.split("Authorization code:").nth(1) {
            code = Some(rest.trim().to_string());
        }
        line.clear();
    }
    let code = code.unwrap_or_else(|| panic!("bb printed no code: {seen}"));

    // A person takes a while to approve: BB_REAL_APPROVE_DELAY_SECS waits before the browser's side starts.
    if let Some(s) = std::env::var("BB_REAL_APPROVE_DELAY_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        std::thread::sleep(std::time::Duration::from_secs(s));
    }
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let http = reqwest::Client::new();
        let email = format!("legacy22b-{}@beebeeb.io", std::process::id());
        let signup: Value = http
            .post(format!("{api}/api/v1/auth/signup"))
            .header("X-Beebeeb-Client", "web")
            .json(&json!({ "email": email, "password": PASSWORD }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let browser = signup["session_token"]
            .as_str()
            .expect("signup gave no session")
            .to_string();

        let pubkey: Value = http
            .get(format!("{api}/api/v1/auth/cli-pubkey"))
            .query(&[("code", code.as_str())])
            .bearer_auth(&browser)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let cli_pub = B64.decode(pubkey["ecdh_public_key_b64"].as_str().unwrap()).unwrap();

        let confirm: Value = http
            .post(format!("{api}/api/v1/auth/confirm"))
            .bearer_auth(&browser)
            .json(&json!({ "password": PASSWORD, "purpose": "cli_device_approval", "cli_code": code }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let token = confirm["confirmation_token"]
            .as_str()
            .expect("no step-up token")
            .to_string();

        let minted: Value = http
            .post(format!("{api}/api/v1/auth/cli-session"))
            .bearer_auth(&browser)
            .header("X-Confirm-Token", &token)
            .json(&json!({ "user_code": code }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let cli_session = minted["session_token"].as_str().expect("no cli session").to_string();

        let plain = json!({
            "session_token": cli_session,
            "master_key_b64": B64.encode([7u8; 32]),
            "email": email,
        })
        .to_string();
        let sealed = beebeeb_core::cli_auth::encrypt_for_requester(&cli_pub, plain.as_bytes()).unwrap();
        let resp = http
            .post(format!("{api}/api/v1/auth/cli-authorize"))
            .bearer_auth(&browser)
            .json(&json!({
                "user_code": code,
                "nonce_b64": B64.encode(sealed.nonce),
                "encrypted_payload_b64": B64.encode(&sealed.ciphertext),
                "browser_ecdh_public_b64": B64.encode(&sealed.approver_public),
            }))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success(), "cli-authorize: {}", resp.status());
    });

    // bb must now finish by itself.
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if start.elapsed().as_secs() > 60 {
            let _ = child.kill();
            panic!("bb login never finished after the approval");
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    };
    let mut rest = String::new();
    for l in lines.lines().map_while(Result::ok) {
        rest.push_str(&l);
        rest.push('\n');
    }
    assert!(
        status.success() && rest.contains("Logged in as"),
        "login did not finish: {rest}"
    );
}
