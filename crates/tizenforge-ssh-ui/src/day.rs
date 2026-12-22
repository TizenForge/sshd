//! The day of the last connection in words.
use std::time::{SystemTime, UNIX_EPOCH};

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs())
}

/// The local time, and the number of the local day.
fn local(time: u64) -> Option<(libc::tm, i64)> {
    let seconds = libc::time_t::try_from(time).ok()?;
    // SAFETY: all fields of tm accept zero.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are valid for the call.
    if unsafe { libc::localtime_r(&seconds, &mut tm) }.is_null() {
        return None;
    }
    let day = (i64::try_from(time).ok()? + i64::from(tm.tm_gmtoff)).div_euclid(24 * 3600);
    Some((tm, day))
}

pub fn name(time: u64, now: u64) -> String {
    let (Some((tm, day)), Some((today_tm, today))) = (local(time), local(now)) else { return String::new() };
    match today - day {
        _ if time == 0 => "Never".into(),
        0 => "Today".into(),
        1 => "Yesterday".into(),
        _ => {
            let date = format!("{} {}", tm.tm_mday, MONTHS[tm.tm_mon as usize % 12]);
            if tm.tm_year == today_tm.tm_year { date } else { format!("{date} {}", tm.tm_year + 1900) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_day_has_a_short_name() {
        const DAY: u64 = 24 * 3600;
        // Noon of 15 June 2026 in UTC, so the test works in most time zones.
        let now = 1_781_524_800;
        assert_eq!(
            [0, now, now - DAY, now - 5 * DAY, now - 365 * DAY].map(|time| name(time, now)),
            ["Never", "Today", "Yesterday", "10 Jun", "15 Jun 2025"]
        );
    }
}
