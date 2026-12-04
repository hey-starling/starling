//! Where a message is, as its sender sees it, in three steps: delivered but not read yet (with what to expect: its
//! session is idle and was woken, or busy and takes it when its turn ends, or takes it at its next activity, or it waits
//! for its person, and why: `WHY`), read (its model saw it), replied. The receiving machine tells the sending one how its messages get
//! on, in its presence (`Progress`, only to the machine that sent them), and what to expect in its acknowledgement:
//! optional fields, which older engines ignore, rather than a frame of a kind of its own, which they would drop the
//! connection over.

use serde::{Deserialize, Serialize};

/// What a machine's presence carries a step of, for one message the machine it goes to sent it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    pub id: String,
    /// `stage` (below) on the receiving machine.
    pub stage: String,
    /// When it got there (ms, the receiving machine's clock).
    pub at: i64,
    /// The receiving machine's recorded session address, when assigned. Older engines omit it and ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_session: Option<String>,
    /// With `delivered` and `inbox`: what to expect (`EXPECT`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect: Option<String>,
    /// The session it went to has no tool to answer with (no shell, and no Reason Network tools of its own): it may
    /// not answer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_reply: bool,
    /// With `inbox`: why it waits there. With `refused`: whether it was ignored rather than rejected. Only safe
    /// codes (`WHY`), worded by the sending machine: never the receiving machine's own words about its sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// The machine it goes to (the one that sent the message): never sent itself (see `net::for_peer`).
    #[serde(skip)]
    pub to: Option<iroh::EndpointId>,
}

/// The presence feature saying a machine reports how messages sent to it get on.
pub const FEATURE: &str = "progress";

/// Safe reasons a receiving machine shares (`Progress::why`): why a message waits, or was ignored.
pub const WHY: &[&str] = &[
    "no_session",
    "no_other_session",
    "pick_off",
    "no_picker",
    "not_picked",
    "project_gone",
    "model_unsure",
    "model_none_fits",
    "model_failed",
    "model_timeout",
    "no_candidates",
    "picked_gone",
    "picked_stuck",
    "new_session_busy",
    "new_session_limit",
    "new_session_no_agent",
    "new_session_failed",
    "new_session_from_started",
    "new_session_resume_limit",
    "inbox_thread",
    "person_thread",
    "reply_inbox",
    "session_offline",
    "session_archived",
    "session_resume_failed",
    "session_resume_unsupported",
    "codex_archived",
    "session_folder_gone",
    "session_not_resumable",
    "new_session_off",
    "ignored_by_person",
    "lead_no_action",
    "feishu_notified",
];

/// A safe reason, in words, for the sender (`WHY`).
pub fn because(why: &str) -> Option<&'static str> {
    Some(match why {
        "no_session" => "no session of the project was online there",
        "no_other_session" => "no other session of the project was online there",
        "pick_off" => "the project there doesn't have a model pick a session",
        "no_picker" => "their machine has no Codex or Claude Code to pick a session with",
        "not_picked" => "no session is picked for such messages there",
        "project_gone" => "the project isn't registered there any more",
        "model_unsure" => "their model wasn't sure which session should take it",
        "model_none_fits" => "their model found no session that fits",
        "model_failed" => "their model couldn't pick a session (it failed)",
        "model_timeout" => "their model took too long to pick a session",
        "no_candidates" => "there was no session to pick from",
        "picked_gone" => "the session picked for it had gone",
        "picked_stuck" => "the session picked for it was stuck",
        "new_session_busy" => "too many sessions were already started there for messages",
        "new_session_limit" => "too many sessions were started there for your messages lately",
        "new_session_no_agent" => "no agent there could start a session for it",
        "new_session_failed" => "the session started for it there failed",
        "new_session_from_started" => {
            "it came from a session started for a message, which nobody watches, so none is started for it there"
        }
        "new_session_resume_limit" => "the session it was for there was resumed as often as it may be lately",
        "inbox_thread" => "what it follows waits in the person's inbox there, so it waits beside it",
        "person_thread" => "it answers what the person said from their inbox there",
        "reply_inbox" => "the original session is no longer available; the reply waits in their inbox",
        "session_offline" => "the session it was sent to there was offline for a day",
        "session_archived" => "the session it was sent to there was archived",
        "session_resume_failed" => "the session it was sent to there was offline and couldn't be resumed",
        "session_resume_unsupported" => "the session it was sent to there was offline, and their Codex can't resume it",
        "codex_archived" => "the session it was sent to there was archived, and no session was started in its place",
        "session_folder_gone" => "the folder of the session it was sent to there is gone",
        "session_not_resumable" => "the session it was sent to there was a one-off run, which can't be resumed",
        "new_session_off" => "the project there starts no session of itself",
        "ignored_by_person" => "the person cleared its reminder there; its record is kept",
        "lead_no_action" => "their Lead decided no further handling was needed",
        "feishu_notified" => "notified via Feishu; awaiting the person's handling",
        _ => return None,
    })
}

