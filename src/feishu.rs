//! Mainland Feishu only. Device registration follows oapi-sdk-go v3.12.2 scene/registration
//! (db9f52d0); message/token contracts are linked in docs/feishu.md. No user OAuth or CLI.
use crate::{config::Feishu, network::http};
use anyhow::{Result, anyhow, bail, ensure};
use iroh::RelayUrl;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{sync::Mutex, time::Instant};

pub(crate) mod callback;

const LIMIT: usize = 64 * 1024;
const TIMEOUT: Duration = Duration::from_secs(15);
// base64url(gzip({"preset":false,"scopes":{"tenant":["im:message:send_as_bot"]}})).
// A fixed minimal template avoids a compression dependency; never add the platform default scopes.
const ADDONS: &str =
    "H4sIAAAAAAAC_w3JwQmAMBAEwF72bQXXiki46CqCuQQ3v5Dedb4z0F6KHXb6Iy7QXhsFG-gMjz9W3MUKJb9oYhzJlXLt2Ob8ADrDyYw_AAAA";
// base64url(gzip({"preset":false,"callbacks":{"items":["card.action.trigger"]}})).
const CALLBACK_ADDONS: &str =
    "H4sIAAAAAAACE6tWKihKLU4tUbJKS8wpTtVRSk7MyUlKTM4uVrKqVsosSc0FMqKBokUpeonJJZn5eXolRZnp6alFSrG1tQBqvLowPgAAAA";
pub const SCOPE: &str = "im:message:send_as_bot";

pub struct Client {
    registration: String,
    token: String,
    messages: String,
    cache: Mutex<Option<Token>>,
}
struct Token {
    binding: Feishu,
    value: String,
    until: Instant,
}
impl Default for Client {
    fn default() -> Self {
        Self {
            registration: "https://accounts.feishu.cn/oauth/v1/app/registration".into(),
            token: "https://accounts.feishu.cn/oauth/v3/token".into(),
            messages: "https://open.feishu.cn/open-apis/im/v1/messages?receive_id_type=open_id".into(),
            cache: Default::default(),
        }
    }
}

#[derive(Deserialize)]
struct Begin {
    device_code: String,
    verification_uri_complete: String,
    #[serde(default)]
    interval: u64,
    #[serde(default)]
    expire_in: u64,
}
#[derive(Deserialize, Default)]
struct User {
    #[serde(default)]
    open_id: String,
    #[serde(default)]
    tenant_brand: String,
}
#[derive(Deserialize)]
struct Poll {
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    client_secret: String,
    #[serde(default)]
    user_info: User,
    #[serde(default)]
    error: String,
}

