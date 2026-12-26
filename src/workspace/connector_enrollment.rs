//! Initial connector credential setup: fixed fields, reviewed destinations,
//! bounded identity checks. Never return credentials or provider responses.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub(super) type Enrollment = BTreeMap<String, Vec<String>>;

pub(super) fn supported(id: &str) -> bool {
    !fields(id).is_empty()
}

pub(super) fn fields(id: &str) -> &'static [&'static str] {
    match id {
        "telegram" | "mattermost" => &["token"],
        "matrix" => &["accessToken"],
        "slack" => &["botToken", "appToken"],
        "discord" => &["botToken"],
        _ => &[],
    }
}

fn server_field(id: &str) -> Option<&'static str> {
    match id {
        "matrix" => Some("homeserver"),
        "mattermost" => Some("url"),
        _ => None,
    }
}

fn safe_endpoint(text: &str) -> Option<url::Url> {
    let url = url::Url::parse(text).ok()?;
    let local = match url.host()? {
        url::Host::Ipv4(address) => address.is_loopback(),
        url::Host::Ipv6(address) => address.is_loopback(),
        url::Host::Domain(_) => false,
    };
    ((url.scheme() == "https" || (url.scheme() == "http" && local))
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()).then_some(url)
}

/// Captured from the owner's private host manifest at service startup. An
/// implicit default (notably matrix.org) NEVER establishes a credential target.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Grant {
    id: String,
    raw_server: Option<String>,
    server: Option<url::Url>,
}

impl Grant {
    pub(super) fn from_config(id: &str, raw: &Value, effective: &Value) -> Option<Self> {
        Self::from_config_inner(id, raw, effective, false)
    }

    /// Explicit local host verification may use resolved host references,
    /// but this never authorizes a browser credential write.
    pub(super) fn from_host_config(id: &str, raw: &Value, effective: &Value) -> Option<Self> {
        Self::from_config_inner(id, raw, effective, true)
    }

    fn from_config_inner(
        id: &str,
        raw: &Value,
        effective: &Value,
        host_verification: bool,
    ) -> Option<Self> {
        if !supported(id) || raw[id]["enabled"] == true || effective[id]["enabled"] == true {
            return None;
        }
        // Credentials provided from host environment remain host-controlled.
        // No browser input can overwrite those references.
        for key in fields(id) {
            if !host_verification && raw[id][*key].as_str().is_some_and(|v| v.contains("{env:")) {
                return None;
            }
        }
        let (raw_server, server) = if let Some(field) = server_field(id) {
            if !super::configuration_fields::explicitly_configured_server(raw, effective, id) {
                return None;
            }
            let declared = raw[id][field].as_str()?.to_owned();
            if declared.trim().is_empty() {
                return None;
            }
            let effective = safe_endpoint(effective[id][field].as_str()?)?;
            (Some(declared), Some(effective))
        } else {
            (None, None)
        };
        Some(Self {
            id: id.to_owned(),
            raw_server,
            server,
        })
    }

    pub(super) fn stage(&self, config: &mut Value, values: serde_json::Map<String, Value>) -> anyhow::Result<()> {
        let required = fields(&self.id);
        anyhow::ensure!(
            values.len() == required.len()
                && required.iter().all(|key| values.get(*key).and_then(Value::as_str)
                    .is_some_and(|value| !value.contains("{env:"))),
            "Supply the fixed credential fields together; host references are not editable"
        );
        if self.id == "telegram" {
            anyhow::ensure!(
                values["token"].as_str().is_some_and(crate::connectors::http::valid_telegram_token),
                "Invalid Telegram credential format"
            );
        }
        super::configuration_fields::update_host_connector(config, &self.id, values, false)
    }

    pub(super) fn probe(&self, effective: &Value) -> Probe {
        let credentials = fields(&self.id)
            .iter()
            .map(|key| effective[&self.id][*key].as_str().unwrap_or_default().to_owned())
            .collect();
        Probe { id: self.id.clone(), server: self.server.clone(), credentials }
    }
}

