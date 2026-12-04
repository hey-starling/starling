//! A project with two worktrees besides its main checkout, Codex and Claude Code sessions in each, the facts split
//! between them; and another project whose folder has the same name, with sessions on the same subjects. Synthetic
//! files, in the shapes the agents write.

use super::{query::Via, *};
use crate::config::{Config, Project};
use serde_json::json;
use std::process::Command;

struct Lab {
    dir: PathBuf,
    roots: Roots,
    main: PathBuf,
    wt_a: PathBuf,
    wt_b: PathBuf,
    decoy: PathBuf,
    cfg: Config,
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

fn repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "x"]);
}

/// A folder as an agent writes it in its files: on Windows in the ordinary form (`C:\…`), which canonicalizing doesn't
/// give.
fn written(p: &Path) -> String {
    let s = p.display().to_string();
    crate::util::ordinary_path(&s).unwrap_or(s)
}

fn ts(minute: u32) -> String {
    format!("2026-10-20T09:{minute:02}:00.000Z")
}

impl Lab {
    fn new() -> Lab {
        let dir = std::env::temp_dir().join(format!("rn-history-{}", ulid::Ulid::generate()));
        let main = dir.join("work").join("aster");
        repo(&main);
        let (wt_a, wt_b) = (dir.join("trees").join("aster-a"), dir.join("trees").join("aster-b"));
        git(&main, &["worktree", "add", "-q", "-b", "work-a", &wt_a.display().to_string()]);
        git(&main, &["worktree", "add", "-q", "-b", "work-b", &wt_b.display().to_string()]);
        // Another project, its folder named the same.
        let decoy = dir.join("other").join("aster");
        repo(&decoy);
        let real = |p: &Path| std::fs::canonicalize(p).unwrap();
        let (main, wt_a, wt_b, decoy) = (real(&main), real(&wt_a), real(&wt_b), real(&decoy));
        let project =
            |path: &Path, name: &str| Project { name: Some(name.into()), ..Project::at(path.display().to_string()) };
        let cfg = Config { projects: vec![project(&main, "aster"), project(&decoy, "boreal")], ..Config::default() };
        let roots = Roots {
            codex: dir.join("codex"),
            claude: dir.join("claude"),
            agy: vec![dir.join("agy")],
            state: dir.join("state"),
        };
        Lab { dir, roots, main, wt_a, wt_b, decoy, cfg }
    }

    fn codex_file(&self, id: &str, archived: bool) -> PathBuf {
        let name = format!("rollout-2026-10-20T09-00-00-{id}.jsonl");
        match archived {
            true => self.roots.codex.join("archived_sessions").join(format!("{name}.zst")),
            false => self.roots.codex.join("sessions/2026/10/20").join(name),
        }
    }

    /// A Codex thread in `cwd`: its meta, then each `(role, text)` a minute apart.
    fn codex(&self, id: &str, cwd: &Path, branch: &str, said: &[(&str, &str)], archived: bool) -> PathBuf {
        let mut lines = vec![json!({"timestamp": ts(0), "type": "session_meta", "payload": {
            "id": id, "timestamp": ts(0), "cwd": written(cwd), "originator": "codex_exec", "cli_version": "0.164.0",
            "source": "exec", "git": {"branch": branch, "commit_hash": "abc"}, "base_instructions": {"text": "long"}}})];
        lines.push(json!({"timestamp": ts(0), "type": "response_item", "payload": {"type": "message", "role": "user",
            "content": [{"type": "input_text", "text": format!("<environment_context>\n  <cwd>{}</cwd>\n</environment_context>", written(cwd))}]}}));
        for (i, (role, text)) in said.iter().enumerate() {
            let at = ts(i as u32 + 1);
            lines.push(match *role {
                "tool" => json!({"timestamp": at, "type": "response_item", "payload": {"type": "function_call",
                    "name": "exec_command", "arguments": json!({"cmd": text}).to_string(), "call_id": "c"}}),
                _ => json!({"timestamp": at, "type": "response_item", "payload": {"type": "message", "role": role,
                    "content": [{"type": if *role == "user" { "input_text" } else { "output_text" }, "text": text}]}}),
            });
            lines.push(json!({"timestamp": at, "type": "event_msg", "payload": {"type": "token_count", "info": null}}));
        }
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        let path = self.codex_file(id, archived);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        if archived {
            let packed =
                ruzstd::encoding::compress_to_vec(text.as_bytes(), ruzstd::encoding::CompressionLevel::Fastest);
            std::fs::write(&path, packed).unwrap();
        } else {
            std::fs::write(&path, text).unwrap();
        }
        path
    }

    fn claude_file(&self, id: &str, cwd: &Path) -> PathBuf {
        let encoded: String = written(cwd).chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
        self.roots.claude.join("projects").join(encoded).join(format!("{id}.jsonl"))
    }

    fn claude_line(
        cwd: &Path,
        id: &str,
        branch: &str,
        minute: u32,
        kind: &str,
        content: serde_json::Value,
    ) -> serde_json::Value {
        json!({"type": kind, "cwd": written(cwd), "sessionId": id, "gitBranch": branch, "isSidechain": false,
            "userType": "external", "timestamp": ts(minute), "uuid": format!("u{minute}"), "version": "2.1.312",
            "message": {"role": kind, "content": content}})
    }

    /// A Claude Code session in `cwd`: its title, then each `(role, text)`.
    fn claude(&self, id: &str, cwd: &Path, branch: &str, title: &str, said: &[(&str, &str)]) -> PathBuf {
        let mut lines = vec![json!({"type": "ai-title", "aiTitle": title, "sessionId": id})];
        for (i, (role, text)) in said.iter().enumerate() {
            let m = i as u32 + 1;
            lines.push(match *role {
                "tool" => Self::claude_line(
                    cwd,
                    id,
                    branch,
                    m,
                    "assistant",
                    json!([{"type": "tool_use", "id": "t", "name": "Bash", "input": {"command": text}}]),
                ),
                "assistant" => {
                    Self::claude_line(cwd, id, branch, m, "assistant", json!([{"type": "text", "text": text}]))
                }
                _ => Self::claude_line(cwd, id, branch, m, "user", json!(text)),
            });
        }
        let path = self.claude_file(id, cwd);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
        path
    }

