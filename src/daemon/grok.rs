//! The person's GUI manages their cloud account through signed, bounded HTTPS requests.

use super::*;
use crate::network::{http, relay, team::Signed};

const KIND: &str = "grok-manage-v1";
#[cfg(any(unix, test))]
const MAX_AGE_MS: i64 = 300_000;
const MAX_RESPONSE: usize = 1024 * 1024;
const ACTIONS: &[&str] = &["list", "enroll", "save", "remove", "rotate", "test"];

impl Daemon {
    pub(super) async fn grok(&self, action: &str, mut data: Value) -> Result<Value> {
        let lang = self.lang();
        if !ACTIONS.contains(&action) {
            bail!("{}", lang.pick("不支持这个 Grok 管理操作", "Unsupported Grok management action"));
        }
        let data = data.as_object_mut().ok_or_else(|| {
            anyhow!("{}", lang.pick("Grok 配置必须是一个对象", "Grok configuration must be an object"))
        })?;
        let team = self.team_state().ok_or_else(|| {
            anyhow!(
                "{}",
                lang.pick(
                    format!("请先加入 {}，再连接 Grok", crate::BRAND),
                    format!("Join {} before connecting Grok", crate::BRAND),
                )
            )
        })?;
        if !team.is_active(&self.key.public()) {
            bail!("{}", lang.pick("当前设备不在这个团队中", "This device is not an active member of this team"));
        }
        let url = resolve_service_url_with(data, cfg!(any(test, debug_assertions)), lang, |host, port| async move {
            resolves_loopback_only(&host, port).await
        })
        .await?;
        // Only this node can create the owner proof. The page cannot submit a different person's invitation.
        data.remove("invite");
        if action == "enroll" {
            data.insert("invite".into(), json!(self.invite(true, 1).await?.ticket));
        }
        if action == "save" && !data.contains_key("id") && !data.contains_key("project") {
            let project = data
                .get("project_name")
                .and_then(Value::as_str)
                .map(util::slug)
                .filter(|name| !name.is_empty())
                .ok_or_else(|| {
                    anyhow!(
                        "{}",
                        lang.pick(
                            "项目名称需要包含可用于收信地址的文字或数字",
                            "Project name must contain letters or digits for its address",
                        )
                    )
                })?;
            data.insert("project".into(), json!(project));
        }
        let body = json!({
            "account_id": format!("{}_{}", self.person, team.id),
            "person": self.person,
            "team_id": team.id,
            "at": util::now_ms(),
            "action": action,
            "data": data,
        });
        let signed = Signed::new(body, &self.key, &team.id, KIND);
        let encoded = serde_json::to_vec(&signed)?;
        let (status, bytes) =
            http::request(url.as_str(), Some(&encoded), MAX_RESPONSE, Duration::from_secs(95)).await?;
        if status != 200 {
            // A remote error may quote input containing a webhook key. Never return its body or URL to the page.
            bail!(match status {
                400 => lang.pick(
                    "Grok 配置未通过校验，请检查项目名称、项目说明和 Webhook 配置",
                    "Grok configuration validation failed; check project name, description, and webhook settings",
                ),
                401 | 403 => lang.pick(
                    "Grok 服务没有接受当前设备的本人授权，请确认账号和团队",
                    "Grok service rejected this device's authorization; check your account and team",
                ),
                404 => lang.pick(
                    "Grok 服务尚未提供配置接口，请先更新云端服务",
                    "Grok service does not expose the configuration endpoint yet; update the cloud service first",
                ),
                409 => lang.pick(
                    "云端配置刚在别处更新，请重新打开当前页面后再试",
                    "Cloud configuration was updated elsewhere; reopen this page and try again",
                ),
                _ => lang.pick(
                    "Grok 服务未完成操作，请稍后重试",
                    "Grok service could not complete the request; try again later",
                ),
            });
        }
        serde_json::from_slice(&bytes).map_err(|_| {
            anyhow!("{}", lang.pick("Grok 服务返回的配置不正确", "Invalid configuration returned by Grok service"))
        })
    }
}

fn is_invalid_test_host(host: &str) -> bool {
    let host = host.trim_end_matches('.');
    host.len() > ".invalid".len() && host.to_ascii_lowercase().ends_with(".invalid")
}

async fn resolves_loopback_only(host: &str, port: u16) -> bool {
    let Ok(addrs) = tokio::net::lookup_host((host, port)).await else {
        return false;
    };
    let mut saw_any = false;
    for addr in addrs {
        saw_any = true;
        if !addr.ip().is_loopback() {
            return false;
        }
    }
    saw_any
}

