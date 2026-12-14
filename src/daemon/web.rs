//! Loopback-only local server for the Peerly desktop window (`/projects`). The local socket mints one-use launch
//! secrets; HTTP never exposes them.
use super::Daemon;
use crate::proto::*;
use anyhow::{Result, anyhow};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    HeaderMap, Method, Request as HttpRequest, Response, StatusCode,
    body::{Bytes, Incoming},
    header,
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde_json::json;
use std::{
    collections::HashMap,
    convert::Infallible,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::net::TcpListener;

const LAUNCH_TTL: Duration = Duration::from_secs(60);
const MAX_SESSIONS: usize = 32;
const MAX_BODY: usize = 256 * 1024;
const MAX_UPLOAD_BODY: usize = 20 * 1024 * 1024;
type HttpResponse = Response<Full<Bytes>>;

struct Session {
    csrf: String,
    /// Last successful authentication. A full table drops the session idle the longest.
    used: Instant,
}
#[derive(Default)]
struct Auth {
    launches: HashMap<String, Instant>,
    sessions: HashMap<String, Session>,
}
pub(super) struct Gui {
    origin: String,
    host: String,
    cookie: String,
    auth: Mutex<Auth>,
}

fn secret() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("browser secret: {e}"))?;
    Ok(data_encoding::HEXLOWER.encode(&bytes))
}

impl Gui {
    fn new(port: u16) -> Self {
        let host = format!("127.0.0.1:{port}");
        Self { origin: format!("http://{host}"), host, cookie: format!("reason_gui_{port}"), auth: Default::default() }
    }

    pub(super) fn url(&self) -> Result<String> {
        let token = secret()?;
        let mut auth = self.auth.lock().unwrap();
        auth.launches.retain(|_, at| at.elapsed() < LAUNCH_TTL);
        if auth.launches.len() >= 32 {
            auth.launches.clear();
        }
        auth.launches.insert(token.clone(), Instant::now());
        // Fragments never reach HTTP logs or referrers. Peerly rewrites `/` to `/projects` before loading.
        Ok(format!("{}/#token={token}", self.origin))
    }

    fn source(&self, headers: &HeaderMap, write: bool) -> bool {
        let one = |name| {
            let mut vals = headers.get_all(name).iter();
            let first = vals.next();
            if vals.next().is_some() { None } else { first.and_then(|v| v.to_str().ok()) }
        };
        if one("host") != Some(self.host.as_str()) {
            return false;
        }
        if (headers.contains_key(header::ORIGIN) || write) && one("origin") != Some(self.origin.as_str()) {
            return false;
        }
        !headers.get("sec-fetch-site").is_some_and(|v| v != "same-origin" && v != "none")
    }

    fn exchange(&self, token: &str) -> Result<Option<(String, String)>> {
        let mut auth = self.auth.lock().unwrap();
        let Some(at) = auth.launches.remove(token) else { return Ok(None) };
        if at.elapsed() >= LAUNCH_TTL {
            return Ok(None);
        }
        let (cookie, csrf) = (secret()?, secret()?);
        // The window open the longest may be the one still refreshing. Drop whichever has been idle the longest.
        while auth.sessions.len() >= MAX_SESSIONS {
            let idle = auth.sessions.iter().min_by_key(|(_, s)| s.used).map(|(key, _)| key.clone());
            let Some(idle) = idle else { break };
            auth.sessions.remove(&idle);
        }
        auth.sessions.insert(cookie.clone(), Session { csrf: csrf.clone(), used: Instant::now() });
        Ok(Some((cookie, csrf)))
    }

    fn session(&self, headers: &HeaderMap) -> Option<String> {
        let mut values = Vec::new();
        for line in headers.get_all(header::COOKIE) {
            for part in line.to_str().ok()?.split(';') {
                if let Some((name, value)) = part.trim().split_once('=')
                    && name == self.cookie
                {
                    values.push(value);
                }
            }
        }
        if values.len() != 1 {
            return None;
        }
        let mut auth = self.auth.lock().unwrap();
        let s = auth.sessions.get_mut(values[0])?;
        s.used = Instant::now();
        Some(s.csrf.clone())
    }

