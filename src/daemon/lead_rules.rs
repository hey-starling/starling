//! Local Lead directory (`lead/AGENTS.md`): registered projects view and collaborator notes used by `daemon::lead`
//! when choosing which project a message to this machine belongs to.
//! Execution permissions are no longer stored here; they live in `config.toml` (`execution_mode`).

use super::{Daemon, ask, desk};
use crate::config::{self, Config};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::Path,
};

const COLLABORATORS: &str = "## 合作同事";
const PROJECTS: &str = "## 注册项目";
const LIMIT: u64 = 256 * 1024;
const COLLAB_COLUMNS: &[&str] = &["team_id", "person", "project_path", "合作内容"];

#[derive(Default)]
pub(super) struct Rules {
    collaborators: BTreeMap<(String, String, String), String>,
    text: String,
}

impl Rules {
    fn read(path: &Path) -> Result<Self> {
        let file = match fs::File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.into()),
        };
        let mut content = String::new();
        file.take(LIMIT + 1).read_to_string(&mut content)?;
        Self::parse(content).with_context(|| format!("invalid Lead rules in {}", path.display()))
    }

    fn parse(text: String) -> Result<Self> {
        ensure!(text.len() as u64 <= LIMIT, "Lead policy exceeds {LIMIT} bytes");
        let project = text.lines().filter(|l| l.trim() == PROJECTS).count();
        ensure!(project == 1, "expected one {PROJECTS} section");
        let mut rules = Self::default();
        if text.lines().any(|l| l.trim() == COLLABORATORS) {
            for row in rows(&text, COLLABORATORS, COLLAB_COLUMNS)? {
                let [team, person, path, notes] = row.as_slice() else { unreachable!() };
                validate_key(team, person, path)?;
                ensure!(*person != "*", "collaborators must name one account");
                let key = ((*team).into(), (*person).into(), (*path).into());
                ensure!(rules.collaborators.insert(key, (*notes).into()).is_none(), "duplicate collaboration");
            }
        }
        rules.text = text;
        Ok(rules)
    }

    pub(super) fn collaboration(&self, team: &str, person: &str, path: &str) -> Option<&str> {
        self.collaborators.get(&(team.into(), person.into(), path.into())).map(String::as_str)
    }
}

fn validate_key(team: &str, person: &str, path: &str) -> Result<()> {
    let plain =
        |s: &str| !s.is_empty() && s == ask::plain(s) && !s.chars().any(char::is_control) && !s.contains(['|', '`']);
    ensure!(
        plain(team)
            && plain(person)
            && plain(path)
            && !team.contains('\\')
            && !person.contains('\\')
            && Path::new(path).is_absolute(),
        "expected a team, account and an absolute project path"
    );
    Ok(())
}

fn cells(s: &str, n: usize) -> Result<Vec<&str>> {
    let s = s.trim();
    let data = s.strip_prefix('|').and_then(|s| s.strip_suffix('|')).context("expected a Markdown table row")?;
    let fields: Vec<_> = data.split('|').map(str::trim).collect();
    ensure!(fields.len() == n && fields.iter().all(|s| !s.is_empty()), "expected {n} non-empty columns");
    Ok(fields)
}

fn rows<'a>(text: &'a str, name: &str, headers: &[&str]) -> Result<Vec<Vec<&'a str>>> {
    let mut parts = text.lines().filter(|l| l.trim() == name);
    ensure!(parts.next().is_some() && parts.next().is_none(), "expected one {name} section");
    let mut table = text
        .lines()
        .skip_while(|l| l.trim() != name)
        .skip(1)
        .take_while(|l| !l.starts_with("## "))
        .filter(|l| l.trim_start().starts_with('|'));
    let parse = |s| cells(s, headers.len()).with_context(|| format!("invalid table under {name}"));
    ensure!(parse(table.next().unwrap_or_default())? == headers, "unexpected columns under {name}");
    ensure!(
        parse(table.next().unwrap_or_default())?.iter().all(|c| c.len() >= 3 && c.bytes().all(|b| b == b'-')),
        "missing Markdown table separator under {name}"
    );
    table.map(parse).collect()
}

fn line(values: &[&str]) -> String {
    format!("| {} |", values.join(" | "))
}

fn table(columns: &[&str]) -> String {
    format!("{}\n{}\n", line(columns), line(&vec!["---"; columns.len()]))
}

fn project_view(cfg: &Config) -> String {
    let mut out = format!("{PROJECTS}\n\n{}", table(&["项目", "project_path", "简介"]));
    let odd = cfg.odd_projects();
    for p in cfg.projects.iter().filter(|p| !odd.contains(p)) {
        let cell = |s: &str| crate::util::one_line(s, 512).replace('|', "｜");
        out.push_str(&line(&[
            &cell(&p.name()),
            &cell(&desk::real_path(&p.path)),
            &cell(p.description.as_deref().unwrap_or("—")),
        ]));
        out.push('\n');
    }
    out.push('\n');
    out
}

