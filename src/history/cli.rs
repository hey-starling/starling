//! `reason-network history overview|sessions|search|read`: the project history from the command line, for a person
//! and for an agent's shell. In an agent's shell it reads only the project the session works in, as the MCP tools
//! do; a person at a terminal may name any registered project (`--project`).
//!
//! Telling an agent's shell from a terminal goes by the environment (`agent_shell`), which a command can clear: that
//! refusal is a courtesy, not a boundary. The boundary is that agents are let to run only the MCP tools without asking
//! (`setup`), never this command: a prefix rule for it would let `--project` through too.

use super::{History, Roots, Scope, Via};
use crate::{config::Config, hosts::agent};
use anyhow::{Result, bail};

#[derive(clap::Args, Debug, Clone, Default)]
pub struct Common {
    /// A registered project, by name or folder (from a terminal; an agent's shell reads its own project's)
    #[arg(long)]
    pub project: Option<String>,
    /// Print the result as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(clap::Subcommand, Debug, Clone)]
pub enum Cmd {
    /// What the project's latest Codex and Claude Code sessions (every worktree's) did last
    Overview {
        /// How many sessions (default 8)
        #[arg(long)]
        limit: Option<usize>,
        #[command(flatten)]
        common: Common,
    },
    /// The project's sessions, the latest first
    Sessions {
        /// How many (default 30)
        #[arg(long)]
        limit: Option<usize>,
        /// Subagents' sessions too
        #[arg(long)]
        all: bool,
        #[command(flatten)]
        common: Common,
    },
    /// Find what was said or done: the entries with the most of these words
    Search {
        #[arg(required = true)]
        query: Vec<String>,
        /// How many hits (default 10)
        #[arg(long)]
        limit: Option<usize>,
        #[command(flatten)]
        common: Common,
    },
    /// Read a session (a ref from the others, `codex:<id>` or `claude:<id>`) from an entry on
    Read {
        reference: String,
        /// The entry to start at (from the end when negative; default 0)
        #[arg(long, allow_hyphen_values = true)]
        at: Option<i64>,
        /// How much text at most (default 8000)
        #[arg(long)]
        max_chars: Option<usize>,
        #[command(flatten)]
        common: Common,
    },
}

impl Cmd {
    pub fn json(&self) -> bool {
        self.common().json
    }

    fn common(&self) -> &Common {
        match self {
            Cmd::Overview { common, .. }
            | Cmd::Sessions { common, .. }
            | Cmd::Search { common, .. }
            | Cmd::Read { common, .. } => common,
        }
    }
}

/// The folder the agent session whose shell this is was started in: its shell may have gone anywhere since.
fn agent_folder() -> String {
    agent::detect_env()
        .and_then(|a| Some((a, agent::env_session_id(a)?)))
        .and_then(|(a, id)| super::session_folder(a, &id))
        .unwrap_or_else(agent::cwd)
}

/// The project this command reads: from an agent's shell (`agent`, the folder its session was started in), that
/// session's own, and `--project` may name only it; from a terminal, the one `--project` names, else the one here.
pub(super) fn scope(cfg: &Config, project: Option<&str>, agent: Option<&str>, roots: &Roots) -> Result<Scope> {
    let Some(folder) = agent else {
        return match project {
            Some(p) => Scope::named(cfg, p, roots),
            None => Scope::at(cfg, &agent::cwd(), roots),
        };
    };
    let scope = Scope::for_session(cfg, folder, None, roots)?;
    if let Some(p) = project
        && Scope::named(cfg, p, roots).ok().map(|s| s.project.path) != Some(scope.project.path.clone())
    {
        bail!(
            "an agent session reads only the history of its own project, {}; --project can't name another",
            scope.project.name()
        );
    }
    Ok(scope)
}

pub fn run(cmd: Cmd) -> Result<()> {
    let (cfg, roots) = (Config::read(), Roots::here());
    let common = cmd.common().clone();
    let agent = crate::agent_shell().then(agent_folder);
    let scope = scope(&cfg, common.project.as_deref(), agent.as_deref(), &roots)?;
    let history = History::open(&cfg, scope, Via::Cli, &roots);
    let (json, text) = match cmd {
        Cmd::Overview { limit, .. } => {
            let o = history.overview(limit, None);
            (serde_json::to_value(&o)?, o.text())
        }
        Cmd::Sessions { limit, all, .. } => {
            let s = history.sessions(limit, all);
            (serde_json::to_value(&s)?, s.text())
        }
        Cmd::Search { query, limit, .. } => {
            let r = history.search(&query.join(" "), limit)?;
            (serde_json::to_value(&r)?, r.text())
        }
        Cmd::Read { reference, at, max_chars, .. } => {
            let r = history.read(&reference, at, max_chars)?;
            (serde_json::to_value(&r)?, r.text())
        }
    };
    if common.json {
        println!("{json}");
    } else {
        println!("{text}");
    }
    Ok(())
}
