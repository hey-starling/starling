//! Only Reason Network's messaging operations, and its project-history tools (which read only the session's own
//! project): command prefixes don't grant the rest of the shell access. Not the `history` command: its prefix would let
//! `--project` through, which reads any project.

use super::{same_path, write_file};
use crate::AGENT_NAME;
use anyhow::{Context, Result, bail};
use std::path::Path;
use toml_edit::{DocumentMut, Item, Table};

// TODO(brand): internal rule block delimiters stay `# >>> Reason Network send approval` so existing
// `~/.codex/rules/reason-network.rules` files can be updated or removed cleanly.
const BEGIN: &str = "# >>> Reason Network send approval\n";
const END: &str = "# <<< Reason Network send approval\n";
pub(crate) const TOOLS: [&str; 12] = [
    "send_message",
    "list_team",
    "find_recipient",
    "check_inbox",
    "board",
    "history_overview",
    "history_sessions",
    "history_search",
    "history_read",
    "update_peerly",
    "message_status",
    "ask_user",
];
const RULES: &str = "rules/reason-network.rules";

fn block(exe: &Path) -> String {
    let pattern = serde_json::json!([exe.to_string_lossy(), "send"]);
    format!("{BEGIN}prefix_rule(pattern = {pattern}, decision = \"allow\")\n{END}")
}

fn patch(text: &str, exe: &Path, remove: bool) -> Result<Option<String>> {
    let mut starts = Vec::new();
    let mut ends = Vec::new();
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        match line.trim_end_matches(['\r', '\n']) {
            s if s == BEGIN.trim_end() => starts.push(at),
            s if s == END.trim_end() => ends.push(at + line.len()),
            _ => {}
        }
        at += line.len();
    }
    match (starts.as_slice(), ends.as_slice()) {
        ([a], [b]) if b > a => {
            let replacement = if remove {
                String::new()
            } else {
                block(exe).replace('\n', if text.contains("\r\n") { "\r\n" } else { "\n" })
            };
            let updated = format!("{}{replacement}{}", &text[..*a], &text[*b..]);
            Ok((updated != text).then_some(updated))
        }
        ([], []) if remove => Ok(None),
        ([], []) if text.is_empty() => Ok(Some(block(exe))),
        _ => bail!("{RULES} isn't an intact {} rules file; left as is", crate::BRAND),
    }
}

pub(super) fn rules(dir: &Path, exe: &Path, remove: bool, dry: bool) -> Result<bool> {
    let path = dir.join(RULES);
    let text = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let Some(updated) = patch(&text, exe, remove)? else { return Ok(false) };
    if remove && updated.is_empty() {
        if !dry {
            std::fs::remove_file(&path)?;
        }
        Ok(true)
    } else {
        write_file(&path, &updated, dry)
    }
}

pub(super) fn mcp(server: &mut Table) -> Result<()> {
    // Asking the user is already a permission gate. Preserve per-tool settings beside the approval mode.
    server["default_tools_approval_mode"] = toml_edit::value("prompt");
    let tools = server.entry("tools").or_insert(Item::Table(Table::new()));
    let tools = tools.as_table_like_mut().context("Codex MCP tools must be a table; left as is")?;
    for tool in TOOLS {
        let entry = tools.entry(tool).or_insert(Item::Table(Table::new()));
        let table = entry.as_table_like_mut().with_context(|| format!("Codex MCP {tool} must be a table"))?;
        table.insert("approval_mode", toml_edit::value("approve"));
    }
    Ok(())
}

/// Upgrade the wiring of an existing installation only; don't enroll a Codex the person didn't set up.
pub(super) fn repair(exe: &Path) -> Result<()> {
    let dir = crate::hosts::codex::home();
    let path = dir.join("config.toml");
    let text = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let mut doc: DocumentMut = text.parse().with_context(|| format!("parsing {}", path.display()))?;
    let Some(server) = doc.get_mut("mcp_servers").and_then(|v| v.get_mut(AGENT_NAME)).and_then(Item::as_table_mut)
    else {
        return Ok(());
    };
    if !server.get("command").and_then(Item::as_str).is_some_and(|s| same_path(s, exe)) {
        return Ok(());
    }
    mcp(server)?;
    // If an unrecognized rules file collides, don't silently apply half the configuration upgrade.
    rules(&dir, exe, false, true)?;
    write_file(&path, &doc.to_string(), false)?;
    rules(&dir, exe, false, false)?;
    Ok(())
}

