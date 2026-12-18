//! The shared account sign-in (epic account-signin): the HTTP side of `beebeeb_core::auth_flow::account_signin`.
//!
//! Core owns every protocol and key step and never touches the network; this file sends the requests it hands out
//! and gives the answers back. Nothing here logs a code, token, key or address (I6.6).
//!
//! The server announces the flow in its discovery document (`authorization_endpoint`). A server without it gets the
//! old WebSocket hand-off, unchanged.

use beebeeb_core::auth_flow::account_signin::{FORM_CONTENT_TYPE, form_body, is_form_request};
use beebeeb_core::auth_flow::{HttpRequest, HttpResponse, Method, RequestAuth};

/// The client id of this program in the server's registry (I5).
pub const CLIENT_ID: &str = "cli";

/// Does this server speak the shared flow? Only a discovery document with an `authorization_endpoint` says yes; a
/// missing document, an error or a document without it is "no", and `bb login` uses the old flow.
pub async fn server_has_shared_flow(api_url: &str) -> bool {
    let client = crate::api::ApiClient::flow_http();
    let url = format!(
        "{}/.well-known/oauth-authorization-server",
        api_url.trim_end_matches('/')
    );
    let Ok(resp) = client.get(url).send().await else {
        return false;
    };
    if !resp.status().is_success() {
        return false;
    }
    let Ok(body) = resp.json::<serde_json::Value>().await else {
        return false;
    };
    has_authorization_endpoint(&body)
}

pub(crate) fn has_authorization_endpoint(discovery: &serde_json::Value) -> bool {
    discovery
        .get("authorization_endpoint")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.trim().is_empty())
}

/// Send one request core handed out. `token` is the signed-in session for `RequestAuth::Session`.
pub async fn send(
    client: &reqwest::Client,
    api_url: &str,
    req: &HttpRequest,
    token: Option<&str>,
) -> Result<HttpResponse, String> {
    let url = format!("{}{}", api_url.trim_end_matches('/'), req.path);
    let mut builder = match req.method {
        Method::Get => client.get(&url),
        Method::Post => client.post(&url),
        Method::Delete => client.delete(&url),
        Method::Put => client.put(&url),
        Method::Patch => client.patch(&url),
    };
    if req.auth == RequestAuth::Session {
        builder = builder.bearer_auth(token.ok_or("Not signed in. Run `bb login` first.")?);
    }
    if let Some(confirm) = req.confirm_token_header() {
        builder = builder.header("X-Confirm-Token", confirm);
    }
    if is_form_request(req) {
        if let Some(body) = form_body(req) {
            builder = builder
                .header(reqwest::header::CONTENT_TYPE, FORM_CONTENT_TYPE)
                .body(body.as_str().to_owned());
        }
    } else if let Some(body) = &req.body {
        builder = builder.json(body);
    }
    let resp = builder
        .send()
        .await
        .map_err(|_| "Could not reach Beebeeb. Check your connection and try again.".to_string())?;
    let status = resp.status().as_u16();
    let retry_after = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok());
    let text = resp.text().await.unwrap_or_default();
    Ok(HttpResponse::from_text(status, &text, retry_after))
}

/// `401 {"error":"device_revoked"}`: the one answer that signs this machine out (I7).
pub fn is_device_revoked(status: u16, body: &str) -> bool {
    status == 401
        && serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .is_some_and(|v| v.get("error").and_then(|e| e.as_str()) == Some("device_revoked"))
}

/// Wipe the stored sign-in because the owner removed this device. Called only for `device_revoked`.
pub fn sign_out_revoked() {
    if crate::config::clear_config().is_ok() {
        eprintln!("  This device was removed from your account. Run `bb login` to sign in again.");
    }
}

/// What this machine calls itself.
pub fn device_name() -> String {
    hostname::get()
        .ok()
        .and_then(|h| h.into_string().ok())
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "bb".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn discovery_without_authorization_endpoint_means_the_old_flow() {
        assert!(!has_authorization_endpoint(
            &json!({ "issuer": "x", "device_authorization_endpoint": "y" })
        ));
        assert!(!has_authorization_endpoint(&json!({ "authorization_endpoint": "" })));
        assert!(!has_authorization_endpoint(&json!(null)));
        assert!(has_authorization_endpoint(
            &json!({ "authorization_endpoint": "https://a/authorize" })
        ));
    }

    #[test]
    fn only_device_revoked_counts() {
        assert!(is_device_revoked(401, r#"{"error":"device_revoked"}"#));
        assert!(!is_device_revoked(401, r#"{"error":"unauthorized"}"#));
        assert!(!is_device_revoked(401, ""));
        assert!(!is_device_revoked(403, r#"{"error":"device_revoked"}"#));
        assert!(!is_device_revoked(500, r#"{"error":"device_revoked"}"#));
    }
}
