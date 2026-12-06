//! Long-lived Antigravity desktop sidecar (`reason-network agy-sidecar`): connects to the local Reason Network
//! daemon and pushes incoming messages/replies directly into idle or running Antigravity Desktop conversations via the
//! official `agentapi send-message` command.

use crate::{client::Link, hosts::agent, paths, proto::*, util};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    process::Command,
    sync::mpsc,
};

const SEND_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) fn agentapi_bin() -> PathBuf {
    if let Some(p) = paths::env_var_os("AGENTAPI_BIN") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return p;
        }
    }
    if let Some(p) = std::env::var_os("ANTIGRAVITY_AGENTAPI_EXE") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return p;
        }
    }
    if let Some(p) = agent::find_bin("agentapi") {
        return p;
    }
    let exe = if cfg!(windows) { "agentapi.exe" } else { "agentapi" };
    if let Some(p) = paths::agy_data_dirs().into_iter().map(|d| d.join("bin").join(exe)).find(|p| p.is_file()) {
        return p;
    }
    exe.into()
}

fn needs_agentapi_subcommand(bin: &Path) -> bool {
    bin.file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.starts_with("language_server") || s.eq_ignore_ascii_case("agy"))
}

pub(crate) async fn deliver_via_agentapi(bin: &Path, conversation_id: &str, title: &str, text: &str) -> Result<()> {
    anyhow::ensure!(crate::hosts::codex::uuid(conversation_id), "invalid AGY conversation id: {conversation_id}");
    let mut cmd = Command::new(bin);
    if needs_agentapi_subcommand(bin) {
        cmd.arg("agentapi");
    }
    cmd.args(["send-message", &format!("--title={title}"), "--", conversation_id, text])
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(SEND_TIMEOUT, cmd.output())
        .await
        .map_err(|_| anyhow::anyhow!("agentapi send-message timed out after {}s", SEND_TIMEOUT.as_secs()))?
        .with_context(|| format!("running {}", bin.display()))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        let detail = if stderr.trim().is_empty() { stdout.trim() } else { stderr.trim() };
        bail!("agentapi send-message exited {}: {}", out.status, util::one_line(detail, 300));
    }
    if let Ok(v) = serde_json::from_str::<Value>(stdout.trim())
        && let Some(err) = v.get("error").filter(|e| !e.is_null())
    {
        let msg = err.as_str().map(str::to_string).unwrap_or_else(|| err.to_string());
        if !msg.trim().is_empty() {
            bail!("agentapi send-message failed: {}", util::one_line(&msg, 300));
        }
    }
    Ok(())
}

fn decode_chunked(mut raw: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let Some(pos) = raw.windows(2).position(|w| w == b"\r\n") else {
            bail!("malformed chunked HTTP body");
        };
        let size_str = std::str::from_utf8(&raw[..pos])?.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_str, 16).context("invalid HTTP chunk size")?;
        raw = &raw[pos + 2..];
        if size == 0 {
            break;
        }
        if raw.len() < size + 2 {
            bail!("truncated HTTP chunk");
        }
        out.extend_from_slice(&raw[..size]);
        raw = &raw[size + 2..];
    }
    Ok(out)
}