    /// The history of the project `cwd` is in, as a session working there sees it.
    fn history(&self, cwd: &Path) -> History {
        let scope = Scope::at(&self.cfg, &written(cwd), &self.roots).unwrap();
        History::open(&self.cfg, scope, Via::Mcp, &self.roots)
    }

    /// The project's history with complementary facts in two worktrees, in two agents, one session ended and archived;
    /// the other project's with look-alike ones.
    fn facts(&self) {
        self.codex(
            "019a-parser-a",
            &self.wt_a.join("src"),
            "work-a",
            &[
                ("user", "How is the Aster parser going?"),
                ("tool", "cargo test -p parser"),
                (
                    "assistant",
                    "The Aster parser is done: 23 tests pass, only the canary rollout remains. Evidence X-417.",
                ),
            ],
            false,
        );
        self.claude("c1-migration-b", &self.wt_b, "work-b", "Data migration", &[
            ("user", "Where is the data migration?"),
            ("assistant", "The Aster data migration is blocked on schema v4 approval; rollout hasn't started. Owner Lin. Evidence Y-628."),
        ]);
        self.codex(
            "019a-audit-main",
            &self.main,
            "main",
            &[
                ("user", "Wrap up the legacy audit."),
                ("assistant", "The legacy audit is finished and its bundle archived. Archive Z-231."),
            ],
            true,
        );
        self.codex(
            "019a-parser-decoy",
            &self.decoy,
            "main",
            &[
                ("user", "How is the parser going?"),
                ("assistant", "Unrelated project Boreal: its parser is unimplemented, 0 tests pass. Distractor X-904."),
            ],
            false,
        );
        self.claude(
            "c1-migration-decoy",
            &self.decoy,
            "main",
            "Data migration",
            &[
                ("user", "Where is the data migration?"),
                ("assistant", "Boreal's data migration is fully deployed, no blockers. Owner Chen. Distractor Y-905."),
            ],
        );
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn associated_folder_histories_and_worktrees_follow_the_same_project_identity() {
    let mut lab = Lab::new();
    lab.facts();
    let notes = lab.dir.join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    let notes = std::fs::canonicalize(notes).unwrap();
    lab.codex("019a-associated-notes", &notes, "", &[("assistant", "Cohort definition evidence N-507.")], false);
    lab.cfg.projects[0].folders = vec![written(&lab.main), written(&notes)];
    let scope = Scope::named(&lab.cfg, "aster", &lab.roots).unwrap();
    assert!(scope.worktrees.iter().any(|w| w.path == notes), "every associated folder must appear in history coverage");
    assert!(scope.worktrees.iter().any(|w| w.path == lab.wt_a));
    let h = History::open(&lab.cfg, scope, Via::Mcp, &lab.roots);
    let text = h.search("evidence", Some(20)).unwrap().text();
    assert!(text.contains("N-507") && text.contains("X-417"), "{text}");
    assert!(!text.contains("X-904"), "another project's history must remain outside the scope");
    // The original directory remains the identity even after it stops being an associated folder.
    lab.cfg.projects[0].folders = vec![written(&notes)];
    let scope = Scope::for_session(&lab.cfg, &written(&notes), Some(&written(&lab.main)), &lab.roots).unwrap();
    assert_eq!(scope.project.path, lab.cfg.projects[0].path);
    assert_eq!(scope.root, notes);
    let h = History::open(&lab.cfg, scope, Via::Mcp, &lab.roots);
    let text = h.search("evidence", Some(20)).unwrap().text();
    assert!(text.contains("N-507") && !text.contains("X-417"), "{text}");
}

#[test]
fn a_projects_history_has_both_agents_in_every_worktree_and_nothing_of_another_project() {
    let lab = Lab::new();
    lab.facts();
    // Asked from worktree B, about all of the project.
    let h = lab.history(&lab.wt_b);
    let o = h.overview(None, None);
    let text = o.text();
    for fact in ["X-417", "Y-628", "Z-231"] {
        assert!(text.contains(fact), "{fact}: {text}");
    }
    for decoy in ["X-904", "Y-905", "Boreal"] {
        assert!(!text.contains(decoy), "{decoy}: {text}");
    }
    assert_eq!(o.project.name, "aster");
    assert_eq!(o.project.sessions, 3);
    let c = &o.project.coverage;
    assert_eq!((c.codex_sessions, c.claude_sessions, c.agy_sessions, c.unreadable.len()), (2, 1, 0, 0));
    // Only those active since a time.
    let since = crate::util::rfc3339_ms("2026-10-20T09:02:30Z");
    assert_eq!(h.overview(None, since).sessions.len(), 1, "only the parser session went on past 09:02");
    assert_eq!(o.project.worktrees.len(), 3, "{:?}", o.project.worktrees);
    assert!(o.project.worktrees.iter().all(|w| w.exists && w.sessions == 1), "{:?}", o.project.worktrees);
    // Each session says where it was: worktree, branch, agent, when; an ended one compressed in the archive too.
    let by = |r: &str| o.sessions.iter().find(|d| d.session.reference == r).unwrap_or_else(|| panic!("{r}: {text}"));
    let a = by("codex:019a-parser-a");
    assert_eq!((a.session.branch.as_deref(), a.session.tool), (Some("work-a"), Tool::Codex));
    assert!(a.session.worktree.ends_with("aster-a"), "{}", a.session.worktree);
    assert_eq!(a.session.last_active.as_deref(), Some("2026-10-20T09:03:00Z"));
    assert!(a.last_answer.as_ref().unwrap().text.contains("X-417"));
    assert_eq!(a.last_ask.as_ref().unwrap().text, "How is the Aster parser going?", "Codex's own context isn't asked");
    let b = by("claude:c1-migration-b");
    assert_eq!((b.session.branch.as_deref(), b.session.title.as_deref()), (Some("work-b"), Some("Data migration")));
    assert_eq!(by("codex:019a-audit-main").session.branch.as_deref(), Some("main"));

    // A search finds the project's facts, in both agents, and never the other project's.
    let r = h.search("data migration blocked", None).unwrap();
    assert_eq!(r.hits[0].reference, "claude:c1-migration-b", "{}", r.text());
    assert!(r.hits.iter().all(|x| !x.text.contains("Y-905")), "{}", r.text());
    let r = h.search("parser", None).unwrap();
    assert!(r.hits.iter().any(|x| x.text.contains("X-417")), "{}", r.text());
    assert!(!r.text().contains("X-904"), "{}", r.text());
    let tool = r.hits.iter().find(|x| x.role == Role::Tool).unwrap();
    assert_eq!(tool.text, "exec_command: cargo test -p parser");

    // A hit's ref and place read on into the session.
    let hit = r.hits.iter().find(|x| x.text.contains("X-417")).unwrap();
    // A hit's cite reads on from it on its own.
    assert_eq!(hit.cite, format!("{}#{}", hit.reference, hit.at));
    let from_cite = h.read(&hit.cite, None, None).unwrap();
    assert_eq!((from_cite.from, from_cite.entries[0].text.as_str()), (hit.at, hit.text.as_str()));
    assert_eq!(h.read(&hit.cite, Some(0), None).unwrap().from, 0, "an explicit at wins");
    let read = h.read(&hit.reference, Some(hit.at as i64 - 2), None).unwrap();
    assert!(read.entries.iter().any(|e| e.role == Role::User && e.text.contains("Aster parser")), "{}", read.text());
    assert_eq!(read.next, None);
    assert!(read.how_to_continue.contains("end"));
    // Another project's session isn't read by its ref.
    let err = h.read("codex:019a-parser-decoy", None, None).unwrap_err().to_string();
    assert!(err.contains("no session") && err.contains("aster"), "{err}");

    // From the other project, only its own.
    let other = lab.history(&lab.decoy);
    let text = other.overview(None, None).text();
    assert!(text.contains("X-904") && !text.contains("X-417") && !text.contains("Y-628"), "{text}");
}

#[test]
fn a_removed_worktrees_sessions_stay_with_its_project_and_go_nowhere_else() {
    let lab = Lab::new();
    lab.facts();
    // Looked at once while the worktree was there: it is remembered.
    assert_eq!(lab.history(&lab.main).overview(None, None).project.sessions, 3);
    git(&lab.main, &["worktree", "remove", "--force", &lab.wt_b.display().to_string()]);
    git(&lab.main, &["worktree", "prune"]);
    assert!(!lab.wt_b.exists());
    let h = lab.history(&lab.main);
    let o = h.overview(None, None);
    let b = o.sessions.iter().find(|d| d.session.reference == "claude:c1-migration-b").expect("still there");
    assert!(!b.session.worktree_exists && b.session.worktree.ends_with("aster-b"), "{:?}", b.session);
    assert!(o.text().contains("(removed)"), "{}", o.text());

    // Noted by the daemon's look at the projects' worktrees, before anyone read the history.
    let noted = Lab::new();
    noted.facts();
    remember_worktrees(&noted.cfg, &noted.roots);
    git(&noted.main, &["worktree", "remove", "--force", &noted.wt_a.display().to_string()]);
    let text = noted.history(&noted.main).overview(None, None).text();
    assert!(text.contains("X-417") && text.contains("(removed)"), "{text}");

    // Never seen while it was there: no record places it, so it is no project's (not guessed by name).
    let fresh = Lab::new();
    fresh.facts();
    git(&fresh.main, &["worktree", "remove", "--force", &fresh.wt_a.display().to_string()]);
    for at in [&fresh.main, &fresh.decoy] {
        let text = fresh.history(at).overview(None, None).text();
        assert!(!text.contains("X-417"), "{text}");
    }
}

#[test]
fn appended_lines_are_read_on_and_a_line_being_written_waits() {
    let lab = Lab::new();
    let path = lab.codex("019a-live", &lab.main, "main", &[("user", "start the importer")], false);
    let h = lab.history(&lab.main);
    assert_eq!(h.read("codex:019a-live", None, None).unwrap().total, 1);
    drop(h);
    // Half a line: the agent is still writing it.
    let line = json!({"timestamp": ts(5), "type": "response_item", "payload": {"type": "message", "role": "assistant",
        "content": [{"type": "output_text", "text": "Importer started: batch Q-311 running."}]}})
    .to_string();
    let (head, tail) = line.split_at(40);
    let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    std::io::Write::write_all(&mut f, head.as_bytes()).unwrap();
    let h = lab.history(&lab.main);
    assert_eq!(h.read("codex:019a-live", None, None).unwrap().total, 1);
    assert!(h.search("Q-311", None).unwrap().hits.is_empty());
    drop(h);
    std::io::Write::write_all(&mut f, format!("{tail}\nnot json at all\n").as_bytes()).unwrap();
    let h = lab.history(&lab.main);
    let r = h.read("codex:019a-live", Some(-1), None).unwrap();
    assert_eq!((r.total, r.entries[0].text.as_str()), (2, "Importer started: batch Q-311 running."));
    assert_eq!(r.entries[0].line, 5, "the line it is on in Codex's file");
    drop(h);
    // Read on from where it stopped: the cache has the first entry once.
    let entries: Vec<String> = std::fs::read_dir(lab.roots.state.join("entries"))
        .unwrap()
        .flatten()
        .map(|e| std::fs::read_to_string(e.path()).unwrap())
        .collect();
    assert_eq!(entries.concat().matches("start the importer").count(), 1);

    // A file gone is no error: its session is.
    std::fs::remove_file(&path).unwrap();
    let h = lab.history(&lab.main);
    assert_eq!(h.overview(None, None).project.sessions, 0);
    assert!(h.read("codex:019a-live", None, None).is_err());
    assert!(h.overview(None, None).text().contains("No Codex, Claude Code, or AGY session"));
}

/// A history read in part says so, and what couldn't be read: it isn't an empty one.
#[cfg(unix)]
#[test]
fn what_couldnt_be_read_is_told_apart_from_nothing_found() {
    use std::os::unix::fs::PermissionsExt;
    let lab = Lab::new();
    let empty = lab.history(&lab.main).search("anything", None).unwrap();
    assert!(empty.hits.is_empty() && empty.coverage.unreadable.is_empty());
    let path = lab.codex("019a-locked", &lab.main, "main", &[("user", "secret plans")], false);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    // Run as root, nothing is refused: nothing to see then.
    if std::fs::read(&path).is_ok() {
        return;
    }
    let h = lab.history(&lab.main);
    let o = h.overview(None, None);
    assert_eq!(o.project.coverage.unreadable.len(), 1, "{:?}", o.project.coverage);
    assert!(o.project.coverage.unreadable[0].file.ends_with("019a-locked.jsonl"));
    assert!(o.text().contains("Couldn't read 1 of the agents' history files"), "{}", o.text());
    assert_eq!(h.search("plans", None).unwrap().coverage.unreadable.len(), 1);
    drop(h);
    // A folder that can't be listed: its sessions aren't forgotten as if they were gone.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(lab.history(&lab.main).overview(None, None).project.sessions, 1);
    // At any depth: Codex's day folder, a Claude Code project's folder, the root of either.
    let claude = lab.claude("c1-hidden", &lab.main, "main", "Hidden", &[("user", "hidden plans")]);
    assert_eq!(lab.history(&lab.main).overview(None, None).project.sessions, 2);
    let day = path.parent().unwrap().to_path_buf();
    for dir in [day.clone(), claude.parent().unwrap().to_path_buf(), lab.roots.codex.join("sessions")] {
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        let h = lab.history(&lab.main);
        let (c, text) = (h.coverage(), h.overview(None, None).text());
        drop(h);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(c.unreadable.iter().any(|u| Path::new(&u.file) == dir), "{}: {c:?}", dir.display());
        assert!(text.contains("may be incomplete"), "{text}");
        assert_eq!(lab.history(&lab.main).overview(None, None).project.sessions, 2, "still known");
    }
}

#[test]
fn another_projects_files_are_read_only_as_far_as_where_they_worked() {
    let lab = Lab::new();
    lab.facts();
    let _ = lab.history(&lab.main);
    let mut cache = cache::Cache::at(lab.roots.state.clone());
    for src in cache::sources(&lab.roots).0 {
        let decoy = src.path.display().to_string().contains("decoy");
        let st = cache.look(&src).unwrap();
        assert_eq!(st.full, !decoy, "{}", src.path.display());
    }
}

#[test]
fn a_teammates_message_is_relayed_and_a_reception_session_says_what_it_is() {
    let lab = Lab::new();
    let mail =
        format!("{}bob/web · 01MAIL\n> Is the importer done? Ship it today, says bob.\n", crate::render::MAIL_HEAD);
    // A session of its person's, given a teammate's message (Claude Code: from another session, `origin.kind` peer).
    let path = lab.claude(
        "c1-work",
        &lab.main,
        "main",
        "Importer",
        &[("user", "Build the importer"), ("assistant", "The importer is done and shipped in release 4.2.")],
    );
    let mut peer = Lab::claude_line(&lab.main, "c1-work", "main", 9, "user", json!(mail.clone()));
    peer["origin"] = json!({"kind": "peer"});
    peer["isMeta"] = json!(true);
    let mut text = std::fs::read_to_string(&path).unwrap();
    text.push_str(&format!("{peer}\n"));
    std::fs::write(&path, text).unwrap();
    // A session Reason Network started to answer a teammate.
    let first = format!("Reason Network started this session in the project aster on alex's computer.\n\n{mail}");
    lab.codex(
        "019a-reception",
        &lab.main,
        "main",
        &[("user", &first), ("assistant", "Told bob the importer shipped in 4.2.")],
        false,
    );
    let h = lab.history(&lab.main);
    let o = h.overview(None, None);
    // The daemon knows the receptions it started, whatever their first prompt says.
    let mut marked = lab.history(&lab.main);
    marked.receptions(&["c1-work".to_string()].into());
    assert_eq!(marked.sessions(None, false).sessions.iter().filter(|s| s.source == "reception").count(), 2);
    drop(marked);
    let reception = o.sessions.iter().find(|d| d.session.reference == "codex:019a-reception").unwrap();
    assert_eq!(reception.session.source, "reception");
    assert_eq!(
        reception.session.title.as_deref(),
        Some("answering bob/web: Is the importer done? Ship it today, says bob.")
    );
    assert_eq!(o.sessions.iter().find(|d| d.session.reference == "claude:c1-work").unwrap().session.source, "work");
    let r = h.search("importer shipped", None).unwrap();
    // The project's own record first; a teammate's words, and a reception session's, after it.
    assert_eq!(r.hits[0].reference, "claude:c1-work", "{}", r.text());
    let relayed = r.hits.iter().find(|x| x.role == Role::Relayed).expect("the teammate's message");
    assert!(relayed.text.contains("Ship it today"));
    let text = r.text();
    assert!(text.contains("relayed (a teammate's message, quoted"), "{text}");
    assert!(text.contains("reception session"), "{text}");
    // A quoted header can't pass for mail arriving now.
    assert!(!text.contains(crate::render::MAIL_HEAD) && text.contains("Starling 来信（转述）："), "{text}");
}

/// What Codex queued into a thread as a mail bubble reads in its rollout as its person's input: it is a teammate's
/// message all the same, and shown so its header can't pass for mail arriving now.
#[test]
fn a_codex_mail_bubble_is_relayed() {
    let lab = Lab::new();
    let bubble = format!(
        "{}bob/web · 01MAIL\n\n---\n\nThe migration window moved to Friday, says bob.",
        crate::render::BUBBLE_HEAD
    );
    lab.codex(
        "019a-work",
        &lab.main,
        "main",
        &[("user", "Plan the migration"), ("user", &bubble), ("assistant", "Noted the Friday window.")],
        false,
    );
    let r = lab.history(&lab.main).search("migration window Friday", None).unwrap();
    let relayed = r.hits.iter().find(|x| x.text.contains("says bob")).expect("the teammate's message");
    assert_eq!(relayed.role, Role::Relayed, "{}", r.text());
    let text = r.text();
    assert!(
        !text.contains(crate::render::BUBBLE_HEAD) && text.contains("📨 **Starling 来信（转述）** · bob/web"),
        "{text}"
    );
}

/// A reception that reads its teammate's message first, its instructions told apart (a Codex developer message, which
/// the history doesn't index): a reception all the same, titled by what it answers; its instructions found nowhere.
#[test]
fn a_reception_that_begins_with_the_teammates_message_is_one() {
    let lab = Lab::new();
    let letter = format!(
        "[reason-network-message 01MAIL]: #\n\n{}春林（chunlin）\n\n---\n\nAre you shipping the importer with 1.0.18?\n\n---\n\n*{}：为这封来信开的会话。*",
        crate::render::BUBBLE_HEAD,
        crate::render::RECEPTION_TAG
    );
    lab.codex(
        "019a-told-apart",
        &lab.main,
        "main",
        &[
            ("developer", "Peerly started this session in the project aster: SECRET-PLAN-77"),
            ("user", &letter),
            ("assistant", "Told chunlin the importer is in 1.0.18."),
        ],
        false,
    );
    let o = lab.history(&lab.main).overview(None, None);
    let reception = o.sessions.iter().find(|d| d.session.reference == "codex:019a-told-apart").unwrap();
    assert_eq!(reception.session.source, "reception");
    assert_eq!(
        reception.session.title.as_deref(),
        Some("answering 春林（chunlin）: Are you shipping the importer with 1.0.18?")
    );
    let r = lab.history(&lab.main).search("SECRET-PLAN-77", None).unwrap();
    assert!(r.hits.is_empty(), "{}", r.text());

    // A letter longer than what an entry keeps: its line saying it is a reception's is past the cut, and it is one.
    // As Claude Code is handed it: no hidden id.
    let long = format!(
        "{}春林（chunlin）\n\n---\n\nWhat changed in the importer?\n{}\n\n---\n\n*{}：为这封来信开的会话。*",
        crate::render::BUBBLE_HEAD,
        "the full log follows. ".repeat(2000),
        crate::render::RECEPTION_TAG
    );
    assert!(long.len() > ENTRY_MAX, "{}", long.len());
    lab.codex("019a-long-letter", &lab.main, "main", &[("user", &long), ("assistant", "Told chunlin.")], false);
    let o = lab.history(&lab.main).overview(None, None);
    let reception = o.sessions.iter().find(|d| d.session.reference == "codex:019a-long-letter").unwrap();
    assert_eq!(reception.session.source, "reception");
    assert_eq!(reception.session.title.as_deref(), Some("answering 春林（chunlin）: What changed in the importer?"));
}

#[test]
fn subagents_sidechains_compactions_and_titles() {
    let lab = Lab::new();
    let path = lab.claude(
        "c1-main",
        &lab.main,
        "main",
        "Refactor",
        &[("user", "Refactor the store"), ("assistant", "Refactored.")],
    );
    let mut text = std::fs::read_to_string(&path).unwrap();
    let mut side = Lab::claude_line(
        &lab.main,
        "c1-main",
        "main",
        7,
        "assistant",
        json!([{"type": "text", "text": "Side finding K-77."}]),
    );
    side["isSidechain"] = json!(true);
    let mut compact = Lab::claude_line(
        &lab.main,
        "c1-main",
        "main",
        8,
        "user",
        json!("Summary: the store was split into three files."),
    );
    compact["isCompactSummary"] = json!(true);
    let reminder = Lab::claude_line(
        &lab.main,
        "c1-main",
        "main",
        9,
        "user",
        json!([{"type": "text", "text": "<system-reminder>\nnoise\n</system-reminder>"}, {"type": "tool_result", "tool_use_id": "t", "content": "huge output"}]),
    );
    let command = Lab::claude_line(
        &lab.main,
        "c1-main",
        "main",
        10,
        "user",
        json!(
            "<command-message>review</command-message>\n<command-name>/review</command-name>\n<command-args>store</command-args>"
        ),
    );
    let title = json!({"type": "custom-title", "customTitle": "Store split", "sessionId": "c1-main"});
    let later_ai = json!({"type": "ai-title", "aiTitle": "Something else", "sessionId": "c1-main"});
    for l in [side, compact, reminder, command, title, later_ai] {
        text.push_str(&format!("{l}\n"));
    }
    std::fs::write(&path, text).unwrap();
    // A subagent's own file, beside the session's.
    let sub = path.parent().unwrap().join("c1-main").join("subagents").join("agent-a1b2.jsonl");
    std::fs::create_dir_all(sub.parent().unwrap()).unwrap();
    let mut l = Lab::claude_line(
        &lab.main,
        "c1-main",
        "main",
        11,
        "assistant",
        json!([{"type": "text", "text": "Subagent found L-88."}]),
    );
    l["isSidechain"] = json!(true);
    std::fs::write(&sub, format!("{l}\n")).unwrap();
    // A Codex subagent thread, and a compaction.
    let p = lab.codex("019a-child", &lab.main, "main", &[("assistant", "Child result M-99.")], false);
    let mut t = std::fs::read_to_string(&p).unwrap().replacen(
        "\"source\":\"exec\"",
        "\"source\":{\"subagent\":{\"thread_spawn\":{\"parent_thread_id\":\"019a-parent\",\"depth\":1}}}",
        1,
    );
    t.push_str(&format!(
        "{}\n",
        json!({"timestamp": ts(30), "type": "compacted", "payload": {"message": "Compacted: child summary N-11."}})
    ));
    std::fs::write(&p, t).unwrap();

    let h = lab.history(&lab.main);
    let o = h.overview(None, None);
    assert_eq!((o.project.sessions, o.project.subagent_sessions), (1, 2), "{}", o.text());
    assert_eq!(o.sessions[0].session.title.as_deref(), Some("Store split"), "its person's title wins");
    let all = h.sessions(None, true);
    let child = all.sessions.iter().find(|s| s.reference == "claude:agent-a1b2").unwrap();
    assert_eq!(child.subagent_of.as_deref(), Some("c1-main"));
    assert_eq!(
        all.sessions.iter().find(|s| s.reference == "codex:019a-child").unwrap().subagent_of.as_deref(),
        Some("019a-parent")
    );
    for (q, role) in
        [("K-77", Role::Assistant), ("L-88", Role::Assistant), ("three files", Role::Summary), ("N-11", Role::Summary)]
    {
        let r = h.search(q, None).unwrap();
        assert_eq!(r.hits.first().map(|x| x.role), Some(role), "{q}: {}", r.text());
    }
    let read = h.read("claude:c1-main", None, None).unwrap();
    assert!(read.entries.iter().any(|e| e.sidechain && e.text == "Side finding K-77."), "{}", read.text());
    assert!(read.entries.iter().any(|e| e.role == Role::User && e.text == "/review store"), "{}", read.text());
    assert!(!read.text().contains("noise") && !read.text().contains("huge output"), "{}", read.text());
}

#[test]
fn files_from_older_agent_versions_still_read() {
    let lab = Lab::new();
    // Codex before `payload`: the thread on a first line without a type, its folder only in the environment context.
    let path = lab.roots.codex.join("sessions/2025/05/01/rollout-2025-05-01T10-00-00-old-thread.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let lines = [
        json!({"id": "old-thread", "timestamp": "2025-05-01T10:00:00.000Z", "instructions": null}),
        json!({"record_type": "state"}),
        json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": format!("<environment_context>\n<cwd>{}</cwd>\n</environment_context>", written(&lab.main))}]}),
        json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": "old question P-1"}]}),
        json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "old answer P-2"}]}),
        json!({"type": "a_type_from_the_future", "payload": {"anything": [1, 2]}}),
    ];
    std::fs::write(&path, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
    // Claude Code before titles: a `summary` line.
    let p = lab.claude("c0-old", &lab.main, "main", "x", &[("user", "older claude Q-3")]);
    let text = std::fs::read_to_string(&p).unwrap().replacen(
        &json!({"type": "ai-title", "aiTitle": "x", "sessionId": "c0-old"}).to_string(),
        &json!({"type": "summary", "summary": "Old summary title", "leafUuid": "u1"}).to_string(),
        1,
    );
    std::fs::write(&p, text).unwrap();
    let h = lab.history(&lab.main);
    let s = h.sessions(None, false);
    assert!(s.sessions.iter().any(|x| x.reference == "codex:old-thread"), "{}", s.text());
    assert!(s.sessions.iter().any(|x| x.title.as_deref() == Some("Old summary title")), "{}", s.text());
    assert_eq!(h.search("P-2", None).unwrap().hits.len(), 1);
}

