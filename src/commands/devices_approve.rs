//! `bb devices approve`: approve another device's sign-in from here. The person types the code the other device
//! shows (12 characters), reviews who is asking, and confirms with the account password. The key handoff, the proof
//! and every request body come from `beebeeb_core::auth_flow::account_signin::Approval`.

use colored::Colorize;

use crate::account_signin::{is_device_revoked, send, sign_out_revoked};
use crate::api::ApiClient;
use crate::config::load_config;
use beebeeb_core::auth_flow::{AuthFlowError, HttpRequest};
use beebeeb_core::auth_flow::account_signin::{Approval, ApprovalStep, EndReason, RequestFacts};

fn read_line(prompt: &str) -> Result<String, String> {
    use std::io::{BufRead, Write};
    eprint!("{prompt}");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| format!("could not read input: {e}"))?;
    Ok(line.trim().to_string())
}

/// The facts of the request, the measured ones apart from what the device says about itself (I6.4).
fn facts_block(f: &RequestFacts) -> String {
    let mut out = String::new();
    out.push_str(&format!("\n  {}\n", "Someone is signing in on a new device".bold()));
    out.push_str("  The device says:\n");
    out.push_str(&format!(
        "    {} · {} · {} {}\n",
        f.device_name, f.client_label, f.device_kind, f.version
    ));
    out.push_str("  Beebeeb measured:\n");
    let m = &f.measured;
    out.push_str(&format!(
        "    {} · {}{}\n",
        m.country.as_deref().unwrap_or("place unknown"),
        m.address.as_deref().unwrap_or("address unknown"),
        m.at.as_deref().map(|a| format!(" · {a}")).unwrap_or_default()
    ));
    if m.same_network == Some(false) {
        out.push_str(&format!(
            "  {}\n",
            "Warning: this request comes from a different network than this machine."
                .custom_color(crate::colors::RED_ERR)
        ));
    }
    if let Some(words) = &f.check_words {
        out.push_str(&format!("  Check words: {}\n", words.join(" ")));
    }
    out
}

fn ended(reason: EndReason) -> String {
    match reason {
        EndReason::Denied => "The request was refused.".into(),
        EndReason::WrongCode => "That code did not match. Check it on the other device and try again.".into(),
        EndReason::Expired => "That code expired. Start a fresh sign-in on the other device.".into(),
        EndReason::ProductOff => "This account does not have the app that asked to sign in. Nothing was approved.".into(),
        EndReason::Failed => "The approval failed. Nothing was approved.".into(),
    }
}

fn failure(e: AuthFlowError) -> String {
    match e.code() {
        "request_not_found" => "No waiting sign-in has that code. It may have expired or been used.".to_string(),
        "invalid_credentials" => "The sign-in of this computer has ended. Run `bb login` and try again.".to_string(),
        "rate_limited" => "Too many wrong codes. Wait a few minutes and try again.".to_string(),
        _ => format!("The approval failed ({e})."),
    }
}

/// Send a request; a `device_revoked` answer signs this machine out. None: no answer came.
async fn call(
    http: &reqwest::Client,
    api_url: &str,
    token: &str,
    req: &HttpRequest,
) -> Result<Option<beebeeb_core::auth_flow::HttpResponse>, String> {
    let Ok(resp) = send(http, api_url, req, Some(token)).await else {
        return Ok(None);
    };
    if is_device_revoked(resp.status, &resp.body.to_string()) {
        sign_out_revoked();
        return Err("This device was removed from your account.".into());
    }
    Ok(Some(resp))
}

pub async fn run(code: Option<String>, assume_yes: bool) -> Result<(), String> {
    let api = ApiClient::from_config();
    let token = api.require_auth().map_err(|e| e.message)?.to_string();
    let master_key = crate::commands::push::load_master_key()?;
    let api_url = load_config().api_url;
    let http = ApiClient::flow_http();

    let account_id = {
        let me = api.get_me().await.map_err(|e| e.message)?;
        me.get("user_id")
            .or_else(|| me.get("id"))
            .and_then(|v| v.as_str())
            .map(str::to_owned)
            .ok_or("Beebeeb did not say which account this is.")?
    };

    let typed = match code {
        Some(c) => c,
        None => read_line("  Code shown on the other device: ")?,
    };
    // A Station shows 8 characters; it is approved in Station or on the account page, never here.
    if typed.chars().filter(|c| c.is_ascii_alphanumeric()).count() != 12 {
        return Err("A code has 12 letters and digits, like ABCD-EFGH-JKLM. A Station shows 8: approve it in Station or at account.beebeeb.io/device. Nothing was sent.".into());
    }
    let (mut approval, mut req) = Approval::from_typed(&typed)
        .map_err(|_| "A code has 12 letters and digits, like ABCD-EFGH-JKLM.".to_string())?;

    // How many errors in a row the check of a typed code survives.
    const MAX_ERRORS: u32 = 6;
    let mut errors = 0u32;
    loop {
        let Some(resp) = call(&http, &api_url, &token, &req).await? else {
            match approval.poll() {
                Ok(next) if errors < MAX_ERRORS => {
                    errors += 1;
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    req = next;
                    continue;
                }
                _ if approval.facts().is_none() => {
                    return Err("Could not reach Beebeeb. Check your connection and try again.".into());
                }
                _ => return Err("Could not reach Beebeeb. Look at the other device before you try again.".into()),
            }
        };
        let (status, wait) = (resp.status, resp.retry_after_secs);
        let step = match approval.on_response(resp) {
            Ok(step) => {
                errors = 0;
                step
            }
            Err(e) => {
                if matches!(status, 401 | 403) || errors >= MAX_ERRORS {
                    return Err(failure(e));
                }
                match approval.poll() {
                    Ok(next) => {
                        errors += 1;
                        tokio::time::sleep(std::time::Duration::from_secs(wait.unwrap_or(2).clamp(1, 60))).await;
                        req = next;
                        continue;
                    }
                    Err(_) => return Err(failure(e)),
                }
            }
        };
        match step {
            ApprovalStep::Send(next) => req = next,
            ApprovalStep::WaitForDevice { secs } => {
                tokio::time::sleep(std::time::Duration::from_secs(secs.max(1))).await;
                req = approval.poll().map_err(|e| format!("The approval failed ({e})."))?;
            }
            ApprovalStep::Review(facts) => {
                if facts.via == "none" {
                    return Err(
                        "That is a Station code. Approve it in Station or at account.beebeeb.io/device.".into(),
                    );
                }
                print!("{}", facts_block(&facts));
                if !assume_yes {
                    let answer = read_line("  Approve this sign-in? Only if you started it just now. [y/N] ")?;
                    if !matches!(answer.to_ascii_lowercase().as_str(), "y" | "yes") {
                        if let Ok(deny) = approval.deny(beebeeb_core::auth_flow::account_signin::DenyReason::Refused) {
                            let _ = call(&http, &api_url, &token, &deny).await;
                        }
                        return Err("Not approved.".into());
                    }
                }
                crate::commands::confirm::acquire_confirm_token(&api).await?;
                req = approval
                    .approve(&master_key, &account_id)
                    .map_err(|e| format!("The approval failed ({e})."))?;
            }
            ApprovalStep::Approved { .. } => {
                println!("  {} Approved. The other device is signed in.", "✓".green());
                return Ok(());
            }
            ApprovalStep::Ended(reason) => return Err(ended(reason)),
        }
    }
}
