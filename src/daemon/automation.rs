//! Local board rules. Claim and advance a deadline before handing its Prompt to the normal board entry point.
use super::{Daemon, log};
use crate::{
    i18n::Lang,
    proto::{Automation, AutomationInput, AutomationTrigger, IntervalUnit, ScheduleCadence},
    util,
};
use anyhow::{Result, anyhow, ensure};
use chrono::{Datelike, Local, NaiveTime, TimeZone};
use std::{sync::Arc, time::Duration};

fn interval_ms(every: u32, unit: IntervalUnit) -> Result<i64> {
    ensure!(every > 0, "Interval must be a positive integer");
    let unit_ms = match unit {
        IntervalUnit::Minutes => 60_000,
        IntervalUnit::Hours => 3_600_000,
        IntervalUnit::Days => 86_400_000,
    };
    i64::from(every).checked_mul(unit_ms).ok_or_else(time_overflow)
}

fn time_overflow() -> anyhow::Error {
    anyhow!("Automation deadline is outside the supported time range")
}

fn compute_initial_next_run_at(trigger: &AutomationTrigger, now: i64, tz: &impl TimeZone) -> Result<i64> {
    match trigger {
        AutomationTrigger::Interval { every, unit } => {
            now.checked_add(interval_ms(*every, *unit)?).ok_or_else(time_overflow)
        }
        AutomationTrigger::Schedule { cadence, hour, minute, weekdays } => {
            let time = NaiveTime::from_hms_opt((*hour).into(), (*minute).into(), 0)
                .ok_or_else(|| anyhow!("Invalid local time"))?;
            ensure!(
                *cadence == ScheduleCadence::Daily
                    || (!weekdays.is_empty() && weekdays.iter().all(|d| (1..=7).contains(d))),
                "Select at least one valid weekday"
            );
            let mut date = tz.timestamp_millis_opt(now).single().ok_or_else(time_overflow)?.date_naive();
            loop {
                if (*cadence == ScheduleCadence::Daily
                    || weekdays.contains(&(date.weekday().number_from_monday() as u8)))
                    && let Some(at) = tz.from_local_datetime(&date.and_time(time)).earliest()
                    && at.timestamp_millis() > now
                {
                    return Ok(at.timestamp_millis());
                }
                date = date.succ_opt().ok_or_else(time_overflow)?;
            }
        }
    }
}

fn advance_next_run_at(trigger: &AutomationTrigger, due: i64, now: i64, tz: &impl TimeZone) -> Result<i64> {
    if let AutomationTrigger::Interval { every, unit } = trigger {
        let step = interval_ms(*every, *unit)?;
        let elapsed = now.max(due).checked_sub(due).ok_or_else(time_overflow)?;
        // Keep the original phase even when a poll is late by several periods.
        return now.max(due).checked_add(step - elapsed % step).ok_or_else(time_overflow);
    }
    compute_initial_next_run_at(trigger, now.max(due), tz)
}

impl Daemon {
    pub(super) async fn save_automation(&self, mut input: AutomationInput) -> Result<()> {
        let lang = self.lang();
        input.name = input.name.trim().into();
        input.prompt = input.prompt.trim().into();
        input.project = input.project.trim().into();
        ensure!(
            (1..=80).contains(&input.name.chars().count()),
            "{}",
            lang.pick("名称需为 1 至 80 个字符", "Use 1 to 80 characters for the name")
        );
        ensure!(!input.prompt.is_empty(), "{}", lang.pick("请填写 Prompt", "Enter a Prompt"));
        ensure!(
            self.project_named(&input.project).is_some(),
            "{}",
            lang.pick("请选择已注册的本机项目", "Select a registered local project")
        );
        input.workflow_id = input.workflow_id.map(|id| id.trim().to_owned()).filter(|id| !id.is_empty());
        if let Some(id) = &input.workflow_id {
            ensure!(
                self.load_validated_workflows().await?.iter().any(|w| w.id == *id),
                "{}",
                lang.pick("模板已失效，请重新选择", "Workflow no longer exists. Choose another workflow.")
            );
        }
        if let AutomationTrigger::Schedule { cadence, weekdays, .. } = &mut input.trigger {
            if *cadence == ScheduleCadence::Daily {
                weekdays.clear();
            } else {
                weekdays.sort_unstable();
                weekdays.dedup();
            }
        }
        let now = util::now_ms();
        let next = compute_initial_next_run_at(&input.trigger, now, &Local).map_err(|e| match lang {
            Lang::Zh => anyhow!("触发时间无效，请检查时刻、星期或间隔"),
            Lang::En => e,
        })?;
        self.lock_inner().store.save_automation(&input, next, now)
    }