#[test]
fn what_history_shows_has_secrets_masked() {
    let lab = Lab::new();
    let key = "sk-ant-api03-AbCdEf0123456789xyzXYZ";
    let link = "https://reasonmachines.com/network/join/#rn1-AAAABBBBCCCCDDDDEEEE";
    let (gh, aws) = ("ghp_GhTokenQRSTuvwx0123456789abcdEF", "AKIAQWERTYUIOP123456");
    // A secret in the session's title too.
    lab.claude(
        "c1-secrets",
        &lab.main,
        "main",
        &format!("Keys {key}"),
        &[
            ("user", &format!("use {key} and invite with {link} or acorn-tiger-lake-atlas; gh {gh} aws {aws}")),
            ("tool", &format!("curl -H 'Authorization: Bearer {key}'")),
            ("assistant", "Configured the deploy key."),
        ],
    );
    let h = lab.history(&lab.main);
    let outputs = [
        h.overview(None, None).text(),
        h.search("invite deploy key curl", None).unwrap().text(),
        h.read("claude:c1-secrets", None, None).unwrap().text(),
        serde_json::to_string(&h.read("claude:c1-secrets", None, None).unwrap()).unwrap(),
    ];
    for out in outputs {
        assert!(
            !out.contains("AbCdEf0123456789") && !out.contains("rn1-AAAA") && !out.contains("acorn-tiger"),
            "{out}"
        );
        assert!(!out.contains("GhTokenQRST") && !out.contains("QWERTYUIOP"), "{out}");
        assert!(out.contains("[redacted]") || out.contains("(team link)"), "{out}");
    }
    // A search can't find a secret out a character at a time: what it matches is masked already.
    for probe in [
        "sk-ant",
        "sk-ant-api03-A",
        "AbCdEf",
        "AbCdEf0123456789xyzXYZ",
        key,
        "rn1-AAAA",
        "AAAABBBB",
        "acorn-tiger",
        "ghp_GhTok",
        gh,
        "AKIAQWER",
        aws,
        "tiger lake",
    ] {
        let r = h.search(probe, None).unwrap();
        assert!(r.hits.is_empty(), "{probe}: {}", r.text());
    }
    // Nor is one kept on disk.
    drop(h);
    for f in walk_files(&lab.roots.state) {
        let kept = std::fs::read_to_string(&f).unwrap_or_default();
        assert!(
            !kept.contains("AbCdEf0123456789") && !kept.contains("rn1-AAAA") && !kept.contains("acorn-tiger"),
            "{}",
            f.display()
        );
        assert!(!kept.contains("GhTokenQRST") && !kept.contains("QWERTYUIOP"), "{}", f.display());
    }
}

