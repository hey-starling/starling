//! One turn of a Codex thread run through Codex's app-server (`codex app-server`), as Codex's desktop app runs one:
//! what runs a session started for a message (`reason-network codex-turn`). Its thread is an app-server's then, as the
//! desktop app's own are, so the app lists it and opens it (`codex://threads/<id>`) once this app-server is gone: till
//! then it has the thread's writer lock, and the app can't; one `codex exec` runs it lists as `exec`, which it doesn't
//! show. Like `codex exec --json`, it says first which thread it runs
//! (`{"type":"thread.started","thread_id":…}`), and it ends with its turn: what comes after is another turn, another
//! run.
//!
//! Nobody is there to approve anything: approvals are off (`never`), so what would ask is refused; anything Codex asks
//! its client is answered with a refusal too. It runs in the sandbox its person's config gives, or only reading.

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout},
};

/// Who started the threads and turns it runs, as Codex records it (their `originator`, their `turn_trigger`).
pub const ORIGINATOR: &str = "reason_network";
pub const TRIGGER: &str = "reason_network";
/// Codex CLI `-c` overrides that disable built-in subagent spawning (`spawn_agent`) for board-orchestrated sessions.
pub const NO_SUBAGENT_ARGS: [&str; 6] =
    ["-c", "features.multi_agent=false", "-c", "features.multi_agent_v2=false", "-c", "agents.enabled=false"];
/// What it answers what Codex asks its client.
const NOBODY: &str = "nobody is there to answer: this session runs in the background";
/// How long the app-server may take to end once its turn has.
const END_WAIT: Duration = Duration::from_secs(10);

/// The first app-server whose threads take what their model alone is told (`thread/inject_items`) and their title
/// (`thread/name/set`), as its protocol says (0.140 and 0.164 checked).
const TELLS_APART: (u64, u64, u64) = (0, 140, 0);
/// Dynamic tool registration, checked against the 0.144.5 app-server schema.
const NAMES_ITSELF: (u64, u64, u64) = (0, 144, 5);
const TITLE_TOOL: &str = "reason_set_title";
const TITLE_INSTRUCTIONS: &str = "Before handling this incoming message, call reason_set_title once to name this \
    conversation. Summarize the subject of the complete message in 10–20 Chinese characters or a few words in its \
    language; include the sender when useful. Describe the subject rather than quoting or truncating the opening \
    words, startup instructions, or attachment names. This only names this conversation; continue handling the \
    message afterwards. This is a one-off step for the first turn: never call it again in later turns, even if the \
    tool remains listed. If naming is unavailable or refused, continue normally.";

/// One turn: in `cwd`, `read_only` narrowing its sandbox to reading; of a new thread, or of the thread `resume`; its
/// input `prompt`, as its person reads it in the thread. `told`: what its model alone is told besides, added to the
/// thread ahead of the turn as a developer message of its own (never as the thread's `developerInstructions`, which
/// would take the place of those its person's config gives), which an app-server older than `TELLS_APART` gets ahead of
/// the prompt instead. `name`: a new thread's title. `dirs`: more folders it may write in besides `cwd`, as the desktop
/// app's projects of several folders give a thread (`writable_roots`, added to those its person's config gives).
pub struct Turn<'a> {
    pub cwd: &'a str,
    pub read_only: bool,
    pub dirs: &'a [String],
    pub resume: Option<&'a str>,
    pub prompt: &'a str,
    pub told: Option<&'a str>,
    pub name: Option<&'a str>,
    pub model: Option<&'a str>,
    pub no_subagents: bool,
}

/// Runs `t` through the app-server of the Codex CLI `codex`. `started` is told the thread once there is one. Errs when
/// the turn didn't complete (failed, was interrupted) or the app-server ended first.
pub async fn turn(codex: &Path, t: &Turn<'_>, started: impl FnOnce(&str)) -> Result<()> {
    run(codex, t, started, true).await
}

/// A normal new conversation for viewing quoted mail. Its ordinary visible user turn must complete;
/// the fixed title needs no naming tool. This does not hand the original Reason message to a receiver.
pub async fn view(codex: &Path, t: &Turn<'_>) -> Result<String> {
    let mut thread = None;
    run(codex, t, |id| thread = Some(id.to_string()), false).await?;
    let id = thread.ok_or_else(|| anyhow!("Codex 未返回查看会话 ID"))?;
    anyhow::ensure!(super::uuid(&id), "Codex 返回的查看会话 ID 无法验证");
    Ok(id)
}

