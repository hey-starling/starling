//! Why something its person asked of the island didn't happen: a tip of a few words that comes, stays long enough to
//! read and goes by itself. Nothing about a failure stays on the island; the next action ends the tip at once.
use super::presentation::FRAME;
use std::time::{Duration, Instant};

/// How long a tip takes to come, and to go.
const COMING: Duration = Duration::from_millis(150);
const GOING: Duration = Duration::from_millis(400);
/// How long a tip stays in full at least, and at most: in between, long enough to read it.
const SHORTEST: Duration = Duration::from_secs(2);
const LONGEST: Duration = Duration::from_secs(8);

pub(super) struct Tip {
    pub(super) text: String,
    since: Instant,
}

impl Tip {
    pub(super) fn new(text: String, now: Instant) -> Self {
        Self { text, since: now }
    }

    /// When it starts to go: a moment, and a little longer for each character to read.
    fn going(&self) -> Duration {
        let characters = u32::try_from(self.text.chars().count()).unwrap_or(u32::MAX);
        COMING + (SHORTEST + Duration::from_millis(100).saturating_mul(characters)).min(LONGEST)
    }

    /// How visible it is: coming in, in full, going out, then gone.
    pub(super) fn alpha(&self, now: Instant) -> f64 {
        let since = now.saturating_duration_since(self.since);
        if since < COMING {
            since.as_secs_f64() / COMING.as_secs_f64()
        } else {
            let out = since.saturating_sub(self.going()).as_secs_f64() / GOING.as_secs_f64();
            (1.0 - out).max(0.0)
        }
    }

    pub(super) fn gone(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.since) >= self.going() + GOING
    }

    /// How long the run loop may wait before it looks different: a frame while it comes or goes, else until it goes.
    pub(super) fn wait(&self, now: Instant) -> Duration {
        let since = now.saturating_duration_since(self.since);
        if since < COMING || since >= self.going() { FRAME } else { (self.going() - since).max(FRAME) }
    }
}