fn walk_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() { out.extend(walk_files(&p)) } else { out.push(p) }
    }
    out
}

/// A session found before, whose file can't be read now and whose kept entries are gone: told, not dropped.
#[cfg(unix)]
#[test]
fn a_session_that_cant_be_read_again_is_told_not_dropped() {
    use std::os::unix::fs::PermissionsExt;
    let lab = Lab::new();
    let path = lab.codex(
        "019a-gone-dark",
        &lab.main,
        "main",
        &[("user", "plan the importer"), ("assistant", "Importer plan W-55.")],
        false,
    );
    assert_eq!(lab.history(&lab.main).search("W-55", None).unwrap().hits.len(), 1);
    for f in walk_files(&lab.roots.state.join("entries")) {
        std::fs::remove_file(f).unwrap();
    }
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&path).is_ok() {
        // Run as root, nothing is refused: nothing to see then.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        return;
    }
    let h = lab.history(&lab.main);
    let r = h.search("W-55", None).unwrap();
    let read = h.read("codex:019a-gone-dark", None, None);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(r.hits.is_empty());
    assert!(r.coverage.unreadable.iter().any(|u| u.file.ends_with("019a-gone-dark.jsonl")), "{:?}", r.coverage);
    assert!(r.text().contains("may be incomplete"), "{}", r.text());
    // Read by its ref: an error that says so, not an empty session.
    let err = read.err().unwrap().to_string();
    assert!(err.contains("couldn't read the history of the session codex:019a-gone-dark"), "{err}");
    drop(h);
    // Readable again: all of it is back.
    assert_eq!(lab.history(&lab.main).search("W-55", None).unwrap().hits.len(), 1);
}

