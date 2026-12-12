//! Project controls for the local page, using the registry's planning, persistence and live configuration.
use super::Daemon;
#[cfg(test)]
use crate::paths;
use crate::{
    config::{self, Config, Project},
    proto::{ProjectEdit, ProjectSaved},
};
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};

impl Daemon {
    pub(super) async fn load_validated_workflows(&self) -> Result<Vec<config::Workflow>> {
        let _edit = self.project_actions.lock().await;
        let (workflows, migrated) = config::migrate_workflows_at(&self.state.config())?;
        if migrated {
            self.reload_config();
        }
        Ok(workflows)
    }

    pub(super) async fn gui_save_workflow(&self, workflow: config::Workflow) -> Result<Vec<config::Workflow>> {
        let workflow = normalize_workflow(workflow, self.lang())?;
        let _edit = self.project_actions.lock().await;
        let workflows = config::upsert_workflow_at(&self.state.config(), workflow)?;
        self.reload_config();
        Ok(workflows)
    }

    pub(super) async fn gui_delete_workflow(&self, id: &str) -> Result<Vec<config::Workflow>> {
        let _edit = self.project_actions.lock().await;
        let workflows = config::delete_workflow_at(&self.state.config(), id)?;
        self.reload_config();
        Ok(workflows)
    }

    pub(super) async fn gui_projects(&self, refresh_candidates: bool) -> Result<Value> {
        // What desktop apps keep as projects, read only when asked, as a registration does: offered to import.
        let mut imports = Vec::new();
        if refresh_candidates {
            let cfg = self.cfg();
            let (found, kept) = tokio::task::spawn_blocking(move || {
                (crate::projects::candidates(&cfg), crate::projects::imports(&cfg))
            })
            .await?;
            *self.project_candidates.lock().unwrap() = found;
            imports = kept
                .into_iter()
                .map(|i| {
                    let shared: Vec<Value> =
                        i.shared.iter().map(|(folder, project)| json!({"folder": folder, "project": project})).collect();
                    json!({"name": i.name, "folders": i.folders, "shared": shared, "agents": i.agents, "last_used": i.last_used})
                })
                .collect();
        }
        let cfg = self.cfg();
        let candidates = self
            .project_candidates
            .lock()
            .unwrap()
            .iter()
            .filter(|c| cfg.unregistered(&c.path.display().to_string()))
            .map(|c| json!({"path": c.path, "agents": c.agents, "last_used": c.last_used, "folders": c.folders}))
            .collect::<Vec<_>>();
        let mut projects = Vec::with_capacity(cfg.projects.len());
        for p in &cfg.projects {
            let mut v = serde_json::to_value(p).expect("a project serializes");
            v["folders"] = json!(p.folder_paths().collect::<Vec<_>>());
            let repository = match &p.repository {
                Some(repository) => Some(repository.clone()),
                None => self.git(&config::expand_home(p.working_directory())).await.repo,
            };
            v["repository"] = json!(repository);
            let (on, agent) = session_choice(&cfg, &p.name());
            v["new_session"] = json!(on);
            v["new_session_agent"] = json!(agent);
            v["auto_answer"] = json!(answers(&cfg, &p.name()));
            v["revision"] = json!(revision(&cfg, p));
            projects.push(v);
        }
        Ok(json!({
            "projects": projects,
            "candidates": candidates,
            "imports": imports,
            "new_session_default": session_default(&cfg),
            "execution_mode": cfg.execution_mode,
            // The front desk: whether teammates may message this machine as a whole, and whether its receptions answer
            // by themselves at all (each project's `auto_answer` is within that).
            "lead": {
                "enabled": cfg.lead.enabled,
                "auto_answer": cfg.lead.auto_answer,
                "answer_default": cfg.lead.answer_default,
            },
        }))
    }

