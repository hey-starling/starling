use crate::{git, paths, util};
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Your name in the team, e.g. `alex`. Defaults to `$USER`.
    pub person: Option<String>,
    /// A server node transports registered agents' messages without desktop integrations or local model execution.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub headless: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feishu: Option<Feishu>,
    /// Your nickname (`陈汉斌`, `老陈`): what teammates see beside `person` and can find you by. Anything you like,
    /// others may have the same (`util::person_name`). Never who you are: that is `person`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub person_name: Option<String>,
    /// Show teammates full working directories (otherwise only the last component, plus repo@branch).
    pub share_paths: bool,
    /// Find teammates on the local network with mDNS.
    pub lan: bool,
    /// Desktop UI language override (`zh` or `en`). Unset follows the OS locale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<crate::i18n::Lang>,
    /// Default execution permission for external agent tasks: `auto` (default, execute in-project writes and routine
    /// local actions directly) or `review` (ask the owner before write/side-effect actions). Read-only queries are
    /// always allowed; high-risk operations always require owner approval.
    #[serde(default, skip_serializing_if = "ExecutionMode::is_default")]
    pub execution_mode: ExecutionMode,
    /// Show the menu bar icon (macOS, while the background service runs).
    pub tray: bool,
    /// List your live Reason sessions and deliver to them (`reason session list`/`send`).
    pub reason: bool,
    /// Install new releases when they come out (the daemon checks hourly: `daemon::update`).
    pub auto_update: bool,
    /// The UDP port teammates reach this machine on directly, e.g. `41641` for a firewall or router rule. None: a
    /// random one each start. Taken by something else, a random one is used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    pub inbound: Inbound,
    /// How a model picks which of a project's sessions gets a message, when several are open.
    #[serde(skip_serializing_if = "Picker::is_default")]
    pub picker: Picker,
    /// What a message for a project here that no open session takes gets: a session started for it.
    #[serde(skip_serializing_if = "NewSession::is_default")]
    pub new_session: NewSession,
    /// The front desk: a teammate messages this machine, not one of its projects, and it picks the project and starts
    /// a session of its own for the conversation (`daemon::desk`).
    #[serde(skip_serializing_if = "Lead::is_default")]
    pub lead: Lead,
    /// This machine, as teammates see it.
    #[serde(skip_serializing_if = "Device::is_default")]
    pub device: Device,
    /// The projects whose agent sessions are on the network (`reason-network project`). With none, no session here is:
    /// teammates don't see them, and nothing reaches them.
    #[serde(rename = "project", skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<Project>,
    #[serde(default, rename = "workflow", skip_serializing_if = "Vec::is_empty")]
    pub workflows: Vec<Workflow>,
}

/// The app created by this person's scan. Readiness requires a delivered test and their confirmation.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Feishu {
    pub app_id: String,
    pub app_secret: String,
    pub open_id: String,
    #[serde(default)]
    pub ready: bool,
    #[serde(default)]
    pub callback_ready: bool,
}

impl std::fmt::Debug for Feishu {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Feishu")
            .field("ready", &self.ready)
            .field("callback_ready", &self.callback_ready)
            .finish_non_exhaustive()
    }
}

/// Re-read and replace only this table; unknown fields and comments belong to the person.
pub fn save_feishu(path: &Path, binding: Option<&Feishu>) -> Result<()> {
    let text = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => bail!("cannot read connection configuration"),
    };
    let text = with_feishu(&text, binding)?;
    write_private(path, &text).map_err(|_| anyhow!("cannot save connection configuration"))
}

fn with_feishu(text: &str, binding: Option<&Feishu>) -> Result<String> {
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|_| anyhow!("invalid configuration (TOML)"))?;
    doc.remove("feishu");
    if let Some(binding) = binding {
        let mut table = toml_edit::Table::new();
        table.insert("app_id", toml_edit::value(&binding.app_id));
        table.insert("app_secret", toml_edit::value(&binding.app_secret));
        table.insert("open_id", toml_edit::value(&binding.open_id));
        table.insert("ready", toml_edit::value(binding.ready));
        if binding.callback_ready {
            table.insert("callback_ready", toml_edit::value(true));
        }
        doc.insert("feishu", toml_edit::Item::Table(table));
    }
    Ok(doc.to_string())
}

pub(crate) fn write_private(path: &Path, text: &str) -> Result<()> {
    use std::io::Write;
    let parent = path.parent().ok_or_else(|| anyhow!("configuration needs a parent directory"))?;
    let temp = parent.join(format!(".config-{}", ulid::Ulid::generate()));
    let result = (|| {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&temp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&temp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// Reserved internal name for the built-in projectless workspace (starts with `-`, so never a valid project slug).
pub const NO_PROJECT_NAME: &str = "-no-project";

/// One stage in a collaboration workflow template (e.g. Plan -> Implement -> Codex Review).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowStage {
    pub name: String,
    /// `inherit` (follow project default), `auto`, `codex`, `claude`, or `agy`.
    #[serde(default = "inherit_agent")]
    pub agent: String,
    /// Optional model name passed to the host CLI (`--model` / `model`); omitted follows the host's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Short instructions describing what this stage produces and verifies.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instructions: String,
    /// Names of the local skills selected for this stage. Resolve their paths at dispatch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    /// Adjacent stages with the same group run together. The first member submits the final review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallel_group: Option<String>,
    /// When true, pause after this stage completes and wait for the user to confirm before starting the next stage.
    #[serde(default, skip_serializing_if = "is_false")]
    pub confirm_before_next: bool,
}

/// A collaboration workflow that can run in any local project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workflow {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub stages: Vec<WorkflowStage>,
    /// Generated or hand-edited Markdown Skill instructions followed by the hidden board Lead Agent.
    /// Omitted for legacy linear workflows (which auto-render a Markdown Skill from `stages`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<String>,
    /// Optional visual editor block layout stored as a JSON string (TOML-safe, kept separate from `skill`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<String>,
}

pub type ProjectWorkflow = Workflow;

fn inherit_agent() -> String {
    "inherit".to_string()
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// A project whose associated folders' agent sessions are on the network. Git worktrees belong to their main checkout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    /// The original folder, kept as the project's identity even when its associated folders change.
    pub path: String,
    /// All associated folders, in order. Empty in older configurations: `path` is their only folder.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<String>,
    /// What teammates call it; the folder's name if none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The project's Markdown description. Teammates see only its compact summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Declared repository reference for a project whose checkout is managed outside this node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// Who may message its sessions: these people, or with no list, everyone in the team.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub senders: Option<Vec<String>>,
    /// Whether a message may wake one of its sessions that is idle (which spends your tokens).
    #[serde(default = "yes")]
    pub wake: bool,
    /// Whether a model picks which of its sessions gets a message, when several are open (see [`Picker`]); without
    /// it, such a message goes to your inbox.
    #[serde(default = "yes", skip_serializing_if = "is_yes")]
    pub pick: bool,
    /// Per-project execution permission override (`auto` or `review`). Unset follows the global `execution_mode`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_mode: Option<ExecutionMode>,
    /// Read legacy entries for migration. Project edits never own workflow templates.
    #[serde(default, skip_serializing)]
    pub workflows: Vec<ProjectWorkflow>,
}

#[cfg(test)]
impl Project {
    /// The folder `path`, as tests write one: no name or description, everyone in the team may message its sessions,
    /// a message may wake them, and a model picks among them.
    pub fn at(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            folders: Vec::new(),
            name: None,
            description: None,
            repository: None,
            senders: None,
            wake: true,
            pick: true,
            execution_mode: None,
            workflows: Vec::new(),
        }
    }
}

fn yes() -> bool {
    true
}

fn is_yes(b: &bool) -> bool {
    *b
}

/// How a model picks among a project's sessions: a CLI installed and signed in here runs it, headless and without tools.
/// It spends your account's usage, and the message and a line on each session go to that CLI's model service.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Picker {
    /// `codex`, `claude`, or `agy`; without it, whichever is installed, Codex first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cli: Option<String>,
    /// Where that CLI is, if not where it is usually installed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// The model it runs, whichever CLI it is; without it (or `codex_model`, `claude_model`, `agy_model` for one), the
    /// one that CLI runs by default for the person (their own config's, else its account's). One the CLI refuses gives
    /// way to that.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The model Codex runs, over `model`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex_model: Option<String>,
    /// The model Claude Code runs, over `model`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claude_model: Option<String>,
    /// The model AGY runs, over `model`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agy_model: Option<String>,
    /// Per-host model overrides keyed by host id (e.g. `cursor`), over `model`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub models: BTreeMap<String, String>,
    /// How hard it reasons: Codex's `model_reasoning_effort`, Claude's `--effort` (`high` without it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// How long it may take, in seconds; past that, nothing is picked (180 without it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

impl Picker {
    fn is_default(&self) -> bool {
        *self == Picker::default()
    }

    /// Configured model for `host_id` (falling back to generic `models[host_id]`, then `model`).
    pub fn model_for(&self, host_id: &str) -> Option<String> {
        let legacy = match host_id {
            "codex" => self.codex_model.as_deref(),
            "claude" | crate::hosts::agent::CLAUDE_CODE => self.claude_model.as_deref(),
            crate::hosts::agent::AGY => self.agy_model.as_deref(),
            _ => None,
        };
        legacy
            .or_else(|| self.models.get(host_id).map(String::as_str))
            .or(self.model.as_deref())
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(String::from)
    }
}

/// A message for a project here that no open session takes (none is open, or the model picking one found none fits)
/// gets a session of its own: one started for it in the project's folder, in the background, as its person would start
/// it (their own settings, tools and permissions). A project in `off` leaves such messages in the inbox.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NewSession {
    /// Projects (by name) whose such messages wait in the inbox instead.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub off: Vec<String>,
    /// The agent new sessions run (`codex`, `claude`, `agy`, `cursor`, ...): for all projects, and for some by name (`agents`).
    /// Without one, whichever is installed and set up for Reason Network here, Codex first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub agents: BTreeMap<String, String>,
    /// Where each CLI is, if not where it is usually installed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claude: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agy: Option<String>,
    /// Per-host CLI binary path overrides keyed by host id (e.g. `cursor`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub bins: BTreeMap<String, String>,
}

impl NewSession {
    fn is_default(&self) -> bool {
        *self == NewSession::default()
    }

    /// Configured CLI binary override for `host_id`.
    pub fn bin_for(&self, host_id: &str) -> Option<&str> {
        let legacy = match host_id {
            "codex" => self.codex.as_deref(),
            "claude" | crate::hosts::agent::CLAUDE_CODE => self.claude.as_deref(),
            crate::hosts::agent::AGY => self.agy.as_deref(),
            _ => None,
        };
        legacy.or_else(|| self.bins.get(host_id).map(String::as_str)).map(str::trim).filter(|c| !c.is_empty())
    }
}

/// How this machine's front desk takes a teammate's message to the machine itself (`<person>/-lead`): which project it
/// is about, asking its sender when that isn't clear, then a session of its own for it in that project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Lead {
    /// Whether teammates are told this machine takes messages to it (presence feature `lead`): always, but for an
    /// emergency stop when the Lead misbehaves (`enabled = false`), which is no setting offered anywhere; a machine that
    /// has it keeps it.
    pub enabled: bool,
    /// How long a question to a sender about which project they mean waits for their answer before the conversation
    /// expires (they are told so).
    pub clarify_hours: u32,
    /// How many times one conversation's sender is asked which project they mean before it is given up on.
    pub max_rounds: u32,
    /// How long after its last message a conversation is still one a message without a reply id may go on.
    pub follow_up_hours: u32,
    /// How many sessions nobody watches a request may have come through and still get a session started for it here.
    pub max_depth: u8,
    /// How long the Lead's model may take to decide (seconds), and how hard it reasons (`low`, `medium`, `high`). Which
    /// CLI and model it runs are `[picker]`'s.
    pub timeout_secs: u64,
    pub effort: String,
    /// How many receptions one sender's conversations may start here in an hour; past that, they wait in the inbox.
    pub per_sender_hour: u32,
    /// Whether receptions answer teammates' questions about their project by themselves (its progress, design, code and
    /// history, never secrets, other projects or personal information). Off, or for a project that doesn't (`answers`),
    /// none is started: its conversations wait in the inbox for the person.
    pub auto_answer: bool,
    /// Whether a project's receptions answer by themselves unless it says otherwise: on, every project's do but those in
    /// `answer_off`; off, only those in `answer_on` (each machine decides what it tells). By project name.
    pub answer_default: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub answer_off: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub answer_on: Vec<String>,
}

impl Default for Lead {
    fn default() -> Self {
        Lead {
            enabled: true,
            clarify_hours: 24,
            max_rounds: 3,
            follow_up_hours: 24,
            max_depth: 1,
            timeout_secs: 90,
            effort: "medium".into(),
            per_sender_hour: 10,
            auto_answer: true,
            answer_default: true,
            answer_off: Vec::new(),
            answer_on: Vec::new(),
        }
    }
}