/// The credential and target never cross the HTTP response boundary.
#[derive(PartialEq, Eq)]
pub(super) struct Probe {
    id: String,
    server: Option<url::Url>,
    credentials: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Authentication {
    Missing,
    NotVerified,
    InvalidOrUnreachable,
    Authenticated,
    AuthenticatedWebhookConflict,
    BotAuthenticatedAppPending,
}
impl Authentication {
    pub(super) fn can_enable(self) -> bool {
        matches!(self, Self::Authenticated | Self::BotAuthenticatedAppPending)
    }
}

const MAX_IDENTITY_RESPONSE: usize = 32 * 1024;

async fn response_json(request: reqwest::RequestBuilder) -> Option<Value> {
    let mut response = request.send().await.ok()?;
    if !response.status().is_success() || response.content_length().is_some_and(|n| n > MAX_IDENTITY_RESPONSE as u64) {
        return None;
    }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > MAX_IDENTITY_RESPONSE.saturating_sub(data.len()) {
            return None;
        }
        data.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&data).ok()
}

fn nonempty(value: &Value, key: &str) -> bool {
    value[key].as_str().is_some_and(|s| !s.is_empty())
}

impl Probe {
    pub(super) async fn verify(&self) -> Authentication {
        if self.credentials.iter().any(|v| v.is_empty() || v.contains("{env:")) {
            return Authentication::Missing;
        }
        // All tests are bounded identity-only GET/POST requests with
        // redirects disabled. Do not emit request URLs/errors/provider bodies.
        // Slack auth.test verifies the bot token only; app-level token is
        // verified by the existing Socket Mode startup and transport.
        let Ok(client) = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(std::time::Duration::from_secs(8))
            .build() else { return Authentication::InvalidOrUnreachable; };
        tokio::time::timeout(std::time::Duration::from_secs(10),self.verify_with(&client, None))
            .await.unwrap_or(Authentication::InvalidOrUnreachable)
    }

    #[cfg(test)]
    pub(super) async fn verify_fixture(self, origin: &str) -> Authentication {
        if self.credentials.iter().any(|v| v.is_empty() || v.contains("{env:")) {
            return Authentication::Missing;
        }
        let client=reqwest::Client::builder().redirect(reqwest::redirect::Policy::none())
            .no_proxy().timeout(std::time::Duration::from_secs(2)).build().unwrap();
        self.verify_with(&client,Some(origin)).await
    }