    pub(super) async fn gui_save_project(&self, edit: ProjectEdit) -> Result<ProjectSaved> {
        let lang = self.lang();
        let _edit = self.project_actions.lock().await;
        let cfg = Config::load_at(&self.state.config()).map_err(|e| {
            anyhow!(
                "{}",
                lang.pick(
                    format!("请先修复 {}：{e}", self.state.config().display()),
                    format!("Fix {} first: {e}", self.state.config().display()),
                )
            )
        })?;
        let (p, new) = plan(&cfg, &edit)?;
        if let Err(e) = unchanged_since(&cfg, &p, new, edit.revision.as_deref()) {
            // The page shows what is there now on its next read, not what this daemon read last.
            self.reload_config();
            return Err(e);
        }
        // The same check as the other switches, before anything is written.
        if let Some(agent) = edit.new_session_agent.as_deref()
            && !matches!(agent, "auto" | "codex" | "claude" | "agy" | "cursor")
        {
            bail!(
                "{}",
                lang.pick(
                    "新开会话只能选自动、Codex、Claude、AGY 或 Cursor",
                    "Default agent must be auto, Codex, Claude, AGY, or Cursor"
                )
            );
        }
        // Human browser registration needs no agent-induced system prompt. The project and its `[new_session]`
        // entry are one write, so a rename cannot land without the switch that was saved with it.
        let mut saved = self
            .register_project(
                &cfg,
                &edit.path,
                p,
                new,
                false,
                None,
                edit.new_session,
                edit.new_session_agent.as_deref(),
                edit.auto_answer,
                edit.create_only,
            )
            .await?;
        let cfg = self.cfg();
        let (on, agent) = session_choice(&cfg, &saved.project.name());
        let auto_answer = Some(answers(&cfg, &saved.project.name()));
        let stored = cfg.projects.iter().find(|q| q.path == saved.project.path).unwrap_or(&saved.project);
        let revision = Some(revision(&cfg, stored));
        saved.project.folders = saved.project.folder_paths().map(str::to_string).collect();
        Ok(ProjectSaved { new_session: Some(on), new_session_agent: Some(agent), auto_answer, revision, ..saved })
    }
}

/// A project as it is stored, its entry and its `[new_session]` and `[lead]` answer settings, in a few letters:
/// what a page's form of it was loaded from. Another project changing leaves it as it is.
fn revision(cfg: &Config, p: &Project) -> String {
    let name = p.name();
    let mut stored = json!({
        "project": p,
        "off": cfg.new_session.off.contains(&name),
        "agent": cfg.new_session.agents.get(&name),
    });
    // Only where it is off: a form loaded before this setting was is the same as it was.
    if !answers(cfg, &name) {
        stored["answer_off"] = json!(true);
    }
    blake3::hash(stored.to_string().as_bytes()).to_hex()[..16].to_string()
}

/// Refuses a save from a form loaded before its project changed elsewhere (the command line, another page): `loaded`
/// is its `revision` then. Written anyway, it would take back what was done there, a name teammates use included.
fn unchanged_since(cfg: &Config, p: &Project, new: bool, loaded: Option<&str>) -> Result<()> {
    let Some(loaded) = loaded else { return Ok(()) };
    let lang = crate::i18n::resolve(cfg.language);
    match cfg.projects.iter().find(|q| !new && q.path == p.path) {
        None => bail!("{}", lang.pick(REMOVED, REMOVED_EN)),
        Some(now) if revision(cfg, now) != loaded => bail!("{}", lang.pick(CHANGED, CHANGED_EN)),
        Some(_) => Ok(()),
    }
}

/// What the page is told when a save is refused that way. It knows them by `刚在别处` / `elsewhere`, and shows the project as it is.
const CHANGED: &str = "这个项目刚在别处被改过（比如命令行），这次没有保存。表单已换成现在的设置，请重新修改后再保存。";
const CHANGED_EN: &str = "This project was just changed elsewhere (for example, via CLI). Nothing was saved; reload and apply your edits again.";
const REMOVED: &str = "这个项目刚在别处取消注册了，这次没有保存。要重新注册，请在「注册项目」里填写。";
const REMOVED_EN: &str =
    "This project was just unregistered elsewhere. Nothing was saved; register it again if needed.";

