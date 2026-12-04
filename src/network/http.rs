//! Small, bounded HTTPS requests through the system's curl, using its certificate store and proxy settings.

use anyhow::{Context, Result, anyhow, bail};
use iroh::RelayUrl;
use std::{process::Stdio, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn curl_args(url: &str, post: bool, timeout: Duration) -> Result<Vec<String>> {
    let url: RelayUrl = url.parse().map_err(|_| anyhow!("invalid HTTPS URL"))?;
    if url.host_str().is_none() || !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        bail!("an HTTPS URL must have a host and no credentials or fragment");
    }
    let loopback = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    let proto = match url.scheme() {
        "https" => "=https",
        "http" if cfg!(debug_assertions) && loopback => "=http",
        _ => bail!("only HTTPS URLs are allowed"),
    };
    if timeout.is_zero() {
        bail!("an HTTP request needs a nonzero timeout");
    }
    let mut args = [
        "-q",
        "-sS",
        "--globoff",
        "--proto",
        proto,
        "--max-redirs",
        "0",
        "--max-time",
        &timeout.as_secs_f64().to_string(),
        "--write-out",
        "%{http_code}",
    ]
    .map(String::from)
    .to_vec();
    if post {
        args.extend(["--header", "Content-Type: application/json", "--data-binary", "@-"].map(String::from));
    }
    args.extend(["--url".to_string(), url.to_string()]);
    Ok(args)
}

/// GET, or POST JSON from `body`, without redirects. The response body is capped even if it is chunked.
/// Errors omit the URL and curl's stderr: either can contain an invitation or credentials.
pub async fn request(url: &str, body: Option<&[u8]>, max_bytes: usize, timeout: Duration) -> Result<(u16, Vec<u8>)> {
    execute(curl_args(url, body.is_some(), timeout)?, body, max_bytes, timeout).await
}

/// Form/JSON requests with private headers and body passed through stdin, never process arguments.
pub async fn post(
    url: &str,
    body: &str,
    content_type: &str,
    bearer: Option<&str>,
    max_bytes: usize,
    timeout: Duration,
) -> Result<(u16, Vec<u8>)> {
    let mut args = curl_args(url, false, timeout)?;
    args.extend(["--config".into(), "-".into()]);
    let input = private_config(body, content_type, bearer)?;
    execute(args, Some(input.as_bytes()), max_bytes, timeout).await
}

fn private_config(body: &str, content_type: &str, bearer: Option<&str>) -> Result<String> {
    anyhow::ensure!(
        matches!(content_type, "application/json" | "application/x-www-form-urlencoded"),
        "unsupported HTTP content type"
    );
    if let Some(token) = bearer {
        anyhow::ensure!(
            !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\'),
            "invalid HTTP authorization"
        );
    }
    anyhow::ensure!(!body.contains('\0'), "invalid HTTP body");
    let quote = |s: &str| {
        s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\r', "\\r").replace('\t', "\\t")
    };
    let mut config = format!("header = \"Content-Type: {content_type}\"\ndata-raw = \"{}\"\n", quote(body));
    if let Some(token) = bearer {
        config.push_str(&format!("header = \"Authorization: Bearer {token}\"\n"));
    }
    Ok(config)
}