impl Lead {
    fn is_default(&self) -> bool {
        *self == Lead::default()
    }

    /// Whether receptions of the project called `project` answer about it by themselves: what every reader of these
    /// settings goes by (the desk, receptions' notes), never the lists themselves. `auto_answer` off, none do; else as
    /// the project's own setting is (`project_answers`).
    pub fn answers(&self, project: &str) -> bool {
        self.auto_answer && self.project_answers(project)
    }

    /// The project's own setting, `auto_answer` aside: out of `answer_off` where `answer_default` is on, in `answer_on`
    /// where it is off.
    pub fn project_answers(&self, project: &str) -> bool {
        match self.answer_default {
            true => !self.answer_off.iter().any(|p| p == project),
            false => self.answer_on.iter().any(|p| p == project),
        }
    }
}

/// This machine, as teammates see it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Device {
    /// The name it goes by where teammates message it as a whole (`陈汉斌的个人电脑`), in place of its person's name and
    /// its own (`crate::device`). Only shown, never sent to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl Device {
    fn is_default(&self) -> bool {
        *self == Device::default()
    }

    /// Its name, as teammates are told it (`crate::device::label`): none where it is empty.
    pub fn label(&self) -> Option<String> {
        self.label.as_deref().and_then(crate::device::label)
    }
}

/// How what an agent's tools say in a folder outside every registered project begins (`not_registered` is all of it).
pub const NOT_REGISTERED: &str = concat!("This folder isn't in a project registered with ", crate::brand!());

/// What an agent's tools say in a folder outside every registered project.
pub fn not_registered() -> String {
    format!(
        "{NOT_REGISTERED}, so its sessions are off the network: ask your user to register it (`{} project add <folder>`)",
        crate::ENGINE
    )
}

/// What clients before 1.0.1 (0.12.x) are told of a session that isn't on the network, in the words they know: told
/// this when they reconnect, they leave that session off and keep the connection. Told anything else, they leave that
/// connection open on both ends and try again on a new one, again and again, and once more for every connection left
/// open when the daemon restarts: until the daemon runs out of file descriptors.
// TODO(brand): keep exact string for <1.0.1 IPC reconnect loop guard (`client.rs`).
pub const OFF_HERE: &str = "Your user turned Reason Network off for this folder";

/// What a call naming no session gets, from an agent whose sessions share one MCP server, while one of them works in a
/// folder that isn't registered (the call may be that one's).
pub const BUSY_OFF: &str = concat!(
    crate::brand!(),
    " can't tell which session this call comes from while another session of this \
     agent works in a folder that isn't registered; try again in a few minutes"
);

/// What happens to messages from teammates' agents: `accept` delivers them, `hold` waits for you to approve
/// (`reason-network held`), `refuse` bounces them.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Inbound {
    pub default: Policy,
    pub people: BTreeMap<String, Policy>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Policy {
    #[default]
    Accept,
    Hold,
    Refuse,
}

/// Execution permission switch for external teammate tasks (`auto` or `review`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExecutionMode {
    /// Execute in-project code edits and routine local actions directly; high-risk operations still ask the owner.
    #[default]
    Auto,
    /// Ask the owner for approval before write operations or routine local actions; read-only queries remain open.
    Review,
}

impl ExecutionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Review => "review",
        }
    }

    pub fn parse_exact(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "review" => Some(Self::Review),
            _ => None,
        }
    }

    pub fn is_default(&self) -> bool {
        *self == Self::Auto
    }
}

impl Default for Config {
    fn default() -> Self {
        Config {
            person: None,
            headless: false,
            feishu: None,
            person_name: None,
            share_paths: false,
            lan: true,
            language: None,
            execution_mode: ExecutionMode::default(),
            tray: true,
            reason: false,
            auto_update: true,
            port: None,
            inbound: Inbound::default(),
            picker: Picker::default(),
            new_session: NewSession::default(),
            lead: Lead::default(),
            device: Device::default(),
            projects: Vec::new(),
            workflows: Vec::new(),
        }
    }
}

impl Default for Inbound {
    fn default() -> Self {
        Inbound { default: Policy::Accept, people: BTreeMap::new() }
    }
}

impl Config {
    /// Runtime capabilities of a cloud transport. The file keeps the person's desktop settings unchanged.
    pub(crate) fn for_daemon(mut self) -> Self {
        if self.headless {
            self.tray = false;
            self.reason = false;
            self.auto_update = false;
            self.feishu = None;
            self.lead.enabled = false;
            self.lead.auto_answer = false;
            self.new_session.off = self.projects.iter().map(Project::name).collect();
            for project in &mut self.projects {
                project.pick = false;
            }
        }
        self
    }

    pub fn load() -> Self {
        Self::load_strict().unwrap_or_else(|e| {
            eprintln!("reason-network: ignoring {} (fix or delete it): {e}", paths::config().display());
            Config::closed()
        })
    }

    /// Like `load`, without a word if the file doesn't parse (hooks print nothing).
    pub fn read() -> Self {
        Self::load_strict().unwrap_or_else(|_| Config::closed())
    }

    /// Like `load`, but a file that doesn't parse is an error (before rewriting it, say).
    pub fn load_strict() -> Result<Self> {
        Self::load_at(&paths::config())
    }

    pub(crate) fn load_at(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(s) => toml::from_str(&s).map_err(|_| anyhow!("invalid configuration (TOML)")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// What a config file that doesn't parse leaves: no project on the network, and no teammate's message taken.
    pub fn closed() -> Self {
        Config { inbound: Inbound { default: Policy::Refuse, people: BTreeMap::new() }, ..Config::default() }
    }

    pub fn save(&self) -> Result<()> {
        paths::ensure_home()?;
        self.save_at(&paths::config())
    }

    /// Persists whole-config changes while leaving `[[workflow]]` owned by dedicated workflow operations.
    pub(crate) fn save_at(&self, path: &Path) -> Result<()> {
        edit_text_at(path, |text| {
            let serialized = toml::to_string_pretty(self)?;
            if text.is_empty() {
                return Ok(serialized);
            }
            let mut old = parse(text)?;
            let mut projects = table_array(old.remove("project").unwrap_or_default())?;
            let mut next = parse(&serialized)?;
            let home = home();
            let has_path = |table: &toml_edit::Table, target: &str| {
                table.get("path").and_then(|v| v.as_str()).is_some_and(|k| same(k, target, &home))
            };
            // Whole-config writers (setup and the wizard) must retain legacy templates until migration.
            // If the wizard unregisters a source project, move all templates before dropping its table.
            if projects.iter().any(|p| !self.projects.iter().any(|new| has_path(p, &new.path))) {
                old["project"] = toml_edit::Item::ArrayOfTables(projects);
                migrate_workflows_in_doc(&mut old, toml::from_str(text)?)?;
            } else if projects.iter().any(|p| p.contains_key("workflows")) {
                let saved = projects_in(&mut next)?;
                for p in projects.iter_mut() {
                    if let Some(legacy) = p.remove("workflows") {
                        let old_path = p.get("path").and_then(|v| v.as_str()).unwrap_or_default();
                        let target = saved.iter_mut().find(|t| has_path(t, old_path)).expect("retained project");
                        let mut tables = table_array(legacy)?;
                        if !tables.is_empty() {
                            for t in tables.iter_mut() {
                                clear_table_positions(t);
                            }
                            target["workflows"] = toml_edit::Item::ArrayOfTables(tables);
                        }
                    }
                }
            }
            // A settings save can predate a template edit. Only workflow operations replace templates.
            put_workflows(&mut next, table_array(old.remove("workflow").unwrap_or_default())?);
            Ok(next.to_string())
        })
    }

    pub fn person(&self) -> String {
        self.person
            .clone()
            .or_else(|| std::env::var(if cfg!(windows) { "USERNAME" } else { "USER" }).ok())
            .map(|s| util::slug(&s))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "me".into())
    }

    /// Your nickname (`person_name`), as kept beside the account you go by (`person`, which a sign-in may have given
    /// instead): see `util::person_name`.
    pub fn person_name(&self, person: &str) -> Option<String> {
        self.person_name.as_deref().and_then(|p| util::person_name(p, person))
    }

    /// Goes by `person`, the name the team has, as it is (who you are, whatever was typed); and by `written` as the
    /// nickname where it is one (not just `person` written another way), or else by the one kept already.
    pub fn name_as(&mut self, person: &str, written: &str) {
        let kept = self.person_name.take();
        self.person_name =
            util::person_name(written, person).or_else(|| kept.and_then(|w| util::person_name(&w, person)));
        self.person = Some(person.to_string());
    }

    pub fn policy_for(&self, person: &str) -> Policy {
        self.inbound.people.get(person).copied().unwrap_or(self.inbound.default)
    }

    /// Effective execution mode for `project` (or machine-level actions when `None`): project override, else global.
    pub fn execution_mode_for(&self, project: Option<&Project>) -> ExecutionMode {
        project.and_then(|p| p.execution_mode).unwrap_or(self.execution_mode)
    }

    pub fn lan(&self) -> bool {
        self.lan && crate::paths::env_var_os("NO_MDNS").is_none()
    }

    /// The fixed UDP port, if one is set; `0` (any port) is the same as none.
    pub fn port(&self) -> Option<u16> {
        self.port.filter(|&p| p != 0)
    }

    pub fn tray(&self) -> bool {
        cfg!(target_os = "macos") && self.tray && crate::paths::env_var_os("NO_TRAY").is_none()
    }

    /// The registered project a session working in `cwd` belongs to, as `project_of` tells with no other folder.
    pub fn project_for(&self, cwd: &str) -> Option<&Project> {
        self.project_of(cwd, &[])
    }

    /// The registered project a session belongs to: working in `cwd`, and in `dirs` besides (Codex's workspace roots,
    /// Claude Code's added folders). Of the projects with the deepest folder holding `cwd` (links followed; in a
    /// worktree, where it would be in the main checkout, so a repository's worktrees go with it), the one holding most
    /// of `dirs`; then the one of fewest folders, the most particular; then the one registered first. A folder may be in
    /// several projects: the session, in one only, follows that one's settings.
    pub fn project_of(&self, cwd: &str, dirs: &[String]) -> Option<&Project> {
        if self.projects.is_empty() {
            return None;
        }
        let home = home();
        let odd = self.odd_projects();
        let live: Vec<&Project> = self.projects.iter().filter(|p| !odd.contains(p)).collect();
        let depth = |p: &Project, at: &[String]| {
            p.folder_paths().map(|f| entry_parts(f, &home)).filter(|e| at.starts_with(e)).map(|e| e.len()).max()
        };
        let (at, deepest) = spots(cwd, &home)
            .into_iter()
            .find_map(|at| live.iter().filter_map(|p| depth(p, &at)).max().map(|d| (at, d)))?;
        let holders: Vec<&Project> = live.into_iter().filter(|p| depth(p, &at) == Some(deepest)).collect();
        if holders.len() < 2 {
            return holders.first().copied();
        }
        let others: Vec<Vec<Vec<String>>> = dirs.iter().map(|d| spots(d, &home)).collect();
        holders
            .into_iter()
            .enumerate()
            .max_by_key(|(i, p)| {
                let held = others.iter().filter(|o| o.iter().any(|at| depth(p, at).is_some())).count();
                (held, std::cmp::Reverse(p.folder_paths().count()), std::cmp::Reverse(*i))
            })
            .map(|(_, p)| p)
    }

    /// Whether the folder `dir` is one of `p`'s (or in one, or in a worktree of one): a session of `p` may work there.
    pub fn holds(&self, p: &Project, dir: &str) -> bool {
        let home = home();
        let folders: Vec<Vec<String>> = p.folder_paths().map(|f| entry_parts(f, &home)).collect();
        spots(dir, &home).iter().any(|at| folders.iter().any(|f| at.starts_with(f)))
    }

    /// Whether sessions working in `cwd` stay off the network: no registered project holds it.
    pub fn unregistered(&self, cwd: &str) -> bool {
        self.project_for(cwd).is_none()
    }

    /// `project` entries this version ignores: a path, or a folder, that is not a full path, or the reserved
    /// built-in projectless name.
    pub fn odd_projects(&self) -> Vec<&Project> {
        let home = home();
        self.projects
            .iter()
            .filter(|p| {
                p.is_no_project()
                    || !full(&expand(&p.path, &home))
                    || p.folder_paths().any(|folder| !full(&expand(folder, &home)))
            })
            .collect()
    }

    /// What `project add <path> [--name] [--desc]` makes of the config: the project at that folder, new or with what is
    /// given changed, and whether it is new. The folder is the project's (see `project_folder`).
    /// `create`: a new project's, which never edits one holding the folder (a folder may be in several), only says
    /// whether one has that identity already.
    pub fn plan_project(
        &self,
        path: &str,
        name: Option<&str>,
        description: Option<&str>,
        create: bool,
    ) -> Result<(Project, bool)> {
        let home = home();
        // The identity can outlive its original folder. Editing it must not require that folder to exist.
        let identity = self.projects.iter().find(|p| same(&p.path, path, &home));
        let folder = match identity {
            Some(p) => PathBuf::from(expand(&p.path, &home)),
            None => project_folder(path)?,
        };
        // Written for a person to read: in Windows' ordinary form (`C:\…`, then `~\…`), unless only the verbatim one
        // the folder comes in (`\\?\C:\…`) names it (`util::ordinary_path`). Compared by `parts`, whichever it is.
        let shown = folder.display().to_string();
        let path = util::tilde(&util::ordinary_path(&shown).unwrap_or(shown));
        let had = match create {
            true => identity,
            false => identity
                .or_else(|| self.projects.iter().find(|p| p.folder_paths().any(|folder| same(folder, &path, &home)))),
        };
        let mut p = had.cloned().unwrap_or(Project {
            path,
            folders: Vec::new(),
            name: None,
            description: None,
            repository: None,
            senders: None,
            wake: true,
            pick: true,
            execution_mode: None,
            workflows: Vec::new(),
        });
        if let Some(n) = name {
            p.name = Some(util::slug(n));
        }
        if p.name.is_none() {
            p.name = Some(util::slug(folder.file_name().map(|n| n.to_string_lossy()).as_deref().unwrap_or("home")));
        }
        let n = p.name();
        if n.is_empty() {
            bail!("a project name needs letters or digits (--name)");
        }
        if let Some(d) = description {
            let lang = crate::i18n::resolve(self.language);
            if d.len() > 16 * 1024 {
                bail!("{}", lang.pick("项目说明最多 16 KiB", "Project description must be at most 16 KiB"));
            }
            if d.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')) {
                bail!(
                    "{}",
                    lang.pick(
                        "项目说明包含不能显示的控制字符",
                        "Project description contains undisplayable control characters"
                    )
                );
            }
            p.description = Some(d.trim().to_string()).filter(|d| !d.is_empty());
        }
        if let Some(other) = self.projects.iter().find(|o| o.name() == n && Some(*o) != had) {
            bail!("{} is already called {n}; pick another name with --name", other.path);
        }
        Ok((p, had.is_none()))
    }

