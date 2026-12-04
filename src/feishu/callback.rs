//! Feishu long-connection transport, following oapi-sdk-go v3.12.2 (db9f52d0), `ws/`.
//! One session per call. The daemon owns reconnecting and handling the authenticated callback.
use super::{LIMIT, TIMEOUT};
use crate::{config::Feishu, network::http};
use anyhow::{Result, anyhow, bail, ensure};
use data_encoding::BASE64;
use futures_lite::StreamExt;
use futures_util::SinkExt;
use iroh::RelayUrl;
use prost::Message as _;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashMap, future::Future, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    time::{Instant, sleep_until, timeout},
};
use tokio_websockets::{ClientBuilder, Limits, Message, WebSocketStream};

const BOOTSTRAP: &str = "https://open.feishu.cn/callback/ws/endpoint";
const FRAME_LIMIT: usize = 256 * 1024;
const FRAGMENT_GROUP_LIMIT: usize = 16;
const FRAGMENT_COUNT_LIMIT: usize = 32;
const FRAGMENT_TTL: Duration = Duration::from_secs(5);
const DEFAULT_PING: Duration = Duration::from_secs(120);
const HANDLE_LIMIT: Duration = Duration::from_secs(2);
const WRITE_LIMIT: Duration = Duration::from_millis(500);
const CONTROL: i32 = 0;
const DATA: i32 = 1;

pub(crate) struct CardAction {
    pub event_id: String,
    pub app_id: String,
    pub operator_open_id: String,
    pub open_message_id: String,
    pub value: Value,
}