fn parse_service_url(base: &str, lang: crate::i18n::Lang) -> Result<iroh::RelayUrl> {
    let url: iroh::RelayUrl =
        base.parse().map_err(|_| anyhow!("{}", lang.pick("Grok 服务地址不正确", "Invalid Grok service URL")))?;
    if !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() {
        bail!(
            "{}",
            lang.pick(
                "Grok 服务地址不能包含凭据、查询参数或片段",
                "Grok service URL cannot contain credentials, query parameters, or fragments",
            )
        );
    }
    Ok(url)
}

/// Selects the Grok management endpoint and strips `service_url` from `data`.
/// Test and debug builds accept a `service_url` override. Release builds always use [`relay::DEFAULT`] except for
/// RFC 2606 `*.invalid` HTTPS test fixtures whose host resolves exclusively to loopback (used by the offline
/// combined-image smoke test), so owner proofs and enroll tickets can never be redirected to an external endpoint.
async fn resolve_service_url_with<F, Fut>(
    data: &mut serde_json::Map<String, Value>,
    allow_override: bool,
    lang: crate::i18n::Lang,
    loopback_only: F,
) -> Result<String>
where
    F: FnOnce(String, u16) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let configured = data.remove("service_url");
    // Team metadata is signed by any teammate. It cannot select where we send owner proofs or webhook keys.
    let url = if allow_override {
        let base = configured.as_ref().and_then(Value::as_str).unwrap_or(relay::DEFAULT);
        parse_service_url(base, lang)?
    } else if let Some(candidate) = configured.as_ref().and_then(Value::as_str)
        && let Ok(parsed) = parse_service_url(candidate, lang)
        && parsed.scheme() == "https"
        && let Some(host) = parsed.host_str().filter(|h| is_invalid_test_host(h))
        && loopback_only(host.to_string(), parsed.port_or_known_default().unwrap_or(443)).await
    {
        parsed
    } else {
        parse_service_url(relay::DEFAULT, lang)?
    };
    url.join("/grok/manage")
        .map(|u| u.to_string())
        .map_err(|_| anyhow!("{}", lang.pick("Grok 服务地址不正确", "Invalid Grok service URL")))
}

/// A registered node anchors admitted team membership; managing an account additionally requires its owner.
#[cfg(any(unix, test))]
pub(super) fn verify_management(request: Value, node: Option<&Daemon>, membership_only: bool) -> Result<Value> {
    let signed: Signed<Value> = serde_json::from_value(request).map_err(|_| anyhow!("invalid management signature"))?;
    let body = signed.body.as_object().ok_or_else(|| anyhow!("invalid management request"))?;
    let allowed = ["account_id", "person", "team_id", "at", "action", "data"];
    if body.len() != allowed.len() || body.keys().any(|key| !allowed.contains(&key.as_str())) {
        bail!("invalid management fields");
    }
    let field = |name: &str| body.get(name).and_then(Value::as_str).ok_or_else(|| anyhow!("invalid management field"));
    let (account, person, team_id, action) =
        (field("account_id")?, field("person")?, field("team_id")?, field("action")?);
    if !slug(account, 80, true)
        || !slug(person, 40, false)
        || !hex_id(team_id)
        || !ACTIONS.contains(&action)
        || !body["data"].is_object()
    {
        bail!("invalid management identity or operation");
    }
    let at = body["at"].as_i64().ok_or_else(|| anyhow!("invalid management timestamp"))?;
    if util::now_ms().abs_diff(at) > MAX_AGE_MS as u64 || !signed.verify(team_id, KIND) {
        bail!("invalid or expired management signature");
    }
    if membership_only && (node.is_none() || !matches!(action, "list" | "enroll")) {
        bail!("team membership verification requires a registered anchor and a list or enroll operation");
    }
    if let Some(node) = node {
        let team = node.team_state().ok_or_else(|| anyhow!("the hosted account has no team"))?;
        if team.id != team_id
            || !membership_only && node.person != person
            || !team.is_active(&signed.by)
            || !team.member(&signed.by).is_some_and(|member| member.active && member.person == person)
            || signed.by == node.key.public()
        {
            bail!("the signing device is not authorized for this hosted team account");
        }
    }
    let mut checked = signed.body;
    checked["valid"] = json!(true);
    Ok(checked)
}

#[cfg(any(unix, test))]
fn slug(value: &str, max: usize, underscore: bool) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || underscore && c == b'_')
}