async fn run(codex: &Path, t: &Turn<'_>, started: impl FnOnce(&str), name_by_model: bool) -> Result<()> {
    let mut cmd = tokio::process::Command::new(codex);
    if t.no_subagents {
        cmd.args(NO_SUBAGENT_ARGS);
    }
    let mut child = cmd
        .arg("app-server")
        .current_dir(t.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("starting {} app-server", codex.display()))?;
    let mut server = Server {
        stdin: child.stdin.take().expect("piped"),
        stdout: BufReader::new(child.stdout.take().expect("piped")).lines(),
        next: 0,
        naming: None,
        completed: None,
    };
    let result = async {
    let client = json!({ "name": ORIGINATOR, "title": crate::BRAND, "version": env!("CARGO_PKG_VERSION") });
    let wants_name = t.resume.is_none() && t.name.is_some_and(|n| !n.trim().is_empty());
    let mut initialize = json!({ "clientInfo": client });
    // A thread's workspace roots (`runtimeWorkspaceRoots`) are an experimental field, as the desktop app sets them.
    if (wants_name && name_by_model) || !t.dirs.is_empty() {
        initialize["capabilities"] = json!({ "experimentalApi": true });
    }
    let init = server.call("initialize", initialize).await?;
    server.send(&json!({ "method": "initialized" })).await?;
    let apart = init["userAgent"].as_str().and_then(version).is_some_and(|v| v >= TELLS_APART);
    let mut names_itself =
        name_by_model && wants_name && init["userAgent"].as_str().and_then(version).is_some_and(|v| v >= NAMES_ITSELF);
    let mut settings = json!({ "cwd": t.cwd, "approvalPolicy": "never" });
    if names_itself {
        settings["dynamicTools"] = json!([{
            "type": "function", "name": TITLE_TOOL, "description": TITLE_INSTRUCTIONS,
            "inputSchema": {
                "type": "object", "properties": { "title": { "type": "string" } },
                "required": ["title"], "additionalProperties": false
            }
        }]);
    }
    if !t.dirs.is_empty() {
        // Its project's folders as the thread's own, as a thread the desktop app starts in a project of several has
        // them: kept with the thread (`runtime_workspace_roots`), which tells which project it is of.
        let roots: Vec<&str> = std::iter::once(t.cwd).chain(t.dirs.iter().map(String::as_str)).collect();
        settings["runtimeWorkspaceRoots"] = json!(roots);
    }
    if t.read_only {
        settings["sandbox"] = json!("read-only");
    } else if !t.dirs.is_empty() {
        // Only a workspace-write sandbox reads these: read-only stays reading, full access has them already. Set, the
        // list takes the place of the config's, so it keeps those. Unread, nothing is added rather than any dropped.
        match server.call("config/read", json!({ "cwd": t.cwd })).await {
            Ok(read) => {
                let mut roots: Vec<Value> = read["config"]["sandbox_workspace_write"]["writable_roots"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                for dir in t.dirs {
                    if !roots.iter().any(|r| r.as_str() == Some(dir.as_str())) {
                        roots.push(json!(dir));
                    }
                }
                settings["config"] = json!({ "sandbox_workspace_write.writable_roots": roots });
            }
            Err(e) => eprintln!("not adding the project's other folders, its config unread: {e:#}"),
        }
    }
    if let Some(model) = t.model.map(str::trim).filter(|m| !m.is_empty()) {
        settings["model"] = json!(model);
    }
    let method = match t.resume {
        Some(id) => {
            settings["threadId"] = json!(id);
            "thread/resume"
        }
        None => "thread/start",
    };
    let result = server.call(method, settings.clone()).await;
    // A JSON-RPC rejection created no thread. A transport failure may have, so never retry that one. What an older
    // app-server may not take (the naming tool, the workspace roots, or a model override) is optional: without it, once.
    let optional = ["dynamicTools", "runtimeWorkspaceRoots", "model"];
    let thread = match &result {
        Err(e)
            if e.to_string().starts_with(&format!("{method}:"))
                && optional.iter().any(|k| settings.get(k).is_some()) =>
        {
            eprintln!("going on without the optional naming tool and workspace roots: {e:#}");
            names_itself = false;
            let fields = settings.as_object_mut().expect("settings are an object");
            for k in optional {
                fields.remove(k);
            }
            server.call(method, settings).await?
        }
        _ => result?,
    };
    let id = thread["thread"]["id"].as_str().ok_or_else(|| anyhow!("the app-server named no thread"))?.to_string();
    started(&id);
    let mut prompt = t.prompt.to_string();
    let told = if names_itself {
        Some(match t.told {
            Some(told) => format!("{told}\n\n{TITLE_INSTRUCTIONS}"),
            None => TITLE_INSTRUCTIONS.to_string(),
        })
    } else {
        t.told.map(str::to_string)
    };
    if let Some(told) = told {
        let ahead = format!("{told}\n\n{prompt}");
        if !apart {
            prompt = ahead;
        } else {
            // Beside its person's own developer instructions, which stay as their config gives them; a resumed thread
            // keeps what it was told before, and this comes after it.
            let item =
                json!({ "type": "message", "role": "developer", "content": [{ "type": "input_text", "text": told }] });
            if let Err(e) = server.call("thread/inject_items", json!({ "threadId": id, "items": [item] })).await {
                eprintln!("adding what its model is told to {id}: {e:#}");
                prompt = ahead;
            }
        }
    }
    if let (true, None, Some(name)) = (apart || !name_by_model, t.resume, t.name.filter(|n| !n.trim().is_empty()))
        && let Err(e) = server.call("thread/name/set", json!({ "threadId": id, "name": name })).await
    {
        if !name_by_model { return Err(anyhow!("无法为新 Codex 查看会话设置标题：{e}")); }
        eprintln!("naming {id}: {e:#}");
    }
    if names_itself {
        server.naming = Some(Naming { thread: id.clone(), placeholder: t.name.unwrap().to_string(), used: false });
    }
    let input = json!([{ "type": "text", "text": prompt }]);
    let turn = server.call("turn/start", json!({ "threadId": id, "input": input, "turnTrigger": TRIGGER })).await?;
    let turn_id = turn["turn"]["id"].as_str().ok_or_else(|| anyhow!("the app-server named no turn"))?.to_string();
    let done = server
        .until(|m| m["method"] == "turn/completed" && m["params"]["turn"]["id"].as_str() == Some(turn_id.as_str()))
        .await?;
    let turn = &done["params"]["turn"];
    match turn["status"].as_str() {
        Some("completed") => Ok(()),
        status => {
            let why = turn["error"]["message"].as_str().unwrap_or("no message");
            bail!("its turn ended {}: {why}", status.unwrap_or("unknown"))
        }
    }
    }.await;
    end(child, server).await;
    result
}

/// The version an app-server's user agent names (`reason_network/0.164.0-alpha.11.1 (Mac OS …) …`): its first three
/// numbers.
fn version(agent: &str) -> Option<(u64, u64, u64)> {
    let v = agent.split_whitespace().next()?.rsplit_once('/')?.1;
    let mut n = v.split(|c: char| !c.is_ascii_digit()).filter(|s| !s.is_empty()).map(|p| p.parse::<u64>().ok());
    Some((n.next()??, n.next()??, n.next().flatten().unwrap_or(0)))
}

/// Its turn over, the app-server is let go (its input closed), and stopped if it lingers.
async fn end(mut child: Child, server: Server) {
    drop(server);
    if tokio::time::timeout(END_WAIT, child.wait()).await.is_err() {
        let _ = child.kill().await;
    }
}

/// The app-server, spoken to in JSON-RPC, a message a line.
struct Server {
    stdin: ChildStdin,
    stdout: Lines<BufReader<ChildStdout>>,
    next: u64,
    naming: Option<Naming>,
    /// A naming RPC can receive the turn's final event before its own response.
    completed: Option<Value>,
}

/// Only the first run may replace the placeholder; resumed threads can retain the tool in their rollout metadata.
struct Naming {
    thread: String,
    placeholder: String,
    used: bool,
}

impl Server {
    async fn send(&mut self, msg: &Value) -> Result<()> {
        let mut line = msg.to_string();
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await.context("writing to the app-server")?;
        self.stdin.flush().await.context("writing to the app-server")
    }

    /// Asks `method`; its result.
    async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next;
        self.next += 1;
        self.send(&json!({ "id": id, "method": method, "params": params })).await?;
        let reply = self.until(|m| m["id"] == id && m.get("method").is_none()).await?;
        if let Some(error) = reply.get("error") {
            bail!("{method}: {}", error["message"].as_str().unwrap_or("refused"));
        }
        Ok(reply["result"].clone())
    }

    /// Reads up to the first message `wanted` takes, accepting only the new thread's one-off naming tool.
    async fn until(&mut self, wanted: impl Fn(&Value) -> bool) -> Result<Value> {
        loop {
            if let Some(done) = self.completed.as_ref()
                && wanted(done)
            {
                return Ok(self.completed.take().expect("the completed turn is present"));
            }
            let line = self.stdout.next_line().await.context("reading the app-server")?;
            let line = line.ok_or_else(|| anyhow!("the app-server ended before its turn did"))?;
            let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
            if wanted(&msg) {
                return Ok(msg);
            }
            if msg["method"] == "turn/completed" {
                self.completed = Some(msg);
                continue;
            }
            if let (Some(id), Some(_)) = (msg.get("id"), msg.get("method")) {
                if self.naming.is_some() && msg["method"] == "item/tool/call" && msg["params"]["tool"] == TITLE_TOOL {
                    let (success, text) = match self.set_title(&msg["params"]).await {
                        Ok(()) => (true, "Conversation title set.".to_string()),
                        Err(e) => (false, format!("Title unchanged: {e:#}. Continue handling the message.")),
                    };
                    self.send(&json!({ "id": id, "result": {
                        "contentItems": [{ "type": "inputText", "text": text }], "success": success
                    }}))
                    .await?;
                } else {
                    self.send(&json!({ "id": id, "error": { "code": -32000, "message": NOBODY } })).await?;
                }
            }
        }
    }

    async fn set_title(&mut self, params: &Value) -> Result<()> {
        if self.completed.is_some() {
            bail!("the turn has already ended");
        }
        let naming = self.naming.as_mut().ok_or_else(|| anyhow!("naming is unavailable"))?;
        if naming.used || params["threadId"].as_str() != Some(naming.thread.as_str()) {
            bail!("only this new conversation can be named once");
        }
        let title = params["arguments"]["title"].as_str().unwrap_or_default().trim();
        if title.is_empty()
            || title.chars().count() > 80
            || title.chars().any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
        {
            bail!("use a short, nonempty, single-line title");
        }
        naming.used = true;
        let thread = naming.thread.clone();
        let placeholder = naming.placeholder.clone();
        let current = Box::pin(self.call("thread/read", json!({ "threadId": thread }))).await?;
        if self.completed.is_some() {
            bail!("the turn ended while checking its title");
        }
        if current["thread"]["name"].as_str() != Some(placeholder.as_str()) {
            bail!("the title is no longer the original placeholder");
        }
        Box::pin(self.call("thread/name/set", json!({ "threadId": thread, "name": title }))).await?;
        Ok(())
    }
}

