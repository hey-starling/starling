//! When a card's message was, as this Mac's clock and calendar show it.
use crate::i18n::Lang;

fn local_date(ms: i64) -> Option<libc::tm> {
    if ms <= 0 {
        return None;
    }
    let secs = (ms / 1000) as libc::time_t;
    // SAFETY: localtime_r reads `secs` and writes only into the zeroed `tm` it is given.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&secs, &mut tm) }.is_null() {
        return None;
    }
    Some(tm)
}

/// The current card item's time, in this Mac's time zone.
pub(super) fn card_time(ms: i64, now: i64, lang: Lang) -> String {
    let Some(date) = local_date(ms) else { return lang.pick("时间未知", "Unknown time").into() };
    let now = local_date(now);
    let same_year = now.as_ref().is_some_and(|today| today.tm_year == date.tm_year);
    let today = now.as_ref().is_some_and(|today| today.tm_year == date.tm_year && today.tm_yday == date.tm_yday);
    let time = format!("{:02}:{:02}", date.tm_hour, date.tm_min);
    if today {
        time
    } else if same_year {
        format!("{:02}-{:02} {time}", date.tm_mon + 1, date.tm_mday)
    } else {
        format!("{}-{:02}-{:02} {time}", date.tm_year + 1900, date.tm_mon + 1, date.tm_mday)
    }
}

/// The seconds left until `until` (ms) at `now`, rounded up.
pub(super) fn seconds_left(until: i64, now: i64) -> i64 {
    ((until - now).max(0) + 999) / 1000
}

/// The time left until `until` (ms) at `now`, as `m:ss`: a countdown.
pub(super) fn countdown(until: i64, now: i64) -> String {
    let left = seconds_left(until, now);
    format!("{}:{:02}", left / 60, left % 60)
}

pub(super) fn full_time(ms: i64, lang: Lang) -> String {
    local_date(ms).map_or_else(
        || lang.pick("时间未知", "Unknown time").into(),
        |date| {
            format!(
                "{}-{:02}-{:02} {:02}:{:02}:{:02}",
                date.tm_year + 1900,
                date.tm_mon + 1,
                date.tm_mday,
                date.tm_hour,
                date.tm_min,
                date.tm_sec
            )
        },
    )
}