pub struct Registration {
    device_code: String,
    pub qr_svg: String,
    pub until: Instant,
    interval: Duration,
    next: Instant,
}
pub enum Progress {
    Waiting,
    Bound(Feishu),
    Ended(&'static str),
}

pub fn form(pairs: &[(&str, &str)]) -> String {
    let url: RelayUrl = "https://accounts.feishu.cn".parse().expect("constant URL");
    let mut url = (*url).clone();
    url.query_pairs_mut().extend_pairs(pairs.iter().copied());
    url.query().unwrap_or_default().into()
}

fn qr_url(raw: &str, upgrade_app: Option<&str>) -> Result<String> {
    let url: RelayUrl = raw.parse().map_err(|_| anyhow!("飞书返回了无效扫码地址"))?;
    ensure!(
        url.scheme() == "https"
            && matches!(url.host_str(), Some("accounts.feishu.cn" | "open.feishu.cn"))
            && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none()
            && url.fragment().is_none(),
        "飞书返回了非大陆飞书扫码地址"
    );
    let mut url = (*url).clone();
    // Query parameters returned by the platform remain, but our requested template cannot be overridden.
    let kept: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(k, _)| {
            !matches!(k.as_ref(), "from" | "tp" | "source" | "name" | "desc" | "addons" | "createOnly" | "clientID")
        })
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    url.set_query(None);
    let mut query = url.query_pairs_mut();
    // TODO(brand): Feishu SDK registration `source` query identifier stays `reason-network` for platform attribution stability.
    query.extend_pairs(kept).extend_pairs([("from", "sdk"), ("tp", "sdk"), ("source", "reason-network")]);
    if let Some(app_id) = upgrade_app {
        ensure!(identifier(app_id, "cli_"), "当前飞书应用标识无效");
        query.extend_pairs([("addons", CALLBACK_ADDONS), ("clientID", app_id)]);
    } else {
        let name = format!("{{user}}的 {} 通知", crate::BRAND);
        let desc = format!("仅向本人发送本机 {} 待处理事项", crate::BRAND);
        query.extend_pairs([
            ("name", name.as_str()),
            ("desc", desc.as_str()),
            ("addons", ADDONS),
            ("createOnly", "true"),
        ]);
    }
    drop(query);
    Ok(url.to_string())
}
fn qr_svg(url: &str) -> Result<String> {
    let qr = qrcode::QrCode::new(url.as_bytes()).map_err(|_| anyhow!("扫码地址过长，请重新扫码"))?;
    let width = qr.width();
    let mut path = String::new();
    for y in 0..width {
        for x in 0..width {
            if qr[(x, y)] == qrcode::Color::Dark {
                path.push_str(&format!("M{} {}h1v1h-1z", x + 4, y + 4));
            }
        }
    }
    Ok(format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {size} {size}" shape-rendering="crispEdges"><rect width="100%" height="100%" fill="white"/><path d="{path}" fill="black"/></svg>"#,
        size = width + 8
    ))
}

impl Client {
    #[cfg(test)]
    pub(crate) fn test_endpoints(url: &str) -> Self {
        Self { registration: url.into(), token: url.into(), messages: url.into(), cache: Default::default() }
    }
    async fn post(&self, url: &str, body: &str, kind: &str, bearer: Option<&str>) -> Result<(u16, Value)> {
        let (status, bytes) = http::post(url, body, kind, bearer, LIMIT, TIMEOUT)
            .await
            .map_err(|_| anyhow!("飞书网络请求失败或超时，请重试"))?;
        let value: Value = serde_json::from_slice(&bytes).map_err(|_| anyhow!("飞书返回格式不正确，请重试"))?;
        Ok((status, value))
    }
    pub async fn begin(&self) -> Result<Registration> {
        self.begin_for(None).await
    }
    pub async fn begin_callback_upgrade(&self, binding: &Feishu) -> Result<Registration> {
        self.begin_for(Some(&binding.app_id)).await
    }
    async fn begin_for(&self, upgrade_app: Option<&str>) -> Result<Registration> {
        let (status, v) = self
            .post(
                &self.registration,
                &form(&[
                    ("action", "begin"),
                    ("archetype", "PersonalAgent"),
                    ("auth_method", "client_secret"),
                    ("request_user_info", "open_id"),
                ]),
                "application/x-www-form-urlencoded",
                None,
            )
            .await?;
        ensure!(status == 200, "飞书创建请求未被接受，请重试或联系管理员");
        let b: Begin = serde_json::from_value(v).map_err(|_| anyhow!("飞书未返回完整注册信息"))?;
        ensure!(!b.device_code.is_empty() && b.device_code.len() <= 8192, "飞书未返回有效注册信息");
        let now = Instant::now();
        ensure!(b.interval <= 86400 && b.expire_in <= 86400, "飞书返回的注册时限不受支持");
        let interval = Duration::from_secs(if b.interval == 0 { 5 } else { b.interval });
        let until = now + Duration::from_secs(if b.expire_in == 0 { 600 } else { b.expire_in });
        let url = qr_url(&b.verification_uri_complete, upgrade_app)?;
        let parsed: RelayUrl = url.parse().expect("validated URL");
        ensure!(
            !parsed.query_pairs().any(|(k, v)| k == "device_code" || v == b.device_code),
            "扫码地址包含私有注册凭据"
        );
        Ok(Registration { device_code: b.device_code, qr_svg: qr_svg(&url)?, until, interval, next: now + interval })
    }
    pub async fn poll(&self, r: &mut Registration) -> Result<Progress> {
        tokio::time::sleep_until(r.next.min(r.until)).await;
        if Instant::now() >= r.until {
            return Ok(Progress::Ended("expired"));
        }
        let result = tokio::time::timeout_at(
            r.until,
            self.post(
                &self.registration,
                &form(&[("action", "poll"), ("device_code", &r.device_code)]),
                "application/x-www-form-urlencoded",
                None,
            ),
        )
        .await;
        let (status, v) = match result {
            Ok(v) => v?,
            Err(_) => return Ok(Progress::Ended("expired")),
        };
        // RFC device errors may use HTTP 400; never treat them as successful credentials.
        ensure!(matches!(status, 200 | 400), "飞书扫码校验失败，请重新扫码");
        let p: Poll = serde_json::from_value(v).map_err(|_| anyhow!("飞书扫码响应不完整"))?;
        if p.user_info.tenant_brand == "lark" {
            return Ok(Progress::Ended("unsupported_region"));
        }
        if p.error.is_empty() && status == 200 && !p.client_id.is_empty() && !p.client_secret.is_empty() {
            ensure!(
                identifier(&p.client_id, "cli_")
                    && identifier(&p.user_info.open_id, "ou_")
                    && p.client_secret.len() <= 8192
                    && !p.client_secret.contains(char::is_control),
                "飞书未返回有效的应用和本人身份，请重新扫码"
            );
            return Ok(Progress::Bound(Feishu {
                app_id: p.client_id,
                app_secret: p.client_secret,
                open_id: p.user_info.open_id,
                ready: false,
                callback_ready: false,
            }));
        }
        match p.error.as_str() {
            "" | "authorization_pending" => {}
            "slow_down" => r.interval += Duration::from_secs(5),
            "access_denied" => return Ok(Progress::Ended("denied")),
            "expired_token" => return Ok(Progress::Ended("expired")),
            _ => bail!("飞书未完成注册，请重新扫码或联系管理员"),
        }
        r.next = Instant::now() + r.interval;
        Ok(Progress::Waiting)
    }

