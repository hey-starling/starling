//! Short invites hosted beside a team's own relay. The server stores an encrypted ticket; only the URL fragment
//! holds the decryption key. Resolving a link restores the existing ticket and uses the unchanged join protocol.

use crate::{
    network::{http, team::Ticket},
    util,
};
use anyhow::{Context, Result, anyhow, bail};
use data_encoding::BASE64URL_NOPAD;
use iroh::RelayUrl;
use ring::{aead, digest};
use serde::{Deserialize, Serialize};
use std::time::Duration;

const VERSION: u8 = 1;
const AAD: &[u8] = b"peerly short invite v1";
const MAX_PAYLOAD: usize = 4096;
const MAX_RESPONSE: usize = 8192;
const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_TTL: i64 = 30 * 86_400;

#[derive(Serialize, Deserialize)]
pub struct Published {
    pub ticket: String,
    pub url: String,
    pub expires_at: i64,
    /// Missing in older caches: still usable, but refreshed on the next explicit request.
    #[serde(default)]
    pub refresh_at: i64,
}

impl Published {
    pub fn should_refresh(&self) -> bool {
        self.refresh_at <= now()
    }

    /// Address hints can age, but newly selected peers must be reachable through a freshly published ticket.
    pub fn usable_for(&self, ticket: &str) -> bool {
        let Ok(old) = Ticket::decode(&self.ticket) else { return false };
        let Ok(current) = Ticket::decode(ticket) else { return false };
        let Ok(link) = parse(&self.url) else { return false };
        self.expires_at > now()
            && old.team == current.team
            && old.secret == current.secret
            && current.peers.iter().all(|peer| old.peers.contains(peer))
            && current.relay.as_deref().and_then(|r| origin(r).ok()).as_deref() == Some(link.origin.as_str())
            && old.relay.as_deref().and_then(|r| origin(r).ok()).as_deref() == Some(link.origin.as_str())
    }
}

struct Link {
    origin: String,
    id: String,
    key: [u8; 16],
}

#[derive(Deserialize)]
struct Stored {
    payload: String,
    expires_at: i64,
}

#[derive(Deserialize)]
struct Created {
    id: String,
    expires_at: i64,
}

fn now() -> i64 {
    util::now_ms() / 1000
}

/// Refresh during the last 10% of the remaining lifetime, at most one hour before expiry.
fn refresh_at(expires_at: i64, published_at: i64) -> i64 {
    expires_at - ((expires_at - published_at).max(0) / 10).min(3600)
}

fn checked_url(text: &str) -> Result<RelayUrl> {
    if text.len() > 2048 || text.chars().any(|c| c.is_whitespace() || c == '\\') {
        bail!("invalid short invite URL");
    }
    let url: RelayUrl = text.parse().map_err(|_| anyhow!("invalid short invite URL"))?;
    let local = cfg!(debug_assertions)
        && url.scheme() == "http"
        && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    if (url.scheme() != "https" && !local)
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
    {
        bail!("short invite links require HTTPS and no credentials or query");
    }
    if crate::network::relay::is_official(&url) {
        bail!("this invite uses a retired public relay; ask for a new link on relay.maxgent.cc");
    }
    Ok(url)
}

fn origin(relay: &str) -> Result<String> {
    let url = checked_url(relay)?;
    if url.fragment().is_some() {
        bail!("invalid relay URL for short invites");
    }
    Ok(url.origin().ascii_serialization())
}

fn token(text: &str) -> Result<[u8; 16]> {
    BASE64URL_NOPAD
        .decode(text.as_bytes())
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| anyhow!("damaged short invite link (copy the complete link, including #)"))
}

fn parse(text: &str) -> Result<Link> {
    let url = checked_url(text.trim())?;
    let id = url.path().strip_prefix("/join/").ok_or_else(|| anyhow!("not a short invite link"))?;
    token(id)?;
    let key = token(url.fragment().unwrap_or_default())?;
    Ok(Link { origin: url.origin().ascii_serialization(), id: id.into(), key })
}

pub fn is_link(text: &str) -> bool {
    parse(text).is_ok()
}

fn cipher(key: &[u8; 16]) -> Result<aead::LessSafeKey> {
    aead::UnboundKey::new(&aead::AES_128_GCM, key)
        .map(aead::LessSafeKey::new)
        .map_err(|_| anyhow!("could not prepare invite encryption"))
}

fn seal(ticket: &str) -> Result<([u8; 16], Vec<u8>)> {
    let mut key = [0; 16];
    let mut nonce = [0; 12];
    getrandom::fill(&mut key)?;
    getrandom::fill(&mut nonce)?;
    let mut body = ticket.as_bytes().to_vec();
    cipher(&key)?
        .seal_in_place_append_tag(aead::Nonce::assume_unique_for_key(nonce), aead::Aad::from(AAD), &mut body)
        .map_err(|_| anyhow!("could not encrypt invite"))?;
    let mut payload = vec![VERSION];
    payload.extend(nonce);
    payload.extend(body);
    if payload.len() > MAX_PAYLOAD {
        bail!("the invite is too large for a short link");
    }
    Ok((key, payload))
}