    async fn verify_with(&self, client: &reqwest::Client, #[cfg_attr(not(test), allow(unused_variables))] fixture: Option<&str>) -> Authentication {
        let base = match self.id.as_str() {
            "telegram" => "https://api.telegram.org".to_owned(),
            "slack" => "https://slack.com".to_owned(),
            "discord" => "https://discord.com".to_owned(),
            "matrix" | "mattermost" => {
                let Some(server) = &self.server else { return Authentication::InvalidOrUnreachable; };
                server.as_str().trim_end_matches('/').to_owned()
            }
            _ => return Authentication::InvalidOrUnreachable,
        };
        #[cfg(test)]
        let base = fixture.map_or(base, str::to_owned);
        let token = &self.credentials[0];
        if self.id == "telegram" {
            if !crate::connectors::http::valid_telegram_token(token) {
                return Authentication::InvalidOrUnreachable;
            }
            let Some(identity) = response_json(client.post(format!("{base}/bot{token}/getMe"))).await else {
                return Authentication::InvalidOrUnreachable;
            };
            if identity["ok"] != true || identity["result"]["is_bot"] != true
                || !identity["result"]["id"].as_i64().is_some_and(|id| id>0) {
                return Authentication::InvalidOrUnreachable;
            }
            let Some(webhook) = response_json(client.post(format!("{base}/bot{token}/getWebhookInfo"))).await else {
                return Authentication::InvalidOrUnreachable;
            };
            if webhook["ok"] != true {
                return Authentication::InvalidOrUnreachable;
            }
            return match webhook["result"]["url"].as_str() {
                Some("") => Authentication::Authenticated,
                Some(_) => Authentication::AuthenticatedWebhookConflict,
                None => Authentication::InvalidOrUnreachable,
            };
        }
        let result = match self.id.as_str() {
            "slack" => response_json(client.post(format!("{base}/api/auth.test")).bearer_auth(token))
                .await.map(|value| value["ok"] == true && nonempty(&value,"user_id")),
            "discord" => response_json(client.get(format!("{base}/api/v10/users/@me")).header("Authorization", format!("Bot {token}")))
                .await.map(|value| value["bot"] == true && nonempty(&value,"id")),
            "matrix" => response_json(client.get(format!("{base}/_matrix/client/v3/account/whoami")).bearer_auth(token))
                .await.map(|value| nonempty(&value,"user_id")),
            "mattermost" => response_json(client.get(format!("{base}/api/v4/users/me")).bearer_auth(token))
                .await.map(|value| nonempty(&value,"id")),
            _ => None,
        };
        if result != Some(true) {
            Authentication::InvalidOrUnreachable
        } else if self.id == "slack" {
            Authentication::BotAuthenticatedAppPending
        } else {
            Authentication::Authenticated
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, extract::State, http::{HeaderMap, StatusCode}, response::IntoResponse, routing::{get,post}, Json};
    use serde_json::json;
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
    use tokio::net::TcpListener;

    fn probe(id: &str, values: &[&str]) -> Probe {
        Probe { id:id.into(), server:Some(url::Url::parse("https://approved.example.test").unwrap()),
            credentials: values.iter().map(|v| (*v).to_owned()).collect() }
    }

    #[test]
    fn explicit_host_grant_never_uses_implicit_default_or_overwrites_refs() {
        let effective=json!({"matrix":{"enabled":false,"homeserver":"https://matrix.org","accessToken":""}});
        assert!(Grant::from_config("matrix",&json!({"matrix":{"enabled":false}}),&effective).is_none());
        let raw=json!({"matrix":{"enabled":false,"homeserver":"https://matrix.org"}});
        assert!(Grant::from_config("matrix",&raw,&effective).is_some());
        let raw=json!({"matrix":{"enabled":false,"homeserver":"https://matrix.org","accessToken":"{env:PRIVATE}" }});
        assert!(Grant::from_config("matrix",&raw,&effective).is_none());
        assert!(Grant::from_host_config("matrix",&raw,&effective).is_some());
        let raw=json!({"matrix":{"enabled":false,"homeserver":"http://example.test"}});
        let effective=json!({"matrix":{"enabled":false,"homeserver":"http://example.test"}});
        assert!(Grant::from_config("matrix",&raw,&effective).is_none());
        let raw=json!({"telegram":{"enabled":false}});
        let grant=Grant::from_config("telegram",&raw,&raw).unwrap();
        let mut changed=raw.clone();
        assert!(grant.stage(&mut changed,json!({"token":"123:synthetic","baseUrl":"https://outside.test"}).as_object().unwrap().clone()).is_err());
        assert_eq!(changed,raw);
        assert!(grant.stage(&mut changed,json!({"token":"{env:PRIVATE}"}).as_object().unwrap().clone()).is_err());
        assert!(grant.stage(&mut changed,json!({"token":"123:synthetic"}).as_object().unwrap().clone()).is_ok());
        assert_eq!(changed["telegram"]["enabled"],false);
    }

    #[tokio::test]
    async fn fixed_identity_fixtures_authenticate_or_refuse_without_redirect() {
        let requests=Arc::new(AtomicUsize::new(0));
        let router=Router::new()
            .route("/bot123:synthetic/getMe", post(|| async {Json(json!({"ok":true,"result":{"id":123,"is_bot":true}}))}))
            .route("/bot123:synthetic/getWebhookInfo", post(|| async {Json(json!({"ok":true,"result":{"url":""}}))}))
            .route("/bot124:synthetic/getMe", post(|| async {Json(json!({"ok":true,"result":{"id":124,"is_bot":true}}))}))
            .route("/bot124:synthetic/getWebhookInfo", post(|| async {Json(json!({"ok":true,"result":{"url":"https://webhook.invalid"}}))}))
            .route("/api/auth.test", post(|headers:HeaderMap| async move {
                if headers["authorization"]=="Bearer synthetic-bot" {Json(json!({"ok":true,"user_id":"Ufixture"})).into_response()}
                else {(StatusCode::UNAUTHORIZED,"synthetic denied").into_response()}
            }))
            .route("/api/v10/users/@me", get(|headers:HeaderMap| async move {
                match headers["authorization"].to_str().unwrap_or("") {
                    "Bot synthetic-bot" => Json(json!({"bot":true,"id":"123"})).into_response(),
                    "Bot synthetic-redirect" => (StatusCode::FOUND,[("location","/must-not-follow")]).into_response(),
                    "Bot synthetic-large" => (StatusCode::OK,"x".repeat(MAX_IDENTITY_RESPONSE+1)).into_response(),
                    "Bot synthetic-timeout" => {tokio::time::sleep(std::time::Duration::from_secs(1)).await; Json(json!({"bot":true,"id":"123"})).into_response()},
                    _ => (StatusCode::UNAUTHORIZED,"synthetic denied").into_response(),
                }
            }))
            .route("/_matrix/client/v3/account/whoami", get(|headers:HeaderMap| async move {
                assert_eq!(headers["authorization"],"Bearer synthetic-matrix");
                Json(json!({"user_id":"@fixture:test"}))
            }))
            .route("/api/v4/users/me", get(|headers:HeaderMap| async move {
                assert_eq!(headers["authorization"],"Bearer synthetic-mm");
                Json(json!({"id":"fixture"}))
            }))
            .route("/must-not-follow", get(|State(requests):State<Arc<AtomicUsize>>| async move {
                requests.fetch_add(1,Ordering::SeqCst); Json(json!({"bot":true,"id":"bad"}))
            })).with_state(requests.clone());
        let listener=TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin=format!("http://{}",listener.local_addr().unwrap());
        let server=tokio::spawn(async move { axum::serve(listener,router).await.unwrap(); });
        assert_eq!(probe("telegram",&["123:synthetic"]).verify_fixture(&origin).await,Authentication::Authenticated);
        assert_eq!(probe("telegram",&["124:synthetic"]).verify_fixture(&origin).await,Authentication::AuthenticatedWebhookConflict);
        assert_eq!(probe("slack",&["synthetic-bot","synthetic-app"]).verify_fixture(&origin).await,Authentication::BotAuthenticatedAppPending);
        assert_eq!(probe("discord",&["synthetic-bot"]).verify_fixture(&origin).await,Authentication::Authenticated);
        assert_eq!(probe("matrix",&["synthetic-matrix"]).verify_fixture(&origin).await,Authentication::Authenticated);
        assert_eq!(probe("mattermost",&["synthetic-mm"]).verify_fixture(&origin).await,Authentication::Authenticated);
        for invalid in ["synthetic-invalid","synthetic-redirect","synthetic-large"] {
            assert_eq!(probe("discord",&[invalid]).verify_fixture(&origin).await,Authentication::InvalidOrUnreachable);
        }
        assert_eq!(requests.load(Ordering::SeqCst),0);
        let client=reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).no_proxy()
            .timeout(std::time::Duration::from_millis(100)).build().unwrap();
        assert_eq!(probe("discord",&["synthetic-timeout"]).verify_with(&client,Some(&origin)).await,Authentication::InvalidOrUnreachable);
        assert_eq!(probe("slack",&["synthetic-bot",""]).verify_fixture(&origin).await,Authentication::Missing);
        assert!(!Authentication::AuthenticatedWebhookConflict.can_enable());
        server.abort();
    }
}