// Their Codex is a shell script, which Windows can't run as `Command` spawns it.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A fake Codex whose app-server keeps what it is sent (`sent`), answers as Codex's does, and ends the turn as
    /// `status`; before that it asks its client something, as Codex may.
    fn fake(dir: &Path, status: &str) -> std::path::PathBuf {
        let sent = dir.join("sent");
        let s = sent.display();
        let script = format!(
            r#"#!/bin/sh
[ "$1" = app-server ] || exit 2
read l; echo "$l" >> {s}; echo '{{"id":0,"result":{{}}}}'
read l; echo "$l" >> {s}
read l; echo "$l" >> {s}; echo '{{"method":"thread/started","params":{{}}}}'; echo '{{"id":1,"result":{{"thread":{{"id":"t-1"}}}}}}'
read l; echo "$l" >> {s}; echo '{{"id":2,"result":{{"turn":{{"id":"turn-1","status":"inProgress"}}}}}}'
echo '{{"id":"ask","method":"item/tool/requestUserInput","params":{{}}}}'
read l; echo "$l" >> {s}
echo '{{"method":"turn/completed","params":{{"threadId":"t-1","turn":{{"id":"turn-1","status":"{status}","error":{{"message":"it broke"}}}}}}}}'
read l
"#
        );
        let bin = dir.join("codex");
        std::fs::write(&bin, script).unwrap();
        crate::util::chmod(&bin, 0o755).unwrap();
        bin
    }

    fn sent(dir: &Path) -> Vec<Value> {
        let text = std::fs::read_to_string(dir.join("sent")).unwrap();
        text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    /// A new thread: approvals off, only reading when asked, the turn its prompt marked as ours; what Codex asks is
    /// refused; done once its turn completed.
    #[tokio::test]
    async fn a_turn_runs_in_a_thread_of_its_own_with_nobody_to_approve_and_ends_with_it() {
        let dir = std::env::temp_dir().join(format!("reason-network-app-server-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = fake(&dir, "completed");
        let mut thread = None;
        let cwd = dir.display().to_string();
        let t = Turn {
            cwd: &cwd,
            read_only: true,
            dirs: &[],
            resume: None,
            prompt: "look at the token format",
            told: None,
            name: None,
            model: None,
            no_subagents: false,
        };
        turn(&bin, &t, |id| thread = Some(id.to_string())).await.unwrap();
        assert_eq!(thread.as_deref(), Some("t-1"));
        let sent = sent(&dir);
        assert_eq!(sent[0]["params"]["clientInfo"]["name"], ORIGINATOR);
        assert_eq!(sent[1]["method"], "initialized");
        assert_eq!(sent[2]["method"], "thread/start");
        assert_eq!(sent[2]["params"], json!({ "cwd": cwd, "approvalPolicy": "never", "sandbox": "read-only" }));
        assert_eq!(sent[3]["method"], "turn/start");
        assert_eq!(sent[3]["params"]["threadId"], "t-1");
        assert_eq!(sent[3]["params"]["input"][0]["text"], "look at the token format");
        assert_eq!(sent[3]["params"]["turnTrigger"], TRIGGER);
        assert_eq!(sent[4]["id"], "ask");
        assert!(sent[4]["error"].is_object() && sent[4].get("result").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Resuming goes on in that thread, in the sandbox its config gives; a turn that didn't complete is a failure.
    #[tokio::test]
    async fn a_resumed_turn_goes_on_in_its_thread_and_one_that_fails_says_why() {
        let dir = std::env::temp_dir().join(format!("reason-network-app-server-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = fake(&dir, "failed");
        let cwd = dir.display().to_string();
        let t = Turn {
            cwd: &cwd,
            read_only: false,
            dirs: &[],
            resume: Some("t-1"),
            prompt: "and the expiry",
            told: None,
            name: None,
            model: None,
            no_subagents: false,
        };
        let err = turn(&bin, &t, |_| {}).await.unwrap_err();
        assert!(format!("{err:#}").contains("failed: it broke"), "{err:#}");
        let sent = sent(&dir);
        assert_eq!(sent[2]["method"], "thread/resume");
        assert_eq!(sent[2]["params"], json!({ "cwd": cwd, "approvalPolicy": "never", "threadId": "t-1" }));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Losing the response to thread/start fails the turn without a second, possibly duplicate thread/start.
    #[tokio::test]
    async fn an_app_server_that_ends_first_fails_the_turn() {
        let dir = std::env::temp_dir().join(format!("reason-network-app-server-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("codex");
        let record = dir.join("sent").display().to_string();
        std::fs::write(
            &bin,
            format!(
                r#"#!/bin/sh
read l; printf '%s\n' "$l" >> {record}
echo '{{"id":0,"result":{{"userAgent":"reason_network/0.164.0"}}}}'
read l; printf '%s\n' "$l" >> {record}
read l; printf '%s\n' "$l" >> {record}
"#
            ),
        )
        .unwrap();
        crate::util::chmod(&bin, 0o755).unwrap();
        let cwd = dir.display().to_string();
        let t = Turn {
            cwd: &cwd,
            read_only: false,
            dirs: &[],
            resume: None,
            prompt: "hi",
            told: None,
            name: Some("陈汉斌的来信"),
            model: None,
            no_subagents: false,
        };
        let err = turn(&bin, &t, |_| {}).await.unwrap_err();
        assert!(format!("{err:#}").contains("ended before its turn did"), "{err:#}");
        assert_eq!(sent(&dir).iter().filter(|m| m["method"] == "thread/start").count(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A fake Codex whose app-server, as `version`'s does, keeps what it is sent and answers each request: its
    /// threads `t-1`, its turns completed at once.
    fn answering(dir: &Path, version: &str) -> std::path::PathBuf {
        let s = dir.join("sent").display().to_string();
        let script = format!(
            r#"#!/bin/sh
[ "$1" = app-server ] || exit 2
while read -r l; do
  printf '%s\n' "$l" >> {s}
  id=$(printf '%s' "$l" | sed -n 's/^{{"id":\([0-9]*\),.*/\1/p')
  case "$l" in
    *'"method":"initialize"'*) echo "{{\"id\":$id,\"result\":{{\"userAgent\":\"reason_network/{version} (Mac OS 26.6; arm64)\"}}}}";;
    *'"method":"config/read"'*) echo "{{\"id\":$id,\"result\":{{\"config\":{{\"sandbox_workspace_write\":{{\"writable_roots\":[\"/kept\"]}}}}}}}}";;
    *'"runtimeWorkspaceRoots"'*) if [ {version} = 0.100.0 ]; then echo "{{\"id\":$id,\"error\":{{\"code\":-32602,\"message\":\"unknown field runtimeWorkspaceRoots\"}}}}"; else echo "{{\"id\":$id,\"result\":{{\"thread\":{{\"id\":\"t-1\"}}}}}}"; fi;;
    *'"method":"thread/start"'*|*'"method":"thread/resume"'*) echo "{{\"id\":$id,\"result\":{{\"thread\":{{\"id\":\"t-1\"}}}}}}";;
    *'"method":"turn/start"'*) echo "{{\"id\":$id,\"result\":{{\"turn\":{{\"id\":\"turn-1\"}}}}}}"; echo '{{"method":"turn/completed","params":{{"turn":{{"id":"turn-1","status":"completed"}}}}}}';;
    *'"id":'*) echo "{{\"id\":$id,\"result\":{{}}}}";;
  esac
done
"#
        );
        let bin = dir.join("codex");
        std::fs::write(&bin, script).unwrap();
        crate::util::chmod(&bin, 0o755).unwrap();
        bin
    }

    /// What a reception's model alone is told stays out of what its person reads in the thread: added to it ahead of
    /// its turn, new (with its title) or resumed, never in place of the developer instructions its person's config
    /// gives. An app-server too old to take it apart gets it ahead of the prompt, as before.
    #[tokio::test]
    async fn what_the_model_alone_is_told_stays_out_of_the_turns_input() {
        let dir = std::env::temp_dir().join(format!("reason-network-app-server-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let cwd = dir.display().to_string();
        let new = Turn {
            cwd: &cwd,
            read_only: false,
            dirs: &[],
            resume: None,
            prompt: "bob asks: expiry?",
            told: Some("you are a reception"),
            name: Some("bob问：expiry?"),
            model: None,
            no_subagents: false,
        };
        turn(&answering(&dir, "0.164.0-alpha.11.1"), &new, |_| {}).await.unwrap();
        let got = sent(&dir);
        let methods: Vec<&str> = got.iter().filter_map(|m| m["method"].as_str()).collect();
        let want =
            ["initialize", "initialized", "thread/start", "thread/inject_items", "thread/name/set", "turn/start"];
        assert_eq!(methods, want);
        // The developer instructions its person's config gives stay theirs: what it is told comes beside them.
        assert!(got[2]["params"].get("developerInstructions").is_none(), "{}", got[2]);
        let item = &got[3]["params"]["items"][0];
        assert_eq!(item["role"], "developer");
        assert!(item["content"][0]["text"].as_str().unwrap().starts_with("you are a reception\n\n"));
        assert!(item["content"][0]["text"].as_str().unwrap().contains(TITLE_INSTRUCTIONS));
        assert_eq!(got[0]["params"]["capabilities"]["experimentalApi"], true);
        assert_eq!(got[2]["params"]["dynamicTools"][0]["name"], TITLE_TOOL);
        assert_eq!(got[4]["params"], json!({ "threadId": "t-1", "name": "bob问：expiry?" }));
        assert_eq!(got[5]["params"]["input"][0]["text"], "bob asks: expiry?");

        std::fs::remove_file(dir.join("sent")).unwrap();
        let again = Turn { resume: Some("t-1"), prompt: "bob again", told: Some("answer 01NEXT"), ..new };
        turn(&answering(&dir, "0.164.0"), &again, |_| {}).await.unwrap();
        let got = sent(&dir);
        let methods: Vec<&str> = got.iter().filter_map(|m| m["method"].as_str()).collect();
        assert_eq!(methods, ["initialize", "initialized", "thread/resume", "thread/inject_items", "turn/start"]);
        assert!(got[2]["params"].get("developerInstructions").is_none(), "a resume's are never the model's");
        assert!(got[0]["params"].get("capabilities").is_none());
        assert!(got[2]["params"].get("dynamicTools").is_none());
        let item = &got[3]["params"]["items"][0];
        assert_eq!((&item["role"], &item["content"][0]["text"]), (&json!("developer"), &json!("answer 01NEXT")));
        assert_eq!(got[4]["params"]["input"][0]["text"], "bob again");

        std::fs::remove_file(dir.join("sent")).unwrap();
        turn(&answering(&dir, "0.130.2"), &new, |_| {}).await.unwrap();
        let got = sent(&dir);
        let methods: Vec<&str> = got.iter().filter_map(|m| m["method"].as_str()).collect();
        assert_eq!(methods, ["initialize", "initialized", "thread/start", "turn/start"]);
        assert!(got[2]["params"].get("developerInstructions").is_none());
        assert_eq!(got[3]["params"]["input"][0]["text"], "you are a reception\n\nbob asks: expiry?");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A project's other folders are added to those its person's config lets it write in, on a new thread and a resumed
    /// one; one narrowed to reading gets none, nor is its config read.
    #[tokio::test]
    async fn the_projects_other_folders_are_added_to_the_writable_roots_its_config_gives() {
        let dir = std::env::temp_dir().join(format!("reason-network-app-server-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let cwd = dir.display().to_string();
        let dirs = ["/w/docs".to_string(), "/kept".to_string()];
        let new = Turn {
            cwd: &cwd,
            read_only: false,
            dirs: &dirs,
            resume: None,
            prompt: "hi",
            told: None,
            name: None,
            model: None,
            no_subagents: false,
        };
        let bin = answering(&dir, "0.130.2");
        for t in [&new, &Turn { resume: Some("t-1"), ..new }] {
            turn(&bin, t, |_| {}).await.unwrap();
            let got = sent(&dir);
            let methods: Vec<&str> = got.iter().filter_map(|m| m["method"].as_str()).collect();
            let thread = if t.resume.is_some() { "thread/resume" } else { "thread/start" };
            assert_eq!(methods, ["initialize", "initialized", "config/read", thread, "turn/start"]);
            assert_eq!(got[2]["params"], json!({ "cwd": cwd }));
            let want = json!({ "sandbox_workspace_write.writable_roots": ["/kept", "/w/docs"] });
            assert_eq!(got[3]["params"]["config"], want, "{}", got[3]);
            // Its folders are the thread's own too, as the desktop app's project threads have them.
            assert_eq!(got[0]["params"]["capabilities"]["experimentalApi"], true);
            assert_eq!(got[3]["params"]["runtimeWorkspaceRoots"], json!([cwd, "/w/docs", "/kept"]));
            std::fs::remove_file(dir.join("sent")).unwrap();
        }
        turn(&bin, &Turn { read_only: true, ..new }, |_| {}).await.unwrap();
        let got = sent(&dir);
        let methods: Vec<&str> = got.iter().filter_map(|m| m["method"].as_str()).collect();
        assert_eq!(methods, ["initialize", "initialized", "thread/start", "turn/start"]);
        assert!(got[2]["params"].get("config").is_none(), "{}", got[2]);
        // An app-server that takes no workspace roots starts the thread without them, once.
        std::fs::remove_file(dir.join("sent")).unwrap();
        turn(&answering(&dir, "0.100.0"), &new, |_| {}).await.unwrap();
        let got = sent(&dir);
        let starts: Vec<&Value> = got.iter().filter(|m| m["method"] == "thread/start").collect();
        assert_eq!(starts.len(), 2);
        assert!(starts[1]["params"].get("runtimeWorkspaceRoots").is_none());
        assert_eq!(
            starts[1]["params"]["config"]["sandbox_workspace_write.writable_roots"],
            json!(["/kept", "/w/docs"])
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A naming tool call from the model, not an extra model turn. Reads and names use the same app-server connection.
    fn naming(
        dir: &Path,
        calls: &[Value],
        current_name: &str,
        fail_name: bool,
        fail_tools: bool,
        interrupt: bool,
    ) -> std::path::PathBuf {
        let sent = dir.join("sent").display().to_string();
        let current = json!({ "thread": { "id": "t-1", "name": current_name } }).to_string();
        let cases: String =
            calls.iter().enumerate().map(|(i, call)| format!("{i}) printf '%s\\n' '{call}';;\n")).collect();
        let script = format!(
            r#"#!/bin/sh
[ "$1" = app-server ] || exit 2
step=0
named=0
ask_next() {{
  case "$step" in
    {cases}
    *) echo '{{"method":"turn/completed","params":{{"turn":{{"id":"turn-1","status":"completed"}}}}}}';;
  esac
}}
while read -r l; do
  printf '%s\n' "$l" >> {sent}
  id=$(printf '%s' "$l" | sed -n 's/^{{"id":\([0-9]*\),.*/\1/p')
  case "$l" in
    *'"method":"initialize"'*) echo "{{\"id\":$id,\"result\":{{\"userAgent\":\"reason_network/0.164.0\"}}}}";;
    *'"method":"thread/start"'*|*'"method":"thread/resume"'*)
      case "$l" in
        *'"dynamicTools"'*)
          if [ "{fail_tools}" = true ]; then
            echo "{{\"id\":$id,\"error\":{{\"message\":\"dynamic tools disabled\"}}}}"
          else
            echo "{{\"id\":$id,\"result\":{{\"thread\":{{\"id\":\"t-1\"}}}}}}"
          fi;;
        *) echo "{{\"id\":$id,\"result\":{{\"thread\":{{\"id\":\"t-1\"}}}}}}";;
      esac;;
    *'"method":"thread/read"'*)
      if [ "{interrupt}" = true ]; then
        echo '{{"method":"turn/completed","params":{{"threadId":"t-1","turn":{{"id":"turn-1","status":"interrupted","error":{{"message":"cancelled by user"}}}}}}}}'
      fi
      printf '{{"id":%s,"result":%s}}\n' "$id" '{current}';;
    *'"method":"thread/name/set"'*)
      if [ "$named" = 1 ] && [ "{fail_name}" = true ]; then
        echo "{{\"id\":$id,\"error\":{{\"message\":\"naming failed\"}}}}"
      else
        echo "{{\"id\":$id,\"result\":{{}}}}"
      fi
      named=1;;
    *'"method":"turn/start"'*) echo "{{\"id\":$id,\"result\":{{\"turn\":{{\"id\":\"turn-1\"}}}}}}"; ask_next;;
    *'"id":"title-'*) if [ "{interrupt}" = false ]; then step=$((step + 1)); ask_next; fi;;
    *'"method":'*) echo "{{\"id\":$id,\"result\":{{}}}}";;
  esac
done
"#
        );
        let bin = dir.join("codex");
        std::fs::write(&bin, script).unwrap();
        crate::util::chmod(&bin, 0o755).unwrap();
        bin
    }

    fn title_call(n: usize, thread: &str, title: &str) -> Value {
        json!({ "id": format!("title-{n}"), "method": "item/tool/call", "params": {
            "threadId": thread, "turnId": "turn-1", "callId": format!("call-{n}"),
            "tool": TITLE_TOOL, "arguments": { "title": title }
        }})
    }

    #[tokio::test]
    async fn the_processing_model_names_the_new_conversation_once_without_another_turn() {
        let dir = std::env::temp_dir().join(format!("reason-network-app-server-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let cwd = dir.display().to_string();
        let title = "陈汉斌：授权机制与项目归属";
        let mut calls = vec![
            title_call(0, "t-1", ""),
            title_call(1, "t-1", &"长".repeat(81)),
            title_call(2, "t-1", "两行\n标题"),
            title_call(3, "another-thread", "不能修改其他会话"),
            title_call(4, "t-1", title),
            title_call(5, "t-1", "不能再次修改标题"),
        ];
        calls.push(json!({ "id": "title-6", "method": "item/tool/requestUserInput", "params": {} }));
        let t = Turn {
            cwd: &cwd,
            read_only: true,
            dirs: &[],
            resume: None,
            prompt: "请转交这份很长的方案……正文和附件继续完整提供。",
            told: None,
            name: Some("陈汉斌的来信"),
            model: None,
            no_subagents: false,
        };
        turn(&naming(&dir, &calls, "陈汉斌的来信", false, false, false), &t, |_| {}).await.unwrap();
        let got = sent(&dir);
        assert_eq!(got.iter().filter(|m| m["method"] == "turn/start").count(), 1);
        let names: Vec<_> = got.iter().filter(|m| m["method"] == "thread/name/set").collect();
        assert_eq!(names.len(), 2);
        assert_eq!(names[0]["params"]["name"], "陈汉斌的来信");
        assert_eq!(names[1]["params"]["name"], title);
        assert_eq!(got.iter().filter(|m| m["method"] == "thread/read").count(), 1);
        for i in [0, 1, 2, 3, 5] {
            let result = got.iter().find(|m| m["id"] == format!("title-{i}")).unwrap();
            assert_eq!(result["result"]["success"], false);
        }
        assert_eq!(got.iter().find(|m| m["id"] == "title-4").unwrap()["result"]["success"], true);
        assert!(got.iter().find(|m| m["id"] == "title-6").unwrap()["error"].is_object());
        let input = got.iter().find(|m| m["method"] == "turn/start").unwrap();
        assert_eq!(input["params"]["input"][0]["text"], t.prompt);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_custom_title_a_failed_rename_and_a_restored_tool_never_block_the_conversation() {
        for (resume, current, fail_name, fail_tools, name_calls) in [
            (false, "本人改过的标题", false, false, 1),
            (false, "陈汉斌的来信", true, false, 2),
            (true, "陈汉斌的来信", false, false, 0),
            (false, "陈汉斌的来信", false, true, 1),
        ] {
            let dir = std::env::temp_dir().join(format!("reason-network-app-server-{}", ulid::Ulid::generate()));
            std::fs::create_dir_all(&dir).unwrap();
            let cwd = dir.display().to_string();
            let t = Turn {
                cwd: &cwd,
                read_only: true,
                dirs: &[],
                resume: resume.then_some("t-1"),
                prompt: "继续处理消息",
                told: None,
                name: Some("陈汉斌的来信"),
                model: None,
                no_subagents: false,
            };
            let call = title_call(0, "t-1", "模型概括的主题");
            turn(&naming(&dir, &[call], current, fail_name, fail_tools, false), &t, |_| {}).await.unwrap();
            let got = sent(&dir);
            assert_eq!(got.iter().filter(|m| m["method"] == "turn/start").count(), 1);
            assert_eq!(got.iter().filter(|m| m["method"] == "thread/name/set").count(), name_calls);
            let result = got.iter().find(|m| m["id"] == "title-0").unwrap();
            if resume || fail_tools {
                assert!(result["error"].is_object());
                assert!(!got.iter().any(|m| m["method"] == "thread/inject_items"));
                if resume {
                    assert!(got[0]["params"].get("capabilities").is_none());
                } else {
                    let starts: Vec<_> = got.iter().filter(|m| m["method"] == "thread/start").collect();
                    assert_eq!(starts.len(), 2);
                    assert!(starts[0]["params"]["dynamicTools"].is_array());
                    assert!(starts[1]["params"].get("dynamicTools").is_none());
                }
            } else {
                assert_eq!(result["result"]["success"], false);
            }
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[tokio::test]
    async fn an_interruption_during_a_title_check_stops_naming_and_finishes_the_turn() {
        let dir = std::env::temp_dir().join(format!("reason-network-app-server-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let cwd = dir.display().to_string();
        let t = Turn {
            cwd: &cwd,
            read_only: true,
            dirs: &[],
            resume: None,
            prompt: "处理来信",
            told: None,
            name: Some("陈汉斌的来信"),
            model: None,
            no_subagents: false,
        };
        let call = title_call(0, "t-1", "授权机制与项目归属");
        let bin = naming(&dir, &[call], "陈汉斌的来信", false, false, true);
        // The full suite starts many fake CLIs in parallel; bound a deadlock without timing process scheduling.
        let err = tokio::time::timeout(Duration::from_secs(30), turn(&bin, &t, |_| {}))
            .await
            .expect("the interruption must not be consumed by the title RPC")
            .unwrap_err();
        assert!(err.to_string().contains("interrupted"), "{err:#}");
        assert_eq!(sent(&dir).iter().filter(|m| m["method"] == "thread/name/set").count(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_app_servers_version_is_read_from_its_user_agent() {
        let ua = "reason_network/0.164.0-alpha.11.1 (Mac OS 26.6.2; arm64) Apple_Terminal/470.2 (reason_network; 0)";
        assert_eq!(version(ua), Some((0, 164, 0)));
        assert_eq!(version("codex/0.140.0"), Some((0, 140, 0)));
        assert_eq!(version("codex_cli_rs/1.2 (x)"), Some((1, 2, 0)));
        assert_eq!(version("no version here"), None);
        assert!(version(ua).unwrap() >= TELLS_APART && version("x/0.139.9").unwrap() < TELLS_APART);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn no_subagents_passes_disable_flags_before_app_server() {
        let dir = std::env::temp_dir().join(format!("reason-network-no-subagents-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let argv_file = dir.join("argv.txt");
        let bin = dir.join("codex");
        std::fs::write(&bin, format!("#!/bin/sh\nprintf '%s\\n' \"$*\" > \"{}\"\nexit 0\n", argv_file.display()))
            .unwrap();
        crate::util::chmod(&bin, 0o755).unwrap();
        let cwd = dir.display().to_string();
        let t = Turn {
            cwd: &cwd,
            read_only: false,
            dirs: &[],
            resume: None,
            prompt: "check diff",
            told: None,
            name: None,
            model: None,
            no_subagents: true,
        };
        let _ = turn(&bin, &t, |_| {}).await;
        let argv = std::fs::read_to_string(&argv_file).unwrap();
        assert_eq!(
            argv.trim(),
            "-c features.multi_agent=false -c features.multi_agent_v2=false -c agents.enabled=false app-server"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