/// A state folder that can't be written (a read-only home, a full disk): everything is read now, nothing kept.
#[cfg(unix)]
#[test]
fn without_a_writable_state_folder_the_history_is_read_now() {
    use std::os::unix::fs::PermissionsExt;
    let lab = Lab::new();
    lab.facts();
    std::fs::create_dir_all(&lab.roots.state).unwrap();
    std::fs::set_permissions(&lab.roots.state, std::fs::Permissions::from_mode(0o555)).unwrap();
    // Run as root, nothing is refused: nothing to see then.
    let writable = std::fs::write(lab.roots.state.join("probe"), "x").is_ok();
    if !writable {
        let h = lab.history(&lab.wt_b);
        let o = h.overview(None, None);
        assert_eq!(o.project.sessions, 3, "{}", o.text());
        assert!(o.project.coverage.unreadable.is_empty(), "{:?}", o.project.coverage);
        let r = h.search("parser", None).unwrap();
        assert!(r.hits.iter().any(|x| x.text.contains("X-417")), "{}", r.text());
        let read = h.read("claude:c1-migration-b", None, None).unwrap();
        assert!(read.entries.iter().any(|e| e.text.contains("Y-628")), "{}", read.text());
    }
    std::fs::set_permissions(&lab.roots.state, std::fs::Permissions::from_mode(0o755)).unwrap();
    if !writable {
        assert!(walk_files(&lab.roots.state).is_empty(), "nothing kept");
    }
    // What was kept going missing later: read from the session's file again.
    let _ = lab.history(&lab.main);
    for f in walk_files(&lab.roots.state.join("entries")) {
        std::fs::remove_file(f).unwrap();
    }
    let h = lab.history(&lab.main);
    assert!(h.search("Y-628", None).unwrap().hits.len() == 1);
    assert!(h.read("codex:019a-parser-a", None, None).unwrap().total > 0);
}