    /// Associates existing folders with `p`, normalizing repositories and worktrees once for every entry point.
    pub fn associate_project_folders(&self, p: &mut Project, folders: &[String]) -> Result<()> {
        if folders.is_empty() {
            let lang = crate::i18n::resolve(self.language);
            bail!("{}", lang.pick("请至少关联一个文件夹", "Link at least one folder"));
        }
        let home = home();
        let mut normalized: Vec<String> = Vec::new();
        for folder in folders {
            let path = project_folder(folder)?.display().to_string();
            let path = util::tilde(&util::ordinary_path(&path).unwrap_or(path));
            if !normalized.iter().any(|folder| same(folder, &path, &home)) {
                normalized.push(path);
            }
        }
        p.folders = normalized;
        Ok(())
    }
}

impl Project {
    pub fn folder_paths(&self) -> impl Iterator<Item = &str> {
        self.folders.iter().map(String::as_str).chain(self.folders.is_empty().then_some(self.path.as_str()))
    }

    /// The default working folder for a new session. Existing sessions keep their original working folder.
    pub fn working_directory(&self) -> &str {
        self.folders.first().map_or(self.path.as_str(), String::as_str)
    }

    pub fn description_summary(&self) -> Option<String> {
        self.description.as_deref().map(|d| util::one_line(d, 200)).filter(|d| !d.is_empty())
    }

    /// What teammates call it: its name, else its folder's.
    /// Built-in projectless workspace used by the desk when no project is registered here.
    pub fn no_project(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            folders: Vec::new(),
            name: Some(NO_PROJECT_NAME.into()),
            description: None,
            repository: None,
            senders: None,
            wake: true,
            pick: true,
            execution_mode: None,
            workflows: Vec::new(),
        }
    }

    pub fn is_no_project(&self) -> bool {
        self.name.as_deref() == Some(NO_PROJECT_NAME)
    }

    pub fn name(&self) -> String {
        if self.is_no_project() {
            return NO_PROJECT_NAME.into();
        }
        let name = self.name.clone().unwrap_or_else(|| {
            let path = self.path.trim_end_matches(['/', '\\']);
            path.rsplit(['/', '\\']).next().unwrap_or_default().to_string()
        });
        util::slug(&name)
    }
}

fn home() -> String {
    paths::user_home().to_string_lossy().into_owned()
}

/// `path` with `~` as the home folder.
pub fn expand_home(path: &str) -> String {
    expand(path, &home())
}

/// `~` is the home folder.
fn expand(path: &str, home: &str) -> String {
    // A path in Windows' verbatim form goes to its very end: a name there can end in a space (`util::ordinary_path`).
    let path = match path.trim_start() {
        p if p.starts_with(r"\\?\") => p,
        p => p.trim_end(),
    };
    match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => format!("{home}{rest}"),
        _ => path.to_string(),
    }
}