    async fn request<B>(&self, daemon: &Arc<Daemon>, req: HttpRequest<B>) -> HttpResponse
    where
        B: hyper::body::Body<Data = Bytes>,
        B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        let lang = daemon.lang();
        let (parts, body) = req.into_parts();
        let post = parts.method == Method::POST;
        if !self.source(&parts.headers, post) {
            return response(StatusCode::FORBIDDEN, "text/plain", lang.pick("请求来源不符", "Invalid request origin"));
        }
        if parts.uri.authority().is_some_and(|a| a.as_str() != self.host) {
            return response(StatusCode::FORBIDDEN, "text/plain", lang.pick("请求地址不符", "Invalid request host"));
        }
        match (parts.method.as_str(), parts.uri.path()) {
            ("GET", "/projects") => {
                return response(StatusCode::OK, "text/html; charset=utf-8", include_str!("gui/projects.html"));
            }
            ("GET", "/i18n.js") => {
                return response(StatusCode::OK, "text/javascript; charset=utf-8", include_str!("gui/i18n.js"));
            }
            ("GET", "/projects.js") => {
                return response(StatusCode::OK, "text/javascript; charset=utf-8", include_str!("gui/projects.js"));
            }
            ("GET", "/grok.js") => {
                return response(StatusCode::OK, "text/javascript; charset=utf-8", include_str!("gui/grok.js"));
            }
            ("GET", "/room.js") => {
                return response(StatusCode::OK, "text/javascript; charset=utf-8", include_str!("gui/room.js"));
            }
            ("GET", "/automation.js") => {
                return response(StatusCode::OK, "text/javascript; charset=utf-8", include_str!("gui/automation.js"));
            }
            ("GET", "/board.js") => {
                return response(StatusCode::OK, "text/javascript; charset=utf-8", include_str!("gui/board.js"));
            }
            ("GET", "/projects.css") => {
                return response(StatusCode::OK, "text/css; charset=utf-8", include_str!("gui/projects.css"));
            }
            ("GET", "/workflow-canvas.css") => {
                return response(StatusCode::OK, "text/css; charset=utf-8", include_str!("gui/workflow-canvas.css"));
            }
            ("GET", "/workflow-canvas.js") => {
                return response(
                    StatusCode::OK,
                    "text/javascript; charset=utf-8",
                    include_str!("gui/workflow-canvas.js"),
                );
            }
            ("GET", "/feishu.js") => {
                return response(StatusCode::OK, "text/javascript; charset=utf-8", include_str!("gui/feishu.js"));
            }
            ("GET", "/api/session") => {
                return match self.session(&parts.headers) {
                    Some(csrf) => response(StatusCode::OK, "application/json", json!({"csrf":csrf}).to_string()),
                    None => response(
                        StatusCode::UNAUTHORIZED,
                        "text/plain",
                        lang.pick(
                            concat!("请从 ", crate::brand!(), " 重新打开窗口"),
                            concat!("Please reopen the window from ", crate::brand!()),
                        ),
                    ),
                };
            }
            ("GET", path)
                if let Some((board_id, hash)) =
                    path.strip_prefix("/api/boards/").and_then(|p| p.split_once("/files/")) =>
            {
                if self.session(&parts.headers).is_none() {
                    return response(
                        StatusCode::UNAUTHORIZED,
                        "text/plain",
                        lang.pick("请重新打开窗口", "Please reopen the window"),
                    );
                }
                if !crate::files::is_hash(hash) {
                    return response(
                        StatusCode::BAD_REQUEST,
                        "text/plain",
                        lang.pick("附件哈希无效", "Invalid attachment hash"),
                    );
                }
                let missing =
                    || response(StatusCode::NOT_FOUND, "text/plain", lang.pick("找不到附件", "Attachment not found"));
                let failed = || {
                    response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "text/plain",
                        lang.pick("无法读取附件", "Cannot read attachment"),
                    )
                };
                let (attachment, blob) = match daemon.board_attachment_for_current_team(board_id, hash) {
                    Ok(Some(file)) => file,
                    Ok(None) => return missing(),
                    Err(_) => return failed(),
                };
                let bytes = match tokio::fs::read(blob).await {
                    Ok(bytes) => bytes,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return missing(),
                    Err(_) => return failed(),
                };
                return match crate::files::image_mime(&attachment.name, &bytes) {
                    Some(mime) => response(StatusCode::OK, mime, bytes),
                    None => response(
                        StatusCode::UNSUPPORTED_MEDIA_TYPE,
                        "text/plain",
                        lang.pick("不支持预览此附件", "Unsupported image format"),
                    ),
                };
            }
            _ => {}
        }
        let upload = parts.uri.path() == "/api/board-uploads";
        if !post || !(upload || matches!(parts.uri.path(), "/auth" | "/api" | "/feishu")) {
            return response(StatusCode::NOT_FOUND, "text/plain", lang.pick("找不到页面", "Page not found"));
        }
        if !upload && parts.headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()) != Some("application/json")
        {
            return response(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "text/plain",
                lang.pick("需要 JSON 请求", "JSON request required"),
            );
        }
        if parts.uri.path() != "/auth" {
            let Some(csrf) = self.session(&parts.headers) else {
                return response(
                    StatusCode::UNAUTHORIZED,
                    "text/plain",
                    lang.pick("窗口已过期，请重新打开", "Window session expired; please reopen"),
                );
            };
            let mut tokens = parts.headers.get_all("x-csrf-token").iter();
            if tokens.next().and_then(|v| v.to_str().ok()) != Some(csrf.as_str()) || tokens.next().is_some() {
                return response(
                    StatusCode::FORBIDDEN,
                    "text/plain",
                    lang.pick("防伪令牌不符，请刷新页面", "CSRF token mismatch; please refresh"),
                );
            }
        }
        let (limit, secs) = if upload { (MAX_UPLOAD_BODY, 15) } else { (MAX_BODY, 5) };
        let bytes = match tokio::time::timeout(Duration::from_secs(secs), Limited::new(body, limit).collect()).await {
            Ok(Ok(b)) => b.to_bytes(),
            _ => {
                return response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "text/plain",
                    lang.pick("请求过大或读取超时", "Request too large or timed out"),
                );
            }
        };
        if upload {
            // The header carries base64-encoded UTF-8 so screenshot names survive ASCII-only HTTP headers.
            let name = match parts.headers.get("x-file-name") {
                Some(h) => {
                    match data_encoding::BASE64.decode(h.as_bytes()).ok().and_then(|b| String::from_utf8(b).ok()) {
                        Some(name) => name,
                        None => {
                            return response(
                                StatusCode::BAD_REQUEST,
                                "text/plain",
                                lang.pick("文件名无效", "Invalid filename"),
                            );
                        }
                    }
                }
                None => String::new(),
            };
            let blobs = daemon.lock_inner().store.blobs();
            return match tokio::task::spawn_blocking(move || crate::files::stage_image(&name, &bytes, &blobs)).await {
                Ok(Ok(Some(f))) => response(
                    StatusCode::OK,
                    "application/json",
                    json!({"name": f.name, "size": f.size, "hash": f.hash}).to_string(),
                ),
                Ok(Ok(None)) => response(
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    "text/plain",
                    lang.pick("不支持此图片格式", "Unsupported image format"),
                ),
                _ => response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "text/plain",
                    lang.pick("无法保存图片", "Could not save image"),
                ),
            };
        }
        if parts.uri.path() == "/auth" {
            let token = serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()
                .and_then(|v| v.get("token")?.as_str().map(String::from));
            return match token.as_deref().map(|t| self.exchange(t)) {
                Some(Ok(Some((cookie, csrf)))) => {
                    let mut res = response(StatusCode::OK, "application/json", json!({"csrf":csrf}).to_string());
                    res.headers_mut().insert(
                        header::SET_COOKIE,
                        format!("{}={cookie}; HttpOnly; SameSite=Strict; Path=/", self.cookie).parse().unwrap(),
                    );
                    res
                }
                _ => response(
                    StatusCode::UNAUTHORIZED,
                    "text/plain",
                    lang.pick(
                        concat!("打开链接已过期或已用过，请从 ", crate::brand!(), " 重新打开"),
                        concat!("Launch link expired or already used; please reopen from ", crate::brand!()),
                    ),
                ),
            };
        }
        if parts.uri.path() == "/feishu" {
            let action = match serde_json::from_slice::<super::feishu::Action>(&bytes) {
                Ok(a) => a,
                Err(_) => {
                    return response(
                        StatusCode::BAD_REQUEST,
                        "text/plain",
                        lang.pick("飞书操作格式不正确", "Invalid Feishu action format"),
                    );
                }
            };
            return match daemon.feishu_action(action).await {
                Ok(value) => response(StatusCode::OK, "application/json", value.to_string()),
                Err(e) => response(StatusCode::BAD_REQUEST, "text/plain", e.to_string()),
            };
        }
        let frame = match serde_json::from_slice::<Frame<Request>>(&bytes) {
            Ok(f) => f,
            Err(_) => {
                return response(
                    StatusCode::BAD_REQUEST,
                    "text/plain",
                    lang.pick("请求格式不正确", "Invalid request format"),
                );
            }
        };
        if !matches!(
            frame.body,
            Request::Projects { .. }
                | Request::ProjectSave(_)
                | Request::Automations
                | Request::AutomationSave { .. }
                | Request::AutomationDelete { .. }
                | Request::Workflows
                | Request::WorkflowSave { .. }
                | Request::WorkflowDelete { .. }
                | Request::HostAgents
                | Request::SetupAgents { .. }
                | Request::CodexSandboxNetwork { .. }
                | Request::Grok { .. }
                | Request::RemoveProject { .. }
                | Request::Who { .. }
                | Request::DisplayName { .. }
                | Request::Language { .. }
                | Request::ExecutionMode { .. }
                | Request::CreateTeam { .. }
                | Request::Join { .. }
                | Request::Link { .. }
                | Request::Invite { .. }
                | Request::Leave { .. }
                | Request::Boards { .. }
                | Request::BoardDetail { .. }
                | Request::BoardStart { .. }
                | Request::BoardAdvance { .. }
                | Request::BoardComment { .. }
                | Request::BoardDecide { .. }
                | Request::BoardRecoverAuth { .. }
                | Request::Board { action: BoardRequestAction::Archive { .. }, .. }
        ) {
            return response(
                StatusCode::FORBIDDEN,
                "text/plain",
                lang.pick("桌面窗口不支持这个操作", "This action is not allowed from the desktop window"),
            );
        }
        let is_who = matches!(frame.body, Request::Who { .. });
        let reply = match daemon.handle(0, frame.body).await {
            Ok(mut v) => {
                if is_who {
                    enrich_who_project_names(&mut v);
                }
                Reply::ok(frame.id, v)
            }
            Err(e) => Reply::err(frame.id, e),
        };
        response(StatusCode::OK, "application/json", serde_json::to_string(&reply).expect("reply serializes"))
    }
}