/// A configured agent name as the page's choices. `claude-code` is the same agent as `claude`.
fn page_agent(name: &str) -> Option<&'static str> {
    match name {
        "codex" => Some("codex"),
        "claude" | crate::hosts::agent::CLAUDE_CODE => Some("claude"),
        crate::hosts::agent::AGY => Some("agy"),
        "cursor" | "cursor-agent" => Some("cursor"),
        _ => None,
    }
}

/// Whether `name` starts a session when none fits, and which agent the page offers (`auto`, `codex`, `claude`, `agy`).
/// `auto` follows [`session_default`]: the global `[new_session] agent` when one is set, otherwise Codex, Claude, then AGY.
fn session_choice(cfg: &Config, name: &str) -> (bool, String) {
    let on = !cfg.new_session.off.iter().any(|n| n == name);
    let agent = cfg.new_session.agents.get(name).and_then(|n| page_agent(n)).unwrap_or("auto");
    (on, agent.to_string())
}

/// Whether the project called `name` has its receptions answer by themselves, as its own setting has it
/// (`Lead::project_answers`, under `answer_default`); `[lead] auto_answer` off overrides every project's, and the page
/// says so.
fn answers(cfg: &Config, name: &str) -> bool {
    cfg.lead.project_answers(name)
}

/// What `auto` does on this machine: `codex`, `claude`, `agy`, or `auto` (Codex, Claude, then AGY) when no global agent is set.
fn session_default(cfg: &Config) -> &'static str {
    cfg.new_session.agent.as_deref().and_then(page_agent).unwrap_or("auto")
}

fn plan(cfg: &Config, edit: &ProjectEdit) -> Result<(Project, bool)> {
    if edit.workflows.is_some() {
        bail!("{}", crate::i18n::resolve(cfg.language).pick("请在「工作流」中保存模板", "Save templates in Workflows"));
    }
    // A new project's identity is a folder of its no other project has as its own (its folders may be others' too).
    let path = match (edit.create_only, &edit.folders) {
        (true, Some(folders)) => folders
            .iter()
            .find(|f| config::project_name_at(cfg, f).is_none())
            .map_or(edit.path.as_str(), String::as_str),
        _ => edit.path.as_str(),
    };
    let lang = crate::i18n::resolve(cfg.language);
    let (mut p, new) = cfg.plan_project(path, edit.name.as_deref(), edit.description.as_deref(), edit.create_only)?;
    if edit.create_only && !new {
        bail!(
            "{}",
            lang.pick(
                format!("这个文件夹已注册为项目 {}，请打开原项目编辑", p.name()),
                format!("This folder is already registered as project {}; open that project to edit it", p.name()),
            )
        );
    }
    if let Some(folders) = &edit.folders {
        cfg.associate_project_folders(&mut p, folders)?;
    }
    let previous = cfg.projects.iter().find(|previous| previous.path == p.path);
    let broad_added = p.folder_paths().any(|folder| {
        let already = previous.is_some_and(|previous| {
            previous.folder_paths().any(|old| {
                config::real(std::path::Path::new(&config::expand_home(old)))
                    == config::real(std::path::Path::new(&config::expand_home(folder)))
            })
        });
        !already && config::holds_home(std::path::Path::new(&config::expand_home(folder)))
    });
    if broad_added && !edit.allow_home {
        bail!(
            "{}",
            lang.pick(
                "这个目录包含你的家目录；其中未单独注册的文件夹都会加入团队。请阅读警告并再次确认。",
                "This folder contains your home directory; any unregistered subfolders inside it will join the team. Confirm to continue.",
            )
        );
    }
    p.senders = edit
        .senders
        .as_ref()
        .map(|people| people.iter().map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect());
    p.wake = edit.wake;
    if let Some(pick) = edit.pick {
        p.pick = pick;
    }
    if let Some(raw) = edit.execution_mode.as_deref() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("inherit") {
            p.execution_mode = None;
        } else if let Some(mode) = config::ExecutionMode::parse_exact(trimmed) {
            p.execution_mode = Some(mode);
        } else {
            bail!(
                "{}",
                lang.pick(
                    "项目执行权限只能选跟随全局、自动执行（auto）或执行前确认（review）",
                    "Project execution mode must be inherit, auto, or review",
                )
            );
        }
    }
    Ok((p, new))
}