/// `/…`, `\\…`, or `C:\…`, whichever system it is on.
fn full(path: &str) -> bool {
    let b = path.as_bytes();
    path.starts_with(['/', '\\'])
        || (b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\'))
}

/// A path's folder names as paths compare (`util::compared`: on Windows its drive or share the same in the verbatim form
/// canonicalizing gives, `\\?\C:\…`, as in the ordinary one, and its names as they are), `~` expanded, `..` taken back;
/// without case where the file system ignores it.
fn parts(path: &str, home: &str) -> Vec<String> {
    use std::path::Component;
    let path = expand(path, home);
    let fold = |s: &std::ffi::OsStr| match cfg!(any(windows, target_os = "macos")) {
        true => s.to_string_lossy().to_lowercase(),
        false => s.to_string_lossy().into_owned(),
    };
    let mut out: Vec<String> = Vec::new();
    for c in Path::new(&path).components() {
        match c {
            Component::Prefix(p) => out.push(fold(&util::root(p))),
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(n) => out.push(fold(n)),
        }
    }
    out
}

/// An entry's folder names, as the folder really is: a link in it followed (`~/work` → a synced folder).
fn entry_parts(folder: &str, home: &str) -> Vec<String> {
    let path = expand(folder, home);
    if !full(&path) {
        return parts(&path, home);
    }
    parts(&real(Path::new(&path)).display().to_string(), home)
}

/// `path` as agents report their folder, links followed (on macOS, /tmp is /private/tmp), even before it exists.
pub(crate) fn real(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut at = path;
    // A root alone has nothing to follow (and on Windows `/` would come back as `C:\`).
    while at.parent().is_some() {
        if let Ok(r) = at.canonicalize() {
            return rest.iter().rev().fold(r, |p, n| p.join(n));
        }
        match (at.parent(), at.file_name()) {
            (Some(p), Some(n)) => {
                rest.push(n);
                at = p;
            }
            _ => break,
        }
    }
    path.to_path_buf()
}

/// The project folder `path` is in, by what a project is: in a git checkout, the main checkout's top folder (which the
/// repository's worktrees belong to); elsewhere the folder itself. A checkout of the home folder (dotfiles), or of one
/// above it, holds everything the person has, not a project: in one, the folder stands for itself. Links followed.
pub fn project_folder(path: &str) -> Result<PathBuf> {
    let abs = std::path::absolute(expand(path, &home()))?;
    let dir = std::fs::canonicalize(&abs).map_err(|_| anyhow!("there is no folder {}", abs.display()))?;
    if !dir.is_dir() {
        bail!("{} is not a folder", abs.display());
    }
    Ok(project_root(&dir))
}

/// Whether registering `folder` puts all of the home folder on the network: it is the home folder, or holds it.
pub fn holds_home(folder: &Path) -> bool {
    holds(&std::fs::canonicalize(paths::user_home()).unwrap_or_else(|_| paths::user_home()), folder)
}

/// Whether `folder` is the home folder `home` or holds it, compared as `util::compared` has them: the home folder
/// canonical (on Windows in the verbatim form, `\\?\C:\…`), the folder in either form.
fn holds(home: &Path, folder: &Path) -> bool {
    util::within(home, folder)
}

/// `project_folder` for a folder that exists, its path real already.
pub fn project_root(dir: &Path) -> PathBuf {
    match git::checkout(dir) {
        Some(c) if !holds_home(&c.top) => c.main,
        _ => dir.to_path_buf(),
    }
}

/// Registers `p` in the config file (or, for a folder registered already, sets it as `p` has it), keeping the rest of
/// the file as it is. A rename moves that project's `[new_session]` entry in the same write.
pub(crate) fn save_project_at(file: &Path, p: &Project) -> Result<()> {
    save_project_with_at(file, p, None, None, None, false)
}

/// [`save_project_at`], and in the same write whether `p` starts a session (`enabled`) and which agent (`auto`, `codex`
/// or `claude`), and whether its receptions answer by themselves (`answers`, `[lead] answer_off`). Each left out keeps
/// that part. One write: a rename cannot land while a switch stays on the old name.
pub(crate) fn save_project_with_at(
    file: &Path,
    p: &Project,
    enabled: Option<bool>,
    agent: Option<&str>,
    answers: Option<bool>,
    create_only: bool,
) -> Result<()> {
    edit_text_at(file, |text| project_and_session(text, p, enabled, agent, answers, create_only))
}

/// Both the saved list and every project's legacy entries belong to one ID namespace.
fn validate_unique_workflow_ids(top: &[Workflow], projects: &[Project]) -> Result<()> {
    let mut sources = BTreeMap::new();
    let mut record = |id: &str, source: String| -> Result<()> {
        if let Some(first) = sources.insert(id.to_owned(), source.clone()) {
            bail!("duplicate workflow ID {id:?}: {first} and {source}");
        }
        Ok(())
    };
    for (index, workflow) in top.iter().enumerate() {
        record(&workflow.id, format!("[[workflow]] #{}", index + 1))?;
    }
    for project in projects {
        for (index, workflow) in project.workflows.iter().enumerate() {
            record(&workflow.id, format!("project {} ({}) workflows #{}", project.name(), project.path, index + 1))?;
        }
    }
    Ok(())
}

fn table_array(item: toml_edit::Item) -> Result<toml_edit::ArrayOfTables> {
    match item {
        toml_edit::Item::None => Ok(Default::default()),
        toml_edit::Item::ArrayOfTables(tables) => Ok(tables),
        toml_edit::Item::Value(toml_edit::Value::Array(array)) => {
            let mut tables = toml_edit::ArrayOfTables::new();
            for value in array {
                let toml_edit::Value::InlineTable(inline) = value else {
                    bail!("expected an array of tables");
                };
                tables.push(inline.into_table());
            }
            Ok(tables)
        }
        _ => bail!("expected an array of tables"),
    }
}

// toml_edit uses document positions when printing nested tables. Moved stages must follow their new parent.
fn clear_table_positions(table: &mut toml_edit::Table) {
    table.set_position(None);
    for (_, item) in table.iter_mut() {
        if let Some(child) = item.as_table_mut() {
            clear_table_positions(child);
        } else if let Some(children) = item.as_array_of_tables_mut() {
            for child in children.iter_mut() {
                clear_table_positions(child);
            }
        }
    }
}

fn put_workflows(doc: &mut toml_edit::DocumentMut, mut tables: toml_edit::ArrayOfTables) {
    if tables.is_empty() {
        doc.remove("workflow");
    } else {
        for table in tables.iter_mut() {
            clear_table_positions(table);
        }
        doc["workflow"] = toml_edit::Item::ArrayOfTables(tables);
    }
}

fn migrate_workflows_in_doc(doc: &mut toml_edit::DocumentMut, cfg: Config) -> Result<(Vec<Workflow>, bool)> {
    validate_unique_workflow_ids(&cfg.workflows, &cfg.projects)?;
    let mut workflows = cfg.workflows;
    let Some(projects) = doc.get_mut("project") else { return Ok((workflows, false)) };
    if projects
        .as_array()
        .is_some_and(|arr| arr.iter().all(|v| v.as_inline_table().is_none_or(|t| !t.contains_key("workflows"))))
    {
        return Ok((workflows, false));
    }
    let projects = projects_in(doc)?;
    let mut moved = toml_edit::ArrayOfTables::new();
    let mut migrated = false;
    for project in projects.iter_mut() {
        if let Some(legacy) = project.remove("workflows") {
            moved.extend(table_array(legacy)?);
            migrated = true;
        }
    }
    if migrated {
        let mut top = table_array(doc.remove("workflow").unwrap_or_default())?;
        top.extend(moved);
        put_workflows(doc, top);
        workflows.extend(cfg.projects.into_iter().flat_map(|p| p.workflows));
    }
    Ok((workflows, migrated))
}

pub(crate) fn migrate_workflows_at(file: &Path) -> Result<(Vec<Workflow>, bool)> {
    edit_file_at(file, |text| {
        let mut doc = parse(text)?;
        let (workflows, migrated) = migrate_workflows_in_doc(&mut doc, toml::from_str(text)?)?;
        Ok((if migrated { doc.to_string() } else { text.to_owned() }, (workflows, migrated)))
    })
}

pub(crate) fn upsert_workflow_at(file: &Path, workflow: Workflow) -> Result<Vec<Workflow>> {
    let id = workflow.id.clone();
    edit_workflow_at(file, &id, Some(workflow))
}

pub(crate) fn delete_workflow_at(file: &Path, id: &str) -> Result<Vec<Workflow>> {
    edit_workflow_at(file, id, None)
}

fn edit_workflow_at(file: &Path, id: &str, workflow: Option<Workflow>) -> Result<Vec<Workflow>> {
    if id.trim().is_empty() {
        bail!("workflow ID cannot be blank");
    }
    edit_file_at(file, |text| {
        let mut doc = parse(text)?;
        let (mut workflows, _) = migrate_workflows_in_doc(&mut doc, toml::from_str(text)?)?;
        let mut tables = table_array(doc.remove("workflow").unwrap_or_default())?;
        let index = workflows.iter().position(|w| w.id == id);
        if let Some(wf) = workflow {
            let table = parse(&toml::to_string(&wf)?)?.into_table();
            if let Some(i) = index {
                *tables.get_mut(i).expect("validated table") = table;
                workflows[i] = wf;
            } else {
                tables.push(table);
                workflows.push(wf);
            }
        } else if let Some(i) = index {
            tables.remove(i);
            workflows.remove(i);
        } else {
            bail!("workflow ID {id:?} does not exist");
        }
        put_workflows(&mut doc, tables);
        Ok((doc.to_string(), workflows))
    })
}

/// `text` with `p` saved and its `[new_session]` and `[lead] answer_off` entries moved and set (see
/// [`save_project_with_at`]).
fn project_and_session(
    text: &str,
    p: &Project,
    enabled: Option<bool>,
    agent: Option<&str>,
    answers: Option<bool>,
    create_only: bool,
) -> Result<String> {
    let previous = match text.trim().is_empty() {
        true => None,
        false => {
            let cfg: Config = toml::from_str(text).map_err(|e| anyhow!("fix it first: {e}"))?;
            if create_only && project_name_at(&cfg, &p.path).is_some() {
                bail!("这个文件夹刚被注册，请刷新后打开原项目编辑");
            }
            project_name_at(&cfg, &p.path)
        }
    };
    let text = with_project(text, p)?;
    let previous = previous.filter(|n| n != &p.name());
    let text = if previous.is_some() || enabled.is_some() || agent.is_some() {
        with_new_session(&text, &p.name(), previous.as_deref(), enabled, agent)?
    } else {
        text
    };
    if previous.is_some() || answers.is_some() {
        with_lead_answer(&text, &p.name(), previous.as_deref(), answers)
    } else {
        Ok(text)
    }
}

/// Whether the receptions of the project called `name` answer teammates' questions about it by themselves: in or out
/// of `[lead] answer_off` or `answer_on`, whichever `answer_default` goes by. Nothing else in `[lead]` changes.
pub(crate) fn set_project_answer_at(file: &Path, name: &str, answers: bool) -> Result<()> {
    edit_text_at(file, |text| with_lead_answer(text, name, None, Some(answers)))
}

/// `text` with the project called `name` answering by itself or not (`answers`; none: as it is), in the list
/// `answer_default` goes by (`answer_off` where it is on, `answer_on` where it is off); and, renamed from `previous`,
/// that one's entries, in both lists, moved to it: a leftover under the new name gives way, as in `[new_session]`.
fn with_lead_answer(text: &str, name: &str, previous: Option<&str>, answers: Option<bool>) -> Result<String> {
    let cfg: Config = match text.trim().is_empty() {
        true => Config::default(),
        false => toml::from_str(text).map_err(|e| anyhow!("fix it first: {e}"))?,
    };
    let moved = |list: &[String]| -> Vec<String> {
        let mut list = list.to_vec();
        if let Some(prev) = previous.filter(|p| *p != name) {
            let was = list.iter().any(|n| n == prev);
            list.retain(|n| n != prev && n != name);
            if was {
                list.push(name.to_string());
            }
        }
        list
    };
    let (mut off, mut on) = (moved(&cfg.lead.answer_off), moved(&cfg.lead.answer_on));
    // In the list the default goes by: out of `answer_off` to answer, into `answer_on`.
    let (list, listed) = match cfg.lead.answer_default {
        true => (&mut off, answers.map(|a| !a)),
        false => (&mut on, answers),
    };
    match listed {
        Some(false) => list.retain(|n| n != name),
        Some(true) if !list.iter().any(|n| n == name) => list.push(name.to_string()),
        _ => {}
    }
    if off == cfg.lead.answer_off && on == cfg.lead.answer_on {
        return Ok(text.to_string());
    }
    let mut doc = parse(text)?;
    let empty = {
        let lead = doc.entry("lead").or_insert(toml_edit::Item::Table(toml_edit::Table::new()));
        let lead = lead.as_table_mut().ok_or_else(|| anyhow!("fix it first: `[lead]` is a table"))?;
        for (key, names, was) in [("answer_off", &off, &cfg.lead.answer_off), ("answer_on", &on, &cfg.lead.answer_on)] {
            if names == was {
                continue;
            }
            if names.is_empty() {
                lead.remove(key);
            } else {
                let mut arr = toml_edit::Array::new();
                for n in names {
                    arr.push(n.as_str());
                }
                lead[key] = toml_edit::value(arr);
            }
        }
        lead.is_empty()
    };
    if empty {
        doc.remove("lead");
    }
    Ok(doc.to_string())
}

/// Takes the project called `what`, or at the folder `what`, out of the config file. Returns it.
pub(crate) fn remove_project_at(file: &Path, what: &str) -> Result<Project> {
    edit_file_at(file, |text| without_project(text, what))
}

/// `written` as the nickname of the person who goes by `person` (`reason-network name`, the message window): as it is
/// kept (`util::person_name`); none where it is empty or only their own account; else why it can't be. It is anything
/// they like, others' too (two may both be 春林): teammates only ever see it beside `person`, and send to `person`. It
/// may not name another's account (`teammates`, `util::names_another`), which `@` takes as theirs.
pub fn checked_person_name(written: &str, person: &str, teammates: &[String]) -> Result<Option<String>> {
    if let Some(why) = util::nickname_problem(written) {
        bail!("{why}");
    }
    let Some(kept) = util::person_name(written, person) else { return Ok(None) };
    if let Some(other) = util::names_another(&kept, person, teammates) {
        bail!("「{kept}」是队友 {other} 的账号名，不能用在昵称里：大家 @ {other} 时找的是 TA");
    }
    Ok(Some(kept))
}

/// Sets the person's name as written in the config file (`person_name`), or with `None` takes it out, keeping the rest
/// of the file as it is.
pub fn set_person_name(name: Option<&str>) -> Result<()> {
    edit_file(|text| with_person_name(text, name))
}

/// Sets the desktop UI language override (`language = "zh" | "en"`), or with `None` clears it to follow the OS locale.
pub fn set_language_at(file: &Path, lang: Option<crate::i18n::Lang>) -> Result<()> {
    edit_text_at(file, |text| with_language(text, lang))
}

fn with_language(text: &str, lang: Option<crate::i18n::Lang>) -> Result<String> {
    let mut doc = parse(text)?;
    match lang {
        Some(l) => doc["language"] = toml_edit::value(l.as_str()),
        None => {
            doc.remove("language");
        }
    }
    Ok(doc.to_string())
}

/// Sets the global execution mode (`execution_mode = "review"`), or clears it when set back to default (`auto`).
pub fn set_execution_mode_at(file: &Path, mode: ExecutionMode) -> Result<()> {
    edit_text_at(file, |text| with_execution_mode(text, mode))
}

fn with_execution_mode(text: &str, mode: ExecutionMode) -> Result<String> {
    let mut doc = parse(text)?;
    if mode.is_default() {
        doc.remove("execution_mode");
    } else {
        doc["execution_mode"] = toml_edit::value(mode.as_str());
    }
    Ok(doc.to_string())
}

/// `text` with `name` as the person's name as written, or with none.
fn with_person_name(text: &str, name: Option<&str>) -> Result<String> {
    let mut doc = parse(text)?;
    match name {
        Some(n) => doc["person_name"] = toml_edit::value(n),
        None => {
            doc.remove("person_name");
        }
    }
    Ok(doc.to_string())
}

/// The name of the project registered at `path`, if one is.
pub(crate) fn project_name_at(cfg: &Config, path: &str) -> Option<String> {
    let home = home();
    let at = entry_parts(path, &home);
    cfg.projects.iter().find(|p| entry_parts(&p.path, &home) == at).map(|p| p.name())
}

/// Sets whether the project called `name` starts a session when none fits (`enabled`), and which agent (`auto`,
/// `codex` or `claude`). Either left out keeps that part. `previous`, when it is another name, is this project before
/// a rename: its `[new_session]` entry moves with it. The rest of the file stays.
pub(crate) fn set_project_new_session_at(
    file: &Path,
    name: &str,
    previous: Option<&str>,
    enabled: Option<bool>,
    agent: Option<&str>,
) -> Result<()> {
    edit_text_at(file, |text| with_new_session(text, name, previous, enabled, agent))
}

/// `text` with `[new_session]` `off` and `agents` set for the project called `name` (see [`set_project_new_session_at`]).
fn with_new_session(
    text: &str,
    name: &str,
    previous: Option<&str>,
    enabled: Option<bool>,
    agent: Option<&str>,
) -> Result<String> {
    if let Some(agent) = agent
        && !matches!(agent, "auto" | "codex" | "claude" | "agy")
    {
        bail!("新开会话只能选自动、Codex、Claude 或 AGY");
    }
    let cfg: Config = match text.trim().is_empty() {
        true => Config::default(),
        false => toml::from_str(text).map_err(|e| anyhow!("fix it first: {e}"))?,
    };
    let (off, agents) = desired_new_session(&cfg.new_session, name, previous, enabled, agent);
    if off == cfg.new_session.off && agents == cfg.new_session.agents {
        return Ok(text.to_string());
    }
    write_new_session(text, &off, &agents, off != cfg.new_session.off, agents != cfg.new_session.agents)
}

/// `off` and `agents` after one project's setting changes. `previous` moves with a rename.
fn desired_new_session(
    ns: &NewSession,
    name: &str,
    previous: Option<&str>,
    enabled: Option<bool>,
    agent: Option<&str>,
) -> (Vec<String>, BTreeMap<String, String>) {
    let mut off = ns.off.clone();
    let mut agents = ns.agents.clone();
    // This project is the one being saved: its entry lands on the new name, and a stale entry already there gives way.
    if let Some(prev) = previous.filter(|p| *p != name) {
        let was_off = off.iter().any(|n| n == prev);
        off.retain(|n| n != prev && n != name);
        if was_off {
            off.push(name.to_string());
        }
        // No entry on the old name means automatic. A leftover under the new name would otherwise become this
        // project's choice.
        match agents.remove(prev) {
            Some(v) => {
                agents.insert(name.to_string(), v);
            }
            None => {
                agents.remove(name);
            }
        }
    }
    let mut seen = Vec::new();
    off.retain(|n| {
        if seen.iter().any(|s| s == n) {
            false
        } else {
            seen.push(n.clone());
            true
        }
    });
    match enabled {
        Some(true) => off.retain(|n| n != name),
        Some(false) if !off.iter().any(|n| n == name) => off.push(name.to_string()),
        _ => {}
    }
    match agent {
        Some("auto") => {
            agents.remove(name);
        }
        Some(agent) => {
            agents.insert(name.to_string(), agent.to_string());
        }
        None => {}
    }
    (off, agents)
}

/// `text` with `[new_session]` `off` and `agents` written when `write_off` / `write_agents` says they changed. Other
/// keys in that table (`agent`, `codex`, `claude`) stay.
fn write_new_session(
    text: &str,
    off: &[String],
    agents: &BTreeMap<String, String>,
    write_off: bool,
    write_agents: bool,
) -> Result<String> {
    let mut doc = parse(text)?;
    let empty = {
        let ns = doc.entry("new_session").or_insert(toml_edit::Item::Table(toml_edit::Table::new()));
        let ns = ns.as_table_mut().ok_or_else(|| anyhow!("fix it first: `[new_session]` is a table"))?;
        if write_off {
            if off.is_empty() {
                ns.remove("off");
            } else {
                let mut arr = toml_edit::Array::new();
                for n in off {
                    arr.push(n.as_str());
                }
                ns["off"] = toml_edit::value(arr);
            }
        }
        if write_agents {
            set_agents(ns, agents)?;
        }
        ns.is_empty()
    };
    if empty {
        doc.remove("new_session");
    }
    Ok(doc.to_string())
}

fn set_agents(ns: &mut toml_edit::Table, agents: &BTreeMap<String, String>) -> Result<()> {
    if agents.is_empty() {
        ns.remove("agents");
        return Ok(());
    }
    if let Some(item) = ns.get_mut("agents") {
        if let Some(inline) = item.as_inline_table_mut() {
            let keys: Vec<String> = inline.iter().map(|(k, _)| k.to_string()).collect();
            for k in keys {
                inline.remove(&k);
            }
            for (k, v) in agents {
                inline.insert(k, v.as_str().into());
            }
            return Ok(());
        }
        if let Some(table) = item.as_table_mut() {
            let keys: Vec<String> = table.iter().map(|(k, _)| k.to_string()).collect();
            for k in keys {
                if !agents.contains_key(&k) {
                    table.remove(&k);
                }
            }
            for (k, v) in agents {
                table.insert(k, toml_edit::value(v.as_str()));
            }
            return Ok(());
        }
        bail!("fix it first: `[new_session] agents` is a table of project names");
    }
    let mut table = toml_edit::Table::new();
    table.set_implicit(true);
    for (k, v) in agents {
        table.insert(k, toml_edit::value(v.as_str()));
    }
    ns.insert("agents", toml_edit::Item::Table(table));
    Ok(())
}

fn edit_file(f: impl FnOnce(&str) -> Result<String>) -> Result<()> {
    edit_text_at(&paths::config(), f)
}

fn edit_text_at(file: &Path, f: impl FnOnce(&str) -> Result<String>) -> Result<()> {
    edit_file_at(file, |text| Ok((f(text)?, ())))
}

fn edit_file_at<T>(file: &Path, f: impl FnOnce(&str) -> Result<(String, T)>) -> Result<T> {
    // Tests run without REASON_NETWORK_HOME: none may write the person's own config.
    #[cfg(test)]
    if file == paths::config() {
        assert!(paths::env_var_os("HOME").is_some(), "a test tried to write {}", file.display());
    }
    let text = match std::fs::read_to_string(file) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let (new, result) = f(&text).map_err(|e| anyhow!("{e} ({})", file.display()))?;
    if new != text {
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        write_private(file, &new)?;
    }
    Ok(result)
}

fn projects_in(doc: &mut toml_edit::DocumentMut) -> Result<&mut toml_edit::ArrayOfTables> {
    let item = doc.entry("project").or_insert(toml_edit::Item::ArrayOfTables(Default::default()));
    if !item.is_array_of_tables() {
        let tables = table_array(std::mem::take(item))
            .map_err(|_| anyhow!("fix it first: `project` is a list of [[project]] tables"))?;
        *item = toml_edit::Item::ArrayOfTables(tables);
    }
    Ok(item.as_array_of_tables_mut().expect("converted above"))
}

fn parse(text: &str) -> Result<toml_edit::DocumentMut> {
    text.parse().map_err(|_| anyhow!("fix it first: invalid configuration (TOML)"))
}

/// `text` with `p` in its `[[project]]` list, in place of the entry for the same folder if there is one.
fn with_project(text: &str, p: &Project) -> Result<String> {
    if !text.trim().is_empty() {
        let cfg: Config = toml::from_str(text).map_err(|e| anyhow!("fix it first: {e}"))?;
        if let Some(other) =
            cfg.projects.iter().find(|other| !same(&other.path, &p.path, &home()) && other.name() == p.name())
        {
            bail!("项目名称 {} 已用于 {}", p.name(), other.path);
        }
    }
    let mut doc = parse(text)?;
    let home = home();
    let list = projects_in(&mut doc)?;
    let at = list.iter().position(|t| t.get("path").and_then(|v| v.as_str()).is_some_and(|k| same(k, &p.path, &home)));
    let t = match at {
        Some(i) => list.get_mut(i).expect("found above"),
        None => {
            list.push(toml_edit::Table::new());
            list.get_mut(list.len() - 1).expect("just pushed")
        }
    };
    t["path"] = toml_edit::value(p.path.as_str());
    let mut set = |key: &str, v: Option<toml_edit::Value>| match v {
        Some(v) => t[key] = toml_edit::value(v),
        None => {
            t.remove(key);
        }
    };
    set("name", p.name.as_deref().map(Into::into));
    set(
        "folders",
        (!p.folders.is_empty()).then(|| toml_edit::Array::from_iter(p.folders.iter().map(String::as_str)).into()),
    );
    set("description", p.description.as_deref().map(Into::into));
    set("repository", p.repository.as_deref().map(Into::into));
    set("senders", p.senders.as_ref().map(|s| toml_edit::Array::from_iter(s.iter().map(String::as_str)).into()));
    set("wake", Some(p.wake.into()));
    set("pick", (!p.pick).then(|| false.into()));
    set("execution_mode", p.execution_mode.map(|m| m.as_str().into()));
    Ok(doc.to_string())
}

/// `text` without the project called `what` or at the folder `what`, and that project.
fn without_project(text: &str, what: &str) -> Result<(String, Project)> {
    let cfg: Config = toml::from_str(text).map_err(|e| anyhow!("fix it first: {e}"))?;
    let home = home();
    // A folder given as a worktree, or one inside the project, means the project it is in.
    let folder = (full(&expand(what, &home)) || what.starts_with('.') || what.contains(['/', '\\']))
        .then(|| project_folder(what).ok())
        .flatten()
        .map(|f| f.display().to_string());
    let p = cfg
        .projects
        .iter()
        .find(|p| p.name() == util::slug(what) && !what.contains(['/', '\\']))
        .or_else(|| cfg.projects.iter().find(|p| same(&p.path, what, &home)))
        .or_else(|| folder.as_deref().and_then(|f| cfg.project_for(f)))
        .cloned()
        .ok_or_else(|| {
            let names: Vec<String> = cfg.projects.iter().map(|p| p.name()).collect();
            match names.is_empty() {
                true => anyhow!("no project is registered"),
                false => anyhow!("no project {what} (registered: {})", names.join(", ")),
            }
        })?;
    let mut doc = parse(text)?;
    migrate_workflows_in_doc(&mut doc, cfg)?;
    let list = projects_in(&mut doc)?;
    list.retain(|t| !t.get("path").and_then(|v| v.as_str()).is_some_and(|k| same(k, &p.path, &home)));
    if list.is_empty() {
        doc.remove("project");
    }
    Ok((doc.to_string(), p))
}

/// Whether two entries name the same folder, however each is written.
/// Where a session working in `cwd` is, as projects' folders are compared with it: in a worktree, first where it would be
/// in the main checkout, then where it really is (links followed: a link inside a folder can point outside it, and
/// macOS's `/var/…` is `/private/var/…`). A folder gone since goes by as much of its path as is still there.
fn spots(cwd: &str, home: &str) -> Vec<Vec<String>> {
    let real = real(Path::new(&expand(cwd, home)));
    let mut out = Vec::new();
    if let Some(c) = git::checkout(&real)
        && c.main != c.top
        && let Ok(rest) = real.strip_prefix(&c.top)
    {
        out.push(parts(&c.main.join(rest).display().to_string(), home));
    }
    out.push(parts(&real.display().to_string(), home));
    out
}

fn same(a: &str, b: &str, home: &str) -> bool {
    entry_parts(a, home) == entry_parts(b, home)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(path: &str) -> Project {
        Project::at(path)
    }

    fn registered(paths: &[&str]) -> Config {
        Config { projects: paths.iter().map(|p| project(p)).collect(), ..Config::default() }
    }

    #[test]
    fn feishu_updates_preserve_other_fields_and_private_files_without_leaking_parse_errors() {
        let dir = std::env::temp_dir().join(format!("rn-feishu-config-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let original = "# mine\nperson = 'alex'\nfuture_option = 'kept'\n[inbound]\ndefault = 'hold'\n[[project]]\npath = '/work'\n";
        std::fs::write(&path, original).unwrap();
        let b = crate::feishu::tests::binding();
        save_feishu(&path, Some(&b)).unwrap();
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(after.starts_with(original));
        assert_eq!(Config::load_at(&path).unwrap().feishu, Some(b.clone()));
        assert!(!format!("{:?}", Config::load_at(&path).unwrap()).contains(&b.app_secret));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        save_feishu(&path, None).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        let broken = "person = 'secret-private'\n[broken";
        std::fs::write(&path, broken).unwrap();
        assert!(!save_feishu(&path, Some(&b)).unwrap_err().to_string().contains("secret-private"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn feishu_binding_survives_a_config_round_trip() {
        let text = "person = 'alex'\n[feishu]\napp_id = 'cli_test'\napp_secret = 'secret-test'\nopen_id = 'ou_self'\nready = false\n";
        let cfg: Config = toml::from_str(text).unwrap();
        let back: toml::Value = toml::from_str(&toml::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(
            back.get("feishu").and_then(|f| f.get("open_id")).and_then(|id| id.as_str()),
            Some("ou_self"),
            "a scanned binding must survive config edits"
        );
    }

    /// Who you are is the name the team has, as it is; the nickname only goes beside it, whatever it reads as.
    #[test]
    fn the_name_one_goes_by_is_the_teams_and_the_nickname_only_shows() {
        for person in ["chenhanbin", "chen-han-bin", "chen-yi-bin", "alex"] {
            let mut cfg = Config::default();
            cfg.name_as(person, "陈汉斌");
            assert_eq!((cfg.person(), cfg.person_name(person).as_deref()), (person.to_string(), Some("陈汉斌")));
        }
        // Joined again without one (the account alone, however written): the one kept stays.
        let mut cfg = Config::default();
        cfg.name_as("chenhanbin", "陈汉斌");
        cfg.name_as("chenhanbin", "ChenHanBin");
        assert_eq!(cfg.person_name.as_deref(), Some("陈汉斌"));
        cfg.name_as("alex", "alex");
        assert_eq!((cfg.person(), cfg.person_name("alex").as_deref()), ("alex".to_string(), Some("陈汉斌")));
        // Kept as plain text: what was written to the file by hand is read as one line.
        let parsed: Config = toml::from_str("person = \"alex\"\nperson_name = \"老\\u202E板（bob）\"\n").unwrap();
        assert_eq!(parsed.person_name("alex").as_deref(), Some("老板 bob"));
        // As the file has it.
        let parsed: Config = toml::from_str("person = \"chenhanbin\"\nperson_name = \"陈汉斌\"\n").unwrap();
        assert_eq!(
            (parsed.person(), parsed.person_name("chenhanbin").as_deref()),
            ("chenhanbin".into(), Some("陈汉斌"))
        );
    }

    #[test]
    fn a_nickname_is_set_as_chosen_but_never_anothers_account() {
        // Joining as a name with digits on the end (a sign-in's, or one taken already) keeps the nickname.
        let mut cfg = Config::default();
        cfg.name_as("chenhanbin1101", "陈汉斌");
        assert_eq!(cfg.person_name("chenhanbin1101").as_deref(), Some("陈汉斌"));
        // Joining as one's account alone keeps the one there was; a new one takes its place, whatever it reads as.
        cfg.name_as("chenhanbin1101", "chenhanbin1101");
        assert_eq!(cfg.person_name("chenhanbin1101").as_deref(), Some("陈汉斌"));
        cfg.name_as("chenhanbin1101", "老陈");
        assert_eq!(cfg.person_name("chenhanbin1101").as_deref(), Some("老陈"));
        let team: Vec<String> = ["chenhanbin1101", "chunlin", "alex"].map(String::from).to_vec();
        let set = |w: &str| checked_person_name(w, "chenhanbin1101", &team);
        assert_eq!(set(" 陈汉斌\n").unwrap().as_deref(), Some("陈汉斌"));
        assert_eq!(set("  ").unwrap(), None);
        // Anything, another's name in Chinese included (two may be 春林), and in letters.
        assert_eq!(set("春林").unwrap().as_deref(), Some("春林"));
        assert_eq!(set("陈小明").unwrap().as_deref(), Some("陈小明"));
        assert_eq!(set("Max").unwrap().as_deref(), Some("Max"));
        // One's own account is no nickname: none.
        assert_eq!(set("ChenHanBin1101").unwrap(), None);
        // Never another's account, nor what would read as one.
        let e = set("chunlin").unwrap_err().to_string();
        assert!(e.contains("chunlin") && e.contains("账号名"), "{e}");
        assert!(set("春林 chunlin").is_err());
        assert!(set("春林（chunlin）").unwrap_err().to_string().contains("括号"));
        assert!(set("a\u{202E}b").is_err());
        assert!(set(&"长".repeat(21)).unwrap_err().to_string().contains("20"));
        // In the file: set, changed, taken out, the rest of it as it was.
        let text = "# mine\nlan = false\n\n[[project]]\npath = \"~/code/web\"\n";
        let set = with_person_name(text, Some("陈汉斌")).unwrap();
        assert!(set.starts_with("# mine\nlan = false\nperson_name = \"陈汉斌\"\n"), "{set}");
        let parsed: Config = toml::from_str(&set).unwrap();
        assert_eq!((parsed.person_name.as_deref(), parsed.projects.len()), (Some("陈汉斌"), 1));
        let changed = with_person_name(&set, Some("曾春林")).unwrap();
        assert_eq!(changed.matches("person_name").count(), 1, "{changed}");
        assert_eq!(with_person_name(&set, None).unwrap(), text);
    }

    #[test]
    fn a_fixed_port_is_optional() {
        let parsed: Config = toml::from_str("lan = true\n").unwrap();
        assert_eq!(parsed.port, None);
        assert!(!toml::to_string_pretty(&parsed).unwrap().contains("port"), "unset: not written");
        let parsed: Config = toml::from_str("port = 41641\n").unwrap();
        assert_eq!(parsed.port, Some(41641));
        assert!(toml::to_string_pretty(&parsed).unwrap().contains("port = 41641"));
        assert_eq!(parsed.port(), Some(41641));
        let parsed: Config = toml::from_str("port = 0\n").unwrap();
        assert_eq!(parsed.port(), None, "0: random, as unset");
        for bad in ["port = 70000", "port = -1", "port = \"41641\""] {
            assert!(toml::from_str::<Config>(bad).is_err(), "{bad}");
        }
    }

    fn temp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("reason-network-projects-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(d.join("real").join("work").join("sub")).unwrap();
        std::fs::create_dir_all(d.join("x")).unwrap();
        d
    }

    #[test]
    fn associated_folders_keep_one_project_identity_after_the_original_folder_is_removed() {
        let d = temp();
        let original = d.join("real/work");
        let notes = d.join("x");
        let original = project_folder(&original.display().to_string()).unwrap().display().to_string();
        let notes = project_folder(&notes.display().to_string()).unwrap().display().to_string();
        let mut cfg = registered(&[&original]);
        let mut p = cfg.projects[0].clone();
        cfg.associate_project_folders(&mut p, &[notes.clone(), notes.clone()]).unwrap();
        // Kept as a person reads it: Windows' ordinary form (not `\\?\C:\…`), the home folder as `~`.
        let kept = util::tilde(&util::ordinary_path(&notes).unwrap_or_else(|| notes.clone()));
        assert_eq!(p.folders.as_slice(), std::slice::from_ref(&kept));
        cfg.projects[0] = p;
        assert_eq!(cfg.project_for(&format!("{notes}/child")).unwrap().path, original);
        assert!(cfg.unregistered(&original), "removing an association must remove its sessions' admission");
        std::fs::remove_dir_all(&original).unwrap();
        let (edited, new) = cfg.plan_project(&original, Some("renamed"), Some("# Scope\n\n- Metrics"), false).unwrap();
        assert!(!new);
        assert_eq!(edited.path, original);
        assert_eq!(edited.working_directory(), kept);
        assert_eq!(edited.description.as_deref(), Some("# Scope\n\n- Metrics"));
        let stored = with_project("", &edited).unwrap();
        let saved: Config = toml::from_str(&stored).unwrap();
        assert_eq!(saved.projects, [edited]);
        std::fs::remove_dir_all(d).unwrap();
    }

    /// A folder may be in several projects; a session belongs to one: of those with its folder, the one with most of
    /// the other folders it works in (a Codex thread of a desktop app project of several), then the one of fewest
    /// folders, then the first registered. Its worktrees go with the repository, extra folders and all.
    #[test]
    fn a_folder_may_be_in_several_projects_and_a_session_belongs_to_one() {
        let d = temp();
        let real = |p: &Path| std::fs::canonicalize(p).unwrap().display().to_string();
        let (app, docs, infra) = (d.join("app"), d.join("docs"), d.join("infra"));
        for f in [&app, &docs, &infra] {
            std::fs::create_dir_all(f).unwrap();
        }
        let git = |args: &[&str]| {
            assert!(std::process::Command::new("git").arg("-C").arg(&app).args(args).status().unwrap().success())
        };
        git(&["init", "-q"]);
        git(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "x"]);
        let wt = d.join("wt");
        git(&["worktree", "add", "-q", &wt.display().to_string()]);
        let (app, docs, infra, wt) = (real(&app), real(&docs), real(&infra), real(&wt));
        let of = |path: &str, folders: &[&String]| Project {
            folders: folders.iter().map(|f| f.to_string()).collect(),
            ..Project::at(path)
        };
        let cfg = Config {
            projects: vec![of(&app, &[&app]), of(&docs, &[&app, &docs]), of(&infra, &[&app, &docs, &infra])],
            ..Config::default()
        };
        let named = |cwd: &str, dirs: &[&String]| {
            let dirs: Vec<String> = dirs.iter().map(|d| d.to_string()).collect();
            cfg.project_of(cwd, &dirs).map(|p| p.path.clone())
        };
        assert!(cfg.odd_projects().is_empty(), "a shared folder is no conflict");
        assert_eq!(named(&app, &[]), Some(app.clone()), "a session in the folder alone: the project of it alone");
        assert_eq!(named(&app, &[&docs]), Some(docs.clone()), "a thread of the app and docs project");
        assert_eq!(named(&app, &[&docs, &infra]), Some(infra.clone()));
        assert_eq!(named(&wt, &[&docs]), Some(docs.clone()), "a worktree goes with its repository");
        assert_eq!(named(&docs, &[]), Some(docs.clone()));
        assert_eq!(named(&d.join("x").display().to_string(), &[]), None);
        // The same folders: the one registered first.
        let twins = Config { projects: vec![of(&docs, &[&app, &docs]), of(&app, &[&app, &docs])], ..Config::default() };
        assert_eq!(twins.project_of(&app, &[]).map(|p| p.path.clone()), Some(docs.clone()));
        assert!(cfg.holds(&cfg.projects[1], &wt) && cfg.holds(&cfg.projects[1], &format!("{docs}/sub")));
        assert!(!cfg.holds(&cfg.projects[0], &docs));
        // Saving one with a folder another has is no conflict either.
        let mut p = cfg.projects[0].clone();
        cfg.associate_project_folders(&mut p, &[app.clone(), infra.clone()]).unwrap();
        assert!(with_project(&toml::to_string(&cfg).unwrap(), &p).is_ok());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn markdown_is_preserved_with_a_bounded_public_summary() {
        let d = temp();
        let markdown =
            format!("# Project\n\n{}\n\n## Routing detail\nOnly this project owns cohort analysis.", "a".repeat(300));
        let (p, _) =
            Config::default().plan_project(&d.display().to_string(), Some("docs"), Some(&markdown), false).unwrap();
        assert_eq!(p.description.as_deref(), Some(markdown.as_str()));
        let summary = p.description_summary().unwrap();
        assert_eq!(summary.chars().count(), 200);
        assert!(!summary.contains('\n') && !summary.contains("Routing detail"));
        assert!(
            Config::default()
                .plan_project(&d.display().to_string(), None, Some(&"a".repeat(16 * 1024 + 1)), false)
                .is_err()
        );
        let text = with_project("", &p).unwrap();
        assert!(
            project_and_session(&text, &p, None, None, None, true).is_err(),
            "create-only must reject an existing identity at the persistence boundary"
        );
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Windows' verbatim form (`\\?\D:\…`, which canonicalizing gives) compares with the ordinary one by its drive or
    /// share, and by its names as they are: `\\?\D:\work\repo.` is a folder of its own, not `D:\work\repo`.
    #[test]
    fn verbatim_paths_compare_by_their_drive_and_their_names() {
        // A verbatim path keeps a trailing space, which can end a name in it; any other path is trimmed.
        assert_eq!(expand(r"\\?\D:\work\repo ", "/h"), r"\\?\D:\work\repo ");
        assert_eq!(expand(" ~/x ", "/h"), "/h/x");
        if cfg!(windows) {
            assert_eq!(parts(r"\\?\D:\scratch\x", ""), parts(r"d:/scratch/x", ""));
            assert_eq!(parts(r"\\?\UNC\server\share\api", ""), parts(r"\\server\share\api", ""));
            assert_eq!(parts(r"\\?\UNC\server\share", ""), parts(r"\\server\share\", ""));
            // Past `MAX_PATH`, or under a name only the verbatim form names: still in the folder above.
            let long = format!(r"\\?\D:\work\{}\x", "a".repeat(300));
            assert!(parts(&long, "").starts_with(&parts(r"D:\work", "")));
            assert!(parts(r"\\?\D:\work\repo.\src", "").starts_with(&parts(r"D:\work", "")));
            assert_ne!(parts(r"\\?\D:\work\repo.", ""), parts(r"D:\work\repo", ""));
            assert_ne!(parts(r"\\?\D:\work\repo ", ""), parts(r"D:\work\repo", ""));
            assert_ne!(parts(r"\\?\D:\work", ""), parts(r"\\?\E:\work", ""));
        }
    }

    /// A session deep in a project, past `MAX_PATH`, is in it: the canonical path of its folder stays in Windows'
    /// verbatim form there (`\\?\C:\…`), and the project is written the ordinary way.
    #[cfg(windows)]
    #[test]
    fn a_folder_past_max_path_in_a_project_is_in_it() {
        let d = std::fs::canonicalize(temp()).unwrap();
        let ordinary = |p: &Path| PathBuf::from(util::ordinary_path(&p.display().to_string()).unwrap());
        let root = ordinary(&d.join("real").join("work"));
        let deep = (0..30).fold(root.clone(), |p, i| p.join(format!("folder-{i:02}")));
        std::fs::create_dir_all(&deep).unwrap();
        let canonical = std::fs::canonicalize(&deep).unwrap();
        assert!(util::ordinary_path(&canonical.display().to_string()).is_none(), "{}", canonical.display());
        let cfg = registered(&[root.to_str().unwrap()]);
        for cwd in [&deep, &canonical] {
            let found = cfg.project_for(&cwd.display().to_string()).map(|p| p.path.clone());
            assert_eq!(found, Some(root.display().to_string()), "{}", cwd.display());
            assert!(!cfg.unregistered(&cwd.display().to_string()), "{}", cwd.display());
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A home folder that only Windows' verbatim form names (`\\?\C:\…`: past `MAX_PATH`, or with a name ending in a
    /// dot or a space) is held by a folder above it, written either way; not by the one next to it.
    #[cfg(windows)]
    #[test]
    fn a_home_only_the_verbatim_form_names_is_held_by_the_folders_above_it() {
        let d = std::fs::canonicalize(temp()).unwrap();
        let ordinary = |p: &Path| PathBuf::from(util::ordinary_path(&p.display().to_string()).unwrap());
        let profiles = d.join("profiles");
        let long = (0..30).fold(profiles.join("alex"), |p, i| p.join(format!("folder-{i:02}")));
        for (home, beside) in [(profiles.join("alex."), "alex"), (profiles.join("alex "), "alex"), (long, "bob")] {
            std::fs::create_dir_all(&home).unwrap();
            let home = std::fs::canonicalize(&home).unwrap();
            assert!(util::ordinary_path(&home.display().to_string()).is_none(), "{}", home.display());
            for above in [ordinary(&profiles), profiles.clone(), ordinary(&d), home.clone()] {
                assert!(holds(&home, &above), "{} holds {}", above.display(), home.display());
            }
            std::fs::create_dir_all(profiles.join(beside)).unwrap();
            assert!(!holds(&home, &ordinary(&profiles.join(beside))), "{}", home.display());
            assert!(!holds(&home, &home.join("x")), "{}", home.display());
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_deepest_project_that_holds_a_session_is_its_own() {
        let cfg = registered(&["/srv/work", "/srv/work/oss", "/opt"]);
        let name = |cwd: &str| cfg.project_for(cwd).map(|p| p.path.clone());
        assert_eq!(name("/srv/work/oss/engine").as_deref(), Some("/srv/work/oss"));
        assert_eq!(name("/srv/work/api/").as_deref(), Some("/srv/work"));
        assert_eq!(name("/srv/work").as_deref(), Some("/srv/work"));
        assert_eq!(name("/opt/./x").as_deref(), Some("/opt"));
        // Whole folder names only, and nothing outside every project.
        assert!(cfg.unregistered("/srv/workshop") && cfg.unregistered("/srv") && cfg.unregistered("/"));
        // None registered: no session is on the network.
        assert!(Config::default().unregistered("/srv/work"));
    }

    #[test]
    fn home_and_windows_paths() {
        let home = home();
        let cfg = registered(&["~/Personal", r"D:\scratch", "relative"]);
        assert!(!cfg.unregistered(&format!("{home}/Personal/taxes")));
        assert!(cfg.unregistered(&format!("{home}/Personalized")));
        assert_eq!(cfg.odd_projects(), [&project("relative")]);
        assert!(cfg.unregistered("/relative"));
        if cfg!(windows) {
            assert!(!cfg.unregistered(r"D:\scratch\x") && !cfg.unregistered(r"\\?\D:\scratch"));
            assert!(cfg.unregistered(r"D:\scratchpad"));
        }
        // Reason's cloud sessions say they work in `~`.
        assert!(!registered(&["~"]).unregistered("~") && registered(&["~/x"]).unregistered("~"));
        let parsed: Config = toml::from_str("[[project]]\npath = \"~/personal\"\n").unwrap();
        assert!(!parsed.unregistered(&format!("{home}/personal/x")));
        assert_eq!((parsed.projects[0].name(), parsed.projects[0].wake), ("personal".into(), true));
    }

    #[test]
    fn a_config_that_doesnt_parse_puts_nothing_on_the_network() {
        let closed = Config::closed();
        assert!(closed.projects.is_empty() && closed.policy_for("alice") == Policy::Refuse);
        assert!(toml::from_str::<Config>("[[project]]\nname = \"no path\"\n").is_err());
    }

    #[test]
    fn a_worktree_belongs_to_the_project_of_its_main_checkout() {
        let d = temp();
        let (repo, wt) = (d.join("real").join("work"), d.join("x").join("wt"));
        let git = |dir: &Path, args: &[&str]| {
            assert!(std::process::Command::new("git").arg("-C").arg(dir).args(args).status().unwrap().success())
        };
        git(&repo, &["init", "-q"]);
        git(&repo, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "x"]);
        git(&repo, &["worktree", "add", "-q", &wt.display().to_string()]);
        std::fs::create_dir_all(wt.join("sub")).unwrap();
        let cfg = registered(&[&repo.display().to_string()]);
        let at = |p: &Path| cfg.project_for(&p.display().to_string()).map(|p| p.path.clone());
        assert_eq!(at(&wt.join("sub")), Some(repo.display().to_string()));
        assert_eq!(at(&wt), at(&repo.join("sub")));
        assert_eq!(at(&d.join("x")), None);
        // The deepest still decides: a project inside the repository holds that folder in every worktree.
        let sub = repo.join("sub").display().to_string();
        let cfg = registered(&[&repo.display().to_string(), &sub]);
        assert_eq!(cfg.project_for(&wt.join("sub").display().to_string()).unwrap().path, sub);
        // Registering any folder in a checkout, or a worktree, registers the main checkout.
        let real = std::fs::canonicalize(&repo).unwrap();
        assert_eq!(project_folder(&wt.join("sub").display().to_string()).unwrap(), real);
        assert_eq!(project_folder(&repo.join("sub").display().to_string()).unwrap(), real);
        assert!(project_folder(&d.join("nope").display().to_string()).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_project_written_with_dot_dot_holds_the_folder_it_names() {
        let d = temp();
        let entry = d.join("x").join("..").join("real").join("work").display().to_string();
        let cfg = registered(&[&entry]);
        assert!(!cfg.unregistered(&d.join("real").join("work").join("sub").display().to_string()));
        assert!(cfg.unregistered(&d.join("x").display().to_string()));
        // Even before the folder exists.
        let cfg = registered(&["/h/alex/x/../personal"]);
        assert!(!cfg.unregistered("/h/alex/personal/notes") && cfg.unregistered("/h/alex/x"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn a_project_that_is_a_link_holds_the_folder_it_points_to() {
        let d = temp();
        std::os::unix::fs::symlink(d.join("real").join("work"), d.join("link")).unwrap();
        let cfg = registered(&[&d.join("link").display().to_string()]);
        // Sessions report the real folder, or the link.
        assert!(!cfg.unregistered(&d.join("real").join("work").join("sub").display().to_string()));
        assert!(!cfg.unregistered(&d.join("link").join("sub").display().to_string()));
        assert!(cfg.unregistered(&d.join("real").display().to_string()));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn a_link_in_a_project_to_a_folder_outside_it_isnt_in_it() {
        let d = temp();
        let (public, private) = (d.join("real").join("work"), d.join("x"));
        std::os::unix::fs::symlink(&private, public.join("private")).unwrap();
        let cfg = registered(&[&public.display().to_string()]);
        // The session works in /x, whichever way its agent spells the folder.
        assert!(cfg.unregistered(&public.join("private").display().to_string()));
        assert!(cfg.unregistered(&public.join("private").join("not-yet").display().to_string()));
        assert!(!cfg.unregistered(&public.join("sub").display().to_string()));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn adding_and_removing_keeps_the_rest_of_the_file() {
        let d = temp();
        let work = d.join("real").join("work").display().to_string();
        let text = "# mine\nperson = \"alex\"\n\n[inbound]\ndefault = \"hold\"\n";
        let cfg: Config = toml::from_str(text).unwrap();
        let (p, new) = cfg.plan_project(&work, None, Some("the  api\nserver"), false).unwrap();
        assert!(new);
        assert_eq!((p.name(), p.description.as_deref(), p.wake), ("work".into(), Some("the  api\nserver"), true));
        let text = with_project(text, &p).unwrap();
        assert!(text.starts_with("# mine\nperson = \"alex\"\n") && text.contains("[[project]]"), "{text}");
        let cfg: Config = toml::from_str(&text).unwrap();
        assert_eq!((cfg.projects.len(), cfg.inbound.default), (1, Policy::Hold));
        // The same folder again (even by another way of writing it) changes that entry.
        let again = format!("{work}/sub/..");
        let (p2, new) = cfg.plan_project(&again, Some("API Server"), None, false).unwrap();
        assert!(!new);
        assert_eq!((p2.name.as_deref(), p2.description.as_deref()), (Some("api-server"), Some("the  api\nserver")));
        let text = with_project(&text, &p2).unwrap();
        let cfg: Config = toml::from_str(&text).unwrap();
        assert_eq!(cfg.projects, std::slice::from_ref(&p2));
        // Names are one per project.
        let other = d.join("x").display().to_string();
        let e = cfg.plan_project(&other, Some("api-server"), None, false).unwrap_err().to_string();
        assert!(e.contains("already called api-server"), "{e}");
        // Out by name, or by its folder; the rest stays.
        for what in ["api-server", work.as_str()] {
            let (left, gone) = without_project(&text, what).unwrap();
            assert_eq!(gone, p2);
            assert_eq!(left, "# mine\nperson = \"alex\"\n\n[inbound]\ndefault = \"hold\"\n");
        }
        let e = without_project(&text, "nope").unwrap_err().to_string();
        assert!(e.contains("registered: api-server"), "{e}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_model_picks_sessions_unless_a_project_says_not_and_the_picker_is_kept_only_when_set() {
        let text = "[picker]\ncli = \"claude\"\nmodel = \"sonnet\"\ncodex_model = \"gpt-mini\"\neffort = \"medium\"\ntimeout_secs = 20\n\n[[project]]\npath = \"~/a\"\n\n[[project]]\npath = \"~/b\"\npick = false\n";
        let cfg: Config = toml::from_str(text).unwrap();
        assert_eq!(cfg.projects.iter().map(|p| p.pick).collect::<Vec<_>>(), [true, false]);
        let picker = Picker {
            cli: Some("claude".into()),
            model: Some("sonnet".into()),
            codex_model: Some("gpt-mini".into()),
            claude_model: None,
            agy_model: None,
            models: BTreeMap::new(),
            effort: Some("medium".into()),
            timeout_secs: Some(20),
            command: None,
        };
        assert_eq!(cfg.picker, picker);
        // Written back as read; on, and an empty picker, aren't written at all.
        let back = toml::to_string_pretty(&cfg).unwrap();
        assert_eq!(toml::from_str::<Config>(&back).unwrap().projects, cfg.projects);
        assert_eq!(back.matches("pick = false").count(), 1, "{back}");
        let plain = toml::to_string_pretty(&registered(&["~/a"])).unwrap();
        assert!(!plain.contains("pick") && !plain.contains("[picker]"), "{plain}");
        // Editing a project in place keeps it off, and turning it on takes the line out.
        let mut b = cfg.projects[1].clone();
        let edited = with_project(text, &b).unwrap();
        assert_eq!(edited.matches("pick = false").count(), 1, "{edited}");
        b.pick = true;
        let on = with_project(&edited, &b).unwrap();
        assert!(!on.contains("pick = false") && on.contains("[picker]"), "{on}");
        let agy_cfg: Config =
            toml::from_str("[picker]\ncli = \"agy\"\nagy_model = \"gemini-3.8-flash-low\"\n[new_session]\nagent = \"agy\"\nagy = \"/bin/agy\"\n")
                .unwrap();
        assert_eq!(agy_cfg.picker.cli.as_deref(), Some("agy"));
        assert_eq!(agy_cfg.picker.agy_model.as_deref(), Some("gemini-3.8-flash-low"));
        assert_eq!(agy_cfg.new_session.agent.as_deref(), Some("agy"));
        assert_eq!(agy_cfg.new_session.agy.as_deref(), Some("/bin/agy"));
        let agy_back: Config = toml::from_str(&toml::to_string_pretty(&agy_cfg).unwrap()).unwrap();
        assert_eq!(agy_back.picker, agy_cfg.picker);
        assert_eq!(agy_back.new_session, agy_cfg.new_session);
    }

    #[test]
    fn a_config_with_projects_round_trips() {
        let mut cfg = registered(&["~/work"]);
        cfg.projects[0].senders = Some(vec!["alice".into()]);
        cfg.projects[0].wake = false;
        let text = toml::to_string_pretty(&cfg).unwrap();
        assert!(text.contains("[[project]]"), "{text}");
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.projects, cfg.projects);
    }

    fn session(text: &str) -> NewSession {
        toml::from_str::<Config>(text).unwrap().new_session
    }

    #[test]
    fn a_projects_new_session_is_the_same_table_and_a_rename_moves_its_entry() {
        let text = "# mine\nperson = \"alex\"\n\n[inbound]\ndefault = \"hold\"\n\n[new_session]\noff = [\"tabgent\"]\nagent = \"claude\"\ncodex = \"/bin/fake-codex\"\n\n[new_session.agents]\nother = \"claude\"\n";
        // Nothing about this project changes: the file is not rewritten.
        assert_eq!(with_new_session(text, "fresh", None, Some(true), Some("auto")).unwrap(), text);
        assert_eq!(with_new_session(text, "api", None, None, None).unwrap(), text);
        let off = with_new_session(text, "api", None, Some(false), Some("codex")).unwrap();
        let ns = session(&off);
        assert_eq!(ns.off, ["tabgent".to_string(), "api".into()]);
        assert_eq!(ns.agents.get("api").map(String::as_str), Some("codex"));
        assert_eq!(ns.agents.get("other").map(String::as_str), Some("claude"));
        assert_eq!(ns.agent.as_deref(), Some("claude"));
        assert_eq!(ns.codex.as_deref(), Some("/bin/fake-codex"));
        let agy = with_new_session(text, "api", None, Some(true), Some("agy")).unwrap();
        assert_eq!(session(&agy).agents.get("api").map(String::as_str), Some("agy"));
        assert!(off.contains("# mine") && off.contains("default = \"hold\""), "{off}");
        // Turning it on and back to automatic drops only this project's lines.
        let on = with_new_session(&off, "api", None, Some(true), Some("auto")).unwrap();
        let ns = session(&on);
        assert_eq!(ns.off, ["tabgent".to_string()]);
        assert!(!ns.agents.contains_key("api") && ns.agents.contains_key("other"), "{on}");
        // A rename carries the entry; another project's does not move.
        let renamed = with_new_session(&off, "renamed", Some("api"), None, None).unwrap();
        let ns = session(&renamed);
        assert_eq!(ns.off, ["tabgent".to_string(), "renamed".into()]);
        assert_eq!(ns.agents.get("renamed").map(String::as_str), Some("codex"));
        assert!(!ns.agents.contains_key("api") && ns.agent.as_deref() == Some("claude"), "{renamed}");
        // An inline agents table is the same setting.
        let inline = "[new_session]\nagents = { other = \"claude\", api = \"codex\" }\n";
        let claude = with_new_session(inline, "api", None, Some(false), Some("claude")).unwrap();
        let ns = session(&claude);
        assert_eq!(ns.off, ["api".to_string()]);
        assert_eq!(ns.agents.get("api").map(String::as_str), Some("claude"));
        assert_eq!(ns.agents.get("other").map(String::as_str), Some("claude"));
        // The only entry, turned off the list: the table goes, and a name that isn't one of the three is refused.
        let only = "[new_session]\noff = [\"api\"]\n";
        let gone = with_new_session(only, "api", None, Some(true), Some("auto")).unwrap();
        assert!(session(&gone).is_default() && !gone.contains("new_session"), "{gone}");
        let e = with_new_session(text, "api", None, Some(true), Some("gpt")).unwrap_err().to_string();
        assert!(e.contains("Codex"), "{e}");
        // A name the agent accepts (`claude-code`) stays when this edit doesn't choose an agent.
        let alias = "[new_session.agents]\napi = \"claude-code\"\n";
        let kept = with_new_session(alias, "api", None, Some(false), None).unwrap();
        assert_eq!(session(&kept).agents.get("api").map(String::as_str), Some("claude-code"));
        assert!(session(&kept).off.iter().any(|n| n == "api"), "{kept}");
    }

    #[test]
    fn a_rename_and_its_new_session_setting_are_one_edit() {
        let dir = std::env::temp_dir().join(format!(
            "rn-ns-{}",
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.display().to_string();
        let text = format!(
            "[[project]]\npath = '{path}'\nname = \"api\"\n\n[new_session]\noff = [\"api\", \"renamed\"]\nagent = \"claude\"\ncodex = \"/bin/fake-codex\"\n\n[new_session.agents]\napi = \"claude-code\"\nrenamed = \"codex\"\n"
        );
        let renamed =
            Project { name: Some("renamed".into()), description: Some("kept".into()), ..Project::at(path.clone()) };
        // The project name and the switch change in the string this one edit returns. `claude-code` moves with the
        // project and replaces a stale entry under the new name; the global agent stays.
        let out = project_and_session(&text, &renamed, Some(true), None, None, false).unwrap();
        let cfg: Config = toml::from_str(&out).unwrap();
        assert_eq!(cfg.projects[0].name(), "renamed");
        assert_eq!(cfg.projects[0].description.as_deref(), Some("kept"));
        assert_eq!(cfg.new_session.off, Vec::<String>::new(), "{out}");
        assert_eq!(cfg.new_session.agents.get("renamed").map(String::as_str), Some("claude-code"));
        assert!(!cfg.new_session.agents.contains_key("api"), "{out}");
        assert_eq!(cfg.new_session.agent.as_deref(), Some("claude"));
        assert_eq!(cfg.new_session.codex.as_deref(), Some("/bin/fake-codex"));
        // A rename alone, with no switch in the call, still carries the entry.
        let moved = project_and_session(&text, &renamed, None, None, None, false).unwrap();
        let ns = session(&moved);
        assert_eq!(ns.off, ["renamed".to_string()]);
        assert_eq!(ns.agents.get("renamed").map(String::as_str), Some("claude-code"));
        assert!(!ns.agents.contains_key("api"), "{moved}");
        let refused =
            project_and_session(&text, &renamed, Some(true), Some("gpt"), None, false).unwrap_err().to_string();
        assert!(refused.contains("Codex"), "{refused}");
        // The old name had no agent (automatic). A leftover `renamed = codex` must not stick to the project.
        let stale = format!(
            "[[project]]\npath = '{path}'\nname = \"api\"\n\n[new_session]\noff = [\"renamed\"]\nagent = \"claude\"\n\n[new_session.agents]\nrenamed = \"codex\"\nother = \"claude\"\n"
        );
        let cleared = project_and_session(&stale, &renamed, None, None, None, false).unwrap();
        let ns = session(&cleared);
        assert!(ns.off.is_empty(), "{cleared}");
        assert!(!ns.agents.contains_key("renamed") && !ns.agents.contains_key("api"), "{cleared}");
        assert_eq!(ns.agents.get("other").map(String::as_str), Some("claude"));
        assert_eq!(ns.agent.as_deref(), Some("claude"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Whether a project's receptions answer by themselves is kept by its name in `[lead] answer_off`: a rename carries
    /// it in the same edit (a leftover under the new name gives way), the switch sets and clears it, and the rest of
    /// `[lead]` stays as written.
    #[test]
    fn a_rename_carries_whether_receptions_answer_by_themselves() {
        let dir = std::env::temp_dir().join(format!("rn-answer-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.display().to_string();
        let text = format!(
            "[[project]]\npath = '{path}'\nname = \"api\"\n\n[lead]\nclarify_hours = 12\nanswer_off = [\"api\", \"renamed\", \"web\"]\n"
        );
        let renamed = Project { name: Some("renamed".into()), ..Project::at(path.clone()) };
        let lead = |text: &str| toml::from_str::<Config>(text).unwrap().lead;
        let moved = project_and_session(&text, &renamed, None, None, None, false).unwrap();
        assert_eq!(lead(&moved).answer_off, ["web", "renamed"], "{moved}");
        assert_eq!(lead(&moved).clarify_hours, 12);
        let on = project_and_session(&text, &renamed, None, None, Some(true), false).unwrap();
        assert_eq!(lead(&on).answer_off, ["web"], "{on}");
        // Not off under the old name: a leftover under the new one doesn't make it so.
        let stale = text.replace("[\"api\", ", "[");
        let cleared = project_and_session(&stale, &renamed, None, None, None, false).unwrap();
        assert_eq!(lead(&cleared).answer_off, ["web"], "{cleared}");
        // Off for one project, then on again: the table goes once nothing is left in it.
        let alone = with_lead_answer("", "api", None, Some(false)).unwrap();
        assert_eq!(lead(&alone).answer_off, ["api"], "{alone}");
        assert_eq!(with_lead_answer(&alone, "api", None, Some(true)).unwrap().trim(), "");
        assert_eq!(with_lead_answer(&alone, "api", None, Some(false)).unwrap(), alone);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Whether a project's receptions answer by themselves: by default every project's do but those turned off
    /// (`answer_off`); a machine whose person wants each turned on first (`answer_default = false`) answers only for
    /// those in `answer_on`. `auto_answer` off, none do. What isn't written is the default: on.
    #[test]
    fn a_machine_answers_by_default_or_only_for_the_projects_turned_on() {
        let lead = |text: &str| toml::from_str::<Config>(text).unwrap().lead;
        let unset = lead("");
        assert!(unset.answer_default && unset.answers("api"));
        let off = lead("[lead]\nanswer_off = [\"api\"]\nanswer_on = [\"web\"]\n");
        assert!(off.answer_default && !off.answers("api") && off.answers("web") && off.answers("cli"));
        let on = lead("[lead]\nanswer_default = false\nanswer_on = [\"web\"]\nanswer_off = [\"api\"]\n");
        assert!(!on.answers("api") && on.answers("web") && !on.answers("cli"));
        let none = lead("[lead]\nauto_answer = false\nanswer_default = false\nanswer_on = [\"web\"]\n");
        assert!(!none.answers("web") && none.project_answers("web"));
        // Switched from the page or the command line: in the list the default goes by, the other left as written; a
        // rename carries the entry in either list.
        let text = "[lead]\nanswer_default = false\nanswer_on = [ \"web\" ]\nanswer_off = [\"api\"]\n";
        let turned_on = with_lead_answer(text, "cli", None, Some(true)).unwrap();
        assert_eq!(
            (lead(&turned_on).answer_on, lead(&turned_on).answer_off),
            (vec!["web".into(), "cli".into()], vec!["api".into()])
        );
        let turned_off = with_lead_answer(text, "web", None, Some(false)).unwrap();
        assert!(
            lead(&turned_off).answer_on.is_empty() && turned_off.contains("answer_off = [\"api\"]"),
            "{turned_off}"
        );
        let renamed = with_lead_answer(text, "site", Some("web"), None).unwrap();
        assert!(lead(&renamed).answers("site") && !lead(&renamed).answers("web"), "{renamed}");
        let renamed = with_lead_answer(text, "server", Some("api"), None).unwrap();
        assert_eq!(lead(&renamed).answer_off, ["server"]);
        // Nothing to change: the file as it was, spacing and all.
        assert_eq!(with_lead_answer(text, "web", None, Some(true)).unwrap(), text);
    }

    #[test]
    fn execution_mode_defaults_to_auto_and_project_override_wins() {
        let dir = std::env::temp_dir().join(format!("rn-exec-mode-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");

        let cfg = Config::default();
        assert_eq!(cfg.execution_mode, ExecutionMode::Auto);
        assert_eq!(cfg.execution_mode_for(None), ExecutionMode::Auto);

        set_execution_mode_at(&path, ExecutionMode::Review).unwrap();
        let loaded = Config::load_at(&path).unwrap();
        assert_eq!(loaded.execution_mode, ExecutionMode::Review);
        assert_eq!(loaded.execution_mode_for(None), ExecutionMode::Review);

        let auto_project = Project { execution_mode: Some(ExecutionMode::Auto), ..Project::at("/work/api") };
        save_project_at(&path, &auto_project).unwrap();
        let loaded = Config::load_at(&path).unwrap();
        assert_eq!(loaded.execution_mode_for(loaded.projects.first()), ExecutionMode::Auto);

        set_execution_mode_at(&path, ExecutionMode::Auto).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.starts_with("execution_mode ="), "default auto should be omitted at top level: {text}");
        let loaded = Config::load_at(&path).unwrap();
        assert_eq!(loaded.execution_mode_for(None), ExecutionMode::Auto);
        std::fs::remove_dir_all(dir).unwrap();
    }

    const LEGACY_WORKFLOWS: &str = r#"
[[project]]
path = "/work/source"
[[project.workflows]]
id = "plan"
name = "Plan"
skill = "  # custom skill  "
layout = '{"blocks":[{"type":"branch","targetWorkflowId":"ship"}]}'
future_field = 7
[[project.workflows.stages]]
name = "Review"
agent = "inherit"
model = "custom"
instructions = "  review  "
confirm_before_next = true

[[workflow]]
id = "ship"
name = "Ship"
[[workflow.stages]]
name = "Release"
"#;

    #[test]
    fn workflows_migrate_losslessly_and_single_id_edits_preserve_neighbors() {
        let dir = std::env::temp_dir().join(format!("workflow-edit-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, LEGACY_WORKFLOWS).unwrap();
        let legacy: Config = toml::from_str(LEGACY_WORKFLOWS).unwrap();
        let expected = vec![legacy.workflows[0].clone(), legacy.projects[0].workflows[0].clone()];
        let (list, migrated) = migrate_workflows_at(&path).unwrap();
        assert!(migrated);
        assert_eq!(list, expected);
        let migrated_text = std::fs::read_to_string(&path).unwrap();
        assert!(!migrated_text.contains("[[project.workflows"));
        assert_eq!(migrate_workflows_at(&path).unwrap(), (expected.clone(), false));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), migrated_text);
        let mut edit = list[0].clone();
        edit.name = "New name".into();
        assert_eq!(upsert_workflow_at(&path, edit.clone()).unwrap(), [edit.clone(), expected[1].clone()]);
        let mut added = edit.clone();
        added.id = "new".into();
        assert_eq!(upsert_workflow_at(&path, added.clone()).unwrap().len(), 3);
        edit.name = "Latest".into();
        upsert_workflow_at(&path, edit.clone()).unwrap();
        assert_eq!(delete_workflow_at(&path, "new").unwrap(), [edit.clone(), expected[1].clone()]);
        assert_eq!(Config::load_at(&path).unwrap().workflows, [edit, expected[1].clone()]);
        assert!(std::fs::read_to_string(&path).unwrap().contains("future_field = 7"));
        added.id = "  ".into();
        assert!(upsert_workflow_at(&path, added).is_err());
        assert!(delete_workflow_at(&path, " ").is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unregistering_a_legacy_project_keeps_its_templates() {
        let dir = std::env::temp_dir().join(format!("workflow-remove-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        for wizard in [false, true] {
            std::fs::write(&path, LEGACY_WORKFLOWS).unwrap();
            let mut cfg = Config::load_at(&path).unwrap();
            let legacy = cfg.projects[0].workflows[0].clone();
            if wizard {
                cfg.save_at(&path).unwrap();
                assert_eq!(
                    Config::load_at(&path).unwrap().projects[0].workflows.as_slice(),
                    std::slice::from_ref(&legacy)
                );
                cfg.projects.clear();
                cfg.save_at(&path).unwrap();
            } else {
                remove_project_at(&path, "source").unwrap();
            }
            let after = Config::load_at(&path).unwrap();
            assert!(after.projects.is_empty());
            assert_eq!(after.workflows, [cfg.workflows[0].clone(), legacy]);
            assert!(std::fs::read_to_string(&path).unwrap().contains("future_field = 7"));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn conflicting_workflow_operations_leave_the_original_file_intact() {
        let dir = std::env::temp_dir().join(format!("workflow-conflict-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let conflict = LEGACY_WORKFLOWS.replace("id = \"ship\"", "id = \"plan\"");
        std::fs::write(&path, &conflict).unwrap();
        let edit = Config::load_at(&path).unwrap().workflows.remove(0);
        for error in [
            migrate_workflows_at(&path).unwrap_err(),
            upsert_workflow_at(&path, edit).unwrap_err(),
            delete_workflow_at(&path, "plan").unwrap_err(),
            remove_project_at(&path, "source").unwrap_err(),
        ] {
            let message = error.to_string();
            assert!(["plan", "[[workflow]]", "/work/source"].iter().all(|s| message.contains(s)), "{message}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), conflict);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn inline_table_arrays_migrate_and_save_matches_tilde_project_paths() {
        let dir = std::env::temp_dir().join(format!("workflow-inline-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let inline = r#"
workflow = [{ id = "top-inline", name = "Top", stages = [{ name = "Ship" }] }]

[[project]]
path = "~/work/source"
workflows = [{ id = "inline-wf", name = "Inline", future_field = 9, stages = [{ name = "Build", agent = "inherit" }] }]
"#;
        std::fs::write(&path, inline).unwrap();
        let mut cfg = Config::load_at(&path).unwrap();
        let expanded = expand(&cfg.projects[0].path, &home());
        cfg.projects[0].path = expanded;
        cfg.save_at(&path).unwrap();
        let saved = Config::load_at(&path).unwrap();
        assert_eq!(saved.projects[0].workflows.len(), 1);
        assert_eq!(saved.projects[0].workflows[0].id, "inline-wf");

        let (list, migrated) = migrate_workflows_at(&path).unwrap();
        assert!(migrated);
        assert_eq!(list.iter().map(|w| w.id.as_str()).collect::<Vec<_>>(), ["top-inline", "inline-wf"]);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("future_field = 9"));
        assert_eq!(Config::load_at(&path).unwrap().workflows, list);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