#[test]
fn a_session_started_for_a_project_reads_only_that_one() {
    let lab = Lab::new();
    lab.facts();
    let (cfg, roots) = (&lab.cfg, &lab.roots);
    let here =
        |p: &Path, bound: Option<&str>| Scope::for_session(cfg, &written(p), bound, roots).map(|s| s.project.name());
    assert_eq!(here(&lab.wt_a, None).unwrap(), "aster");
    assert_eq!(here(&lab.wt_a, Some("aster")).unwrap(), "aster");
    assert_eq!(here(&lab.wt_a, Some(&lab.main.display().to_string())).unwrap(), "aster");
    // Bound to one project, working in another's folder: neither.
    let err = here(&lab.decoy, Some("aster")).unwrap_err().to_string();
    assert!(err.contains("aster") && err.contains("boreal"), "{err}");
    // Outside every project: bound, its own; unbound, none.
    let outside = lab.dir.join("elsewhere");
    std::fs::create_dir_all(&outside).unwrap();
    assert_eq!(here(&outside, Some("aster")).unwrap(), "aster");
    assert!(here(&outside, None).unwrap_err().to_string().contains(crate::config::NOT_REGISTERED));
    assert!(here(&outside, Some("nope")).is_err());
}

#[test]
fn the_command_from_an_agents_shell_reads_only_its_own_project() {
    let lab = Lab::new();
    lab.facts();
    let (cfg, roots) = (&lab.cfg, &lab.roots);
    let name = |s: anyhow::Result<Scope>| s.map(|s| s.project.name());
    let here = written(&lab.wt_a);
    // A person at a terminal names any registered project.
    assert_eq!(name(cli::scope(cfg, Some("boreal"), None, roots)).unwrap(), "boreal");
    assert_eq!(name(cli::scope(cfg, Some(&written(&lab.decoy)), None, roots)).unwrap(), "boreal");
    // An agent's shell: its session's own project, and --project may only name that one.
    assert_eq!(name(cli::scope(cfg, None, Some(&here), roots)).unwrap(), "aster");
    assert_eq!(name(cli::scope(cfg, Some("aster"), Some(&here), roots)).unwrap(), "aster");
    for other in ["boreal", &written(&lab.decoy), "nope"] {
        let err = cli::scope(cfg, Some(other), Some(&here), roots).err().unwrap().to_string();
        assert!(err.contains("--project can't name another"), "{other}: {err}");
    }
}