/// What to expect of a message delivered but not read yet: its session was idle and is woken now; it is busy, and takes
/// it when its turn ends; it takes it at its next activity (it isn't woken: an FYI, or a session only its hooks or its
/// own asking hand messages to, or that isn't running); it waits in its person's inbox for them.
pub const EXPECT: &[&str] = &["woken", "after_turn", "next_activity", "person"];

/// A message's stage, by its status on either machine: `sending`; `delivered` (taken, not read yet); `read` (its
/// model saw it); `replied`; or off that way: `inbox` (waiting for its person), `held` (for their approval), `failed`
/// (its turn failed: it is handed over again), `expired`, `refused`, `ignored`, `skipped`; or `notice`, Reason Network's word on
/// another message.
pub fn stage(status: &str) -> &'static str {
    match status {
        "sending" => "sending",
        "inbox" => "inbox",
        "held" => "held",
        "turn_failed" => "failed",
        "seen_by_model" => "read",
        "replied" => "replied",
        "expired" => "expired",
        "rejected" => "refused",
        "ignored" => "ignored",
        "skipped" => "skipped",
        // Reason Network's word on another message, kept for its person: no session's.
        "notice" => "notice",
        // received, routing, assigned, handed_to_session, held_by_host
        _ => "delivered",
    }
}

/// A message's stage as its receiving machine tells its sender (`Progress::stage`): `stage`, but `accepted` while it
/// is only taken there (received, being placed, assigned to a session that hasn't fetched it): `delivered` is only
/// for one a session was handed.
pub fn told(status: &str) -> &'static str {
    match status {
        "received" | "routing" | "assigned" => "accepted",
        // Keep the wire stage understood by older peers; `why` distinguishes clearing a reminder from rejection.
        "ignored" => "refused",
        _ => stage(status),
    }
}

/// The stages a receiving machine tells of (`told`).
const TOLD: &[&str] = &["accepted", "delivered", "read", "replied", "inbox", "held", "failed", "expired", "refused"];

/// The status a sender's record of a message takes for a stage its receiving machine told of, if any (`accepted`:
/// none, its first acknowledgement said so already).
pub fn status_for(stage: &str) -> Option<&'static str> {
    Some(match stage {
        "delivered" => "handed_to_session",
        "read" => "seen_by_model",
        "replied" => "replied",
        "inbox" => "inbox",
        "held" => "held",
        "failed" => "turn_failed",
        "expired" => "expired",
        // Held there, then its person rejected it.
        "refused" => "rejected",
        _ => return None,
    })
}

/// How far on a status is, for a sender's record: one taken from its receiving machine only moves it on (a late or
/// repeated presence never takes it back). The same rank changes only to another status of it (a turn failed, then
/// handed over again).
pub fn rank(status: &str) -> u8 {
    match status {
        "sending" => 0,
        "received" | "routing" => 1,
        "inbox" | "held" => 2,
        "assigned" | "handed_to_session" | "held_by_host" | "turn_failed" => 3,
        "expired" => 4,
        "seen_by_model" => 5,
        // Clearing a reminder proves it was accepted; a later refusal ACK cannot undo that. A real reply wins.
        "ignored" => 8,
        "replied" => 9,
        // A system notice never becomes a delivered request or a reply.
        "notice" => 10,
        // rejected, skipped: final
        _ => 7,
    }
}