/// Attach a project's written non-ASCII folder name when it spells the slug, matching `at`'s display rule.
fn enrich_who_project_names(value: &mut serde_json::Value) {
    let Some(sessions) = value.get_mut("sessions").and_then(serde_json::Value::as_array_mut) else { return };
    for row in sessions {
        let Some(obj) = row.as_object_mut() else { continue };
        let is_project = obj.get("agent").and_then(serde_json::Value::as_str) == Some("project")
            || obj.get("sessions").is_some_and(serde_json::Value::is_u64);
        if !is_project {
            continue;
        }
        let (Some(name), Some(cwd)) =
            (obj.get("name").and_then(serde_json::Value::as_str), obj.get("cwd").and_then(serde_json::Value::as_str))
        else {
            continue;
        };
        let folder = cwd.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or_default();
        if let Some(original) = crate::util::original(folder, name) {
            obj.insert("project_name".into(), serde_json::Value::String(original));
        }
    }
}

fn response(status: StatusCode, content: &str, body: impl Into<Bytes>) -> HttpResponse {
    Response::builder().status(status).header(header::CONTENT_TYPE, content)
        .header(header::CACHE_CONTROL, "no-store").header("referrer-policy", "no-referrer")
        .header("x-content-type-options", "nosniff").header("x-frame-options", "DENY")
        .header("content-security-policy", "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self' data:; base-uri 'none'; frame-ancestors 'none'; form-action 'self'")
        .body(Full::new(body.into())).unwrap()
}

pub(super) async fn start(daemon: &Arc<Daemon>) -> Result<()> {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let gui = Arc::new(Gui::new(listener.local_addr()?.port()));
    daemon.gui.set(gui.clone()).map_err(|_| anyhow!("browser server already started"))?;
    let daemon = Arc::downgrade(daemon);
    tokio::spawn(async move {
        loop {
            let (stream, _) = accept_retry(|| listener.accept()).await;
            let Some(daemon) = daemon.upgrade() else { break };
            let gui = gui.clone();
            tokio::spawn(async move {
                let service = service_fn(move |req: HttpRequest<Incoming>| {
                    let (gui, daemon) = (gui.clone(), daemon.clone());
                    async move { Ok::<_, Infallible>(gui.request(&daemon, req).await) }
                });
                let _ = http_server().serve_connection(TokioIo::new(stream), service).await;
            });
        }
    });
    Ok(())
}

fn http_server() -> http1::Builder {
    let mut builder = http1::Builder::new();
    builder.max_buf_size(MAX_BODY).timer(TokioTimer::new()).header_read_timeout(Duration::from_secs(30));
    builder
}