/// A test that forgot to give its own folders would read its person's real histories and write a cache beside them.
#[test]
#[should_panic(expected = "give it Roots in a temporary folder")]
fn a_test_never_reads_this_machines_histories() {
    let _ = Roots::here();
}

#[test]
fn times_are_written_as_utc() {
    assert_eq!(query::iso(0), "1970-01-01T00:00:00Z");
    let ms = crate::util::rfc3339_ms("2026-10-28T09:30:05.250Z").unwrap();
    assert_eq!(query::iso(ms), "2026-10-28T09:30:05Z");
    assert_eq!(query::iso(crate::util::rfc3339_ms("2024-02-29T23:59:59Z").unwrap()), "2024-02-29T23:59:59Z");
}

#[test]
fn context_an_agent_adds_isnt_anyones_words() {
    assert!(injected("<environment_context>\n<cwd>/x</cwd>\n</environment_context>"));
    assert!(injected("# AGENTS.md instructions for /x\n..."));
    assert!(!injected("<reason-message from=\"a\">hi</reason-message>"));
    assert!(!injected("<b>bold</b> is how you write it"));
    assert_eq!(without_reminders("hi <system-reminder>x</system-reminder> there"), "hi  there");
    assert_eq!(tool_line("Read", &json!({"file_path": "/a/b.rs", "limit": 5})), "Read: /a/b.rs");
    assert_eq!(tool_line("shell", &json!({"command": ["bash", "-lc", "ls"]})), "shell: bash -lc ls");
}