/// The three steps in words, for agents: `delivered, unread` with what to expect, `read`, `replied`; else what became
/// of it. `person` is whose machine took it; `no_reply`, its session has no tool to answer with.
pub fn line(stage: &str, expect: Option<&str>, no_reply: bool, person: &str) -> String {
    let steps = steps(stage, expect, person);
    if no_reply && matches!(stage, "delivered" | "failed" | "inbox" | "read") {
        return format!(
            "{steps}; {person}'s session has no tool to answer with (no shell, no {} tools), so it may not \
             answer",
            crate::BRAND
        );
    }
    steps
}

fn steps(stage: &str, expect: Option<&str>, person: &str) -> String {
    match stage {
        "sending" => "sending".into(),
        "delivered" | "failed" => {
            let then = match expect {
                Some("woken") => format!(": {person}'s session was idle, and is woken now"),
                Some("after_turn") => format!(": {person}'s session is busy, and takes it when its turn ends"),
                Some("next_activity") => format!(": {person}'s session gets it at its next activity"),
                Some("person") => format!(": it waits in {person}'s inbox, for them to handle"),
                _ => String::new(),
            };
            let failed = if stage == "failed" { " (its turn failed; it is handed over again)" } else { "" };
            format!("delivered, unread{then}{failed}")
        }
        "inbox" => format!("delivered, unread: it waits in {person}'s inbox, for them to handle"),
        "held" => format!("delivered, unread: it waits for {person}'s approval"),
        "read" => "read".into(),
        "replied" => "replied".into(),
        "expired" => "expired, unread".into(),
        "refused" => "refused".into(),
        "ignored" => "ignored; the message record is kept".into(),
        "skipped" => "skipped".into(),
        other => other.into(),
    }
}

/// A teammate's word on a step, cut down to what is safe to keep: ids, stages and expectations as short plain words.
pub fn tidy(mut p: Vec<Progress>) -> Vec<Progress> {
    let word = |s: &str, max: usize| -> String {
        s.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')).take(max).collect()
    };
    p.truncate(200);
    for e in &mut p {
        e.id = word(&e.id, 40);
        e.stage = word(&e.stage, 16);
        e.expect = e.expect.as_deref().map(|x| word(x, 16)).filter(|x| EXPECT.contains(&x.as_str()));
        e.why = e.why.as_deref().map(|x| word(x, 32)).filter(|x| WHY.contains(&x.as_str()));
        e.to = None;
    }
    p.retain(|e| {
        !e.id.is_empty()
            && TOLD.contains(&e.stage.as_str())
            && e.delivered_session.as_deref().is_none_or(session_address)
    });
    p
}