async fn accept_retry<T, F, A>(mut accept: A) -> T
where
    A: FnMut() -> F,
    F: std::future::Future<Output = std::io::Result<T>>,
{
    let mut accepting = super::Accepting::new("message window");
    loop {
        match accept().await {
            Ok(stream) => {
                accepting.accepted();
                return stream;
            }
            Err(e) => accepting.failed(&e).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn accept_retries_connection_and_resource_errors() {
        use std::io::{Error, ErrorKind};
        let mut attempts = std::collections::VecDeque::from([
            Err(Error::from(ErrorKind::ConnectionAborted)),
            Err(Error::from(ErrorKind::ConnectionReset)),
            Err(Error::from(ErrorKind::Interrupted)),
            Err(Error::other("file descriptors exhausted")),
            Ok(7),
        ]);
        let started = tokio::time::Instant::now();
        let stream = accept_retry(|| std::future::ready(attempts.pop_front().expect("accept must retry"))).await;
        assert_eq!(stream, 7);
        assert!(attempts.is_empty());
        assert_eq!(started.elapsed(), Duration::from_secs(1));
    }

    #[tokio::test(start_paused = true)]
    async fn header_timeout_does_not_interrupt_a_running_request() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut client, stream) = tokio::io::duplex(4096);
        let (started, running) = tokio::sync::oneshot::channel();
        let started = Mutex::new(Some(started));
        let service = service_fn(move |_: HttpRequest<Incoming>| {
            let started = started.lock().unwrap().take().unwrap();
            async move {
                let _ = started.send(());
                tokio::time::sleep(Duration::from_secs(60)).await;
                Ok::<_, Infallible>(response(StatusCode::OK, "text/plain", "reply completed"))
            }
        });
        let conn = tokio::spawn(async move { http_server().serve_connection(TokioIo::new(stream), service).await });
        client.write_all(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n").await.unwrap();
        running.await.unwrap();
        tokio::time::advance(Duration::from_secs(31)).await;
        assert!(!conn.is_finished(), "the connection must outlive 30 seconds while a request is running");
        tokio::time::advance(Duration::from_secs(30)).await;
        let mut out = String::new();
        client.read_to_string(&mut out).await.unwrap();
        assert!(out.contains("reply completed"));
        conn.await.unwrap().unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn incomplete_headers_time_out_without_calling_the_service() {
        use tokio::io::AsyncWriteExt;
        let (mut client, stream) = tokio::io::duplex(4096);
        let called = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = called.clone();
        let service = service_fn(move |_: HttpRequest<Incoming>| {
            seen.store(true, std::sync::atomic::Ordering::Relaxed);
            std::future::ready(Ok::<_, Infallible>(response(StatusCode::OK, "text/plain", "")))
        });
        let conn = tokio::spawn(async move { http_server().serve_connection(TokioIo::new(stream), service).await });
        client.write_all(b"GET / HTTP/1.1\r\nHost: ").await.unwrap();
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(31)).await;
        let result = tokio::time::timeout(Duration::from_secs(1), conn).await.unwrap().unwrap();
        assert!(result.unwrap_err().is_timeout());
        assert!(!called.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[tokio::test]
    async fn unavailable_window_leaves_the_local_daemon_api_usable() {
        let d = Arc::new(super::super::test_daemon(Default::default()));
        assert_eq!(d.handle(0, Request::Gui).await.unwrap_err().to_string(), "desktop window unavailable");
        assert_eq!(d.handle(0, Request::Messages { filter: Default::default() }).await.unwrap(), json!([]));
    }

    fn req(method: &str, path: &str, cookie: Option<&str>, csrf: Option<&str>, body: &str) -> HttpRequest<Full<Bytes>> {
        let mut b = HttpRequest::builder()
            .method(method)
            .uri(path)
            .header("host", "127.0.0.1:41234")
            .header("content-type", "application/json");
        if method == "POST" {
            b = b.header("origin", "http://127.0.0.1:41234");
        }
        if let Some(c) = cookie {
            b = b.header("cookie", c);
        }
        if let Some(c) = csrf {
            b = b.header("x-csrf-token", c);
        }
        b.body(Full::new(Bytes::from(body.to_string()))).unwrap()
    }
    async fn login(gui: &Gui, d: &Arc<Daemon>) -> (String, String) {
        let url = gui.url().unwrap();
        let token = url.split("#token=").nth(1).unwrap();
        let res = gui.request(d, req("POST", "/auth", None, None, &json!({"token":token}).to_string())).await;
        assert_eq!(res.status(), StatusCode::OK);
        let cookie = res.headers()[header::SET_COOKIE].to_str().unwrap().to_string();
        assert!(cookie.contains("HttpOnly; SameSite=Strict; Path=/"));
        assert!(!cookie.contains("Max-Age="));
        let body: serde_json::Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        (cookie.split(';').next().unwrap().into(), body["csrf"].as_str().unwrap().into())
    }

    #[tokio::test]
    async fn uploaded_screenshot_is_saved_with_board_meta_and_the_launch_copy_expires() {
        let gui = Gui::new(41234);
        let (d, dir) = super::super::test_daemon_on_disk(Default::default());
        let mut cfg = (*d.cfg()).clone();
        cfg.projects = vec![crate::config::Project::at(dir.display().to_string())];
        cfg.new_session.agent = Some("fixture".into());
        let project = cfg.projects[0].name();
        d.set_config(cfg);
        let d = Arc::new(d);
        let (cookie, csrf) = login(&gui, &d).await;
        let png = Bytes::from_static(b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR");
        let upload = |cookie: Option<&str>, csrf: Option<&str>, bytes: Bytes| {
            req("POST", "/api/board-uploads", cookie, csrf, "").map(|_| Full::new(bytes))
        };
        assert_eq!(gui.request(&d, upload(None, None, png.clone())).await.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(gui.request(&d, upload(Some(&cookie), None, png.clone())).await.status(), StatusCode::FORBIDDEN);
        let post = |bytes| gui.request(&d, upload(Some(&cookie), Some(&csrf), bytes));
        assert_eq!(post(Bytes::from_static(b"<svg/>")).await.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        let result = post(png.clone()).await;
        assert_eq!(result.status(), StatusCode::OK);
        let file: Attachment = serde_json::from_slice(&result.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(file.name, "screenshot.png");
        let start = |file| d.board_start(project.clone(), None, "Task".into(), String::new(), None, vec![file]);
        let mut missing = file.clone();
        missing.hash = Some("0".repeat(64));
        assert!(start(missing).await.is_err());
        assert!(d.boards(true).unwrap().is_empty());
        let board = start(file.clone()).await.unwrap();
        let meta = board.events.iter().find(|e| e.seq == 1).unwrap();
        assert_eq!(meta.kind, BoardEventKind::BoardMeta);
        assert_eq!(meta.files.as_slice(), std::slice::from_ref(&file));
        let copy = dir.join("inbox").join(&board.board.board_id).join(&file.name);
        let cutoff = meta.created_at + crate::files::KEEP_UNREAD_MS;
        d.lock_inner().store.sweep_files(cutoff - 1).unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), png);
        d.lock_inner().store.sweep_files(cutoff).unwrap();
        assert!(!copy.exists());
        let url = format!("/api/boards/{}/files/{}", board.board.board_id, file.hash.unwrap());
        let res = gui.request(&d, req("GET", &url, Some(&cookie), None, "")).await;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.into_body().collect().await.unwrap().to_bytes(), png);
        drop(d);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn board_images_require_a_session_and_a_reference_in_this_teams_board() {
        let gui = Gui::new(41234);
        let (d, dir) = super::super::test_daemon_on_disk(Default::default());
        super::super::test_team(&d);
        let d = Arc::new(d);
        let (cookie, _) = login(&gui, &d).await;
        let create = |title: &str| {
            let result = d
                .board_action(
                    "cli:terminal".into(),
                    BoardRequestAction::Create { title: title.into(), goal: String::new(), tasks: vec![], op_id: None },
                )
                .unwrap();
            result["board"]["board_id"].as_str().unwrap().to_owned()
        };
        let board = create("Proposal");
        let other = create("Another board");
        let blobs = d.lock_inner().store.blobs();
        let samples: &[(&str, &[u8], Option<&str>)] = &[
            ("first.PNG", b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR", Some("image/png")),
            ("second.webp", b"RIFF\x24\x00\x00\x00WEBPVP8 ", Some("image/webp")),
            ("notes.md", b"Notes", None),
            ("vector.svg", b"<svg></svg>", None),
            ("renamed.jpg", b"<svg>renamed</svg>", None),
        ];
        let mut names = Vec::new();
        for &(name, bytes, _) in samples {
            std::fs::write(dir.join(name), bytes).unwrap();
            names.push(name.to_owned());
        }
        let files = crate::files::read(&names, &dir, &blobs).unwrap();
        d.board_action(
            "cli:terminal".into(),
            BoardRequestAction::Post {
                board_id: board.clone(),
                op_id: None,
                body: "Proposal".into(),
                task: None,
                meta: None,
                decision: None,
                files: files.clone(),
            },
        )
        .unwrap();
        let image_url = |id: &str, hash: &str| format!("/api/boards/{id}/files/{hash}");
        let get = |url: String| gui.request(&d, req("GET", &url, Some(&cookie), None, ""));
        let hash = files[0].hash.as_deref().unwrap();
        let url = image_url(&board, hash);
        assert_eq!(gui.request(&d, req("GET", &url, None, None, "")).await.status(), StatusCode::UNAUTHORIZED);
        let mut cross = req("GET", &url, Some(&cookie), None, "");
        cross.headers_mut().insert("sec-fetch-site", "cross-site".parse().unwrap());
        assert_eq!(gui.request(&d, cross).await.status(), StatusCode::FORBIDDEN);
        assert_eq!(get(image_url(&board, "short")).await.status(), StatusCode::BAD_REQUEST);
        assert_eq!(get(image_url(&other, hash)).await.status(), StatusCode::NOT_FOUND);
        for (file, &(_, bytes, mime)) in files.iter().zip(samples) {
            let res = get(image_url(&board, file.hash.as_deref().unwrap())).await;
            if let Some(mime) = mime {
                assert_eq!(res.status(), StatusCode::OK);
                assert_eq!(res.headers()[header::CONTENT_TYPE], mime);
                assert_eq!(res.into_body().collect().await.unwrap().to_bytes().as_ref(), bytes);
            } else {
                assert_eq!(res.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
            }
        }
        std::fs::remove_file(blobs.join(files[1].hash.as_ref().unwrap())).unwrap();
        assert_eq!(get(image_url(&board, files[1].hash.as_ref().unwrap())).await.status(), StatusCode::NOT_FOUND);
        super::super::test_team(&d); // A newly founded team has a different ID.
        assert_eq!(get(url).await.status(), StatusCode::NOT_FOUND);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn project_window_loads_locally_and_requires_authentication_for_its_data() {
        let gui = Gui::new(41234);
        let d = Arc::new(super::super::test_daemon_as_is(Default::default()));
        for (path, mime) in [
            ("/projects", "text/html; charset=utf-8"),
            ("/i18n.js", "text/javascript; charset=utf-8"),
            ("/projects.js", "text/javascript; charset=utf-8"),
            ("/grok.js", "text/javascript; charset=utf-8"),
            ("/room.js", "text/javascript; charset=utf-8"),
            ("/feishu.js", "text/javascript; charset=utf-8"),
            ("/projects.css", "text/css; charset=utf-8"),
        ] {
            let res = gui.request(&d, req("GET", path, None, None, "")).await;
            assert_eq!(res.status(), StatusCode::OK, "{path} must be embedded in the engine");
            assert_eq!(res.headers()[header::CONTENT_TYPE], mime);
            assert!(res.headers()["content-security-policy"].to_str().unwrap().contains("img-src 'self' data:;"));
            let mut cross = req("GET", path, None, None, "");
            cross.headers_mut().insert("origin", "https://example.com".parse().unwrap());
            assert_eq!(gui.request(&d, cross).await.status(), StatusCode::FORBIDDEN);
        }
        for legacy in ["/", "/app.js", "/style.css"] {
            let res = gui.request(&d, req("GET", legacy, None, None, "")).await;
            assert_eq!(res.status(), StatusCode::NOT_FOUND, "legacy web UI route {legacy} must not be served");
        }
        let body = r#"{"id":1,"op":"projects","gui":true}"#;
        assert_eq!(gui.request(&d, req("POST", "/api", None, None, body)).await.status(), StatusCode::UNAUTHORIZED);
        let (cookie, csrf) = login(&gui, &d).await;
        let res = gui.request(&d, req("POST", "/api", Some(&cookie), Some(&csrf), body)).await;
        assert_eq!(res.status(), StatusCode::OK);
        let reply: serde_json::Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(reply["ok"], true);
        assert_eq!(reply["result"]["projects"], json!([]));

        let lang_get =
            gui.request(&d, req("POST", "/api", Some(&cookie), Some(&csrf), r#"{"id":2,"op":"language"}"#)).await;
        assert_eq!(lang_get.status(), StatusCode::OK);
        let lang_reply: serde_json::Value =
            serde_json::from_slice(&lang_get.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(lang_reply["ok"], true);
        assert_eq!(lang_reply["result"]["effective"], "zh");
    }
    #[tokio::test]
    async fn feishu_status_uses_the_existing_window_authentication() {
        let gui = Gui::new(41234);
        let d = Arc::new(super::super::test_daemon(Default::default()));
        let (cookie, csrf) = login(&gui, &d).await;
        let body = r#"{"action":"status"}"#;
        let res = gui.request(&d, req("POST", "/feishu", Some(&cookie), Some(&csrf), body)).await;
        assert_eq!(res.status(), StatusCode::OK, "the local window must expose the Feishu connection status");
        let value: serde_json::Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(value["state"], "disconnected");
        assert_eq!(
            gui.request(&d, req("POST", "/feishu", None, Some(&csrf), body)).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            gui.request(&d, req("POST", "/feishu", Some(&cookie), Some("forged"), body)).await.status(),
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn launch_secrets_are_single_use_and_expire() {
        let gui = Gui::new(41234);
        let d = Arc::new(super::super::test_daemon(Default::default()));
        let (cookie, csrf) = login(&gui, &d).await;
        assert_ne!(cookie, csrf);
        let res = gui.request(&d, req("GET", "/api/session", Some(&cookie), None, "")).await;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(gui.auth.lock().unwrap().launches.len(), 0);
        assert!(gui.exchange("made-up").unwrap().is_none());
        let url = gui.url().unwrap();
        assert!(!url.contains('?'));
        let token = url.split("#token=").nth(1).unwrap();
        assert!(gui.exchange(token).unwrap().is_some());
        assert!(gui.exchange(token).unwrap().is_none());
        gui.auth.lock().unwrap().launches.insert("old".into(), Instant::now() - LAUNCH_TTL);
        assert!(gui.exchange("old").unwrap().is_none());
        if let Some(old) = Instant::now().checked_sub(Duration::from_secs(48 * 60 * 60)) {
            gui.auth.lock().unwrap().sessions.get_mut(cookie.split('=').nth(1).unwrap()).unwrap().used = old;
        }
        assert_eq!(gui.request(&d, req("GET", "/api/session", Some(&cookie), None, "")).await.status(), StatusCode::OK);
    }
    #[tokio::test]
    async fn rejects_rebinding_cross_origin_missing_or_forged_credentials() {
        let gui = Gui::new(41234);
        let d = Arc::new(super::super::test_daemon(Default::default()));
        let (cookie, csrf) = login(&gui, &d).await;
        let body = r#"{"id":1,"op":"projects"}"#;
        assert_eq!(
            gui.request(&d, req("POST", "/api", None, Some(&csrf), body)).await.status(),
            StatusCode::UNAUTHORIZED
        );
        for token in [None, Some("forged")] {
            assert_eq!(
                gui.request(&d, req("POST", "/api", Some(&cookie), token, body)).await.status(),
                StatusCode::FORBIDDEN
            );
        }
        for host in ["localhost:41234", "127.0.0.1:1", "evil.example:41234", "127.0.0.1:41234.evil.example"] {
            let mut r = req("POST", "/api", Some(&cookie), Some(&csrf), body);
            r.headers_mut().insert("host", host.parse().unwrap());
            assert_eq!(gui.request(&d, r).await.status(), StatusCode::FORBIDDEN);
        }
        for origin in [None, Some("null"), Some("http://127.0.0.1:1"), Some("https://evil.example")] {
            let mut r = req("POST", "/api", Some(&cookie), Some(&csrf), body);
            r.headers_mut().remove("origin");
            if let Some(o) = origin {
                r.headers_mut().insert("origin", o.parse().unwrap());
            }
            assert_eq!(gui.request(&d, r).await.status(), StatusCode::FORBIDDEN);
        }
        for name in ["host", "origin", "x-csrf-token"] {
            let mut r = req("POST", "/api", Some(&cookie), Some(&csrf), body);
            let value = r.headers()[name].clone();
            r.headers_mut().append(name, value);
            assert_eq!(gui.request(&d, r).await.status(), StatusCode::FORBIDDEN);
        }
        let mut r = req("POST", "/api", Some(&cookie), Some(&csrf), body);
        r.headers_mut().insert("sec-fetch-site", "cross-site".parse().unwrap());
        assert_eq!(gui.request(&d, r).await.status(), StatusCode::FORBIDDEN);
        let mut r = req("GET", "/api/session", Some(&cookie), None, "");
        r.headers_mut().append("cookie", cookie.parse().unwrap());
        assert_eq!(gui.request(&d, r).await.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            gui.request(&d, req("POST", "/api", Some("reason_gui_41234=forged"), Some(&csrf), body)).await.status(),
            StatusCode::UNAUTHORIZED
        );
        let (other, _) = login(&gui, &d).await;
        assert_eq!(
            gui.request(&d, req("POST", "/api", Some(&other), Some(&csrf), body)).await.status(),
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn a_page_holding_an_old_token_can_reread_the_cookies() {
        let gui = Gui::new(41234);
        let d = Arc::new(super::super::test_daemon(Default::default()));
        let (first_cookie, first_csrf) = login(&gui, &d).await;
        let (cookie, csrf) = login(&gui, &d).await;
        let body = r#"{"id":1,"op":"projects"}"#;
        // The browser now sends the new cookie; the page still has the previous token in memory.
        assert_eq!(
            gui.request(&d, req("POST", "/api", Some(&cookie), Some(&first_csrf), body)).await.status(),
            StatusCode::FORBIDDEN
        );
        let res = gui.request(&d, req("GET", "/api/session", Some(&cookie), None, "")).await;
        assert_eq!(res.status(), StatusCode::OK);
        let got: serde_json::Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(got["csrf"].as_str(), Some(csrf.as_str()));
        assert_eq!(
            gui.request(&d, req("POST", "/api", Some(&cookie), Some(&csrf), body)).await.status(),
            StatusCode::OK
        );
        // The earlier window's own cookie was not thrown away with the new login.
        assert_eq!(
            gui.request(&d, req("POST", "/api", Some(&first_cookie), Some(&first_csrf), body)).await.status(),
            StatusCode::OK
        );
        let mut cross = req("GET", "/api/session", Some(&cookie), None, "");
        cross.headers_mut().insert("origin", "https://evil.example".parse().unwrap());
        cross.headers_mut().insert("sec-fetch-site", "cross-site".parse().unwrap());
        assert_eq!(gui.request(&d, cross).await.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn a_window_still_in_use_outlasts_logins_that_fill_the_table() {
        let gui = Gui::new(41234);
        let d = Arc::new(super::super::test_daemon(Default::default()));
        let body = r#"{"id":1,"op":"projects"}"#;
        let mut opened = Vec::new();
        for i in 0..MAX_SESSIONS {
            let (cookie, csrf) = login(&gui, &d).await;
            let key = cookie.split('=').nth(1).unwrap().to_string();
            // Oldest by last-used time, so an unused session would be evicted first. Use is what keeps it.
            gui.auth.lock().unwrap().sessions.get_mut(&key).unwrap().used =
                Instant::now() - Duration::from_secs(40 - i as u64);
            opened.push((cookie, csrf));
        }
        assert_eq!(gui.auth.lock().unwrap().sessions.len(), MAX_SESSIONS);
        let call = |cookie: &str, csrf: &str| req("POST", "/api", Some(cookie), Some(csrf), body);
        assert_eq!(gui.request(&d, call(&opened[0].0, &opened[0].1)).await.status(), StatusCode::OK);
        let (newest, newest_csrf) = login(&gui, &d).await;
        assert_eq!(gui.auth.lock().unwrap().sessions.len(), MAX_SESSIONS);
        fn key_of(cookie: &str) -> &str {
            cookie.split('=').nth(1).unwrap()
        }
        assert!(gui.auth.lock().unwrap().sessions.contains_key(key_of(&opened[0].0)));
        assert!(!gui.auth.lock().unwrap().sessions.contains_key(key_of(&opened[1].0)));
        assert_eq!(gui.request(&d, call(&opened[0].0, &opened[0].1)).await.status(), StatusCode::OK);
        assert_eq!(gui.request(&d, call(&opened[1].0, &opened[1].1)).await.status(), StatusCode::UNAUTHORIZED);
        // Left idle, unlike the window above: a request here would count as using it.
        assert!(gui.auth.lock().unwrap().sessions.contains_key(key_of(&opened[2].0)));
        assert_eq!(gui.request(&d, call(&newest, &newest_csrf)).await.status(), StatusCode::OK);
        // It keeps refreshing while 32 logins happen elsewhere.
        for _ in 1..32 {
            assert_eq!(gui.request(&d, call(&opened[0].0, &opened[0].1)).await.status(), StatusCode::OK);
            let _ = login(&gui, &d).await;
        }
        assert_eq!(gui.auth.lock().unwrap().sessions.len(), MAX_SESSIONS);
        assert!(gui.auth.lock().unwrap().sessions.contains_key(key_of(&opened[0].0)));
        assert_eq!(gui.request(&d, call(&opened[0].0, &opened[0].1)).await.status(), StatusCode::OK);
        assert_eq!(gui.request(&d, call(&opened[2].0, &opened[2].1)).await.status(), StatusCode::UNAUTHORIZED);
    }
    #[tokio::test]
    async fn desktop_comment_only_appends_an_owner_post_on_an_open_board() {
        let gui = Gui::new(41234);
        let d = Arc::new(super::super::test_daemon(Default::default()));
        let (cookie, csrf) = login(&gui, &d).await;
        let created = d
            .board_action(
                "cli:terminal".into(),
                BoardRequestAction::Create { title: "Review".into(), goal: String::new(), tasks: vec![], op_id: None },
            )
            .unwrap();
        let bid = created["board"]["board_id"].as_str().unwrap();
        let payload = json!({"id":1,"op":"board_comment","board_id":bid,"body":"  question  "}).to_string();
        let send = || gui.request(&d, req("POST", "/api", Some(&cookie), Some(&csrf), &payload));
        let res = send().await;
        assert_eq!(res.status(), StatusCode::OK);
        let reply: Reply = serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert!(reply.ok, "{:?}", reply.error);
        let detail: BoardDetail = serde_json::from_value(reply.result.unwrap()).unwrap();
        let note = detail.events.last().unwrap();
        assert_eq!(note.kind, BoardEventKind::Post);
        assert_eq!(note.author_addr, d.addr("terminal"));
        assert!(note.op_id.starts_with("owner-note:"));
        assert_eq!(note.body, "question");
        assert!(note.control.is_none());
        assert!(d.board_comment(bid, "   ").is_err());
        d.board_action(
            "cli:terminal".into(),
            BoardRequestAction::Archive { board_id: bid.into(), archived: true, op_id: None },
        )
        .unwrap();
        let reply: Reply =
            serde_json::from_slice(&send().await.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert!(!reply.ok);
        assert_eq!(d.board_detail(bid).unwrap().board.head_seq, note.seq + 1);
    }

    #[tokio::test]
    async fn http_api_uses_the_daemon_envelope_and_allowlist() {
        let gui = Gui::new(41234);
        let d = Arc::new(super::super::test_daemon(Default::default()));
        let (cookie, csrf) = login(&gui, &d).await;
        for (body, expected) in [
            (r#"{"id":7,"op":"projects"}"#, StatusCode::OK),
            (r#"{"id":8,"op":"who","all":true,"recent":true}"#, StatusCode::OK),
            (r#"{"id":8,"op":"display_name"}"#, StatusCode::OK),
            (r#"{"id":10,"op":"boards","include_archived":true}"#, StatusCode::OK),
            (
                r#"{"id":11,"op":"board","key":"cli:terminal","action":"create","title":"blocked"}"#,
                StatusCode::FORBIDDEN,
            ),
            (
                r#"{"id":12,"op":"board","key":"cli:terminal","action":"post","board_id":"b1","body":"hi"}"#,
                StatusCode::FORBIDDEN,
            ),
            (r#"{"id":13,"op":"board","key":"cli:terminal","action":"read","board_id":"b1"}"#, StatusCode::FORBIDDEN),
            (r#"{"id":9,"op":"messages","filter":{"direction":"incoming"}}"#, StatusCode::FORBIDDEN),
            (r#"{"id":9,"op":"message_thread","message_id":"unknown"}"#, StatusCode::FORBIDDEN),
            (r#"{"id":9,"op":"inbox_ignore","message_id":"message"}"#, StatusCode::FORBIDDEN),
            (r#"{"id":9,"op":"inbox_assign","message_id":"message","session":"alice/api"}"#, StatusCode::FORBIDDEN),
            (r#"{"id":9,"op":"inbox_reply","message_id":"message","body":"hi"}"#, StatusCode::FORBIDDEN),
            (r#"{"id":9,"op":"remove","who":"alice"}"#, StatusCode::FORBIDDEN),
            (r#"{"id":9,"op":"set_relay","url":"https://relay.example.com"}"#, StatusCode::FORBIDDEN),
            (r#"{"id":9,"op":"shutdown"}"#, StatusCode::FORBIDDEN),
            (r#"{"id":9,"op":"gui"}"#, StatusCode::FORBIDDEN),
            (r#"{"id":9,"op":"attention"}"#, StatusCode::FORBIDDEN),
            (
                r#"{"id":9,"op":"attention_viewed","updates":[{"message_id":"message","revision":1}]}"#,
                StatusCode::FORBIDDEN,
            ),
            (
                r#"{"id":9,"op":"attention_reminded","keys":[{"message_id":"message","reason":"inbox"}]}"#,
                StatusCode::FORBIDDEN,
            ),
            (r#"{"id":9,"op":"focus_ask","request_id":"request"}"#, StatusCode::FORBIDDEN),
            (r#"{"id":9,"op":"session_window","message_id":"message"}"#, StatusCode::FORBIDDEN),
            // Starting a session spends its person's tokens: only the island, by their own click, does.
            (r#"{"id":9,"op":"inbox_start","message_id":"message"}"#, StatusCode::FORBIDDEN),
            ("bad JSON", StatusCode::BAD_REQUEST),
        ] {
            let res = gui.request(&d, req("POST", "/api", Some(&cookie), Some(&csrf), body)).await;
            assert_eq!(res.status(), expected, "{body}");
            assert_eq!(res.headers()[header::CACHE_CONTROL], "no-store");
            assert_eq!(res.headers()["referrer-policy"], "no-referrer");
            if expected == StatusCode::OK {
                let reply: Reply =
                    serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
                assert!(reply.ok, "{body}: {:?}", reply.error);
                if reply.id == 7 {
                    assert!(reply.result.unwrap()["projects"].is_array());
                }
            }
        }
        let huge = " ".repeat(MAX_BODY + 1);
        assert_eq!(
            gui.request(&d, req("POST", "/api", Some(&cookie), Some(&csrf), &huge)).await.status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        assert_eq!(gui.request(&d, req("GET", "/api", Some(&cookie), None, "")).await.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn room_create_via_project_window_uses_pinyin_for_chinese_names() {
        let gui = Gui::new(41234);
        let (mut d, dir) = super::super::test_daemon_on_disk(Default::default());
        d.state = crate::paths::State::new(dir.clone());
        let restart = Arc::new(tokio::sync::Notify::new());
        d.hosted_restart = Some(restart.clone());
        let d = Arc::new(d);
        let (cookie, csrf) = login(&gui, &d).await;

        let bad_nick = r#"{"id":1,"op":"create_team","name":"研发一组","person":"老陈（测试）"}"#;
        let res = gui.request(&d, req("POST", "/api", Some(&cookie), Some(&csrf), bad_nick)).await;
        assert_eq!(res.status(), StatusCode::OK);
        let reply: Reply = serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert!(!reply.ok, "invalid nickname with brackets must be rejected before creating the room");

        let body = r#"{"id":2,"op":"create_team","name":"研发一组","person":"陈汉斌"}"#;
        let res = gui.request(&d, req("POST", "/api", Some(&cookie), Some(&csrf), body)).await;
        assert_eq!(res.status(), StatusCode::OK);
        let reply: Reply = serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert!(reply.ok, "{:?}", reply.error);
        let result = reply.result.unwrap();
        assert_eq!(result["team_name"], "研发一组");
        assert_eq!(result["person"], "chen-han-bin");
        let cfg = crate::config::Config::load_at(&dir.join("config.toml")).unwrap();
        assert_eq!(cfg.person.as_deref(), Some("chen-han-bin"));
        assert_eq!(cfg.person_name.as_deref(), Some("陈汉斌"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn who_enriches_chinese_folder_project_names_without_affecting_renamed_or_ascii_projects() {
        let mut directory = serde_json::json!({
            "sessions": [
                { "name": "ni-xiang", "agent": "project", "cwd": "/Users/chunlin/逆向", "sessions": 0 },
                { "name": "diao-yan", "agent": "project", "cwd": "调研", "sessions": 1 },
                { "name": "research", "agent": "project", "cwd": "/Users/chunlin/调研", "sessions": 0 },
                { "name": "reason", "agent": "project", "cwd": "/Users/chunlin/reason", "sessions": 1 },
                { "name": "ni-xiang", "agent": "codex", "cwd": "/Users/chunlin/逆向" }
            ]
        });
        enrich_who_project_names(&mut directory);
        let rows = directory["sessions"].as_array().unwrap();
        assert_eq!(rows[0]["project_name"], "逆向");
        assert_eq!(rows[1]["project_name"], "调研");
        assert!(rows[2].get("project_name").is_none());
        assert!(rows[3].get("project_name").is_none());
        assert!(rows[4].get("project_name").is_none());
    }

    #[tokio::test]
    async fn local_reads_answer_while_a_write_holds_inner() {
        let (d, dir) = super::super::test_daemon_on_disk(Default::default());
        let d = Arc::new(d);
        let mut msg = Message { sent_at: 100, ..Message::plain("bob/source", d.addr("api"), "for the inbox") };
        {
            let g = d.inner.lock().unwrap();
            let context = d.message_context(
                &g,
                &msg,
                Direction::Incoming,
                Some("peer".into()),
                Some(d.machine.clone()),
                msg.to.clone(),
            );
            g.store.record(&mut msg, false, false, &context).unwrap();
            let route = crate::store::MessageRoute { recipient_project: Some("api".into()), ..Default::default() };
            g.store.route_message(&msg.id, &route).unwrap();
            g.store.status(&msg.id, "inbox", 100, &crate::store::Why::new("no_session", "waiting")).unwrap();
        }
        let (holder, held) = (d.clone(), std::sync::mpsc::channel());
        let stuck = std::thread::spawn(move || {
            let _g = holder.inner.lock().unwrap();
            held.0.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_secs(3));
        });
        held.1.recv().unwrap();
        let started = std::time::Instant::now();
        let all = d.handle(0, Request::Messages { filter: Default::default() }).await.unwrap();
        assert_eq!(all[0]["message"]["id"], msg.id.as_str());
        assert_eq!(d.handle(0, Request::Held).await.unwrap(), json!([]));
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "{:?}", started.elapsed());
        #[cfg(unix)]
        let client = {
            use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
            let asked = std::time::Instant::now();
            let (client, server) = tokio::net::UnixStream::pair().unwrap();
            tokio::spawn(d.clone().serve(server));
            let (rd, mut wr) = client.into_split();
            wr.write_all(b"{\"id\":9,\"op\":\"messages\",\"filter\":{}}\n").await.unwrap();
            let mut line = String::new();
            let mut rd = tokio::io::BufReader::new(rd);
            rd.read_line(&mut line).await.unwrap();
            assert!(asked.elapsed() < std::time::Duration::from_secs(1), "{:?}", asked.elapsed());
            assert!(line.contains(&msg.id), "{line}");
            (rd, wr)
        };
        stuck.join().unwrap();
        #[cfg(unix)]
        drop(client);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn listener_binds_only_ipv4_loopback_and_socket_returns_launch_url() {
        let d = Arc::new(super::super::test_daemon(Default::default()));
        start(&d).await.unwrap();
        let value = d.handle(0, Request::Gui).await.unwrap();
        let url = value.as_str().unwrap();
        assert!(url.starts_with("http://127.0.0.1:"));
        assert!(url.contains("/#token="));
        let addr = url.strip_prefix("http://").unwrap().split('/').next().unwrap();
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        stream
            .write_all(format!("GET /projects HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut out = String::new();
        stream.read_to_string(&mut out).await.unwrap();
        assert!(out.starts_with("HTTP/1.1 200"));
    }

    #[tokio::test]
    async fn retiring_daemon_refuses_to_mint_desktop_window_url() {
        let d = Arc::new(super::super::test_daemon(Default::default()));
        start(&d).await.unwrap();
        assert!(d.handle(0, Request::Gui).await.is_ok());
        d.retire();
        let err = d.handle(0, Request::Gui).await.unwrap_err().to_string();
        assert!(err.contains("restarting"), "expected restarting error, got: {err}");
    }

    #[tokio::test]
    async fn host_agents_api_is_allowed_in_desktop_window() {
        let gui = Gui::new(41234);
        let (mut d, dir) = super::super::test_daemon_on_disk(Default::default());
        d.headless = true;
        let d = Arc::new(d);
        let (cookie, csrf) = login(&gui, &d).await;

        let res =
            gui.request(&d, req("POST", "/api", Some(&cookie), Some(&csrf), r#"{"id":1,"op":"host_agents"}"#)).await;
        assert_eq!(res.status(), StatusCode::OK);
        let reply: Reply = serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert!(reply.ok, "{:?}", reply.error);
        assert_eq!(reply.result.unwrap()["agents"], serde_json::json!([]));

        let setup_res = gui
            .request(
                &d,
                req(
                    "POST",
                    "/api",
                    Some(&cookie),
                    Some(&csrf),
                    r#"{"id":2,"op":"setup_agents","agent":"agy","install_cli":false}"#,
                ),
            )
            .await;
        assert_eq!(setup_res.status(), StatusCode::OK);
        let setup_reply: Reply =
            serde_json::from_slice(&setup_res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert!(!setup_reply.ok, "headless daemon rejects host setup rather than 403ing in web.rs");
        assert!(setup_reply.error.unwrap_or_default().contains("无界面节点"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