pub(super) fn normalize_workflow(wf: config::Workflow, lang: crate::i18n::Lang) -> Result<config::Workflow> {
    if wf.id.trim().is_empty() {
        bail!("{}", lang.pick("工作流 ID 不能为空", "Workflow ID cannot be blank"));
    }
    let name = wf.name.trim().to_string();
    if name.is_empty() {
        bail!("{}", lang.pick("工作流名称不能为空", "Workflow name cannot be empty"));
    }
    let skill = wf.skill.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    if wf.stages.is_empty() && skill.is_none() {
        bail!(
            "{}",
            lang.pick(
                format!("工作流「{name}」至少需要 1 个阶段"),
                format!("Workflow '{name}' must have at least 1 stage"),
            )
        );
    }
    let mut stages = Vec::with_capacity(wf.stages.len());
    for s in &wf.stages {
        let sname = s.name.trim().to_string();
        if sname.is_empty() {
            bail!("{}", lang.pick("流程阶段名称不能为空", "Workflow stage name cannot be empty"));
        }
        let agent = match s.agent.trim().to_ascii_lowercase().as_str() {
            "" | "inherit" => "inherit",
            "auto" => "auto",
            "codex" => "codex",
            "claude" | "claude-code" => "claude",
            "agy" => "agy",
            other => bail!(
                "{}",
                lang.pick(
                    format!("阶段「{sname}」不支持宿主 {other}（可选：跟随项目、自动、Codex、Claude、AGY）"),
                    format!("Stage '{sname}' has unsupported agent '{other}'"),
                )
            ),
        }
        .to_string();
        let model = s.model.as_deref().map(str::trim).filter(|m| !m.is_empty()).map(String::from);
        let mut seen = std::collections::HashSet::new();
        let skills = s
            .skills
            .iter()
            .map(|name| name.trim())
            .filter(|name| !name.is_empty() && seen.insert(name.to_lowercase()))
            .map(str::to_owned)
            .collect();
        stages.push(config::WorkflowStage {
            skills,
            name: sname,
            agent,
            model,
            instructions: s.instructions.trim().to_string(),
            parallel_group: s.parallel_group.as_deref().map(str::trim).filter(|id| !id.is_empty()).map(str::to_owned),
            confirm_before_next: s.confirm_before_next,
        });
    }
    Ok(config::Workflow { name, stages, skill, ..wf })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_edits_must_omit_legacy_workflows() {
        let base = json!({"path":"/work/source","wake":true});
        for legacy in [Value::Null, json!([]), json!([{"id":"old","name":"Retired"}])] {
            let mut body = base.clone();
            body["workflows"] = legacy;
            let edit: ProjectEdit = serde_json::from_value(body).unwrap();
            assert!(plan(&Config::default(), &edit).is_err());
        }
        let edit: ProjectEdit = serde_json::from_value(base).unwrap();
        assert!(edit.workflows.is_none());
    }

    #[tokio::test]
    async fn project_imports_show_the_cached_repository_without_changing_configuration() {
        let project = Project::at("/work/reason");
        let d = super::super::test_daemon_as_is(Config { projects: vec![project.clone()], ..Default::default() });
        d.git_cache.lock().unwrap().insert(
            "/work/reason".into(),
            (
                std::time::Instant::now(),
                crate::git::GitInfo {
                    root: Some("/work/reason".into()),
                    repo: Some("maxgent-ai/reason".into()),
                    branch: None,
                },
            ),
        );
        let listed = d.gui_projects(false).await.unwrap();
        assert_eq!(listed["projects"][0]["repository"], "maxgent-ai/reason");
        assert_eq!(d.cfg().projects, [project], "repository discovery must not rewrite the local project");
    }
    #[tokio::test]
    async fn project_polls_reuse_candidates_until_an_explicit_rescan() {
        let d = super::super::test_daemon_as_is(Config::default());
        let path = std::env::temp_dir().join("gui-cached-candidate");
        d.project_candidates.lock().unwrap().push(crate::projects::Candidate {
            path: path.clone(),
            agents: vec!["Codex"],
            last_used: None,
            folders: 1,
        });
        let poll = d.gui_projects(false).await.unwrap();
        assert_eq!(poll["candidates"].as_array().unwrap().len(), 1);
        assert_eq!(poll["candidates"][0]["path"], path.display().to_string());
        let project = Project { name: Some("cached".into()), ..Project::at(path.display().to_string()) };
        d.set_config(Config { projects: vec![project], ..Default::default() });
        assert!(
            d.gui_projects(false).await.unwrap()["candidates"].as_array().unwrap().is_empty(),
            "registered folders are filtered without rescanning"
        );
        assert_eq!(d.project_candidates.lock().unwrap().len(), 1);
        d.set_config(Config::default());
        assert_eq!(d.gui_projects(false).await.unwrap()["candidates"].as_array().unwrap().len(), 1);
        d.gui_projects(true).await.unwrap();
        assert!(!d.project_candidates.lock().unwrap().iter().any(|c| c.path == path));
    }

    #[test]
    fn home_registration_requires_an_explicit_second_confirmation() {
        let edit = ProjectEdit {
            path: paths::user_home().display().to_string(),
            folders: None,
            create_only: false,
            name: Some("home".into()),
            description: Some("我的目录".into()),
            senders: Some(vec![" bob ".into()]),
            wake: false,
            pick: None,
            new_session: None,
            new_session_agent: None,
            auto_answer: None,
            execution_mode: None,
            workflows: None,
            allow_home: false,
            revision: None,
        };
        assert!(plan(&Config::default(), &edit).unwrap_err().to_string().contains("家目录"));
        let edit = ProjectEdit { allow_home: true, ..edit };
        let (p, new) = plan(&Config::default(), &edit).unwrap();
        assert!(new);
        assert_eq!(p.senders, Some(vec!["bob".into()]));
        assert!(!p.wake);
        // Editing an already registered broad project does not register more folders.
        let cfg = Config { projects: vec![p], ..Default::default() };
        assert!(!plan(&cfg, &ProjectEdit { allow_home: false, ..edit }).unwrap().1);
    }

    #[test]
    fn adding_home_to_an_existing_project_requires_confirmation_and_create_never_overwrites() {
        let dir = std::env::temp_dir().join(format!("gui-folders-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = config::project_folder(&dir.display().to_string()).unwrap().display().to_string();
        let p = Project { senders: Some(vec!["bob".into()]), wake: false, ..Project::at(path.clone()) };
        let cfg = Config { projects: vec![p.clone()], ..Default::default() };
        let edit = ProjectEdit {
            path: path.clone(),
            folders: Some(vec![paths::user_home().display().to_string()]),
            create_only: false,
            name: None,
            description: None,
            senders: p.senders.clone(),
            wake: p.wake,
            pick: None,
            new_session: None,
            new_session_agent: None,
            auto_answer: None,
            execution_mode: None,
            workflows: None,
            allow_home: false,
            revision: None,
        };
        assert!(plan(&cfg, &edit).unwrap_err().to_string().contains("家目录"));
        assert!(plan(&cfg, &ProjectEdit { allow_home: true, ..edit.clone() }).is_ok());
        let error = plan(&cfg, &ProjectEdit { create_only: true, folders: None, ..edit }).unwrap_err();
        assert!(error.to_string().contains("已注册"));
        assert_eq!(cfg.projects, [p], "a registration collision must leave admission and wake settings untouched");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A project of a name another machine of mine has is registered all the same (whatever else is set, every way in
    /// goes through `register_project`), saying how teammates tell the two apart now: by their machines.
    #[tokio::test]
    async fn a_name_another_of_my_machines_has_is_registered_saying_how_both_are_told_apart() {
        let d = super::super::test_daemon_as_is(Config::default());
        *d.elsewhere.lock().unwrap() = Some(vec![
            ("warehouse".into(), "laptop".into()),
            ("warehouse".into(), "mini".into()),
            ("api".into(), "laptop".into()),
        ]);
        let (person, here) = (d.person.clone(), d.machine.clone());
        let note = d.same_name_note("warehouse").unwrap();
        for shown in [
            format!("@{person}-warehouse@{here}"),
            format!("@{person}-warehouse@laptop"),
            format!("@{person}-warehouse@mini"),
            format!("原来的 @{person}-warehouse 不再只指一个项目"),
        ] {
            assert!(note.contains(&shown), "{shown}: {note}");
        }
        assert!(note.starts_with("你在 laptop、mini 上也有项目 warehouse"), "{note}");
        assert_eq!(d.same_name_note("notes"), None);
    }

    #[test]
    fn the_model_picks_unless_the_page_turns_it_off_and_an_edit_without_it_keeps_it() {
        let dir = std::env::temp_dir().join(format!("gui-pick-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let edit = ProjectEdit {
            path: dir.display().to_string(),
            folders: None,
            create_only: false,
            name: Some("picky".into()),
            description: None,
            senders: None,
            wake: true,
            pick: None,
            new_session: None,
            new_session_agent: None,
            auto_answer: None,
            execution_mode: None,
            workflows: None,
            allow_home: false,
            revision: None,
        };
        let (p, new) = plan(&Config::default(), &edit).unwrap();
        assert!(new && p.pick);
        let (off, _) = plan(&Config::default(), &ProjectEdit { pick: Some(false), ..edit.clone() }).unwrap();
        assert!(!off.pick);
        let cfg = Config { projects: vec![off], ..Default::default() };
        assert!(!plan(&cfg, &edit).unwrap().0.pick);
        assert!(plan(&cfg, &ProjectEdit { pick: Some(true), ..edit }).unwrap().0.pick);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn the_page_shows_whether_a_project_starts_a_session() {
        let project = |name: &str| Project { name: Some(name.into()), ..Project::at(format!("/work/{name}")) };
        let mut agents = std::collections::BTreeMap::new();
        agents.insert("codex-only".into(), "codex".into());
        agents.insert("claude-only".into(), "claude".into());
        agents.insert("agy-only".into(), "agy".into());
        agents.insert("hand".into(), "claude-code".into());
        let cfg = Config {
            projects: vec![
                project("quiet"),
                project("codex-only"),
                project("claude-only"),
                project("agy-only"),
                project("auto"),
                project("hand"),
            ],
            new_session: crate::config::NewSession {
                off: vec!["quiet".into()],
                agent: Some("claude".into()),
                agents,
                ..Default::default()
            },
            lead: crate::config::Lead { answer_off: vec!["hand".into()], ..Default::default() },
            ..Config::default()
        };
        // A global agent is the default the page labels, not a per-project choice. `claude-code` is Claude.
        assert_eq!(session_default(&cfg), "claude");
        assert_eq!(session_choice(&cfg, "hand"), (true, "claude".into()));
        let mut alias = cfg.clone();
        alias.new_session.agent = Some(crate::hosts::agent::CLAUDE_CODE.into());
        assert_eq!(session_default(&alias), "claude");
        alias.new_session.agent = Some(crate::hosts::agent::AGY.into());
        assert_eq!(session_default(&alias), "agy");
        let d = super::super::test_daemon_as_is(cfg);
        let rows = d.gui_projects(false).await.unwrap();
        assert_eq!(rows["new_session_default"].as_str(), Some("claude"));
        let choice = |name: &str| {
            let p = rows["projects"].as_array().unwrap().iter().find(|p| p["name"] == name).unwrap();
            (p["new_session"].as_bool().unwrap(), p["new_session_agent"].as_str().unwrap().to_string())
        };
        assert_eq!(choice("quiet"), (false, "auto".into()));
        assert_eq!(choice("codex-only"), (true, "codex".into()));
        assert_eq!(choice("claude-only"), (true, "claude".into()));
        assert_eq!(choice("agy-only"), (true, "agy".into()));
        assert_eq!(choice("auto"), (true, "auto".into()));
        assert_eq!(choice("hand"), (true, "claude".into()));
        // Whether its receptions answer by themselves: each project's own, and the machine's as a whole.
        let answers = |name: &str| {
            rows["projects"].as_array().unwrap().iter().find(|p| p["name"] == name).unwrap()["auto_answer"].as_bool()
        };
        assert_eq!((answers("hand"), answers("quiet")), (Some(false), Some(true)));
        assert_eq!(rows["lead"]["auto_answer"].as_bool(), Some(true));
        assert_eq!(rows["lead"]["answer_default"].as_bool(), Some(true));
        // A machine that answers only for the projects turned on shows each as its own setting has it.
        let mut each = d.cfg().as_ref().clone();
        each.lead = crate::config::Lead {
            answer_default: false,
            answer_on: vec!["quiet".into()],
            answer_off: vec!["auto".into()],
            ..Default::default()
        };
        d.set_config(each);
        let rows = d.gui_projects(false).await.unwrap();
        let answers = |name: &str| {
            rows["projects"].as_array().unwrap().iter().find(|p| p["name"] == name).unwrap()["auto_answer"].as_bool()
        };
        assert_eq!((answers("quiet"), answers("hand"), answers("auto")), (Some(true), Some(false), Some(false)));
        assert_eq!(rows["lead"]["answer_default"].as_bool(), Some(false));
    }

    #[test]
    fn a_save_from_a_form_loaded_before_a_change_elsewhere_is_refused() {
        let project = |name: &str, description: &str| Project {
            name: Some(name.into()),
            description: Some(description.into()),
            ..Project::at(format!("/work/{name}"))
        };
        let cfg = Config { projects: vec![project("fresh", "old"), project("other", "")], ..Config::default() };
        let loaded = revision(&cfg, &cfg.projects[0]);
        // Nothing changed since, or no revision (a caller that doesn't say): saved.
        let mut edited = project("fresh", "edited on the page");
        assert!(unchanged_since(&cfg, &edited, false, Some(&loaded)).is_ok());
        assert!(unchanged_since(&cfg, &edited, false, None).is_ok());
        // Another project changing is not this one changing.
        let mut other = cfg.clone();
        other.projects[1].description = Some("changed".into());
        other.new_session.off.push("other".into());
        other.lead.answer_off.push("other".into());
        assert!(unchanged_since(&other, &edited, false, Some(&loaded)).is_ok());
        // Renamed or described anew on the command line, or its new-session setting changed: refused.
        let mut renamed = cfg.clone();
        renamed.projects[0] = Project { path: "/work/fresh".into(), ..project("fresh-cli", "CLI") };
        edited.path = "/work/fresh".into();
        let e = unchanged_since(&renamed, &edited, false, Some(&loaded)).unwrap_err().to_string();
        assert!(e.contains("刚在别处被改过"), "{e}");
        for change in [
            |c: &mut Config| c.new_session.off.push("fresh".into()),
            |c: &mut Config| {
                c.new_session.agents.insert("fresh".into(), "claude-code".into());
            },
            |c: &mut Config| c.projects[0].wake = false,
            |c: &mut Config| c.lead.answer_off.push("fresh".into()),
        ] {
            let mut changed = cfg.clone();
            change(&mut changed);
            assert!(unchanged_since(&changed, &edited, false, Some(&loaded)).is_err());
        }
        // Gone meanwhile: saving would register it again.
        let gone = Config { projects: vec![project("other", "")], ..Config::default() };
        let e = unchanged_since(&gone, &edited, true, Some(&loaded)).unwrap_err().to_string();
        assert!(e.contains("刚在别处取消注册"), "{e}");
    }
}