#[derive(Deserialize)]
struct Bootstrap {
    code: i64,
    data: Option<Endpoint>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Endpoint {
    #[serde(rename = "URL")]
    url: String,
    client_config: Option<ClientConfig>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ClientConfig {
    ping_interval: Option<u64>,
}

impl ClientConfig {
    fn ping_interval(&self) -> Option<Duration> {
        self.ping_interval.filter(|seconds| (1..=600).contains(seconds)).map(Duration::from_secs)
    }
}

async fn bootstrap(binding: &Feishu) -> Result<(RelayUrl, i32, Duration)> {
    let request = json!({"AppID": binding.app_id, "AppSecret": binding.app_secret, "ClientAssertion": ""});
    let (status, body) = http::post(BOOTSTRAP, &request.to_string(), "application/json", None, LIMIT, TIMEOUT)
        .await
        .map_err(|_| anyhow!("飞书回调连接地址请求失败"))?;
    ensure!(status == 200, "飞书回调连接地址请求失败（HTTP {status}）");
    let bootstrap: Bootstrap = serde_json::from_slice(&body).map_err(|_| anyhow!("飞书回调连接地址响应无效"))?;
    ensure!(bootstrap.code == 0, "飞书回调连接地址请求被拒绝（代码 {}）", bootstrap.code);
    let endpoint = bootstrap.data.ok_or_else(|| anyhow!("飞书没有返回回调连接地址"))?;
    let url: RelayUrl = endpoint.url.parse().map_err(|_| anyhow!("飞书回调连接地址无效"))?;
    let service = endpoint_service(&url).ok_or_else(|| anyhow!("飞书回调连接地址无效"))?;
    let ping = endpoint.client_config.and_then(|config| config.ping_interval()).unwrap_or(DEFAULT_PING);
    Ok((url, service, ping))
}

fn endpoint_service(url: &RelayUrl) -> Option<i32> {
    if url.scheme() != "wss"
        || !url.host_str().is_some_and(|host| host == "feishu.cn" || host.ends_with(".feishu.cn"))
        || url.port().is_some_and(|port| port != 443)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let mut services = url.query_pairs().filter(|(key, _)| key == "service_id");
    let service = services.next()?.1.parse().ok()?;
    services.next().is_none().then_some(service)
}

/// Callback work must fit the Feishu acknowledgement window. The returned JSON is the callback response.
pub(crate) async fn run<F>(binding: &Feishu, mut on_event: impl FnMut(CardAction) -> F) -> Result<()>
where
    F: Future<Output = Value> + Send,
{
    let (url, service, mut ping_interval) = bootstrap(binding).await?;
    let builder = ClientBuilder::new()
        .uri(url.as_str())
        .map_err(|_| anyhow!("飞书回调连接地址无效"))?
        .limits(Limits::default().max_payload_len(Some(FRAME_LIMIT)));
    // The URL includes a connection ticket, and handshake errors can include its request or response.
    let (mut socket, _) = timeout(TIMEOUT, builder.connect())
        .await
        .map_err(|_| anyhow!("飞书回调连接超时"))?
        .map_err(|_| anyhow!("飞书回调连接失败"))?;

    let mut next_ping = Instant::now();
    let mut read_deadline = Instant::now() + pong_wait(ping_interval);
    let mut fragments = Fragments::default();
    loop {
        let message = tokio::select! {
            _ = sleep_until(next_ping) => {
                send(&mut socket, Frame::ping(service)).await?;
                next_ping = Instant::now() + ping_interval;
                continue;
            }
            _ = sleep_until(read_deadline) => bail!("飞书回调连接心跳超时"),
            message = socket.next() => message,
        };
        let Some(Ok(message)) = message else { bail!("飞书回调连接已断开") };
        read_deadline = Instant::now() + pong_wait(ping_interval);
        if !message.is_binary() {
            continue;
        }
        let Ok(mut frame) = Frame::decode(message.as_payload().as_ref()) else { continue };
        match (frame.method, frame.header("type")) {
            (CONTROL, Some("pong")) => {
                if let Some(interval) = serde_json::from_slice::<ClientConfig>(&frame.payload)
                    .ok()
                    .and_then(|config| config.ping_interval())
                {
                    ping_interval = interval;
                    read_deadline = Instant::now() + pong_wait(ping_interval);
                    next_ping = Instant::now() + ping_interval;
                }
            }
            (DATA, Some("event")) => {
                let Some(payload) = fragments.take(&mut frame) else { continue };
                let started = Instant::now();
                let reply = if let Some(action) = card_action(&payload) {
                    timeout(HANDLE_LIMIT, on_event(action))
                        .await
                        .unwrap_or_else(|_| json!({"toast":{"type":"error","content":"源 Mac 未及时响应，请稍后重试"}}))
                } else {
                    json!({})
                };
                send(&mut socket, frame.ack(reply, started.elapsed())).await?;
            }
            _ => {}
        }
    }
}

fn pong_wait(ping_interval: Duration) -> Duration {
    ping_interval * 2 + Duration::from_secs(5)
}

async fn send<S: AsyncRead + AsyncWrite + Unpin>(socket: &mut WebSocketStream<S>, frame: Frame) -> Result<()> {
    timeout(WRITE_LIMIT, socket.send(Message::binary(frame.encode_to_vec())))
        .await
        .map_err(|_| anyhow!("飞书回调连接写入超时"))?
        .map_err(|_| anyhow!("飞书回调连接写入失败"))
}

fn card_action(payload: &[u8]) -> Option<CardAction> {
    let payload: Value = serde_json::from_slice(payload).ok()?;
    let string = |field| payload.pointer(field)?.as_str().filter(|value| !value.is_empty());
    if string("/header/event_type")? != "card.action.trigger" {
        return None;
    }
    let value = payload.pointer("/event/action/value")?.as_object()?;
    Some(CardAction {
        event_id: string("/header/event_id")?.to_owned(),
        app_id: string("/header/app_id")?.to_owned(),
        operator_open_id: string("/event/operator/open_id")?.to_owned(),
        open_message_id: string("/event/context/open_message_id")?.to_owned(),
        value: Value::Object(value.clone()),
    })
}

// pbbp2.Header and Frame. Required fields are emitted even when a heartbeat uses zero values.
#[derive(Clone, PartialEq, prost::Message)]
struct Header {
    #[prost(string, required, tag = "1")]
    key: String,
    #[prost(string, required, tag = "2")]
    value: String,
}

#[derive(Clone, PartialEq, prost::Message)]
struct Frame {
    #[prost(uint64, required, tag = "1")]
    seq_id: u64,
    #[prost(uint64, required, tag = "2")]
    log_id: u64,
    #[prost(int32, required, tag = "3")]
    service: i32,
    #[prost(int32, required, tag = "4")]
    method: i32,
    #[prost(message, repeated, tag = "5")]
    headers: Vec<Header>,
    #[prost(string, tag = "6")]
    payload_encoding: String,
    #[prost(string, tag = "7")]
    payload_type: String,
    #[prost(bytes = "vec", tag = "8")]
    payload: Vec<u8>,
    #[prost(string, tag = "9")]
    log_id_new: String,
}

impl Frame {
    fn header(&self, key: &str) -> Option<&str> {
        self.headers.iter().find(|header| header.key == key).map(|header| header.value.as_str())
    }

    fn ping(service: i32) -> Self {
        Self {
            service,
            method: CONTROL,
            headers: vec![Header { key: "type".into(), value: "ping".into() }],
            ..Default::default()
        }
    }

    fn ack(mut self, reply: Value, elapsed: Duration) -> Self {
        self.headers.push(Header { key: "biz_rt".into(), value: elapsed.as_millis().to_string() });
        // The SDK encodes Response.Data as Go []byte, so the nested JSON is base64 rather than an object.
        self.payload = json!({"code":200,"headers":null,"data":BASE64.encode(reply.to_string().as_bytes())})
            .to_string()
            .into_bytes();
        self
    }
}

#[derive(Default)]
struct Fragments(HashMap<String, FragmentGroup>);

struct FragmentGroup {
    expires: Instant,
    parts: Vec<Option<Vec<u8>>>,
    bytes: usize,
    remaining: usize,
}

impl Fragments {
    fn take(&mut self, frame: &mut Frame) -> Option<Vec<u8>> {
        let sum: usize = frame.header("sum").unwrap_or("1").parse().ok()?;
        let seq: usize = frame.header("seq").unwrap_or("0").parse().ok()?;
        if sum == 1 && seq == 0 {
            return Some(std::mem::take(&mut frame.payload));
        }
        if !(2..=FRAGMENT_COUNT_LIMIT).contains(&sum) || seq >= sum {
            return None;
        }
        let id = frame.header("message_id").filter(|id| !id.is_empty() && id.len() <= 128)?.to_owned();
        let now = Instant::now();
        self.0.retain(|_, group| group.expires > now);
        if self.0.len() >= FRAGMENT_GROUP_LIMIT && !self.0.contains_key(&id) {
            return None;
        }
        let group = self.0.entry(id.clone()).or_insert_with(|| FragmentGroup {
            expires: now + FRAGMENT_TTL,
            parts: vec![None; sum],
            bytes: 0,
            remaining: sum,
        });
        if group.parts.len() != sum || group.parts[seq].is_some() {
            return None;
        }
        group.bytes += frame.payload.len();
        if group.bytes > FRAME_LIMIT {
            self.0.remove(&id);
            return None;
        }
        group.parts[seq] = Some(std::mem::take(&mut frame.payload));
        group.remaining -= 1;
        if group.remaining != 0 {
            return None;
        }
        let group = self.0.remove(&id)?;
        let mut payload = Vec::with_capacity(group.bytes);
        for part in group.parts.into_iter().flatten() {
            payload.extend(part);
        }
        Some(payload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card_event() -> Value {
        json!({
            "schema":"2.0",
            "header":{"event_type":"card.action.trigger","event_id":"evt-1","app_id":"cli_test"},
            "event":{
                "operator":{"open_id":"ou_test"},
                "context":{"open_message_id":"om_test"},
                "action":{"tag":"button","value":{"kind":"open_original","message_id":"message"}}
            }
        })
    }

    #[test]
    fn ping_has_the_sdk_wire_tags_including_required_zeros() {
        let bytes = b"\x08\x00\x10\x00\x18\x11\x20\x00\x2a\x0c\x0a\x04type\x12\x04ping";
        assert_eq!(Frame::ping(17).encode_to_vec(), bytes);
        assert_eq!(Frame::decode(bytes.as_slice()).unwrap(), Frame::ping(17));
    }

    #[test]
    fn callback_ack_preserves_routing_and_encodes_callback_json_as_bytes() {
        let received = Frame {
            seq_id: 42,
            log_id: 99,
            service: 17,
            method: DATA,
            headers: vec![Header { key: "trace_id".into(), value: "trace".into() }],
            log_id_new: "new-log".into(),
            ..Default::default()
        };
        let ack = received.clone().ack(json!({}), Duration::from_millis(4));
        let ack = Frame::decode(ack.encode_to_vec().as_slice()).unwrap();
        assert_eq!((ack.seq_id, ack.log_id, ack.service, ack.method), (42, 99, 17, DATA));
        assert_eq!(ack.log_id_new, received.log_id_new);
        assert_eq!(ack.header("trace_id"), Some("trace"));
        assert_eq!(ack.header("biz_rt"), Some("4"));
        let payload: Value = serde_json::from_slice(&ack.payload).unwrap();
        assert_eq!(payload, json!({"code":200,"headers":null,"data":"e30="}));
        let toast = json!({"toast":{"type":"error","content":"error"}});
        let ack = received.ack(toast.clone(), Duration::ZERO);
        let payload: Value = serde_json::from_slice(&ack.payload).unwrap();
        let response = BASE64.decode(payload["data"].as_str().unwrap().as_bytes()).unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&response).unwrap(), toast);
    }

    #[test]
    fn extracts_only_card_action_events_with_operator_and_message_context() {
        let mut payload = card_event();
        let action = card_action(payload.to_string().as_bytes()).unwrap();
        assert_eq!(action.event_id, "evt-1");
        assert_eq!(action.app_id, "cli_test");
        assert_eq!(action.operator_open_id, "ou_test");
        assert_eq!(action.open_message_id, "om_test");
        assert_eq!(action.value["kind"], "open_original");

        payload["header"]["event_type"] = json!("im.message.receive_v1");
        assert!(card_action(payload.to_string().as_bytes()).is_none());
        payload = card_event();
        payload["event"]["context"] = Value::Null;
        assert!(card_action(payload.to_string().as_bytes()).is_none());
        payload = card_event();
        payload["event"]["operator"]["open_id"] = json!("");
        assert!(card_action(payload.to_string().as_bytes()).is_none());
    }

    fn fragment(id: &str, sum: usize, seq: usize, payload: &[u8]) -> Frame {
        Frame {
            headers: [("message_id", id.to_owned()), ("sum", sum.to_string()), ("seq", seq.to_string())]
                .map(|(key, value)| Header { key: key.into(), value })
                .into(),
            payload: payload.to_vec(),
            ..Default::default()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn fragments_reassemble_out_of_order_and_expire_with_bounds() {
        let mut fragments = Fragments::default();
        assert!(fragments.take(&mut fragment("a", 2, 1, b"second")).is_none());
        assert!(fragments.take(&mut fragment("a", 2, 1, b"duplicate")).is_none());
        assert_eq!(fragments.take(&mut fragment("a", 2, 0, b"first")), Some(b"firstsecond".to_vec()));
        assert!(fragments.0.is_empty());
        assert!(fragments.take(&mut fragment("a", FRAGMENT_COUNT_LIMIT + 1, 0, b"oversized count")).is_none());
        assert!(fragments.take(&mut fragment("a", 2, 2, b"bad sequence")).is_none());
        assert!(fragments.take(&mut fragment("a", 2, 0, &vec![b'a'; FRAME_LIMIT])).is_none());
        assert!(fragments.take(&mut fragment("a", 2, 1, b"oversized total")).is_none());
        assert!(fragments.0.is_empty());
        for id in 0..FRAGMENT_GROUP_LIMIT {
            assert!(fragments.take(&mut fragment(&id.to_string(), 2, 0, b"first")).is_none());
        }
        assert!(fragments.take(&mut fragment("not admitted", 2, 0, b"first")).is_none());
        assert_eq!(fragments.0.len(), FRAGMENT_GROUP_LIMIT);
        tokio::time::advance(FRAGMENT_TTL).await;
        assert!(fragments.take(&mut fragment("0", 2, 1, b"second")).is_none());
        assert_eq!(fragments.0.len(), 1);
    }

    #[test]
    fn endpoint_requires_tls_on_feishu_with_a_single_service_id() {
        let service = |raw: &str| endpoint_service(&raw.parse().unwrap());
        assert_eq!(service("wss://msg-frontier.feishu.cn/ws/v2?service_id=17&ticket=test"), Some(17));
        assert_eq!(service("ws://msg-frontier.feishu.cn/ws/v2?service_id=17"), None);
        assert_eq!(service("wss://feishu.cn.example/ws/v2?service_id=17"), None);
        assert_eq!(service("wss://msg-frontier.feishu.cn/ws/v2?service_id=17&service_id=18"), None);
        assert_eq!(service("wss://msg-frontier.feishu.cn/ws/v2?ticket=test"), None);
    }
}