async fn execute(
    args: Vec<String>,
    body: Option<&[u8]>,
    max_bytes: usize,
    timeout: Duration,
) -> Result<(u16, Vec<u8>)> {
    let cap = max_bytes.checked_add(4).ok_or_else(|| anyhow!("HTTP response limit is too large"))?;
    let mut curl = tokio::process::Command::new("curl")
        .args(args)
        .stdin(if body.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("could not start curl for the HTTPS request")?;
    let mut stdout = curl.stdout.take().expect("piped").take(cap as u64);
    tokio::time::timeout(timeout, async {
        if let Some(body) = body {
            let mut stdin = curl.stdin.take().expect("piped");
            stdin.write_all(body).await.context("could not send the HTTP request body")?;
        }
        // Three status digits, and one byte more to detect a body beyond the limit.
        let mut received = Vec::new();
        stdout.read_to_end(&mut received).await.context("could not read the HTTP response")?;
        if received.len() > max_bytes + 3 {
            bail!("HTTP response stopped past {max_bytes} bytes");
        }
        let status = curl.wait().await.context("could not wait for the HTTPS request")?;
        if !status.success() {
            bail!("HTTPS request failed (curl exit code {})", status.code().unwrap_or(-1));
        }
        if received.len() < 3 {
            bail!("the HTTP response has no status code");
        }
        let code = received.split_off(received.len() - 3);
        let code: u16 = std::str::from_utf8(&code)
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|n| (100..=599).contains(n))
            .ok_or_else(|| anyhow!("the HTTP response has an invalid status code"))?;
        Ok((code, received))
    })
    .await
    .map_err(|_| anyhow!("the HTTPS request timed out"))?
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) async fn serve(status: &'static str, body: Vec<u8>) -> (String, tokio::task::JoinHandle<Vec<u8>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/invites", listener.local_addr().unwrap());
        let served = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut received = Vec::new();
            let header_end = loop {
                let mut bytes = [0u8; 1024];
                let n = stream.read(&mut bytes).await.unwrap();
                assert_ne!(n, 0);
                received.extend_from_slice(&bytes[..n]);
                if let Some(at) = received.windows(4).position(|p| p == b"\r\n\r\n") {
                    break at + 4;
                }
                assert!(received.len() < 16384);
            };
            let headers = String::from_utf8_lossy(&received[..header_end]).to_ascii_lowercase();
            let length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: ").and_then(|s| s.parse::<usize>().ok()))
                .unwrap_or(0);
            while received.len() < header_end + length {
                let mut bytes = [0u8; 1024];
                let n = stream.read(&mut bytes).await.unwrap();
                assert_ne!(n, 0);
                received.extend_from_slice(&bytes[..n]);
            }
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nLocation: http://127.0.0.1:1/never\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.write_all(&body).await;
            received
        });
        (url, served)
    }

    #[test]
    fn ignores_curlrc_and_requires_https_without_credentials() {
        let args = curl_args("https://example.com/invites", true, Duration::from_secs(2)).unwrap();
        assert_eq!(args[0], "-q");
        assert!(args.windows(2).any(|w| w == ["--proto", "=https"]));
        assert!(args.windows(2).any(|w| w == ["--max-redirs", "0"]));
        assert!(args.windows(2).any(|w| w == ["--data-binary", "@-"]));
        assert!(!args.iter().any(|a| a == "-L" || a == "--location"));
        for bad in [
            "--config=secrets",
            "http://example.com/",
            "http://127.0.0.1.example.com/",
            "https://user:secret@example.com/",
            "https://example.com/#secret",
            "file:///etc/passwd",
        ] {
            let err = curl_args(bad, false, Duration::from_secs(2)).unwrap_err().to_string();
            assert!(!err.contains(bad));
        }
        for local in ["http://127.0.0.1/", "http://localhost/", "http://[::1]/"] {
            assert!(curl_args(local, false, Duration::from_secs(2)).is_ok());
        }
    }

    #[tokio::test]
    async fn posts_the_exact_body_and_returns_http_errors_without_redirects() {
        let posted = br#"{"payload":"sensitive"}"#;
        let (url, served) = serve("200 OK", b"published".to_vec()).await;
        let (status, body) = request(&url, Some(posted), 64, Duration::from_secs(3)).await.unwrap();
        assert_eq!((status, body.as_slice()), (200, b"published".as_slice()));
        let received = served.await.unwrap();
        assert!(received.starts_with(b"POST /invites HTTP/1.1\r\n"));
        assert!(String::from_utf8_lossy(&received).contains("Content-Type: application/json\r\n"));
        assert!(received.ends_with(posted));
        for (line, expected) in [("404 Missing", 404), ("302 Found", 302)] {
            let (url, served) = serve(line, b"no".to_vec()).await;
            assert_eq!(request(&url, None, 64, Duration::from_secs(3)).await.unwrap(), (expected, b"no".to_vec()));
            served.await.unwrap();
        }
    }

    #[tokio::test]
    async fn private_headers_and_form_body_are_sent_exactly_without_argument_exposure() {
        let body = "device_code=private%2Bcode&action=poll";
        let (url, served) = serve("200 OK", b"ok".to_vec()).await;
        post(&url, body, "application/x-www-form-urlencoded", Some("token-private"), 64, Duration::from_secs(3))
            .await
            .unwrap();
        let got = String::from_utf8(served.await.unwrap()).unwrap();
        assert!(got.ends_with(body));
        assert!(got.contains("Authorization: Bearer token-private\r\n"));
        assert!(got.contains("Content-Type: application/x-www-form-urlencoded\r\n"));
        let args = curl_args(&url, false, Duration::from_secs(1)).unwrap();
        assert!(!args.join(" ").contains("token-private"));
        assert!(private_config("{}", "application/json", Some("bad\r\nheader: x")).is_err());
        // Quoting preserves literal slashes, quotes and newlines rather than creating curl options.
        let body = "a\\b\"c\nd\te";
        let (url, served) = serve("200 OK", b"ok".to_vec()).await;
        post(&url, body, "application/json", None, 64, Duration::from_secs(3)).await.unwrap();
        assert!(served.await.unwrap().ends_with(body.as_bytes()));
    }

    #[tokio::test]
    async fn leading_at_in_private_post_body_never_reads_local_files() {
        let secret = std::env::temp_dir().join(format!("rn-http-at-{}", ulid::Ulid::generate()));
        std::fs::write(&secret, "LOCAL_SECRET_NEVER_SEND").unwrap();
        let body = format!("@{}", secret.display());
        let cfg = private_config(&body, "application/json", None).unwrap();
        assert!(cfg.contains("data-raw = "), "{cfg}");
        assert!(!cfg.contains("data-binary"), "{cfg}");
        let (url, served) = serve("200 OK", b"ok".to_vec()).await;
        post(&url, &body, "application/json", None, 64, Duration::from_secs(3)).await.unwrap();
        let got = String::from_utf8(served.await.unwrap()).unwrap();
        let _ = std::fs::remove_file(&secret);
        assert!(got.ends_with(&body), "expected literal @path body, got: {got}");
        assert!(!got.contains("LOCAL_SECRET_NEVER_SEND"), "curl read local file from @-prefixed body: {got}");
    }

    #[tokio::test]
    async fn caps_the_response_and_request_duration() {
        let (url, served) = serve("200 OK", vec![b'x'; 10000]).await;
        let err = request(&url, None, 20, Duration::from_secs(3)).await.unwrap_err().to_string();
        assert!(err.contains("stopped past 20 bytes"), "{err}");
        served.await.unwrap();
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/invites", silent.local_addr().unwrap());
        let start = std::time::Instant::now();
        assert!(request(&url, None, 64, Duration::from_millis(150)).await.is_err());
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
