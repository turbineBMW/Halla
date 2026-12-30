//! HTTP side of the sync protocol, behind `Remote` so tests, or one day the web client's API,
//! can stand in for it.
use crate::{Credentials, Error, Result, auth, wire};
use serde_json::{Value, json};
use std::{future::Future, time::Duration};
use tokio::sync::Mutex;

const API_URL: &str = "https://www.googleapis.com/notes/v1/";
const MEDIA_URL: &str = "https://keep.google.com/media/v2/";

/// What the client says it understands. Without a capability the server leaves data out.
const CAPABILITIES: [&str; 11] = ["NC", "PI", "LB", "AN", "SH", "DR", "TR", "IN", "SNB", "MI", "CO"];
/// With `CL`, notes come as documents with formatting instead of as plain text nodes.
const DOCUMENT_CAPABILITIES: [&str; 12] = ["CL", "NC", "PI", "LB", "AN", "SH", "DR", "TR", "IN", "SNB", "MI", "CO"];
/// A bit per document feature the client knows; this one is "several sections in a note", which
/// Keep requires before it sends or takes formatting.
const DOCUMENT_FEATURES: &str = "AAAAAQ==";

/// Changes to send and the version to continue from.
#[derive(Default, Debug, Clone)]
pub struct Upload {
    pub version: Option<String>,
    pub nodes: Vec<Value>,
    /// All labels, or empty when none changed.
    pub labels: Vec<Value>,
    /// Talk about formatted documents (see `format`). These have versions of their own.
    pub documents: bool,
}

pub trait Remote: Sync {
    /// Send local changes and get one page of remote ones.
    fn changes(&self, upload: Upload) -> impl Future<Output = Result<Value>> + Send;
}

pub struct KeepClient {
    http: reqwest::Client,
    credentials: Credentials,
    token: Mutex<Option<String>>,
    session: String,
    auth_url: String,
    api_url: String,
}

impl KeepClient {
    pub fn new(credentials: Credentials) -> Result<Self> {
        Self::with_urls(credentials, auth::AUTH_URL, API_URL)
    }

    fn with_urls(credentials: Credentials, auth_url: &str, api_url: &str) -> Result<Self> {
        let session = format!("s--{}--{}", jiff::Timestamp::now().as_millisecond(), rand::random_range(1_000_000_000u64..10_000_000_000));
        Ok(Self { http: auth::http()?, credentials, token: Mutex::new(None), session, auth_url: auth_url.into(), api_url: api_url.into() })
    }

    pub fn email(&self) -> &str {
        &self.credentials.email
    }

    async fn token(&self) -> Result<String> {
        let mut token = self.token.lock().await;
        if token.is_none() {
            *token = Some(auth::access_token(&self.http, &self.auth_url, &self.credentials).await?);
        }
        Ok(token.clone().expect("just set"))
    }

    /// Send a request, getting a new access token once if it expired and waiting when rate limited.
    async fn send(&self, build: impl Fn(&reqwest::Client) -> reqwest::RequestBuilder) -> Result<reqwest::Response> {
        let (mut refreshed, mut delay) = (false, 2);
        loop {
            let token = self.token().await?;
            let response = build(&self.http).header("Authorization", format!("OAuth {token}")).send().await?;
            match response.status().as_u16() {
                401 if !refreshed => {
                    refreshed = true;
                    let mut current = self.token.lock().await;
                    // Another request may have replaced it already.
                    if current.as_deref() == Some(&token) {
                        *current = None;
                    }
                }
                // Keep allows 150 syncs a minute.
                429 if delay <= 32 => {
                    tracing::info!("Keep's rate limit reached; waiting {delay}s");
                    tokio::time::sleep(Duration::from_secs(delay)).await;
                    delay *= 2;
                }
                _ => return Ok(response),
            }
        }
    }