fn open(key: &[u8; 16], payload: &[u8]) -> Result<String> {
    if !(30..=MAX_PAYLOAD).contains(&payload.len()) || payload[0] != VERSION {
        bail!("damaged short invite payload");
    }
    let nonce: [u8; 12] = payload[1..13].try_into().expect("checked size");
    let mut body = payload[13..].to_vec();
    let key = cipher(key)?;
    let text = key
        .open_in_place(aead::Nonce::assume_unique_for_key(nonce), aead::Aad::from(AAD), &mut body)
        .map_err(|_| anyhow!("short invite authentication failed (copy the complete link)"))?;
    String::from_utf8(text.to_vec()).map_err(|_| anyhow!("damaged short invite ticket"))
}

fn id(payload: &[u8]) -> String {
    BASE64URL_NOPAD.encode(&digest::digest(&digest::SHA256, payload).as_ref()[..16])
}

fn check_expiry(expires_at: i64) -> Result<()> {
    let now = now();
    if expires_at <= now {
        bail!("this short invite expired; ask for a new team link");
    }
    if expires_at > now + MAX_TTL + 300 {
        bail!("invalid short invite expiry");
    }
    Ok(())
}

/// Publishing is optional: callers retain the long link if this relay has no invite service or it is unavailable.
pub async fn publish(relay: &str, ticket: &str) -> Result<Published> {
    let base = origin(relay)?;
    let decoded = Ticket::decode(ticket)?;
    if decoded.relay.as_deref().and_then(|r| origin(r).ok()).as_deref() != Some(base.as_str()) {
        bail!("the invite belongs to a different relay");
    }
    let (key, payload) = seal(ticket)?;
    let expected = id(&payload);
    let body = serde_json::to_vec(&serde_json::json!({"payload": BASE64URL_NOPAD.encode(&payload)}))?;
    let (status, body) = http::request(&format!("{base}/invites"), Some(&body), MAX_RESPONSE, TIMEOUT).await?;
    if status != 200 {
        bail!("the relay's invite service returned HTTP {status}");
    }
    let made: Created = serde_json::from_slice(&body).context("invalid response from the invite service")?;
    if made.id != expected {
        bail!("the invite service returned a different payload ID");
    }
    check_expiry(made.expires_at)?;
    Ok(Published {
        ticket: ticket.into(),
        url: format!("{base}/join/{expected}#{}", BASE64URL_NOPAD.encode(&key)),
        expires_at: made.expires_at,
        refresh_at: refresh_at(made.expires_at, now()),
    })
}