    pub async fn send(&self, binding: &Feishu, card: Value, uuid: &str, allowed: impl Fn() -> bool) -> Result<()> {
        let cached = self
            .cache
            .lock()
            .await
            .as_ref()
            .filter(|c| {
                c.binding.app_id == binding.app_id
                    && c.binding.app_secret == binding.app_secret
                    && Instant::now() < c.until
            })
            .map(|c| c.value.clone());
        let token = match cached {
            Some(value) => value,
            None => {
                let (status, v) = self
                    .post(
                        &self.token,
                        &form(&[
                            ("grant_type", "client_credentials"),
                            ("client_id", &binding.app_id),
                            ("client_secret", &binding.app_secret),
                            ("scope", SCOPE),
                        ]),
                        "application/x-www-form-urlencoded",
                        None,
                    )
                    .await?;
                check_api(status, &v)?;
                let value = v["access_token"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 16384)
                    .ok_or_else(|| anyhow!("飞书未返回应用 token"))?
                    .to_string();
                let seconds = v["expires_in"]
                    .as_u64()
                    .filter(|n| *n > 0 && *n <= 86400)
                    .ok_or_else(|| anyhow!("飞书未返回有效 token 时限"))?;
                let until = Instant::now() + Duration::from_secs(seconds.saturating_sub((seconds / 10).min(30)));
                *self.cache.lock().await = Some(Token { binding: binding.clone(), value: value.clone(), until });
                value
            }
        };
        if !allowed() {
            self.clear_token().await;
            bail!("本机飞书绑定已更改，发送已取消");
        }
        let body =
            json!({"receive_id":binding.open_id,"msg_type":"interactive","content":card.to_string(),"uuid":uuid})
                .to_string();
        let (status, v) = self.post(&self.messages, &body, "application/json", Some(&token)).await?;
        if let Err(e) = check_api(status, &v) {
            *self.cache.lock().await = None;
            return Err(e);
        }
        ensure!(
            v["data"]["message_id"].as_str().is_some_and(|id| !id.is_empty()),
            "飞书未确认消息发送成功，请检查后重新测试"
        );
        Ok(())
    }
    pub async fn clear_token(&self) {
        *self.cache.lock().await = None;
    }
}
fn identifier(s: &str, prefix: &str) -> bool {
    s.starts_with(prefix)
        && s.len() > prefix.len()
        && s.len() <= 128
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}
fn check_api(status: u16, v: &Value) -> Result<()> {
    if status == 200 && v["code"].as_i64() == Some(0) {
        return Ok(());
    }
    let code = v["code"].as_i64().unwrap_or(-1);
    let hint = match code {
        230006 => "请在开发者后台启用机器人能力并发布版本",
        230013 => "本人不在机器人可用范围内；请检查发布范围和企业管理员设置",
        20009 | 20069 => "应用未安装或未启用；请完成版本发布及企业审批，审批结果以后台为准",
        20068 | 230027 | 99991672 => "发信权限尚未生效；请检查 im:message:send_as_bot 的版本发布及审批",
        20002 | 20048 | 20130 => "应用凭证已失效，请重新扫码连接",
        230034 => "扫码返回的本人身份不可用，请重新扫码连接",
        230035 | 230053 => "飞书禁止发信，请检查屏蔽和企业沟通权限",
        230020 => "飞书限制发送频率，请稍后主动重试",
        _ => "请检查网络、机器人能力、本人可用范围、发信权限和版本发布；企业要求审批时请联系管理员",
    };
    bail!("飞书未接受请求（错误码 {code}，HTTP {status}）：{hint}")
}