async fn ls_post_json(addr: &str, csrf: &str, method: &str, body: &Value) -> Result<Value> {
    let payload = serde_json::to_vec(body)?;
    let req = format!(
        "POST /product.v1.ConversationService/{method} HTTP/1.1\r\n\
         Host: {addr}\r\n\
         Content-Type: application/json\r\n\
         Connect-Protocol-Version: 1\r\n\
         x-antigravity-csrf-token: {csrf}\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n",
        payload.len()
    );
    let mut stream = tokio::time::timeout(SEND_TIMEOUT, TcpStream::connect(addr))
        .await
        .map_err(|_| anyhow::anyhow!("connecting to Antigravity LS at {addr} timed out"))?
        .with_context(|| format!("connecting to Antigravity LS at {addr}"))?;
    stream.write_all(req.as_bytes()).await?;
    stream.write_all(&payload).await?;
    stream.flush().await?;

    let mut resp = Vec::new();
    tokio::time::timeout(SEND_TIMEOUT, stream.read_to_end(&mut resp))
        .await
        .map_err(|_| anyhow::anyhow!("reading response from Antigravity LS timed out"))??;

    let Some(split) = resp.windows(4).position(|w| w == b"\r\n\r\n") else {
        bail!("invalid HTTP response from Antigravity LS");
    };
    let head = String::from_utf8_lossy(&resp[..split]);
    let status_line = head.lines().next().unwrap_or("");
    let status_code = status_line.split_whitespace().nth(1).and_then(|s| s.parse::<u16>().ok()).unwrap_or(0);
    let chunked = head.lines().any(|l| {
        l.to_ascii_lowercase().starts_with("transfer-encoding:") && l.to_ascii_lowercase().contains("chunked")
    });
    let body_bytes = if chunked { decode_chunked(&resp[split + 4..])? } else { resp[split + 4..].to_vec() };
    let text = String::from_utf8_lossy(&body_bytes);
    if !(200..300).contains(&status_code) {
        bail!("ConversationService/{method} HTTP {status_code}: {}", util::one_line(text.trim(), 300));
    }
    serde_json::from_slice(&body_bytes)
        .with_context(|| format!("parsing ConversationService/{method} response: {}", util::one_line(text.trim(), 200)))
}

fn canonical_path(p: &str) -> PathBuf {
    let pb = PathBuf::from(p);
    std::fs::canonicalize(&pb).unwrap_or(pb)
}

async fn resolve_project_id_for_cwd(
    addr: &str,
    csrf: &str,
    cwd: &str,
    data_dirs: &[PathBuf],
) -> Option<(String, bool)> {
    let target = canonical_path(cwd);
    let main_repo = crate::git::checkout(&target).and_then(|c| {
        let main = canonical_path(&c.main.to_string_lossy());
        (main != target).then_some(main)
    });
    let listed =
        ls_post_json(addr, csrf, "ListConversations", &json!({"pageSize": 100, "includeArchived": true})).await.ok()?;
    let convs = listed.get("conversations")?.as_array()?;
    let mut main_match: Option<String> = None;
    for c in convs {
        let Some(cid) = c.get("id").and_then(Value::as_str) else { continue };
        let Some(pid) =
            c.get("metadata").and_then(|m| m.get("projectId")).and_then(Value::as_str).filter(|s| !s.trim().is_empty())
        else {
            continue;
        };
        if let Some(folder) = crate::hosts::agy::folder_in(data_dirs, cid) {
            let folder_canon = canonical_path(&folder);
            if folder_canon == target {
                return Some((pid.to_string(), true));
            }
            if main_match.is_none() && main_repo.as_ref().is_some_and(|m| *m == folder_canon) {
                main_match = Some(pid.to_string());
            }
        }
    }
    main_match.map(|pid| (pid, false))
}

async fn create_via_conversation_service(
    addr: &str,
    csrf: &str,
    cwd: &str,
    title: &str,
    model: Option<&str>,
    prompt: &str,
    data_dirs: &[PathBuf],
) -> Result<String> {
    let matched_project = resolve_project_id_for_cwd(addr, csrf, cwd, data_dirs).await;
    let exact_match = matched_project.as_ref().is_some_and(|(_, exact)| *exact);
    let final_prompt = if exact_match || cwd.trim().is_empty() {
        prompt.to_string()
    } else {
        format!("工作目录：{cwd}\n\n{prompt}")
    };
    let mut req = serde_json::Map::new();
    if let Some((pid, _)) = matched_project {
        req.insert("projectId".into(), Value::String(pid));
    }
    if !title.trim().is_empty() {
        req.insert("title".into(), Value::String(title.trim().to_string()));
    }
    if let Some(m) = model.map(str::trim).filter(|m| !m.is_empty()) {
        req.insert("model".into(), Value::String(m.to_string()));
    }
    req.insert("tags".into(), json!([crate::BRAND_SLUG]));
    req.insert("prompt".into(), json!([{"text": final_prompt}]));
    let resp = ls_post_json(addr, csrf, "CreateConversation", &Value::Object(req)).await?;
    let id = resp
        .get("conversation")
        .and_then(|c| c.get("id"))
        .or_else(|| resp.get("conversationId"))
        .or_else(|| resp.get("id"))
        .and_then(Value::as_str)
        .filter(|s| crate::hosts::codex::uuid(s))
        .ok_or_else(|| anyhow::anyhow!("CreateConversation returned no valid conversation id: {resp}"))?;
    Ok(id.to_string())
}