#[cfg(test)]
fn template(cfg: &Config) -> String {
    format!("# Lead AGENTS.md\n\n{}{COLLABORATORS}\n\n{}", project_view(cfg), table(COLLAB_COLUMNS))
}

fn replace(path: &Path, old: &Rules, new: &str) -> Result<()> {
    Rules::parse(new.to_owned())?;
    ensure!(Rules::read(path)?.text == old.text, "Lead rules changed while saving; try again");
    fs::create_dir_all(path.parent().context("Lead rules need a parent folder")?)?;
    config::write_private(path, new)
}

impl Daemon {
    pub(super) fn lead_rules(&self) -> Result<Rules> {
        self.lead_rules_path.as_deref().map(Rules::read).unwrap_or_else(|| Ok(Rules::default()))
    }

    /// Keeps the generated `## 注册项目` table and `## 合作同事` paths in sync with registered projects.
    pub(super) fn sync_lead_projects(&self, cfg: &Config) -> Result<()> {
        let Some(path) = &self.lead_rules_path else { return Ok(()) };
        let rules = Rules::read(path)?;
        if rules.text.is_empty() {
            return Ok(());
        }
        let registered: BTreeSet<_> = cfg.projects.iter().map(|p| desk::real_path(&p.path)).collect();
        let mut view = false;
        let mut section = "";
        let mut text = String::new();
        for row in rules.text.lines() {
            if row.starts_with("## ") {
                section = row.trim();
                if section == PROJECTS {
                    text.push_str(&project_view(cfg));
                    view = true;
                }
            }
            if section == PROJECTS {
                continue;
            }
            if section == COLLABORATORS
                && let Ok(row) = cells(row, COLLAB_COLUMNS.len())
                && Path::new(row[2]).is_absolute()
                && !registered.contains(row[2])
            {
                continue;
            }
            text.push_str(row);
            text.push('\n');
        }
        ensure!(view, "missing generated project view");
        if text != rules.text {
            replace(path, &rules, &text)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(windows))]
    const PROJECT: &str = "/work/warehouse";
    #[cfg(windows)]
    const PROJECT: &str = r"C:\work\warehouse";

    #[test]
    fn the_local_project_table_keeps_markdown_summaries_bounded() {
        let description = format!("# Scope\n\n{}\n\n## Ownership\nA | B are maintained here.", "a".repeat(600));
        let cfg = Config {
            projects: vec![crate::config::Project {
                description: Some(description),
                ..crate::config::Project::at(PROJECT)
            }],
            ..Default::default()
        };
        let text = template(&cfg);
        assert!(!text.contains("Ownership"));
        assert!(text.len() < 1024);
        assert_eq!(text.lines().filter(|line| line.contains(PROJECT)).count(), 1);
        assert!(Rules::parse(text).is_ok());
    }

    #[test]
    fn legacy_permissions_section_on_disk_is_ignored_without_error() {
        let cfg = Config { projects: vec![crate::config::Project::at(PROJECT)], ..Default::default() };
        let legacy = format!(
            "{}\n## 权限管理\n\n| team_id | project_path | person | action | handling | reply_scope |\n| --- | --- | --- | --- | --- | --- |\n| test-team | {PROJECT} | bob | read_zentor_retention | auto | original_sender_session |\n",
            template(&cfg)
        );
        assert!(Rules::parse(legacy).is_ok());
    }

    #[test]
    fn project_rename_keeps_collaborators_and_removal_clears_them() {
        let cfg = Config { projects: vec![crate::config::Project::at(PROJECT)], ..Default::default() };
        let (mut daemon, folder) = super::super::test_daemon_on_disk(cfg.clone());
        let path = folder.join("lead/AGENTS.md");
        daemon.lead_rules_path = Some(path.clone());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let content = format!("{}| test-team | bob | {PROJECT} | 数据报表 |\n", template(&cfg));
        fs::write(&path, content).unwrap();
        let mut renamed = cfg;
        renamed.projects[0].name = Some("analytics".into());
        daemon.set_config(renamed.clone());
        let policy = daemon.lead_rules().unwrap();
        assert!(policy.text.contains(&format!("| analytics | {PROJECT} |")));
        assert_eq!(policy.collaboration("test-team", "bob", PROJECT), Some("数据报表"));
        daemon.set_config(Config::default());
        daemon.set_config(renamed);
        let policy = daemon.lead_rules().unwrap();
        assert_eq!(policy.collaboration("test-team", "bob", PROJECT), None);
        let _ = fs::remove_dir_all(folder);
    }
}