/// Old tickets, long links and four-word codes pass through unchanged. The decryption key stays out of HTTP.
pub async fn resolve(text: &str) -> Result<String> {
    let trimmed = text.trim();
    let is_url = trimmed.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://"))
        || trimmed.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://"));
    let link = match parse(trimmed) {
        Ok(link) => link,
        Err(_) if Ticket::is_ticket(trimmed) || !is_url => return Ok(text.into()),
        Err(error) => return Err(error),
    };
    let (status, body) =
        http::request(&format!("{}/invites/{}", link.origin, link.id), None, MAX_RESPONSE, TIMEOUT).await?;
    if status == 404 || status == 410 {
        bail!("this short invite expired or was removed; ask for a new team link");
    }
    if status != 200 {
        bail!("the relay's invite service returned HTTP {status}; try again or ask for the full invite");
    }
    let stored: Stored = serde_json::from_slice(&body).context("invalid response from the invite service")?;
    check_expiry(stored.expires_at)?;
    let payload =
        BASE64URL_NOPAD.decode(stored.payload.as_bytes()).map_err(|_| anyhow!("damaged short invite payload"))?;
    if payload.len() > MAX_PAYLOAD || id(&payload) != link.id {
        bail!("the short invite payload does not match its link");
    }
    let ticket = open(&link.key, &payload)?;
    let decoded = Ticket::decode(&ticket)?;
    if decoded.relay.as_deref().and_then(|r| origin(r).ok()).as_deref() != Some(link.origin.as_str()) {
        bail!("the short invite belongs to a different relay");
    }
    Ok(ticket)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ticket(relay: &str) -> String {
        Ticket {
            team: "00112233445566778899aabbccddeeff".into(),
            name: "test team".into(),
            secret: "ffeeddccbbaa99887766554433221100".into(),
            relay: Some(relay.into()),
            hint_relay: None,
            hint_ips: vec![],
            peers: vec![iroh::SecretKey::generate().public()],
        }
        .encode()
    }

    #[test]
    fn encrypted_tickets_authenticate_and_links_are_strict() {
        let ticket = ticket("https://relay.example.com");
        let (key, mut payload) = seal(&ticket).unwrap();
        assert_eq!(open(&key, &payload).unwrap(), ticket);
        assert!(!payload.windows(ticket.len()).any(|p| p == ticket.as_bytes()));
        assert!(open(&[0; 16], &payload).is_err());
        let original_id = id(&payload);
        let last = payload.len() - 1;
        payload[last] ^= 1;
        assert_ne!(id(&payload), original_id);
        assert!(open(&key, &payload).is_err());
        let url = format!("https://relay.example.com/join/{original_id}#{}", BASE64URL_NOPAD.encode(&key));
        assert!(is_link(&url));
        assert!(url.len() < 100);
        for invalid in [
            url.replace("https:", "http:"),
            url.replace("relay.example.com", "user@relay.example.com"),
            url.replace("/join/", "/other/"),
            url.replace('#', "?x=#"),
            url.split('#').next().unwrap().into(),
            format!("{url}more"),
        ] {
            assert!(!is_link(&invalid));
        }
    }

    #[test]
    fn refresh_window_fits_short_lifetimes_and_is_capped_for_long_ones() {
        let published_at = 1000;
        for ttl in 1..10 {
            assert_eq!(refresh_at(published_at + ttl, published_at), published_at + ttl);
        }
        assert_eq!(refresh_at(published_at + 1800, published_at), published_at + 1620);
        assert_eq!(refresh_at(published_at + MAX_TTL, published_at), published_at + MAX_TTL - 3600);
    }

    #[test]
    fn cache_rejects_rotation_relay_changes_and_expiry() {
        let relay = "https://relay.example.com";
        let ticket = ticket(relay);
        let (key, payload) = seal(&ticket).unwrap();
        let mut cache = Published {
            ticket: ticket.clone(),
            url: format!("{relay}/join/{}#{}", id(&payload), BASE64URL_NOPAD.encode(&key)),
            expires_at: now() + MAX_TTL,
            refresh_at: now() + MAX_TTL - 3600,
        };
        assert!(cache.usable_for(&ticket));
        assert!(!cache.should_refresh());
        cache.refresh_at = now();
        assert!(cache.should_refresh());
        assert!(cache.usable_for(&ticket));
        let mut changed = Ticket::decode(&ticket).unwrap();
        changed.name = "new name".into();
        changed.hint_ips.push("192.168.0.1:1234".parse().unwrap());
        assert!(cache.usable_for(&changed.encode()));
        changed.peers.push(iroh::SecretKey::generate().public());
        assert!(!cache.usable_for(&changed.encode()));
        changed.peers.pop();
        changed.secret = "11111111111111111111111111111111".into();
        assert!(!cache.usable_for(&changed.encode()));
        changed = Ticket::decode(&ticket).unwrap();
        changed.relay = Some("https://other.example.com".into());
        assert!(!cache.usable_for(&changed.encode()));
        cache.expires_at = now();
        assert!(!cache.usable_for(&ticket));
    }

    #[tokio::test]
    async fn old_invites_do_not_contact_a_service() {
        let raw = ticket("https://relay.example.com");
        for input in [
            raw.clone(),
            crate::network::invite::join_url(&raw),
            format!("https://reasonmachines.com/network/join/#{raw}"),
            "plum-tiger-lake-orbit".into(),
        ] {
            assert_eq!(resolve(&input).await.unwrap(), input);
        }
    }

    #[tokio::test]
    async fn retired_short_invites_are_rejected_before_http() {
        for host in ["reasonmachines.com", "relay-sfo1.compute.reasonmachines.com", "use1-1.relay.n0.iroh.link."] {
            let url = format!("https://{host}/join/AAAAAAAAAAAAAAAAAAAAAA#AAAAAAAAAAAAAAAAAAAAAA");
            let error = resolve(&url).await.unwrap_err().to_string();
            assert!(error.contains("retired public relay"), "{error}");
            assert!(!is_link(&url));
        }
    }

    #[tokio::test]
    async fn real_service_round_trip_keeps_the_key_out_of_requests() {
        use std::{
            io::{BufRead, Read, Write},
            net::TcpListener,
            sync::{Arc, Mutex},
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let relay = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let requests = seen.clone();
        let thread = std::thread::spawn(move || {
            let mut record = serde_json::Value::Null;
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                let mut head = String::new();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    head.push_str(&line);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = n.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                requests.lock().unwrap().push((head.clone(), body.clone()));
                let response = if head.starts_with("POST ") {
                    record = serde_json::from_slice(&body).unwrap();
                    let bytes = BASE64URL_NOPAD.decode(record["payload"].as_str().unwrap().as_bytes()).unwrap();
                    record["expires_at"] = (now() + MAX_TTL).into();
                    serde_json::json!({"id": id(&bytes), "expires_at": now() + MAX_TTL})
                } else {
                    record.clone()
                };
                let body = response.to_string();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .unwrap();
            }
        });
        let ticket = ticket(&relay);
        let published = publish(&relay, &ticket).await.unwrap();
        assert!(published.usable_for(&ticket));
        assert_eq!(resolve(&published.url).await.unwrap(), ticket);
        thread.join().unwrap();
        let key = published.url.split('#').next_back().unwrap();
        for (head, body) in seen.lock().unwrap().iter() {
            assert!(!head.contains(key));
            assert!(!String::from_utf8_lossy(body).contains(key));
            assert!(!String::from_utf8_lossy(body).contains(&ticket));
        }
    }
}