    fn claim_automations(&self, now: i64) -> Result<Vec<Automation>> {
        // Read the rule and claim its deadline under one lock so an edit cannot replace its Prompt between them.
        let inner = self.lock_inner();
        let mut claimed = Vec::new();
        for rule in inner.store.due_automations(now)? {
            let due = rule.next_run_at;
            let claim = advance_next_run_at(&rule.trigger, due, now, &Local)
                .and_then(|next| inner.store.claim_due_automation(&rule.id, due, next, now));
            match claim {
                Ok(true) if now.saturating_sub(due) <= 300_000 => claimed.push(rule),
                Err(err) => log(&format!("claim automation {}: {err:#}", rule.id)),
                Ok(_) => {}
            }
        }
        Ok(claimed)
    }

    async fn start_automation(self: &Arc<Self>, rule: Automation, now: i64) -> Result<()> {
        let result =
            self.board_start(rule.project, rule.workflow_id, rule.prompt, String::new(), None, Vec::new()).await;
        let (board, error) = match result {
            Ok(detail) => (Some(detail.board.board_id), None),
            Err(err) => (None, Some(format!("{err:#}"))),
        };
        self.lock_inner().store.finish_automation(&rule.id, now, board.as_deref(), error.as_deref())
    }

    pub(super) async fn automation_loop(self: Arc<Self>) {
        let mut ticks = tokio::time::interval(Duration::from_secs(15));
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticks.tick().await;
            let now = util::now_ms();
            match self.claim_automations(now) {
                Ok(rules) => {
                    for rule in rules {
                        let daemon = self.clone();
                        tokio::spawn(async move {
                            if let Err(err) = daemon.start_automation(rule, now).await {
                                log(&format!("record automation result: {err:#}"));
                            }
                        });
                    }
                }
                Err(err) => log(&format!("claim due automations: {err:#}")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::{Config, Project},
        daemon::test_daemon,
        proto::Request,
    };
    use chrono::{FixedOffset, Utc};

    fn minutes(every: u32) -> AutomationTrigger {
        AutomationTrigger::Interval { every, unit: IntervalUnit::Minutes }
    }

    #[test]
    fn interval_phase_survives_late_polls_and_checks_overflow() {
        assert_eq!(compute_initial_next_run_at(&minutes(1), 0, &Utc).unwrap(), 60_000);
        for now in [60_000, 67_000, 119_999] {
            assert_eq!(advance_next_run_at(&minutes(1), 60_000, now, &Utc).unwrap(), 120_000);
        }
        assert_eq!(advance_next_run_at(&minutes(1), 60_000, 367_000, &Utc).unwrap(), 420_000);
        assert!(compute_initial_next_run_at(&minutes(0), 0, &Utc).is_err());
        assert!(compute_initial_next_run_at(&minutes(1), i64::MAX, &Utc).is_err());
        assert!(advance_next_run_at(&minutes(1), i64::MAX - 100, i64::MAX, &Utc).is_err());
        assert_eq!(interval_ms(u32::MAX, IntervalUnit::Days).unwrap(), i64::from(u32::MAX) * 86_400_000);
    }

    #[test]
    fn schedule_uses_strictly_future_local_wall_time() {
        let tz = FixedOffset::east_opt(8 * 3600).unwrap();
        let monday = tz.with_ymd_and_hms(2026, 12, 7, 9, 0, 0).unwrap().timestamp_millis();
        for (cadence, weekdays, days) in [(ScheduleCadence::Daily, vec![], 1), (ScheduleCadence::Weekly, vec![1, 3], 2)]
        {
            let trigger = AutomationTrigger::Schedule { cadence, hour: 9, minute: 0, weekdays };
            assert_eq!(compute_initial_next_run_at(&trigger, monday - 1, &tz).unwrap(), monday);
            assert_eq!(advance_next_run_at(&trigger, monday, monday + 7000, &tz).unwrap(), monday + days * 86_400_000);
        }
        for (hour, minute, weekdays) in [(24, 0, vec![1]), (9, 60, vec![1]), (9, 0, vec![]), (9, 0, vec![8])] {
            let trigger = AutomationTrigger::Schedule { cadence: ScheduleCadence::Weekly, hour, minute, weekdays };
            assert!(compute_initial_next_run_at(&trigger, monday, &tz).is_err());
        }
    }

    #[tokio::test]
    async fn saved_rule_claims_each_deadline_once_and_starts_another_board_while_first_is_blocked() {
        let folder = std::env::temp_dir().join(ulid::Ulid::generate().to_string());
        std::fs::create_dir(&folder).unwrap();
        let mut cfg = Config {
            projects: vec![Project { name: Some("test".into()), ..Project::at(folder.display().to_string()) }],
            ..Default::default()
        };
        cfg.new_session.agents.insert("test".into(), "fixture-unavailable".into());
        cfg.workflows
            .push(toml::from_str("id='review'\nname='Review'\nstages=[{name='Inspect'}, {name='Verify'}]").unwrap());
        let mut daemon = test_daemon(cfg);
        daemon.state = crate::paths::State::new(folder.clone());
        daemon.cfg().save_at(&daemon.state.config()).unwrap();
        let d = Arc::new(daemon);
        let mut input = AutomationInput {
            id: None,
            name: "Rule".into(),
            project: "test".into(),
            workflow_id: Some("review".into()),
            prompt: "Inspect recent changes".into(),
            trigger: minutes(1),
        };
        let save = |input: AutomationInput| d.handle(0, Request::AutomationSave { automation: input });
        let saved = save(input.clone()).await.unwrap();
        let rule: Automation = serde_json::from_value(saved["automations"][0].clone()).unwrap();
        let mut board_ids = Vec::new();
        for due in [rule.next_run_at, rule.next_run_at + 60_000] {
            let now = due + 7_000;
            let mut claimed = d.claim_automations(now).unwrap();
            assert_eq!(claimed.len(), 1);
            assert!(!d.lock_inner().store.claim_due_automation(&rule.id, due, due + 60_000, now).unwrap());
            d.start_automation(claimed.remove(0), now).await.unwrap();
            let row = d.lock_inner().store.automations().unwrap().remove(0);
            assert_eq!(row.next_run_at, due + 60_000);
            assert_eq!(row.last_run_at, Some(now));
            assert_eq!(row.last_error, None);
            let id = row.last_board_id.unwrap();
            let detail = d.board_detail(&id).unwrap();
            assert_eq!(detail.board.title, input.prompt);
            let workflow = detail.workflow.unwrap();
            assert_eq!(workflow.workflow_id, input.workflow_id);
            assert_eq!(workflow.stages.len(), 2);
            assert!(detail.tasks[0].error.as_deref().unwrap().contains("fixture-unavailable"));
            board_ids.push(id);
        }
        assert_ne!(board_ids[0], board_ids[1]);
        let late = rule.next_run_at + 120_000 + 300_001;
        assert!(d.claim_automations(late).unwrap().is_empty());
        let next = d.lock_inner().store.automations().unwrap()[0].next_run_at;
        assert_eq!(next, rule.next_run_at + 480_000);
        d.gui_delete_workflow("review").await.unwrap();
        let claimed = d.claim_automations(next).unwrap().remove(0);
        d.start_automation(claimed, next).await.unwrap();
        let row = d.lock_inner().store.automations().unwrap().remove(0);
        assert!(row.last_error.unwrap().contains("review"));
        assert_eq!(row.last_board_id.as_deref(), Some(board_ids[1].as_str()));
        assert_eq!(row.next_run_at, next + 60_000);
        assert!(save(input.clone()).await.is_err());
        input.workflow_id = None;
        input.id = Some(rule.id.clone());
        input.prompt = "Edited".into();
        let edited = save(input.clone()).await.unwrap();
        assert_eq!(edited["automations"][0]["last_board_id"], board_ids[1]);
        assert_eq!(edited["automations"][0]["prompt"], "Edited");
        d.handle(0, Request::AutomationDelete { id: rule.id }).await.unwrap();
        assert!(save(input).await.is_err());
        assert!(d.lock_inner().store.automations().unwrap().is_empty());
        std::fs::remove_dir_all(folder).unwrap();
    }
}