async fn create_via_agentapi(bin: &Path, cwd: &str, title: &str, model: Option<&str>, prompt: &str) -> Result<String> {
    let mut cmd = Command::new(bin);
    if needs_agentapi_subcommand(bin) {
        cmd.arg("agentapi");
    }
    cmd.arg("new-conversation");
    if let Some(m) = model.map(str::trim).filter(|m| !m.is_empty()) {
        cmd.arg(format!("--model={m}"));
    }
    if !title.trim().is_empty() {
        cmd.arg(format!("--title={}", title.trim()));
    }
    let final_prompt =
        if cwd.trim().is_empty() { prompt.to_string() } else { format!("工作目录：{cwd}\n\n{prompt}") };
    cmd.args(["--", &final_prompt]).stdin(Stdio::null()).kill_on_drop(true);
    let out = tokio::time::timeout(SEND_TIMEOUT, cmd.output())
        .await
        .map_err(|_| anyhow::anyhow!("agentapi new-conversation timed out after {}s", SEND_TIMEOUT.as_secs()))?
        .with_context(|| format!("running {}", bin.display()))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        let detail = if stderr.trim().is_empty() { stdout.trim() } else { stderr.trim() };
        bail!("agentapi new-conversation exited {}: {}", out.status, util::one_line(detail, 300));
    }
    if let Ok(v) = serde_json::from_str::<Value>(stdout.trim()) {
        if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
            let msg = err.as_str().map(str::to_string).unwrap_or_else(|| err.to_string());
            if !msg.trim().is_empty() {
                bail!("agentapi new-conversation failed: {}", util::one_line(&msg, 300));
            }
        }
        if let Some(id) = v
            .get("conversation_id")
            .or_else(|| v.get("conversationId"))
            .or_else(|| v.get("id"))
            .or_else(|| v.get("conversation").and_then(|c| c.get("id")))
            .and_then(Value::as_str)
            .filter(|s| crate::hosts::codex::uuid(s))
        {
            return Ok(id.to_string());
        }
    }
    for tok in stdout.split_whitespace() {
        let trimmed = tok.trim_matches(|c: char| !c.is_ascii_hexdigit() && c != '-');
        if crate::hosts::codex::uuid(trimmed) {
            return Ok(trimmed.to_string());
        }
    }
    bail!("agentapi new-conversation returned no conversation id: {}", util::one_line(stdout.trim(), 200))
}

async fn start_desktop_conversation(
    bin: &Path,
    cwd: &str,
    title: &str,
    model: Option<&str>,
    prompt: &str,
) -> Result<String> {
    if let (Ok(addr), Ok(csrf)) = (std::env::var("ANTIGRAVITY_LS_ADDRESS"), std::env::var("ANTIGRAVITY_CSRF_TOKEN"))
        && !addr.trim().is_empty()
        && !csrf.trim().is_empty()
    {
        let dirs = paths::agy_data_dirs().to_vec();
        match create_via_conversation_service(addr.trim(), csrf.trim(), cwd, title, model, prompt, &dirs).await {
            Ok(id) => return Ok(id),
            Err(e) => {
                eprintln!("reason-network agy-sidecar: ConversationService/CreateConversation failed: {e:#}");
            }
        }
    }
    create_via_agentapi(bin, cwd, title, model, prompt).await
}

