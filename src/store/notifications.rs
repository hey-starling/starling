//! A message's notification channel, independent of its delivery, approval and read state.

use super::{Store, Why, note};
use anyhow::{Context, Result, ensure};
use rusqlite::params;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "channel", rename_all = "snake_case")]
pub enum NotificationChannel {
    Peerly,
    Feishu { binding: String },
}

impl Store {
    pub fn notification_channel(&self, id: &str) -> Result<Option<NotificationChannel>> {
        self.get(&format!("notification_channel:{id}"))?
            .map(|value| serde_json::from_str(&value).context("reading notification channel"))
            .transpose()
    }

    /// Records a channel and optional evidence together, without changing the message's business state.
    /// Repeating the same channel adds no event.
    pub fn record_notification_channel(
        &self,
        id: &str,
        channel: &NotificationChannel,
        evidence: Option<&Why>,
    ) -> Result<bool> {
        let tx = self.db.unchecked_transaction()?;
        ensure!(tx.prepare("SELECT 1 FROM messages WHERE id = ?1")?.exists([id])?, "message not found");
        if self.notification_channel(id)?.as_ref() == Some(channel) {
            return Ok(false);
        }
        tx.execute(
            "INSERT OR REPLACE INTO kv (key, value) VALUES (?1, ?2)",
            params![format!("notification_channel:{id}"), serde_json::to_string(channel)?],
        )?;
        if let Some(evidence) = evidence {
            note(&tx, id, evidence)?;
        }
        tx.commit()?;
        Ok(true)
    }
}