/// A complete, plain session address. Reject malformed evidence rather than turning it into another address.
pub fn session_address(address: &str) -> bool {
    let Some((person, session)) = address.split_once('/') else { return false };
    [person, session].iter().all(|s| {
        !s.is_empty() && s.len() <= 128 && s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_evidence_is_optional_and_never_repaired_into_another_address() {
        for session in [
            None,
            Some("bob/web-claude"),
            Some("bob/web\nclaude"),
            Some("bob@mini/web"),
            Some("bob/web/extra"),
            Some("bob/"),
            Some("web"),
        ] {
            let mut value = serde_json::json!({"id": "01M", "stage": "accepted", "at": 1});
            if let Some(s) = session {
                value["delivered_session"] = s.into();
            }
            let step: Progress = serde_json::from_value(value).unwrap();
            let tidied = tidy(vec![step]);
            if session.is_some_and(|s| s != "bob/web-claude") {
                assert!(tidied.is_empty(), "malformed route is ignored, not treated as a cleared assignment");
            } else {
                assert_eq!(tidied[0].delivered_session.as_deref(), session);
            }
        }
    }

    #[test]
    fn a_message_goes_delivered_then_read_then_replied_and_never_back() {
        for (status, want) in [
            ("received", "delivered"),
            ("handed_to_session", "delivered"),
            ("held_by_host", "delivered"),
            ("turn_failed", "failed"),
            ("seen_by_model", "read"),
            ("replied", "replied"),
            ("inbox", "inbox"),
            ("expired", "expired"),
            ("rejected", "refused"),
            ("notice", "notice"),
        ] {
            assert_eq!(stage(status), want, "{status}");
        }
        // What a stage moves a sender's record to, and only on.
        assert!(rank("handed_to_session") > rank("received") && rank("seen_by_model") > rank("handed_to_session"));
        assert!(rank("replied") > rank("seen_by_model") && rank("seen_by_model") > rank("expired"));
        assert_eq!(rank("turn_failed"), rank("handed_to_session"));
        assert_eq!(status_for("read"), Some("seen_by_model"));
        assert_eq!(status_for("sending"), None);
        // Only taken there, or being placed: told as accepted, which moves no record (no session has it yet).
        for status in ["received", "routing", "assigned"] {
            assert_eq!((stage(status), told(status)), ("delivered", "accepted"), "{status}");
        }
        assert_eq!(told("handed_to_session"), "delivered");
        assert_eq!(status_for("accepted"), None);
    }

    #[test]
    fn the_steps_in_words_say_what_to_expect() {
        assert_eq!(
            line("delivered", Some("after_turn"), false, "bob"),
            "delivered, unread: bob's session is busy, and takes it when its turn ends"
        );
        assert_eq!(
            line("delivered", Some("woken"), false, "bob"),
            "delivered, unread: bob's session was idle, and is woken now"
        );
        assert_eq!(line("inbox", None, false, "bob"), "delivered, unread: it waits in bob's inbox, for them to handle");
        assert_eq!(line("delivered", None, false, "bob"), "delivered, unread");
        let (read, replied) = (line("read", None, false, "bob"), line("replied", None, true, "bob"));
        assert_eq!((read.as_str(), replied.as_str()), ("read", "replied"));
        // A session with no tool to answer with: said so, while an answer is still to come.
        assert_eq!(
            line("delivered", Some("woken"), true, "bob"),
            "delivered, unread: bob's session was idle, and is woken now; bob's session has no tool to answer with (no \
             shell, no Starling tools), so it may not answer"
        );
    }

    #[test]
    fn a_teammates_word_on_steps_is_cut_down_to_plain_known_words() {
        let got = tidy(vec![
            Progress {
                id: "01ABC\u{1b}[2J".into(),
                stage: "read".into(),
                at: 1,
                expect: None,
                no_reply: false,
                delivered_session: None,
                why: None,
                to: None,
            },
            Progress {
                id: "x".into(),
                stage: "taken over".into(),
                at: 1,
                expect: None,
                no_reply: false,
                delivered_session: None,
                why: None,
                to: None,
            },
            Progress {
                id: "y".into(),
                stage: "delivered".into(),
                at: 1,
                expect: Some("whenever".into()),
                no_reply: false,
                delivered_session: None,
                why: None,
                to: None,
            },
            Progress {
                id: "z".into(),
                stage: "inbox".into(),
                at: 1,
                expect: Some("person".into()),
                no_reply: false,
                delivered_session: None,
                why: Some("model_failed".into()),
                to: None,
            },
            Progress {
                id: "w".into(),
                stage: "inbox".into(),
                at: 1,
                expect: None,
                no_reply: false,
                delivered_session: None,
                why: Some("their own words".into()),
                to: None,
            },
        ]);
        assert_eq!(got.len(), 4);
        assert_eq!((got[0].id.as_str(), got[0].stage.as_str()), ("01ABC2J", "read"));
        assert_eq!(got[1].expect, None);
        // Why it waits in the inbox: a code known here, which this machine words itself, or nothing.
        assert_eq!((got[2].why.as_deref(), got[3].why.as_deref()), (Some("model_failed"), None));
        assert!(WHY.iter().all(|w| because(w).is_some()
            && (crate::store::WHY_CODES.contains(w) || crate::store::LEAD_WHY_CODES.contains(w))));
    }
}
