//! Google sign-in the way an Android phone does it.
//!
//! The user signs in on Google's own `EmbeddedSetup` page, which leaves a short-lived
//! `oauth_token` cookie. That is traded once for a long-lived master token, and the master token
//! for access tokens that last about an hour.
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fmt, time::Duration};

pub const SIGN_IN_URL: &str = "https://accounts.google.com/EmbeddedSetup";
pub const SIGN_IN_COOKIE: &str = "oauth_token";
pub const AUTH_URL: &str = "https://android.clients.google.com/auth";
const KEEP_APP: &str = "com.google.android.keep";
const CLIENT_SIG: &str = "38918a453d07199354f8b19af05ec6562ced5788";
/// Answers that mean the master token itself is no good. Any other error may pass.
const FINAL: [&str; 8] = ["BadAuthentication", "NeedsBrowser", "AccountDeleted", "AccountDisabled", "NotVerified", "TermsNotAgreed", "DeviceManagementRequiredOrSyncDisabled", "InvalidSecondFactor"];
const SCOPES: &str = "oauth2:https://www.googleapis.com/auth/memento https://www.googleapis.com/auth/reminders";

/// Everything needed to act as the user. The master token opens much more than Keep, so this is
/// only ever stored in the system keyring.
#[derive(Clone, Serialize, Deserialize)]
pub struct Credentials {
    pub email: String,
    /// The Android ID this sign-in belongs to: 16 hex digits, made up once per sign-in.
    pub device_id: String,
    pub master_token: String,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credentials([redacted])")
    }
}

pub(crate) fn http() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(60))
        .build()?)
}

/// Trade the sign-in page's cookie for a master token.
pub async fn exchange(auth_url: &str, email: &str, cookie: &str) -> Result<Credentials> {
    let device_id = format!("{:016x}", rand::random::<u64>());
    let reply = post(&http()?, auth_url, email, &device_id, &[
        ("add_account", "1"),
        ("ACCESS_TOKEN", "1"),
        ("Token", cookie),
        ("service", "ac2dm"),
        ("callerSig", CLIENT_SIG),
        ("droidguard_results", "dummy123"),
    ]).await?;
    let master_token = reply.get("Token").filter(|t| !t.is_empty()).ok_or_else(|| Error::Login("no token in the answer".into()))?.clone();
    // Google answers with the account's exact address, which may differ from what was typed.
    let email = reply.get("Email").filter(|e| e.contains('@')).cloned().unwrap_or_else(|| email.to_owned());
    Ok(Credentials { email, device_id, master_token })
}

/// Get a short-lived access token for Keep. Only `Error::Login` means that signing in again is
/// needed; other errors are worth another try later.
pub async fn access_token(http: &reqwest::Client, auth_url: &str, c: &Credentials) -> Result<String> {
    let mut reply = post(http, auth_url, &c.email, &c.device_id, &[
        ("EncryptedPasswd", &c.master_token),
        ("service", SCOPES),
        ("app", KEEP_APP),
    ]).await.map_err(|e| match e {
        Error::Login(code) if !FINAL.contains(&code.as_str()) => Error::Api { code: 503, message: format!("sign-in service: {code}") },
        e => e,
    })?;
    reply.remove("Auth").filter(|t| !t.is_empty()).ok_or(Error::Protocol("no access token in the answer"))
}

async fn post(http: &reqwest::Client, url: &str, email: &str, device_id: &str, extra: &[(&str, &str)]) -> Result<HashMap<String, String>> {
    let mut form = vec![
        ("accountType", "HOSTED_OR_GOOGLE"),
        ("Email", email),
        ("has_permission", "1"),
        ("source", "android"),
        ("androidId", device_id),
        ("client_sig", CLIENT_SIG),
        ("device_country", "us"),
        ("operatorCountry", "us"),
        ("lang", "en"),
        ("sdk_version", "17"),
        ("google_play_services_version", "240913000"),
    ];
    form.extend_from_slice(extra);
    let response = http.post(url).header("User-Agent", "GoogleAuth/1.4").header("Accept-Encoding", "identity").form(&form).send().await?;
    let status = response.status();
    let body = response.text().await?;
    let reply: HashMap<String, String> = body.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_owned(), v.to_owned())).collect();
    if let Some(code) = reply.get("Error") {
        // Only a plain code is repeated; anything else might carry account details.
        let plain = code.len() <= 40 && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        return Err(Error::Login(if plain { code.clone() } else { "unknown error".into() }));
    }
    if !status.is_success() {
        return Err(Error::Api { code: status.as_u16(), message: "sign-in service error".into() });
    }
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::{body_string_contains, method}};

    #[tokio::test]
    async fn exchanges_a_cookie_and_hides_the_result() {
        let server = MockServer::start().await;
        Mock::given(method("POST")).and(body_string_contains("Token=cookie%2F1")).and(body_string_contains("callerSig="))
            .respond_with(ResponseTemplate::new(200).set_body_string("Token=aas_et/secret==\nEmail=Real@example.com\n")).mount(&server).await;
        let c = exchange(&server.uri(), "typed@example.com", "cookie/1").await.unwrap();
        assert_eq!((c.master_token.as_str(), c.email.as_str(), c.device_id.len()), ("aas_et/secret==", "Real@example.com", 16));
        assert!(!format!("{c:?}").contains("secret"));
    }

    #[tokio::test]
    async fn reports_googles_error_code() {
        let server = MockServer::start().await;
        Mock::given(method("POST")).respond_with(ResponseTemplate::new(403).set_body_string("Error=BadAuthentication\n")).mount(&server).await;
        let e = exchange(&server.uri(), "a@example.com", "x").await.unwrap_err();
        assert!(matches!(e, Error::Login(code) if code == "BadAuthentication"));
    }

    #[tokio::test]
    async fn only_a_refused_token_ends_the_sign_in() {
        let c = Credentials { email: "a@example.com".into(), device_id: "d".into(), master_token: "m".into() };
        for (status, body, ends) in [(403, "Error=BadAuthentication\n", true), (403, "Error=ServiceUnavailable\n", false), (200, "Expiry=0\n", false), (500, "", false)] {
            let server = MockServer::start().await;
            Mock::given(method("POST")).respond_with(ResponseTemplate::new(status).set_body_string(body)).mount(&server).await;
            let e = access_token(&http().unwrap(), &server.uri(), &c).await.unwrap_err();
            assert_eq!(matches!(e, Error::Login(_)), ends, "{body}: {e}");
        }
    }
}