#[derive(Clone, Copy)]
pub enum CardContext {
    ConnectionTest,
    Inbox,
    Held,
    HeldByHost,
    Ask,
    Message,
}

impl CardContext {
    fn guidance(self) -> &'static str {
        match self {
            Self::ConnectionTest => concat!("请回源电脑 ", crate::brand!(), " 的「飞书通知」页确认收卡。"),
            Self::Inbox => "请在源电脑打开这条消息，查看或处理。",
            Self::Held => "这条消息等待你决定是否接收，请在源电脑打开消息查看处理方式。",
            Self::HeldByHost => "这条消息等待宿主授权，请在源电脑的 Claude Code 中确认是否接收。",
            Self::Ask => "请回源电脑的原提问面板作出决定。",
            Self::Message => "请在源电脑打开这条消息或原会话。",
        }
    }
}

/// Only a stable local message address enters a card. The daemon chooses its label from the verified host.
#[derive(Clone, Debug)]
pub struct CardLink {
    pub url: String,
    pub label: &'static str,
}

pub struct CardAction {
    pub label: &'static str,
    pub value: Value,
}

pub struct CardButton {
    pub label: &'static str,
    pub style: &'static str,
    pub value: Value,
}

pub fn card_buttons(title: &str, text: &str, machine: &str, buttons: &[CardButton], guidance: &str) -> Value {
    let mut elements = vec![
        json!({"tag":"div","text":{"tag":"plain_text","content":text}}),
        json!({"tag":"div","text":{"tag":"plain_text","content":format!("源电脑：{machine}。{guidance}")}}),
    ];
    for button in buttons {
        elements.push(json!({
            "tag":"button",
            "text":{"tag":"plain_text","content":button.label},
            "type":button.style,
            "behaviors":[{"type":"callback","value":button.value}]
        }));
    }
    json!({
        "schema":"2.0",
        "config":{"enable_forward":false},
        "header":{"title":{"tag":"plain_text","content":title},"template":"blue"},
        "body":{"elements":elements}
    })
}