pub async fn run() -> Result<()> {
    let (tx, mut events) = mpsc::unbounded_channel();
    let link = Link::existing_events(tx);
    let mut wait = Duration::from_secs(1);
    while let Err(e) = link.register_agy_sidecar().await {
        eprintln!("reason-network agy-sidecar: waiting for daemon: {e:#}");
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(Duration::from_secs(10));
    }
    while let Some(ev) = events.recv().await {
        match ev {
            Event::AgyDeliver { key, conversation_id, ids, title, text } => {
                let link = link.clone();
                let bin = agentapi_bin();
                tokio::spawn(async move {
                    match deliver_via_agentapi(&bin, &conversation_id, &title, &text).await {
                        Ok(()) => {
                            let _ = link
                                .call::<Value>(Request::Delivered { key, ids, via: Some("agy_sidecar".into()) })
                                .await;
                        }
                        Err(e) => {
                            eprintln!("reason-network agy-sidecar: delivering to {conversation_id}: {e:#}");
                            let _ = link
                                .call::<Value>(Request::PushFailed { key, ids, reason: Some(format!("{e:#}")) })
                                .await;
                        }
                    }
                });
            }
            Event::AgyStart { req_id, cwd, title, model, prompt } => {
                let link = link.clone();
                let bin = agentapi_bin();
                tokio::spawn(async move {
                    match start_desktop_conversation(&bin, &cwd, &title, model.as_deref(), &prompt).await {
                        Ok(id) => {
                            let _ = link
                                .call::<Value>(Request::AgyStarted { req_id, conversation_id: Some(id), error: None })
                                .await;
                        }
                        Err(e) => {
                            eprintln!("reason-network agy-sidecar: starting conversation in {cwd}: {e:#}");
                            let _ = link
                                .call::<Value>(Request::AgyStarted {
                                    req_id,
                                    conversation_id: None,
                                    error: Some(format!("{e:#}")),
                                })
                                .await;
                        }
                    }
                });
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;

    /// Writes an executable test script through a child process so this process never holds a writable fd on it
    /// (avoids Linux `ETXTBSY` when another parallel test thread forks concurrently).
    fn write_script(path: &Path, body: &str) {
        use std::io::Write;
        let mut child = std::process::Command::new("sh")
            .args(["-c", r#"cat > "$1" && chmod 755 "$1""#, "--"])
            .arg(path)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(body.as_bytes()).unwrap();
        assert!(child.wait().unwrap().success());
    }

    fn temp_script(name: &str, body: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("rn-agy-sidecar-{name}-{}", ulid::Ulid::generate()));
        fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("agentapi");
        write_script(&bin, body);
        (dir, bin)
    }

    #[tokio::test]
    async fn agentapi_send_message_passes_expected_args_and_catches_json_and_exit_errors() {
        let id = "a85a0dea-e20e-4d7e-af8d-fca0b9a86766";
        let (dir, ok_bin) = temp_script(
            "ok",
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$(dirname \"$0\")/args.txt\"\nprintf '{\"ok\":true}\\n'\n",
        );
        deliver_via_agentapi(&ok_bin, id, "Peerly · alice", "hello\nline2").await.unwrap();
        let args = fs::read_to_string(dir.join("args.txt")).unwrap();
        assert_eq!(args, format!("send-message\n--title=Peerly · alice\n--\n{id}\nhello\nline2\n"));
        let _ = fs::remove_dir_all(&dir);

        let (dir, json_err_bin) =
            temp_script("json-err", "#!/bin/sh\nprintf '{\"error\":\"ANTIGRAVITY_LS_ADDRESS is not set\"}\\n'\n");
        let err = deliver_via_agentapi(&json_err_bin, id, "t", "hi").await.unwrap_err().to_string();
        assert!(err.contains("ANTIGRAVITY_LS_ADDRESS is not set"), "{err}");
        let _ = fs::remove_dir_all(&dir);

        let (dir, exit_err_bin) = temp_script("exit-err", "#!/bin/sh\necho 'boom' >&2\nexit 2\n");
        let err = deliver_via_agentapi(&exit_err_bin, id, "t", "hi").await.unwrap_err().to_string();
        assert!(err.contains("boom"), "{err}");
        let _ = fs::remove_dir_all(&dir);

        assert!(deliver_via_agentapi(&exit_err_bin, "not-a-uuid", "t", "hi").await.is_err());

        let ls_dir = std::env::temp_dir().join(format!("rn-agy-ls-{}", ulid::Ulid::generate()));
        fs::create_dir_all(&ls_dir).unwrap();
        let ls_bin = ls_dir.join("language_server");
        write_script(
            &ls_bin,
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$(dirname \"$0\")/ls_args.txt\"\nprintf '{\"ok\":true}\\n'\n",
        );
        deliver_via_agentapi(&ls_bin, id, "t", "hi").await.unwrap();
        let ls_args = fs::read_to_string(ls_dir.join("ls_args.txt")).unwrap();
        assert_eq!(ls_args, format!("agentapi\nsend-message\n--title=t\n--\n{id}\nhi\n"));
        let _ = fs::remove_dir_all(&ls_dir);

        // `agy` CLI (which AGY CLI exposes via ANTIGRAVITY_AGENTAPI_EXE) also invokes `agentapi` as a subcommand.
        let agy_dir = std::env::temp_dir().join(format!("rn-agy-cli-{}", ulid::Ulid::generate()));
        fs::create_dir_all(&agy_dir).unwrap();
        let agy_bin = agy_dir.join("agy");
        write_script(
            &agy_bin,
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$(dirname \"$0\")/agy_args.txt\"\nprintf '{\"ok\":true}\\n'\n",
        );
        deliver_via_agentapi(&agy_bin, id, "t", "hi").await.unwrap();
        let agy_args = fs::read_to_string(agy_dir.join("agy_args.txt")).unwrap();
        assert_eq!(agy_args, format!("agentapi\nsend-message\n--title=t\n--\n{id}\nhi\n"));
        let _ = fs::remove_dir_all(&agy_dir);
    }

    #[tokio::test]
    async fn create_via_conversation_service_handles_unmatched_codex_project_cleanly() {
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let created_id = "11111111-2222-4333-8444-555555555555";
        let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let captured_srv = captured.clone();

        tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let n = sock.read(&mut tmp).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(split) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..split]);
                        let cl = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if buf.len() >= split + 4 + cl {
                            break;
                        }
                    }
                }
                let split = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
                let head = String::from_utf8_lossy(&buf[..split]).to_string();
                let body: Value = serde_json::from_slice(&buf[split + 4..]).unwrap();
                let resp_json = if head.contains("ListConversations") {
                    json!({"conversations": []})
                } else {
                    captured_srv.lock().unwrap().push(body);
                    json!({"conversation": {"id": created_id}})
                };
                let resp_bytes = serde_json::to_vec(&resp_json).unwrap();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    resp_bytes.len()
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
                sock.write_all(&resp_bytes).await.unwrap();
            }
        });

        let id = create_via_conversation_service(
            &addr,
            "csrf-test",
            "/tmp/codex-only-repo",
            "出方案 · 测试",
            Some("gemini-4-neon-high"),
            "请先读黑板",
            &[],
        )
        .await
        .unwrap();
        assert_eq!(id, created_id);

        let sent = captured.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].get("projectId").is_none(), "unmatched project should omit projectId");
        assert_eq!(sent[0]["title"], "出方案 · 测试");
        assert_eq!(sent[0]["model"], "gemini-4-neon-high");
        assert_eq!(sent[0]["tags"], json!([crate::BRAND_SLUG]));
        let prompt_text = sent[0]["prompt"][0]["text"].as_str().unwrap();
        assert!(prompt_text.contains("工作目录：/tmp/codex-only-repo"));
        assert!(prompt_text.contains("请先读黑板"));
    }
}