    /// Download an image, recording or drawing. `note` and `blob` are server IDs.
    pub async fn media(&self, note: &str, blob: &str, drawing: Option<&str>) -> Result<(Vec<u8>, Option<String>)> {
        let mut url = format!("{MEDIA_URL}{note}/{blob}");
        if let Some(drawing) = drawing {
            url = format!("{url}/{drawing}");
        }
        for _ in 0..5 {
            check_google(&url)?;
            let response = self.send(|http| http.get(&url)).await?;
            let status = response.status();
            if status.is_redirection() {
                let next = response.headers().get("location").and_then(|l| l.to_str().ok()).ok_or(Error::Protocol("redirect without a location"))?;
                url = response.url().join(next).map_err(|_| Error::Protocol("bad redirect"))?.into();
                continue;
            }
            if !status.is_success() {
                return Err(Error::Api { code: status.as_u16(), message: "media download failed".into() });
            }
            let mime = response.headers().get("content-type").and_then(|v| v.to_str().ok()).map(str::to_owned);
            // An expired session gets a sign-in page with status 200.
            if mime.as_deref().is_some_and(|m| m.starts_with("text/html")) {
                return Err(Error::Protocol("got a web page instead of the media"));
            }
            return Ok((response.bytes().await?.to_vec(), mime));
        }
        Err(Error::Protocol("too many redirects"))
    }
}

/// The access token goes along with media redirects, so only follow them within Google.
fn check_google(url: &str) -> Result<()> {
    let url = reqwest::Url::parse(url).map_err(|_| Error::Protocol("bad media address"))?;
    let host = url.host_str().unwrap_or_default();
    let google = ["google.com", "googleusercontent.com"].iter().any(|d| host == *d || host.ends_with(&format!(".{d}")));
    if url.scheme() == "https" && google { Ok(()) } else { Err(Error::Protocol("media redirect left Google")) }
}

impl Remote for KeepClient {
    async fn changes(&self, upload: Upload) -> Result<Value> {
        let capabilities: &[&str] = if upload.documents { &DOCUMENT_CAPABILITIES } else { &CAPABILITIES };
        let mut body = json!({
            "nodes": upload.nodes,
            "clientTimestamp": wire::now(),
            "requestHeader": {
                "clientSessionId": self.session,
                "clientPlatform": "ANDROID",
                "clientVersion": {"major": "9", "minor": "9", "build": "9", "revision": "9"},
                "capabilities": capabilities.iter().map(|c| json!({"type": c})).collect::<Vec<_>>(),
            },
        });
        if upload.documents {
            body["requestHeader"]["modelOptions"] = json!({"note": {"supportedFeatures": DOCUMENT_FEATURES}});
        }
        if let Some(version) = upload.version {
            body["targetVersion"] = json!(version);
        }
        if !upload.labels.is_empty() {
            body["userInfo"] = json!({"labels": upload.labels});
        }
        let url = format!("{}changes", self.api_url);
        let response = self.send(|http| http.post(&url).json(&body)).await?;
        let status = response.status();
        let bytes = response.bytes().await?;
        let reply: Value = serde_json::from_slice(&bytes).unwrap_or_default();
        if !status.is_success() || reply.get("error").is_some() {
            let code = reply["error"]["code"].as_u64().map_or(status.as_u16(), |c| c as u16);
            return Err(Error::Api { code, message: reply["error"]["message"].as_str().unwrap_or("no details").to_owned() });
        }
        if !reply.is_object() {
            return Err(Error::Protocol("the answer is not JSON"));
        }
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::{header, path}};

    #[tokio::test]
    async fn refreshes_an_expired_access_token_once() {
        let server = MockServer::start().await;
        for (auth, status) in [("old", 401), ("new", 200)] {
            Mock::given(path("/auth")).respond_with(ResponseTemplate::new(200).set_body_string(format!("Auth={auth}"))).up_to_n_times(1).mount(&server).await;
            Mock::given(path("/changes")).and(header("Authorization", format!("OAuth {auth}")))
                .respond_with(ResponseTemplate::new(status).set_body_json(json!({"toVersion": "1"}))).expect(1).mount(&server).await;
        }
        let c = Credentials { email: "a@example.com".into(), device_id: "d".into(), master_token: "m".into() };
        let client = KeepClient::with_urls(c, &format!("{}/auth", server.uri()), &format!("{}/", server.uri())).unwrap();
        assert_eq!(client.changes(Upload::default()).await.unwrap()["toVersion"], "1");
    }

    #[test]
    fn the_token_never_leaves_google() {
        for ok in ["https://keep.google.com/x", "https://doc-1.googleusercontent.com/x"] { check_google(ok).unwrap(); }
        for bad in ["http://keep.google.com/x", "https://evilgoogle.com/x", "https://google.com.evil.org/x"] { check_google(bad).unwrap_err(); }
    }
}