pub(super) fn status(exe: &Path) -> String {
    let dir = crate::hosts::codex::home();
    let rule_ok = std::fs::read_to_string(dir.join(RULES)).is_ok_and(|s| s.replace("\r\n", "\n").contains(&block(exe)));
    let mcp_ok = std::fs::read_to_string(dir.join("config.toml"))
        .ok()
        .and_then(|s| s.parse::<DocumentMut>().ok())
        .is_some_and(|d| {
            let Some(server) = d.get("mcp_servers").and_then(|t| t.get(AGENT_NAME)) else { return false };
            server.get("command").and_then(Item::as_str).is_some_and(|s| same_path(s, exe))
                && TOOLS.iter().all(|tool| {
                    server
                        .get("tools")
                        .and_then(|t| t.get(tool))
                        .and_then(|t| t.get("approval_mode"))
                        .and_then(Item::as_str)
                        == Some("approve")
                })
        });
    format!(
        "{} Codex messaging approvals: CLI send {}; MCP {} {}{}",
        if rule_ok && mcp_ok { "✓" } else { "-" },
        if rule_ok { "configured for new threads" } else { "not configured" },
        TOOLS.join("/"),
        if mcp_ok { "configured" } else { "not configured" },
        if rule_ok && mcp_ok {
            "; an already-open thread may need one command-prefix approval"
        } else {
            "; run reason-network setup"
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What each of our prefix rules lets through: the subcommand after the binary.
    fn subcommands(text: &str) -> Vec<String> {
        text.lines()
            .filter_map(|l| l.strip_prefix("prefix_rule(pattern = ")?.split_once(", decision")?.0.parse().ok())
            .filter_map(|p: serde_json::Value| p.get(1)?.as_str().map(str::to_string))
            .collect()
    }

    #[test]
    fn only_the_installed_binarys_send_prefix_is_allowed_and_removal_keeps_user_rules() {
        let exe = Path::new("/opt/Reason Network/it's/reason-network");
        let text = patch("", exe, false).unwrap().unwrap();
        assert!(text.contains(&format!("pattern = {}", serde_json::json!([exe.to_str().unwrap(), "send"]))));
        // Only `send`, by each rule's shape: the history command's prefix would let --project through.
        assert_eq!(subcommands(&text), ["send"]);
        let named = patch("", Path::new("/srv/history/reason-network"), false).unwrap().unwrap();
        assert_eq!(subcommands(&named), ["send"], "a path that says history isn't the history command");
        assert!(!text.contains("who") && !text.contains("sandbox") && !text.contains("allow_unix"));
        assert!(patch(&text, exe, false).unwrap().is_none());
        let custom = "prefix_rule(pattern = [\"git\", \"status\"], decision = \"prompt\")\n";
        let edited = format!("{custom}{text}{custom}");
        assert_eq!(patch(&edited, exe, true).unwrap().unwrap(), format!("{custom}{custom}"));
        assert!(patch(custom, exe, false).is_err(), "don't overwrite an unowned policy file");
        assert!(patch(BEGIN, exe, true).is_err(), "don't truncate malformed markers");
        let moved = patch(&text, Path::new("/other/reason-network"), false).unwrap().unwrap();
        assert!(!moved.contains("/opt/Reason Network"));
        assert!(patch(&moved, exe, true).unwrap().unwrap().is_empty());
        let crlf = edited.replace('\n', "\r\n");
        assert!(patch(&crlf, exe, false).unwrap().is_none());
        assert_eq!(patch(&crlf, exe, true).unwrap().unwrap(), format!("{custom}{custom}").replace('\n', "\r\n"));
    }

    #[test]
    fn mcp_approvals_are_limited_to_messaging_and_preserve_other_tool_settings() {
        let mut d: DocumentMut = "[server]\ncustom=true\n[server.tools.ask_user]\napproval_mode='prompt'\noutput_token_limit=456\n[server.tools.unrelated]\napproval_mode='prompt'\n[server.tools.send_message]\napproval_mode='prompt'\noutput_token_limit=123\n".parse().unwrap();
        mcp(d["server"].as_table_mut().unwrap()).unwrap();
        assert_eq!(d["server"]["default_tools_approval_mode"].as_str(), Some("prompt"));
        for tool in TOOLS {
            assert_eq!(d["server"]["tools"][tool]["approval_mode"].as_str(), Some("approve"));
        }
        assert_eq!(d["server"]["tools"]["ask_user"]["output_token_limit"].as_integer(), Some(456));
        assert_eq!(d["server"]["tools"]["unrelated"]["approval_mode"].as_str(), Some("prompt"));
        assert_eq!(d["server"]["tools"]["send_message"]["output_token_limit"].as_integer(), Some(123));
        let text = d.to_string();
        mcp(d["server"].as_table_mut().unwrap()).unwrap();
        assert_eq!(d.to_string(), text);
    }
}
