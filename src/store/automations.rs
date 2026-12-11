use super::Store;
use crate::proto::{Automation, AutomationInput};
use anyhow::{Result, ensure};
use rusqlite::{Connection, Row, params};

pub(super) fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS automations (
            id TEXT PRIMARY KEY, name TEXT NOT NULL, project TEXT NOT NULL, workflow_id TEXT,
            prompt TEXT NOT NULL, trigger_json TEXT NOT NULL, next_run_at INTEGER NOT NULL,
            last_run_at INTEGER, last_board_id TEXT, last_error TEXT,
            created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_automations_due ON automations(next_run_at);",
    )?;
    Ok(())
}

const SELECT: &str = "SELECT id, name, project, workflow_id, prompt, trigger_json, next_run_at,
                             last_run_at, last_board_id, last_error, created_at, updated_at FROM automations";

fn automation(row: &Row<'_>) -> rusqlite::Result<Automation> {
    let json: String = row.get(5)?;
    let trigger = serde_json::from_str(&json)
        .map_err(|err| rusqlite::Error::FromSqlConversionFailure(5, rusqlite::types::Type::Text, Box::new(err)))?;
    Ok(Automation {
        id: row.get(0)?,
        name: row.get(1)?,
        project: row.get(2)?,
        workflow_id: row.get(3)?,
        prompt: row.get(4)?,
        trigger,
        next_run_at: row.get(6)?,
        last_run_at: row.get(7)?,
        last_board_id: row.get(8)?,
        last_error: row.get(9)?,
        created_at: row.get(10)?,
        updated_at: row.get(11)?,
    })
}

impl Store {
    pub fn automations(&self) -> Result<Vec<Automation>> {
        let mut stmt = self.db.prepare_cached(&format!("{SELECT} ORDER BY created_at DESC, id"))?;
        Ok(stmt.query_map([], automation)?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn due_automations(&self, now: i64) -> Result<Vec<Automation>> {
        let mut stmt = self.db.prepare_cached(&format!("{SELECT} WHERE next_run_at <= ?1 ORDER BY next_run_at, id"))?;
        Ok(stmt.query_map([now], automation)?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn save_automation(&self, input: &AutomationInput, next: i64, now: i64) -> Result<()> {
        let trigger = serde_json::to_string(&input.trigger)?;
        let (sql, id) = match &input.id {
            Some(id) => ("UPDATE automations SET name=?2, project=?3, workflow_id=?4, prompt=?5, trigger_json=?6,
                          next_run_at=?7, updated_at=?8 WHERE id=?1", id.clone()),
            None => ("INSERT INTO automations (id,name,project,workflow_id,prompt,trigger_json,next_run_at,created_at,updated_at)
                      VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?8)", ulid::Ulid::generate().to_string()),
        };
        let changed = self.db.execute(
            sql,
            params![id, input.name, input.project, input.workflow_id, input.prompt, trigger, next, now],
        )?;
        ensure!(changed == 1, "Automation no longer exists");
        Ok(())
    }

    pub fn delete_automation(&self, id: &str) -> Result<()> {
        self.db.execute("DELETE FROM automations WHERE id=?1", [id])?;
        Ok(())
    }

    pub fn claim_due_automation(&self, id: &str, due: i64, next: i64, now: i64) -> Result<bool> {
        Ok(self.db.execute(
            "UPDATE automations SET next_run_at=?2, updated_at=?3 WHERE id=?1 AND next_run_at=?4",
            params![id, next, now, due],
        )? == 1)
    }

    pub fn finish_automation(&self, id: &str, started: i64, board: Option<&str>, error: Option<&str>) -> Result<()> {
        self.db.execute(
            "UPDATE automations SET last_run_at=?2, last_board_id=COALESCE(?3,last_board_id), last_error=?4
                         WHERE id=?1 AND (last_run_at IS NULL OR last_run_at <= ?2)",
            params![id, started, board, error],
        )?;
        Ok(())
    }
}