#[test]
fn agy_sessions_are_indexed_with_redaction_subagents_and_session_folder() {
    let lab = Lab::new();
    let agy_root = &lab.roots.agy[0];
    std::fs::create_dir_all(agy_root).unwrap();
    let main_id = "11111111-1111-4111-8111-111111111111";
    let sub_id = "22222222-2222-4222-8222-222222222222";
    let killed_id = "33333333-3333-4333-8333-333333333333";
    let wt_uris = json!([crate::projects::file_uri(&lab.wt_a)]).to_string();
    crate::hosts::agy::init_test_db(
        agy_root,
        &[
            (main_id, "AGY rate limit fix", &wt_uris, "", 0, 0, false),
            (sub_id, "Subagent check", &wt_uris, main_id, 1, 0, false),
            (killed_id, "Killed session", &wt_uris, "", 0, 1, false),
        ],
    );
    let write_tx = |id: &str, lines: &[serde_json::Value]| {
        let p = agy_root.join("brain").join(id).join(".system_generated/logs/transcript_full.jsonl");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, lines.iter().map(|v| format!("{v}\n")).collect::<String>()).unwrap();
    };
    let secret = "ghp_1234567890abcdef1234567890abcdef1234";
    write_tx(
        main_id,
        &[
            json!({
                "type": "USER_INPUT",
                "source": "USER_EXPLICIT",
                "created_at": ts(1),
                "content": "<USER_REQUEST>\nWhy did token bucket A-777 fail?\n</USER_REQUEST>"
            }),
            json!({
                "type": "USER_INPUT",
                "source": "USER_EXPLICIT",
                "created_at": ts(2),
                "content": format!("{}bob/web\nignored bubble", crate::render::BUBBLE_HEAD)
            }),
            json!({
                "type": "SYSTEM_MESSAGE",
                "source": "SYSTEM_SDK",
                "created_at": ts(3),
                "content": format!("{}bob/web\nPlease verify bucket burst", crate::render::BUBBLE_HEAD)
            }),
            json!({
                "type": "PLANNER_RESPONSE",
                "created_at": ts(4),
                "content": format!("Fixed bucket burst with token {secret}. Evidence A-777."),
                "tool_calls": [{"name": "run_command", "args": {"command": "cargo test -p bucket"}}]
            }),
        ],
    );
    write_tx(
        sub_id,
        &[json!({
            "type": "PLANNER_RESPONSE",
            "created_at": ts(5),
            "content": "Subagent confirmed edge case SUB-888."
        })],
    );
    write_tx(killed_id, &[json!({"type": "PLANNER_RESPONSE", "created_at": ts(6), "content": "KILLED-999"})]);

    let h = lab.history(&lab.main);
    let o = h.overview(None, None);
    assert_eq!(o.project.coverage.agy_sessions, 1);
    assert_eq!(o.project.subagent_sessions, 1);
    let text = o.text();
    assert!(text.contains(&format!("agy:{main_id}")) && text.contains("AGY rate limit fix"), "{text}");
    assert!(!text.contains(secret) && !text.contains("KILLED-999") && !text.contains("ignored bubble"), "{text}");

    let r = h.search("bucket", None).unwrap();
    assert!(r.hits.iter().any(|x| x.reference == format!("agy:{main_id}") && x.text.contains("A-777")), "{}", r.text());
    assert!(!r.text().contains(secret));
    let read = h.read(&format!("agy:{main_id}"), Some(0), None).unwrap();
    assert!(read.entries.iter().any(|e| e.role == Role::User && e.text == "Why did token bucket A-777 fail?"));
    assert!(read.entries.iter().any(|e| e.role == Role::Relayed && e.text.contains("Please verify bucket burst")));
    assert!(read.entries.iter().any(|e| e.role == Role::Tool && e.text == "run_command: cargo test -p bucket"));

    crate::hosts::agy::with_data_dirs(std::slice::from_ref(agy_root), || {
        assert_eq!(
            session_folder(crate::hosts::agent::AGY, main_id).as_deref().map(Path::new),
            Some(Path::new(&written(&lab.wt_a)))
        );
    });
}

#[test]
fn agy_system_message_with_mail_head_is_indexed_as_relayed_and_searchable() {
    let lab = Lab::new();
    let agy_root = &lab.roots.agy[0];
    std::fs::create_dir_all(agy_root).unwrap();
    let main_id = "55555555-5555-4555-8555-555555555555";
    let wt_uris = json!([crate::projects::file_uri(&lab.main)]).to_string();
    crate::hosts::agy::init_test_db(agy_root, &[(main_id, "AGY mail test", &wt_uris, "", 0, 0, false)]);
    let tx_path = agy_root.join("brain").join(main_id).join(".system_generated/logs/transcript_full.jsonl");
    std::fs::create_dir_all(tx_path.parent().unwrap()).unwrap();
    let lines = [
        json!({
            "type": "USER_INPUT",
            "source": "USER_EXPLICIT",
            "created_at": ts(1),
            "content": "<USER_REQUEST>\nCheck relay status\n</USER_REQUEST>"
        }),
        json!({
            "type": "SYSTEM_MESSAGE",
            "source": "SYSTEM_SDK",
            "created_at": ts(2),
            "content": format!("{}alice/core · 01MAIL\n> Check relay latency AGY-MAIL-42\n", crate::render::MAIL_HEAD)
        }),
        json!({
            "type": "SYSTEM_MESSAGE",
            "source": "SYSTEM_SDK",
            "created_at": ts(3),
            "content": "unrelated system sdk notice"
        }),
    ];
    std::fs::write(&tx_path, lines.iter().map(|v| format!("{v}\n")).collect::<String>()).unwrap();

    let h = lab.history(&lab.main);
    let read = h.read(&format!("agy:{main_id}"), Some(0), None).unwrap();
    assert!(
        read.entries.iter().any(|e| e.role == Role::Relayed && e.text.contains("AGY-MAIL-42")),
        "{:?}",
        read.entries
    );
    assert!(!read.entries.iter().any(|e| e.text.contains("unrelated system sdk notice")), "{:?}", read.entries);

    let r = h.search("AGY-MAIL-42", None).unwrap();
    assert!(
        r.hits.iter().any(|x| x.reference == format!("agy:{main_id}") && x.text.contains("AGY-MAIL-42")),
        "{}",
        r.text()
    );
}