pub fn card_action(title: &str, text: &str, machine: &str, action: Option<&CardAction>, context: CardContext) -> Value {
    let Some(action) = action else { return card(title, text, machine, None, context) };
    let guidance = match context {
        CardContext::ConnectionTest => "点击按钮即可验证本机能收到飞书点击。",
        CardContext::Ask => "请回原提问面板作出决定。打开会话不会批准或完成事项。",
        _ => "在源电脑打开对应会话。未分配的消息可在源电脑选项目。打开会话不会批准或完成事项。",
    };
    card_buttons(
        title,
        text,
        machine,
        &[CardButton { label: action.label, style: "primary", value: action.value.clone() }],
        guidance,
    )
}

pub fn card(title: &str, text: &str, machine: &str, link: Option<&CardLink>, context: CardContext) -> Value {
    let mut elements = vec![
        json!({"tag":"div","text":{"tag":"plain_text","content":text}}),
        json!({"tag":"note","elements":[{"tag":"plain_text","content":format!("源电脑：{machine}。{}通知或打开页面不代表批准或完成。", context.guidance())}]}),
    ];
    if let Some(link) = link {
        elements.push(json!({"tag":"action","actions":[{"tag":"button","text":{"tag":"plain_text","content":link.label},"type":"primary","multi_url":{"url":link.url,"pc_url":link.url,"ios_url":"lark://msgcard/unsupported_action","android_url":"lark://msgcard/unsupported_action"}}]}));
    }
    json!({"config":{"wide_screen_mode":true,"enable_forward":false},"header":{"title":{"tag":"plain_text","content":title},"template":"blue"},"elements":elements})
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    pub fn binding() -> Feishu {
        Feishu {
            app_id: "cli_test".into(),
            app_secret: "secret-private".into(),
            open_id: "ou_self".into(),
            ready: false,
            callback_ready: false,
        }
    }
    pub async fn server(responses: Vec<(u16, Value)>) -> (Client, tokio::task::JoinHandle<Vec<String>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/fixture", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let mut requests = Vec::new();
            for (status, response) in responses {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut bytes = Vec::new();
                let end = loop {
                    let mut buf = [0; 4096];
                    let n = stream.read(&mut buf).await.unwrap();
                    assert!(n > 0);
                    bytes.extend_from_slice(&buf[..n]);
                    if let Some(end) = bytes.windows(4).position(|p| p == b"\r\n\r\n") {
                        break end + 4;
                    }
                    assert!(bytes.len() < 32768);
                };
                let headers = String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase();
                let length = headers
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length: ")?.parse::<usize>().ok())
                    .unwrap_or(0);
                while bytes.len() < end + length {
                    let mut buf = [0; 4096];
                    let n = stream.read(&mut buf).await.unwrap();
                    assert!(n > 0);
                    bytes.extend_from_slice(&buf[..n]);
                }
                requests.push(String::from_utf8(bytes).unwrap());
                let body = response.to_string();
                stream
                    .write_all(
                        format!(
                            "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
            }
            requests
        });
        (Client { registration: url.clone(), token: url.clone(), messages: url, cache: Default::default() }, task)
    }
    pub fn begin_response() -> Value {
        json!({"device_code":"device-private","verification_uri_complete":"https://accounts.feishu.cn/verify?user_code=public_code","interval":1,"expire_in":600})
    }
    pub fn credentials() -> Value {
        json!({"client_id":"cli_test","client_secret":"secret-private","user_info":{"open_id":"ou_self","tenant_brand":"feishu"}})
    }
    pub fn token_response() -> Value {
        json!({"code":0,"access_token":"token-private","expires_in":7200,"token_type":"Bearer","scope":SCOPE})
    }
    pub fn message_response() -> Value {
        json!({"code":0,"data":{"message_id":"om_test"}})
    }

    #[tokio::test]
    async fn feishu_device_registration_uses_official_fields_and_waits_for_interval() {
        let (client, task) = server(vec![
            (200, begin_response()),
            (400, json!({"error":"authorization_pending"})),
            (200, credentials()),
        ])
        .await;
        let mut r = client.begin().await.unwrap();
        assert!(r.qr_svg.starts_with("<svg") && !r.qr_svg.contains("device-private"));
        let due = r.next;
        assert!(matches!(client.poll(&mut r).await.unwrap(), Progress::Waiting));
        assert!(Instant::now() >= due);
        let at = Instant::now();
        let Progress::Bound(b) = client.poll(&mut r).await.unwrap() else { panic!("must bind") };
        assert!(at.elapsed() >= Duration::from_secs(1));
        assert_eq!(b, binding());
        assert!(!b.ready);
        let requests = task.await.unwrap();
        assert!(
            requests[0]
                .ends_with("action=begin&archetype=PersonalAgent&auth_method=client_secret&request_user_info=open_id")
        );
        assert!(requests[1].ends_with("action=poll&device_code=device-private"));
    }
    #[tokio::test]
    async fn feishu_slow_down_expiry_denial_and_region_do_not_produce_credentials() {
        let (client, task) =
            server(vec![(200, json!({"error":"slow_down","error_description":"secret-private"}))]).await;
        let mut r = Registration {
            device_code: "d".into(),
            qr_svg: String::new(),
            until: Instant::now() + Duration::from_secs(60),
            interval: Duration::from_secs(1),
            next: Instant::now(),
        };
        assert!(matches!(client.poll(&mut r).await.unwrap(), Progress::Waiting));
        assert_eq!(r.interval, Duration::from_secs(6));
        assert!(r.next >= Instant::now() + Duration::from_millis(5900));
        task.await.unwrap();
        // Expiry wins over a much later poll, with no HTTP request.
        r.until = Instant::now() + Duration::from_millis(10);
        r.next = Instant::now() + Duration::from_secs(600);
        assert!(matches!(client.poll(&mut r).await.unwrap(), Progress::Ended("expired")));
        for (response, expected) in [
            (json!({"error":"access_denied"}), "denied"),
            (json!({"error":"expired_token"}), "expired"),
            (json!({"user_info":{"tenant_brand":"lark"}}), "unsupported_region"),
        ] {
            let (client, task) = server(vec![(400, response)]).await;
            r.next = Instant::now();
            r.until = Instant::now() + Duration::from_secs(60);
            let Progress::Ended(got) = client.poll(&mut r).await.unwrap() else { panic!("must stop") };
            assert_eq!(got, expected);
            task.await.unwrap();
        }
    }
    #[tokio::test]
    async fn feishu_unknown_errors_missing_identity_and_malformed_responses_are_redacted() {
        for v in [
            json!({"error":"secret-private","error_description":"device-private token-private"}),
            json!({"client_id":"cli_test","client_secret":"secret-private"}),
            json!({"client_id":9,"client_secret":"secret-private"}),
        ] {
            let (client, task) = server(vec![(200, v)]).await;
            let mut r = Registration {
                device_code: "device-private".into(),
                qr_svg: String::new(),
                until: Instant::now() + Duration::from_secs(60),
                interval: Duration::from_secs(1),
                next: Instant::now(),
            };
            let err = client.poll(&mut r).await.err().expect("must reject").to_string();
            for secret in ["secret-private", "device-private", "token-private"] {
                assert!(!err.contains(secret));
            }
            task.await.unwrap();
        }
    }
    #[test]
    fn feishu_inbox_card_only_offers_a_message_button_when_its_link_is_provided() {
        let card = card("Peerly：有消息等待你处理", "safe", "source-mac", None, CardContext::Inbox);
        assert_eq!(card["elements"].as_array().unwrap().len(), 2, "never invent a host-thread button");
        let link = CardLink { url: "peerly://messages/01ARZ3NDEKTSV4RRFFQ69G5FAV".into(), label: "打开消息" };
        let linked = super::card("Peerly：有消息等待你处理", "safe", "source-mac", Some(&link), CardContext::Inbox);
        let action = &linked["elements"][2]["actions"][0];
        assert_eq!(action["multi_url"]["url"], link.url);
        assert_eq!(action["multi_url"]["pc_url"], link.url);
    }
    #[test]
    fn feishu_connection_test_card_points_back_to_the_connection_page() {
        let card = card("Peerly 连接测试", "safe", "source-mac", None, CardContext::ConnectionTest);
        let footer = card["elements"][1]["elements"][0]["content"].as_str().unwrap();
        assert!(footer.contains("飞书通知"), "receipt confirmation belongs to the local connection page");
        assert!(!footer.contains("原提问面板"));
    }
    #[test]
    fn feishu_qr_is_local_with_only_the_minimal_template_and_validated_hosts() {
        let url =
            qr_url("https://accounts.feishu.cn/verify?user_code=abc&addons=untrusted&createOnly=false", None).unwrap();
        let url: RelayUrl = url.parse().unwrap();
        let query: std::collections::HashMap<_, _> = url.query_pairs().collect();
        assert_eq!(query.get("addons").unwrap(), ADDONS);
        assert_eq!(query.get("createOnly").unwrap(), "true");
        assert!(!query.contains_key("clientID"));
        for bad in [
            "https://evil.example/verify",
            "https://accounts.larksuite.com/verify",
            "http://accounts.feishu.cn/",
            "https://secret@accounts.feishu.cn/",
            "https://accounts.feishu.cn/#secret",
        ] {
            assert!(qr_url(bad, None).is_err());
        }
        assert!(!qr_svg(url.as_str()).unwrap().contains("https://"));
    }

    #[test]
    fn callback_upgrade_qr_targets_the_existing_app_and_does_not_create_another() {
        let url = qr_url(
            "https://accounts.feishu.cn/verify?user_code=abc&clientID=cli_wrong&createOnly=true",
            Some("cli_existing"),
        )
        .unwrap();
        let url: RelayUrl = url.parse().unwrap();
        let query: std::collections::HashMap<_, _> = url.query_pairs().collect();
        assert_eq!(query.get("clientID").unwrap(), "cli_existing");
        assert_eq!(query.get("addons").unwrap(), CALLBACK_ADDONS);
        assert!(!query.contains_key("createOnly"));
    }
    #[tokio::test]
    async fn feishu_token_is_cached_and_test_card_targets_only_the_scanned_person() {
        let (client, task) =
            server(vec![(200, token_response()), (200, message_response()), (200, message_response())]).await;
        for id in ["first", "second"] {
            client
                .send(&binding(), card("test", "safe", "source-mac", None, CardContext::Message), id, || true)
                .await
                .unwrap();
        }
        let requests = task.await.unwrap();
        assert_eq!(requests.len(), 3);
        assert!(requests[0].contains("grant_type=client_credentials&client_id=cli_test&client_secret=secret-private&scope=im%3Amessage%3Asend_as_bot"));
        for req in &requests[1..] {
            assert!(req.contains("Authorization: Bearer token-private\r\n"));
            let v: Value = serde_json::from_str(req.split("\r\n\r\n").nth(1).unwrap()).unwrap();
            assert_eq!(v["receive_id"], "ou_self");
            assert_eq!(v["msg_type"], "interactive");
            assert!(!v.to_string().contains("secret-private"));
        }
    }
    #[tokio::test]
    async fn feishu_binding_changed_during_token_fetch_does_not_send_a_message() {
        let (client, task) = server(vec![(200, token_response())]).await;
        let result =
            client.send(&binding(), card("test", "safe", "mac", None, CardContext::Message), "test", || false).await;
        assert!(result.unwrap_err().to_string().contains("已取消"));
        assert_eq!(task.await.unwrap().len(), 1);
        assert!(client.cache.lock().await.is_none());
    }

    #[tokio::test]
    async fn feishu_send_errors_keep_platform_details_private_and_explain_approval_prerequisites() {
        let (client, task) =
            server(vec![(200, token_response()), (400, json!({"code":230006,"msg":"secret-private token-private"}))])
                .await;
        let error = client
            .send(&binding(), card("test", "safe", "mac", None, CardContext::Message), "test", || true)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("230006") && error.contains("机器人能力") && error.contains("发布"));
        assert!(!error.contains("private"));
        task.await.unwrap();
        assert!(check_api(400, &json!({"code":20069})).unwrap_err().to_string().contains("审批"));
    }
}
