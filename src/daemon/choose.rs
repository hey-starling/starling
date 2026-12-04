//! Picking one of a project's sessions for a message that several of them could take. Until a model does it (`chooses`
//! says no), such a message waits in the inbox. When one does, `route` hands the candidates here: the message is kept
//! as `routing` meanwhile, and the sender is told it was accepted; whatever `choose` says, the message ends up with that
//! session or in the inbox (`route::dispatch`).

use super::Daemon;
use crate::{
    proto::{Message, MessageRecord},
    store::Why,
};
use std::{path::PathBuf, sync::Arc};

/// A session that could take the message, as `choose` sees it.
#[derive(Debug, Clone)]
pub(super) struct Candidate {
    pub key: String,
    /// `person/session`.
    pub address: String,
    pub agent: String,
    /// Where it works, and its branch there.
    pub cwd: String,
    pub branch: Option<String>,
    /// What it is doing, as its agent records it (title, task in progress), if known.
    pub doing: Option<String>,
    /// Mid-turn now (a busy session still gets it, between its steps).
    pub busy: bool,
    /// When it last showed activity (ms), if known.
    pub active_at: Option<i64>,
    /// It has a connection of its own (its `reason-network mcp`), and so Reason Network's tools.
    pub conn: bool,
    /// Its agent's process, its own id for the session, and its transcript, where known: what tells more of it (see
    /// `pick`).
    pub pid: Option<u32>,
    pub session: Option<String>,
    pub transcript: Option<PathBuf>,
}

/// What `choose` decides on.
#[derive(Debug, Clone)]
pub(super) struct Choosing {
    pub message: Message,
    /// The project it was sent to.
    pub project: String,
    /// The exchange it belongs to, oldest first, itself included.
    pub thread: Vec<MessageRecord>,
    pub candidates: Vec<Candidate>,
}

/// What `choose` decided.
#[derive(Debug, Clone)]
pub(super) enum Choice {
    /// This candidate (its key), and why.
    Session { key: String, reason: Why },
    /// None of them clearly: it waits in the inbox, with why.
    Unsure { reason: Why },
}

impl Daemon {
    /// Whether a session is picked for the project called `project`'s messages that several of its sessions could take:
    /// a model does it, where the project lets one and a CLI here can run it (see `pick`). Otherwise they wait in the
    /// inbox.
    pub(super) fn chooses(&self, project: &str) -> bool {
        #[cfg(test)]
        if self.picker.lock().unwrap().choice.is_some() {
            return true;
        }
        self.picks(project)
    }

    /// Why a message to the project called `project`, which `n` of its sessions online could take, waits in the inbox
    /// when none is picked for it (`chooses` says no).
    pub(super) fn unchosen(&self, project: &str, n: usize) -> Why {
        let why =
            self.why_not_pick(project).unwrap_or_else(|| Why::new("not_picked", "none is picked for such messages"));
        Why { text: format!("{n} sessions of {project} are online; {}", why.text), ..why }
            .with("project", project)
            .with("n", n)
    }

    /// Picks one of `c.candidates` for `c.message`, or can't. It may take seconds: nothing waits on it but the message.
    pub(super) async fn choose(self: &Arc<Self>, c: &Choosing) -> Choice {
        #[cfg(test)]
        if let Some(choice) = self.picked(c).await {
            return choice;
        }
        self.pick_for(c).await
    }
}

/// What tests have pick sessions in place of a model.
#[cfg(test)]
#[derive(Default)]
pub(super) struct Picker {
    /// What it picks; with nothing, nothing is picked (the messages wait in the inbox).
    pub choice: Option<Choice>,
    /// It picks once this has a permit for it.
    pub gate: Option<Arc<tokio::sync::Semaphore>>,
    /// What it was asked.
    pub asked: Vec<Choosing>,
}

#[cfg(test)]
impl Daemon {
    async fn picked(&self, c: &Choosing) -> Option<Choice> {
        let gate = {
            let mut p = self.picker.lock().unwrap();
            p.choice.as_ref()?;
            p.asked.push(c.clone());
            p.gate.clone()
        };
        if let Some(gate) = gate {
            gate.acquire().await.ok()?.forget();
        }
        self.picker.lock().unwrap().choice.clone()
    }
}