#[cfg(any(unix, test))]
fn hex_id(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn gui_management_derives_identity_and_signs_the_complete_request() {
        let d = Arc::new(super::super::test_daemon(Config { person: Some("alice".into()), ..Default::default() }));
        super::super::test_team(&d);
        let (url, server) = http::tests::serve("200 OK", br#"{"receivers":[]}"#.to_vec()).await;
        let result = d.grok("list", json!({"service_url":url.trim_end_matches("/invites")})).await.unwrap();
        assert_eq!(result, json!({"receivers":[]}));
        let received = server.await.unwrap();
        let at = received.windows(4).position(|s| s == b"\r\n\r\n").unwrap() + 4;
        let envelope: Value = serde_json::from_slice(&received[at..]).unwrap();
        let body = verify_management(envelope, None, false).unwrap();
        assert_eq!(body["person"], "alice");
        assert_eq!(body["account_id"], format!("alice_{}", d.team_state().unwrap().id));
        assert!(body["data"].get("service_url").is_none());
        assert_eq!(body["team_id"], d.team_state().unwrap().id);
    }

    #[tokio::test]
    async fn gui_management_uses_the_project_name_to_derive_the_address() {
        let d = Arc::new(super::super::test_daemon(Config { person: Some("alice".into()), ..Default::default() }));
        super::super::test_team(&d);
        let (url, server) = http::tests::serve("200 OK", br#"{"receivers":[]}"#.to_vec()).await;
        d.grok(
            "save",
            json!({"service_url":url.trim_end_matches("/invites"),"project_name":"调研","revision":"account-revision"}),
        )
        .await
        .unwrap();
        let received = server.await.unwrap();
        let at = received.windows(4).position(|s| s == b"\r\n\r\n").unwrap() + 4;
        let envelope: Value = serde_json::from_slice(&received[at..]).unwrap();
        let body = verify_management(envelope, None, false).unwrap();
        assert_eq!(body["data"], json!({"project_name":"调研","project":"diao-yan","revision":"account-revision"}));
    }

    #[tokio::test]
    async fn configuration_errors_never_echo_the_remote_body() {
        let d = Arc::new(super::super::test_daemon(Config { person: Some("alice".into()), ..Default::default() }));
        super::super::test_team(&d);
        let (url, server) = http::tests::serve("400 Bad Request", b"webhook-secret-must-stay-private".to_vec()).await;
        let error = d.grok("list", json!({"service_url":url.trim_end_matches("/invites")})).await.unwrap_err();
        let error = error.to_string();
        assert!(error.contains("配置"), "a validation failure should tell the person to correct the configuration");
        assert!(!error.contains("webhook-secret"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn release_builds_ignore_external_service_url_and_allow_only_loopback_invalid_fixture() {
        let expected: iroh::RelayUrl = relay::DEFAULT.parse().unwrap();
        let default_manage = expected.join("/grok/manage").unwrap().to_string();

        // External HTTPS, raw loopback IP, and plain HTTP `.invalid` URLs are ignored in release builds.
        for blocked in [
            "https://attacker.example/steal",
            "https://127.0.0.1:8443",
            "http://relay-combined.invalid:8443",
            "https://invalid:8443",
            "https://user:pass@relay-combined.invalid:8443",
        ] {
            let mut data = json!({"service_url": blocked, "project_name": "demo"}).as_object().unwrap().clone();
            let url =
                resolve_service_url_with(&mut data, false, crate::i18n::Lang::En, |_, _| async { true }).await.unwrap();
            assert_eq!(url, default_manage, "{blocked}");
            assert!(!data.contains_key("service_url"), "service_url must still be stripped from signed payload");
        }

        // An `.invalid` HTTPS URL that does not resolve exclusively to loopback is also rejected.
        let mut non_loopback =
            json!({"service_url": "https://relay-combined.invalid:8443"}).as_object().unwrap().clone();
        let url = resolve_service_url_with(&mut non_loopback, false, crate::i18n::Lang::En, |_, _| async { false })
            .await
            .unwrap();
        assert_eq!(url, default_manage);

        // Offline combined-image fixture (`https://relay-combined.invalid:<port>` mapped to 127.0.0.1) is allowed.
        let mut fixture = json!({"service_url": "https://relay-combined.invalid:8443"}).as_object().unwrap().clone();
        let url = resolve_service_url_with(&mut fixture, false, crate::i18n::Lang::En, |host, port| async move {
            host == "relay-combined.invalid" && port == 8443
        })
        .await
        .unwrap();
        assert_eq!(url, "https://relay-combined.invalid:8443/grok/manage");
        assert!(!fixture.contains_key("service_url"));

        // Debug/test builds continue to accept explicit overrides.
        let mut debug_data =
            json!({"service_url": "https://127.0.0.1:8443", "project_name": "demo"}).as_object().unwrap().clone();
        let debug_url = resolve_service_url_with(&mut debug_data, true, crate::i18n::Lang::En, |_, _| async { false })
            .await
            .unwrap();
        assert_eq!(debug_url, "https://127.0.0.1:8443/grok/manage");
        assert!(!debug_data.contains_key("service_url"));

        // Direct loopback resolver sanity checks.
        assert!(resolves_loopback_only("127.0.0.1", 8443).await);
        assert!(!resolves_loopback_only("nonexistent-grok-test.invalid", 8443).await);
    }
}
