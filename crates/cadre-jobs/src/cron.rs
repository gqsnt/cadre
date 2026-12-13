//! Durable cron leases, persisted scheduling cursors, explicit IANA timezone & DST handling,
//! bounded missed-tick recovery, and single-transaction atomic tick commits (`K25`,
//! `docs/5-system.md` §5.4).

use std::{
    any::TypeId, collections::BTreeSet, future::Future, num::NonZeroU32, pin::Pin, sync::Arc,
    time::Duration,
};

use cadre_core::{Clock, SharedClock};
use cadre_data::{
    CRON_CURSORS_TABLE_NAME, CronCursor, CronTick, PrimaryDb, Tx, find_toasty_error,
    is_busy_or_locked, is_unique_violation, timestamp_bind_value,
};
use jiff::{
    SignedDuration, Timestamp,
    civil::{Date, DateTime},
    tz::{AmbiguousOffset, TimeZone},
};
use toasty::Executor;
use tokio_util::sync::CancellationToken;
use topcoat::{Error, Result};
use tracing::{debug, info, warn};

use crate::{
    engine::{SqlDialect, render_sql},
    flash::PurgeExpiredFlash,
    idempotency::PurgeExpiredIdempotency,
    job::{
        DefaultQueue, Job, JobEnqueueOptions, JobId, JobRegistry, JobRegistryBuilder, PlainJob,
        redacted_error_string,
    },
};

/// Explicit missed-tick recovery policy when a scheduler starts or resumes after missing
/// scheduled instants (`docs/5-system.md` §5.4, K25).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MissedTickPolicy {
    /// Advance the persisted cursor to the current skipped horizon and enqueue nothing.
    Skip,
    /// **Default:** enqueue one tick for the most recent due instant and advance past the rest.
    #[default]
    RunLatest,
    /// Enqueue at most `max` missed instants oldest-first (skipping any older instants beyond
    /// `max` and logging the skipped count), persisting progress one tick at a time.
    CatchUp { max: NonZeroU32 },
}

/// Parsed 5-field cron pattern (`minute hour dom month dow`) evaluated in an explicit IANA zone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronPattern {
    minutes: Vec<u8>,
    hours: Vec<u8>,
    doms: Vec<u8>,
    months: Vec<u8>,
    /// 0 = Sunday .. 6 = Saturday (7 also accepted as Sunday during parsing).
    dows: Vec<u8>,
    dom_wildcard: bool,
    dow_wildcard: bool,
}

impl std::fmt::Display for CronPattern {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (index, (values, wildcard)) in [
            (&self.minutes, self.minutes.len() == 60),
            (&self.hours, self.hours.len() == 24),
            (&self.doms, self.dom_wildcard),
            (&self.months, self.months.len() == 12),
            (&self.dows, self.dow_wildcard),
        ]
        .into_iter()
        .enumerate()
        {
            if index > 0 {
                write!(f, " ")?;
            }
            if wildcard {
                write!(f, "*")?;
            } else {
                for (n, v) in values.iter().enumerate() {
                    if n > 0 {
                        write!(f, ",")?;
                    }
                    write!(f, "{v}")?;
                }
            }
        }
        Ok(())
    }
}
impl CronPattern {
    /// Parses a standard 5-field cron expression: `minute hour day-of-month month day-of-week`.
    ///
    /// Supports `*`, `*/step`, single values, `a-b` ranges, `a-b/step`, and comma-separated lists.
    pub fn parse(expr: &str) -> Result<Self> {
        let fields: Vec<&str> = expr.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(Error::msg(format!(
                "cron expression `{expr}` must have exactly 5 whitespace-separated fields (min hour dom month dow)"
            )));
        }
        let minutes = parse_cron_field(fields[0], 0, 59, false)?;
        let hours = parse_cron_field(fields[1], 0, 23, false)?;
        let dom_wildcard = fields[2] == "*";
        let doms = parse_cron_field(fields[2], 1, 31, false)?;
        let months = parse_cron_field(fields[3], 1, 12, false)?;
        let dow_wildcard = fields[4] == "*";
        let dows = parse_cron_field(fields[4], 0, 7, true)?;
        Ok(Self {
            minutes,
            hours,
            doms,
            months,
            dows,
            dom_wildcard,
            dow_wildcard,
        })
    }

    /// Bit zero represents the first of the month. At most 31 DOM values and seven
    /// weekdays determine the whole month, independently of the number of due ticks.
    fn matching_days_in_month(&self, first: Date) -> u32 {
        if self.months.binary_search(&(first.month() as u8)).is_err() {
            return 0;
        }
        let all = (1_u32 << first.days_in_month()) - 1;
        if self.dom_wildcard && self.dow_wildcard {
            return all;
        }
        let mut mask = 0;
        if !self.dom_wildcard {
            for &day in &self.doms {
                mask |= 1 << (day - 1);
            }
        }
        if !self.dow_wildcard {
            const EVERY_SEVENTH_DAY: u32 = (1 << 28) | (1 << 21) | (1 << 14) | (1 << 7) | 1;
            let weekday = first.weekday().to_sunday_zero_offset() as u8;
            for &dow in &self.dows {
                mask |= EVERY_SEVENTH_DAY << ((dow + 7 - weekday) % 7);
            }
        }
        mask & all
    }

    fn matches_date(&self, date: Date) -> bool {
        let month = u8::try_from(date.month()).unwrap_or(0);
        if self.months.binary_search(&month).is_err() {
            return false;
        }
        let day = u8::try_from(date.day()).unwrap_or(0);
        let dom_ok = self.doms.binary_search(&day).is_ok();
        let dow = date.weekday().to_sunday_zero_offset() as u8;
        let dow_ok = self.dows.binary_search(&dow).is_ok();
        match (self.dom_wildcard, self.dow_wildcard) {
            (true, true) => true,
            (false, true) => dom_ok,
            (true, false) => dow_ok,
            // Standard Vixie cron union semantics when both DOM and DOW are restricted.
            (false, false) => dom_ok || dow_ok,
        }
    }
}

fn parse_cron_field(field: &str, min: u8, max: u8, is_dow: bool) -> Result<Vec<u8>> {
    if field.is_empty() {
        return Err(Error::msg("empty cron field"));
    }
    let mut values = BTreeSet::new();
    for part in field.split(',') {
        let (range_part, step) = match part.split_once('/') {
            Some((lhs, rhs)) => {
                let s: u8 = rhs
                    .parse()
                    .map_err(|_| Error::msg(format!("invalid cron step `{rhs}` in `{field}`")))?;
                if s == 0 {
                    return Err(Error::msg(format!("cron step must be >= 1 in `{field}`")));
                }
                (lhs, s)
            }
            None => (part, 1),
        };

        let (start, end) = if range_part == "*" {
            (min, if is_dow { 6 } else { max })
        } else if let Some((a, b)) = range_part.split_once('-') {
            let start: u8 = a
                .parse()
                .map_err(|_| Error::msg(format!("invalid cron bound `{a}` in `{field}`")))?;
            let end: u8 = b
                .parse()
                .map_err(|_| Error::msg(format!("invalid cron bound `{b}` in `{field}`")))?;
            if start < min || end > max || start > end {
                return Err(Error::msg(format!(
                    "cron range `{start}-{end}` out of bounds ({min}..={max})"
                )));
            }
            (start, end)
        } else {
            let val: u8 = range_part.parse().map_err(|_| {
                Error::msg(format!("invalid cron value `{range_part}` in `{field}`"))
            })?;
            if val < min || val > max {
                return Err(Error::msg(format!(
                    "cron value `{val}` out of bounds ({min}..={max})"
                )));
            }
            (val, val)
        };

        let mut cur = start;
        while cur <= end {
            values.insert(if is_dow && cur == 7 { 0 } else { cur });
            match cur.checked_add(step) {
                Some(next) => cur = next,
                None => break,
            }
        }
    }
    if values.is_empty() {
        return Err(Error::msg(format!(
            "cron field `{field}` matched no values"
        )));
    }
    Ok(values.into_iter().collect())
}

/// Explicit UTC or IANA-timezone schedule expression (zero implicit server-local time, K25).
#[derive(Debug, Clone)]
pub enum ScheduleExpr {
    /// Fixed UTC interval aligned to `anchor_utc` (default `Timestamp::UNIX_EPOCH`).
    Every {
        interval: SignedDuration,
        anchor_utc: Timestamp,
    },
    /// Daily wall-clock time in an **explicit IANA timezone** (`jiff::tz::TimeZone`).
    ///
    /// - **DST gap (spring forward):** fires once at the first valid instant after the gap.
    /// - **DST fold (fall back):** fires once at the first occurrence.
    DailyAt {
        hour: u8,
        minute: u8,
        second: u8,
        tz: TimeZone,
    },
    /// Standard 5-field cron expression in an **explicit IANA timezone** (`jiff::tz::TimeZone`).
    ///
    /// Follows the same DST gap (first valid instant after gap) and fold (first occurrence) rules.
    Cron { pattern: CronPattern, tz: TimeZone },
}

impl ScheduleExpr {
    /// Fixed UTC interval anchored at the Unix epoch (`1970-01-01T00:00:00Z`).
    pub fn every(interval: SignedDuration) -> Result<Self> {
        Self::every_from(interval, Timestamp::UNIX_EPOCH)
    }

    /// Fixed UTC interval anchored at `anchor_utc`.
    pub fn every_from(interval: SignedDuration, anchor_utc: Timestamp) -> Result<Self> {
        if interval <= SignedDuration::ZERO {
            return Err(Error::msg(
                "ScheduleExpr::every interval must be strictly positive",
            ));
        }
        Ok(Self::Every {
            interval,
            anchor_utc,
        })
    }

    /// Daily wall-clock schedule in an explicit IANA timezone (e.g. `"America/New_York"`, `"UTC"`).
    pub fn daily_at(hour: u8, minute: u8, second: u8, iana_tz: &str) -> Result<Self> {
        if hour > 23 || minute > 59 || second > 59 {
            return Err(Error::msg(format!(
                "invalid daily time {hour:02}:{minute:02}:{second:02}"
            )));
        }
        let tz = TimeZone::get(iana_tz)
            .map_err(|e| Error::msg(format!("unknown IANA timezone `{iana_tz}`: {e}")))?;
        Ok(Self::DailyAt {
            hour,
            minute,
            second,
            tz,
        })
    }

    /// 5-field cron expression evaluated in an explicit IANA timezone (e.g. `"Europe/Paris"`, `"UTC"`).
    pub fn cron(expr: &str, iana_tz: &str) -> Result<Self> {
        let pattern = CronPattern::parse(expr)?;
        let tz = TimeZone::get(iana_tz)
            .map_err(|e| Error::msg(format!("unknown IANA timezone `{iana_tz}`: {e}")))?;
        Ok(Self::Cron { pattern, tz })
    }

    /// Resolves all scheduled UTC instants strictly after `after_utc` and up to `up_to_utc`
    /// (`after_utc < t <= up_to_utc`), sorted ascending and deduplicated.
    pub fn due_instants_between(
        &self,
        after_utc: Timestamp,
        up_to_utc: Timestamp,
    ) -> Result<Vec<Timestamp>> {
        if up_to_utc <= after_utc {
            return Ok(Vec::new());
        }
        match self {
            Self::Every {
                interval,
                anchor_utc,
            } => {
                let Some((first_k, last_k)) =
                    every_k_range(*interval, *anchor_utc, after_utc, up_to_utc)?
                else {
                    return Ok(Vec::new());
                };
                let interval_ns = interval.as_nanos();
                let anchor_ns = anchor_utc.as_nanosecond();
                // Guard against absurd multi-year misconfigurations in memory. The scheduler uses
                // the O(1) `every_due_summary` path, so this cap never truncates its accounting.
                const MAX_SCAN: i128 = 100_000;
                let mut out = Vec::new();
                let mut k = first_k;
                while k <= last_k && k - first_k < MAX_SCAN {
                    out.push(every_instant(anchor_ns, k, interval_ns)?);
                    k += 1;
                }
                Ok(out)
            }
            Self::DailyAt {
                hour,
                minute,
                second,
                tz,
            } => {
                let start_date = after_utc
                    .to_zoned(tz.clone())
                    .date()
                    .yesterday()
                    .unwrap_or_else(|_| after_utc.to_zoned(tz.clone()).date());
                let end_date = up_to_utc
                    .to_zoned(tz.clone())
                    .date()
                    .tomorrow()
                    .unwrap_or_else(|_| up_to_utc.to_zoned(tz.clone()).date());

                let mut instants = BTreeSet::new();
                let mut date = start_date;
                while date <= end_date {
                    let dt = date.at(*hour as i8, *minute as i8, *second as i8, 0);
                    let ts = resolve_civil_in_tz(dt, tz)?;
                    if ts > after_utc && ts <= up_to_utc {
                        instants.insert(ts);
                    }
                    match date.tomorrow() {
                        Ok(next) => date = next,
                        Err(_) => break,
                    }
                }
                Ok(instants.into_iter().collect())
            }
            Self::Cron { pattern, tz } => {
                let start_date = after_utc
                    .to_zoned(tz.clone())
                    .date()
                    .yesterday()
                    .unwrap_or_else(|_| after_utc.to_zoned(tz.clone()).date());
                let end_date = up_to_utc
                    .to_zoned(tz.clone())
                    .date()
                    .tomorrow()
                    .unwrap_or_else(|_| up_to_utc.to_zoned(tz.clone()).date());

                let mut instants = BTreeSet::new();
                let mut date = start_date;
                while date <= end_date {
                    if pattern.matches_date(date) {
                        for &hour in &pattern.hours {
                            for &minute in &pattern.minutes {
                                let dt = date.at(hour as i8, minute as i8, 0, 0);
                                let ts = resolve_civil_in_tz(dt, tz)?;
                                if ts > after_utc && ts <= up_to_utc {
                                    instants.insert(ts);
                                }
                            }
                        }
                    }
                    match date.tomorrow() {
                        Ok(next) => date = next,
                        Err(_) => break,
                    }
                }
                Ok(instants.into_iter().collect())
            }
        }
    }

    /// Counts calendar ticks and finds the latest, walking constant-offset periods backwards.
    /// Folds run on their first occurrence. All matches in a gap collapse onto the transition.
    fn calendar_due_summary(
        &self,
        after: Timestamp,
        end: Timestamp,
    ) -> Result<(usize, Vec<Timestamp>)> {
        if end <= after {
            return Ok((0, Vec::new()));
        }
        let (hours, minutes, second, pattern, tz) = match self {
            Self::DailyAt {
                hour,
                minute,
                second,
                tz,
            } => (
                std::slice::from_ref(hour),
                std::slice::from_ref(minute),
                *second,
                None,
                tz,
            ),
            Self::Cron { pattern, tz } => (
                pattern.hours.as_slice(),
                pattern.minutes.as_slice(),
                0,
                Some(pattern),
                tz,
            ),
            Self::Every { .. } => unreachable!("fixed intervals use every_due_summary"),
        };
        let calendar = CalendarSlots {
            hours,
            minutes,
            second,
            pattern,
        };
        let ns = SignedDuration::from_nanos(1);
        let start = after.checked_add(ns)?;
        let mut upper = end;
        let mut latest = None;
        let mut total = 0;
        // Jiff's preceding iterator is exclusive. Include a transition at the upper bound.
        let mut changes = tz.preceding(end.checked_add(ns).unwrap_or(end));
        loop {
            let change = changes.next().map(|change| change.timestamp());
            let offset = tz.to_offset(upper);
            let mut lower = offset.to_datetime(start);
            let mut gap = None;
            if let Some(t) = change {
                let previous = tz.to_offset(t.checked_sub(ns)?).to_datetime(t);
                let current = offset.to_datetime(t);
                if previous > current {
                    // Ignore the repeated wall times after the clock turns back.
                    lower = lower.max(previous);
                } else {
                    lower = lower.max(current);
                    if previous < current && t >= start {
                        // Include the first real wall time in the collapsed group too.
                        gap = Some((previous, current, t));
                        lower = current.checked_add(ns)?;
                    }
                }
            }
            let (count, last) = calendar.summary(lower, offset.to_datetime(upper))?;
            total += count;
            if latest.is_none()
                && let Some(last) = last
            {
                latest = Some(offset.to_timestamp(last)?);
            }
            if let Some((from, to, t)) = gap
                && calendar.summary(from, to)?.0 != 0
            {
                total += 1;
                latest.get_or_insert(t);
            }
            let Some(t) = change.filter(|t| *t > start) else {
                break;
            };
            upper = t.checked_sub(ns)?;
        }
        Ok((total, latest.into_iter().collect()))
    }

    /// O(1) summary of a [`Self::Every`] schedule's due instants in `(after_utc, up_to_utc]`:
    /// the exact total count plus up to `keep` trailing (most recent) instants, ascending.
    /// Returns `None` for non-`Every` schedules.
    pub fn every_due_summary(
        &self,
        after_utc: Timestamp,
        up_to_utc: Timestamp,
        keep: usize,
    ) -> Result<Option<(usize, Vec<Timestamp>)>> {
        let Self::Every {
            interval,
            anchor_utc,
        } = self
        else {
            return Ok(None);
        };
        let Some((first_k, last_k)) = every_k_range(*interval, *anchor_utc, after_utc, up_to_utc)?
        else {
            return Ok(Some((0, Vec::new())));
        };
        let total_k = last_k - first_k + 1;
        let total = usize::try_from(total_k).unwrap_or(usize::MAX);
        let kept = keep.min(total);
        let kept_k = i128::try_from(kept).unwrap_or(total_k);
        let interval_ns = interval.as_nanos();
        let anchor_ns = anchor_utc.as_nanosecond();
        let mut tail = Vec::with_capacity(kept);
        let mut k = last_k - kept_k + 1;
        while k <= last_k {
            tail.push(every_instant(anchor_ns, k, interval_ns)?);
            k += 1;
        }
        Ok(Some((total, tail)))
    }

    pub(crate) fn due_summary(
        &self,
        last_scheduled: Timestamp,
        now: Timestamp,
        policy: MissedTickPolicy,
    ) -> Result<(usize, Vec<Timestamp>)> {
        // `total` is the exact number of due instants; `due` holds (at least) the trailing
        // instants each policy may run. `Every` uses O(1) arithmetic so long outages are never
        // truncated by the enumeration cap.
        let keep = match policy {
            MissedTickPolicy::CatchUp { max } => usize::try_from(max.get()).unwrap_or(usize::MAX),
            MissedTickPolicy::Skip | MissedTickPolicy::RunLatest => 1,
        };
        let (total, due) = match self.every_due_summary(last_scheduled, now, keep)? {
            Some(summary) => summary,
            None if !matches!(policy, MissedTickPolicy::CatchUp { .. }) => {
                self.calendar_due_summary(last_scheduled, now)?
            }
            None => {
                let all = self.due_instants_between(last_scheduled, now)?;
                (all.len(), all)
            }
        };
        Ok((total, due))
    }

    /// Returns `true` if `now` is itself an exact scheduled instant (used when seeding a brand-new
    /// schedule with no persisted cursor row yet).
    pub fn matches_exact(&self, now: Timestamp) -> Result<bool> {
        let just_before = now
            .checked_sub(SignedDuration::from_nanos(1))
            .unwrap_or(Timestamp::MIN);
        let due = self.due_instants_between(just_before, now)?;
        Ok(due.contains(&now))
    }
}

/// Ordered wall-clock slots in a single civil day.
struct CalendarSlots<'a> {
    hours: &'a [u8],
    minutes: &'a [u8],
    second: u8,
    pattern: Option<&'a CronPattern>,
}

impl CalendarSlots<'_> {
    fn slot(&self, date: Date, index: usize) -> DateTime {
        date.at(
            self.hours[index / self.minutes.len()] as i8,
            self.minutes[index % self.minutes.len()] as i8,
            self.second as i8,
            0,
        )
    }

    /// Binary search the sorted Cartesian product without materializing it.
    fn rank(&self, date: Date, bound: DateTime, inclusive: bool) -> usize {
        let (mut lo, mut hi) = (0, self.hours.len() * self.minutes.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let dt = self.slot(date, mid);
            if dt < bound || (inclusive && dt == bound) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    /// Count all slots in a closed civil interval. Only its endpoint days need time filtering.
    fn summary(&self, from: DateTime, to: DateTime) -> Result<(usize, Option<DateTime>)> {
        if from > to {
            return Ok((0, None));
        }
        let per_day = self.hours.len() * self.minutes.len();
        let mut last = None;
        let mut count = 0;
        let mut end = to.date();
        loop {
            let full_days = end < to.date() && end > from.date();
            if full_days {
                if let Some(pattern) = self.pattern {
                    let month_start = end.first_of_month();
                    let first = month_start.max(from.date().tomorrow()?);
                    let mask = pattern.matching_days_in_month(month_start)
                        & ((1_u32 << end.day()) - 1)
                        & (u32::MAX << (first.day() - 1));
                    count += mask.count_ones() as usize * per_day;
                    if mask != 0 && last.is_none() {
                        let latest_day = (u32::BITS - mask.leading_zeros()) as i8;
                        let date = Date::new(end.year(), end.month(), latest_day)?;
                        last = Some(self.slot(date, per_day - 1));
                    }
                    end = first.yesterday()?;
                } else {
                    let days = from.date().duration_until(end).as_secs() / 86400;
                    count += usize::try_from(days)? * per_day;
                    last.get_or_insert_with(|| self.slot(end, per_day - 1));
                    end = from.date();
                }
                continue;
            }
            if self.pattern.is_none_or(|p| p.matches_date(end)) {
                let first = self.rank(end, from, false);
                let past = self.rank(end, to, true);
                count += past - first;
                if past > first {
                    last.get_or_insert_with(|| self.slot(end, past - 1));
                }
            }
            if end == from.date() {
                break;
            }
            end = end.yesterday()?;
        }
        Ok((count, last))
    }
}

/// Inclusive multiplier range `[first_k, last_k]` such that `anchor + k * interval` lies in
/// `(after_utc, up_to_utc]`, or `None` when empty. Rejects non-positive intervals without panicking.
fn every_k_range(
    interval: SignedDuration,
    anchor_utc: Timestamp,
    after_utc: Timestamp,
    up_to_utc: Timestamp,
) -> Result<Option<(i128, i128)>> {
    let interval_ns = interval.as_nanos();
    if interval_ns <= 0 {
        return Err(Error::msg(
            "ScheduleExpr::every interval must be strictly positive",
        ));
    }
    if up_to_utc <= after_utc {
        return Ok(None);
    }
    let anchor_ns = anchor_utc.as_nanosecond();
    let first_k = (after_utc.as_nanosecond() - anchor_ns).div_euclid(interval_ns) + 1;
    let last_k = (up_to_utc.as_nanosecond() - anchor_ns).div_euclid(interval_ns);
    Ok((first_k <= last_k).then_some((first_k, last_k)))
}

fn every_instant(anchor_ns: i128, k: i128, interval_ns: i128) -> Result<Timestamp> {
    let ns = k
        .checked_mul(interval_ns)
        .and_then(|off| anchor_ns.checked_add(off))
        .ok_or_else(|| Error::msg("schedule timestamp arithmetic overflow"))?;
    Timestamp::from_nanosecond(ns)
        .map_err(|e| Error::msg(format!("schedule timestamp overflow: {e}")))
}

/// Resolves a local civil `DateTime` in an explicit IANA `TimeZone` according to K25:
/// - **Unambiguous:** exact offset.
/// - **DST fold (fall back):** fires **once** at the **first** occurrence (`before` offset).
/// - **DST gap (spring forward):** fires **once** at the **first valid instant after the gap**
///   (exact timezone transition timestamp).
pub fn resolve_civil_in_tz(dt: DateTime, tz: &TimeZone) -> Result<Timestamp> {
    let amb = tz.to_ambiguous_timestamp(dt);
    match amb.offset() {
        AmbiguousOffset::Unambiguous { offset } => offset.to_timestamp(dt).map_err(|e| {
            Error::msg(format!(
                "failed to resolve unambiguous civil time {dt}: {e}"
            ))
        }),
        AmbiguousOffset::Fold { before, .. } => before
            .to_timestamp(dt)
            .map_err(|e| Error::msg(format!("failed to resolve DST fold civil time {dt}: {e}"))),
        AmbiguousOffset::Gap { after, .. } => {
            // For any gap of duration delta = after - before > 0 and any civil time `dt` inside
            // `[gap_start, gap_start + delta)`, `after.to_timestamp(dt)` is strictly before the
            // transition instant (`gap_start - before`), so `tz.following(...)` lands on the exact
            // first valid instant after the gap!
            let pre_transition = after.to_timestamp(dt).map_err(|e| {
                Error::msg(format!("failed to compute DST gap anchor for {dt}: {e}"))
            })?;
            if let Some(transition) = tz.following(pre_transition).next() {
                Ok(transition.timestamp())
            } else {
                // Fallback if tzdb has no following transition (should not happen for a real gap).
                amb.compatible()
                    .map_err(|e| Error::msg(format!("failed to resolve DST gap {dt}: {e}")))
            }
        }
    }
}

/// Canonical length-framed unique key for `(schedule_id, scheduled_for_utc)` in `cadre_cron_ticks`.
#[must_use]
pub fn cron_tick_key(schedule_id: &str, scheduled_for_utc: Timestamp) -> String {
    format!("{}:{schedule_id}:{scheduled_for_utc:.9}", schedule_id.len())
}

type EnqueueScheduledJobFn = Arc<
    dyn for<'a> Fn(
            &'a JobRegistry,
            &'a mut Tx<'_>,
            Timestamp,
        ) -> Pin<Box<dyn Future<Output = Result<JobId>> + Send + 'a>>
        + Send
        + Sync,
>;

/// A registered durable cron schedule binding a unique `schedule_id`, explicit [`ScheduleExpr`],
/// [`MissedTickPolicy`], and typed job factory.
#[derive(Clone)]
pub struct CronSchedule {
    id: String,
    expr: ScheduleExpr,
    missed_policy: MissedTickPolicy,
    misfire_grace: SignedDuration,
    target: (TypeId, &'static str, u32),
    enqueue_job: EnqueueScheduledJobFn,
}

impl std::fmt::Debug for CronSchedule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CronSchedule")
            .field("id", &self.id)
            .field("expr", &self.expr)
            .field("missed_policy", &self.missed_policy)
            .field("misfire_grace", &self.misfire_grace)
            .finish()
    }
}

impl CronSchedule {
    /// Creates a new durable cron schedule on the primary database that enqueues `make_job(scheduled_for_utc)` on each
    /// committed tick (default policy: [`MissedTickPolicy::RunLatest`], misfire grace: `1s`).
    ///
    /// # Panics
    ///
    /// Panics if `id` is empty or whitespace-only.
    #[must_use]
    pub fn new<J, F>(id: impl Into<String>, expr: ScheduleExpr, make_job: F) -> Self
    where
        J: PlainJob,
        F: Fn(Timestamp) -> J + Send + Sync + 'static,
    {
        Self::new_with_options(id, expr, move |ts| {
            (make_job(ts), JobEnqueueOptions::default())
        })
    }

    /// Creates a new durable cron schedule on the primary database with per-tick [`JobEnqueueOptions`].
    ///
    /// # Panics
    ///
    /// Panics if `id` is empty or whitespace-only.
    #[must_use]
    pub fn new_with_options<J, F>(id: impl Into<String>, expr: ScheduleExpr, make_job: F) -> Self
    where
        J: Job,
        F: Fn(Timestamp) -> (J, JobEnqueueOptions) + Send + Sync + 'static,
    {
        Self::for_registered_job(id, expr, make_job)
    }

    pub(crate) fn for_registered_job<J: Job, F>(
        id: impl Into<String>,
        expr: ScheduleExpr,
        make_job: F,
    ) -> Self
    where
        F: Fn(Timestamp) -> (J, JobEnqueueOptions) + Send + Sync + 'static,
    {
        let id = id.into();
        assert!(!id.trim().is_empty(), "CronSchedule id must not be empty");
        let factory = Arc::new(make_job);
        let enqueue_job: EnqueueScheduledJobFn =
            Arc::new(move |registry, tx, scheduled_for_utc| {
                let factory = Arc::clone(&factory);
                Box::pin(async move {
                    let (job, opts) = factory(scheduled_for_utc);
                    registry.enqueue_correlated_in(tx, job, opts, None).await
                })
            });
        Self {
            id,
            expr,
            missed_policy: MissedTickPolicy::default(),
            misfire_grace: SignedDuration::from_secs(1),
            target: (TypeId::of::<J>(), J::NAME, J::VERSION),
            enqueue_job,
        }
    }

    /// The Rust type and durable identity of the job enqueued by this schedule.
    pub fn target(&self) -> (TypeId, &'static str, u32) {
        self.target
    }

    fn unregistered_target(&self) -> Error {
        let (_, name, version) = self.target;
        Error::msg(format!(
            "cron schedule `{}` targets unregistered job `{name}@v{version}`",
            self.id
        ))
    }

    /// Sets the explicit [`MissedTickPolicy`] (`Skip`, `RunLatest`, or `CatchUp { max }`).
    #[must_use]
    pub fn missed_policy(mut self, policy: MissedTickPolicy) -> Self {
        self.missed_policy = policy;
        self
    }

    /// Sets the grace window during which a single due tick is considered on-time (default `1s`).
    #[must_use]
    pub fn misfire_grace(mut self, grace: SignedDuration) -> Self {
        self.misfire_grace = grace.max(SignedDuration::ZERO);
        self
    }

    /// Returns the schedule's unique identifier.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Returns the schedule's expression.
    #[must_use]
    pub fn expr(&self) -> &ScheduleExpr {
        &self.expr
    }

    /// Returns the schedule's missed-tick policy.
    #[must_use]
    pub const fn policy(&self) -> MissedTickPolicy {
        self.missed_policy
    }
}

/// Collects the schedules to install on a [`CronScheduler`].
#[derive(Debug, Default)]
pub struct CronScheduleBuilder {
    schedules: Vec<CronSchedule>,
    flash_purge: bool,
    idempotency_purge: bool,
}

impl CronScheduleBuilder {
    /// Starts with no scheduled jobs.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a durable cron schedule.
    #[must_use]
    pub fn schedule(mut self, schedule: CronSchedule) -> Self {
        self.schedules.push(schedule);
        self
    }

    /// Schedules periodic expiry of flash rows under a stable framework schedule ID.
    ///
    /// Use [`Self::build_with_registry`] to register [`PurgeExpiredFlash`] with the scheduler
    /// and workers, or [`Self::build`] when the shared registry already includes it.
    #[must_use]
    pub fn flash_purge(mut self, schedule_expr: ScheduleExpr) -> Self {
        self.flash_purge = true;
        self.schedule(CronSchedule::new(
            PurgeExpiredFlash::NAME,
            schedule_expr,
            |_| PurgeExpiredFlash,
        ))
    }

    /// Schedules periodic expiry of idempotency receipts under a stable framework schedule ID.
    ///
    /// Use [`Self::build_with_registry`] to register [`PurgeExpiredIdempotency`] with the
    /// scheduler and workers, or [`Self::build`] when the shared registry already includes it.
    #[must_use]
    pub fn idempotency_purge(mut self, schedule_expr: ScheduleExpr) -> Self {
        self.idempotency_purge = true;
        self.schedule(CronSchedule::new(
            PurgeExpiredIdempotency::NAME,
            schedule_expr,
            |_| PurgeExpiredIdempotency,
        ))
    }

    /// Returns whether idempotency receipt purging was scheduled.
    #[must_use]
    pub const fn has_idempotency_purge(&self) -> bool {
        self.idempotency_purge
    }

    /// Returns the schedules to pass to [`CronScheduler::new`].
    #[must_use]
    pub fn build(self) -> Vec<CronSchedule> {
        self.schedules
    }

    /// Checks every schedule against the jobs that will be installed at startup.
    pub fn validate_targets(&self, jobs: &JobRegistryBuilder) -> Result<()> {
        for schedule in &self.schedules {
            let (id, name, version) = schedule.target();
            let built_in = (self.flash_purge && id == TypeId::of::<PurgeExpiredFlash>())
                || (self.idempotency_purge && id == TypeId::of::<PurgeExpiredIdempotency>());
            if !built_in && !jobs.has_target(id, name, version) {
                return Err(schedule.unregistered_target());
            }
        }
        Ok(())
    }

    /// Builds the schedules and the registry to share with the scheduler and worker pools.
    ///
    /// Registers the framework jobs enabled by [`Self::flash_purge`] and [`Self::idempotency_purge`].
    pub fn build_with_registry(
        self,
        jobs: JobRegistryBuilder,
    ) -> Result<(Vec<CronSchedule>, JobRegistry)> {
        self.validate_targets(&jobs)?;
        let jobs = if self.flash_purge {
            jobs.register_on::<DefaultQueue, PurgeExpiredFlash>()
        } else {
            jobs
        };
        let jobs = if self.idempotency_purge {
            jobs.register_on::<DefaultQueue, PurgeExpiredIdempotency>()
        } else {
            jobs
        };
        Ok((self.schedules, jobs.build()?))
    }
}

/// Summary of one [`CronScheduler::tick_once`] pass across all registered schedules.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CronTickReport {
    /// Ticks committed atomically in this pass `(schedule_id, scheduled_for_utc, outbox_id)`.
    pub committed: Vec<(String, Timestamp, JobId)>,
    /// Number of due instants skipped (under `Skip`, `RunLatest`, or bounded `CatchUp`).
    pub skipped_count: usize,
    /// Number of ticks already committed by a racing scheduler (unique constraint winner).
    pub already_committed_count: usize,
}

/// Outcome of committing a single `(schedule_id, scheduled_for_utc)` tick transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SingleTickOutcome {
    /// Atomically inserted `CronTick`, enqueued `OutboxEntry`, and advanced `CronCursor`.
    Committed(JobId),
    /// A racing scheduler (or prior post-commit cancellation) already committed this exact
    /// `(schedule_id, scheduled_for_utc)` tick; zero duplicate job was enqueued.
    AlreadyCommitted,
}

/// Optional deterministic hook for testing cancellation before vs. after Toasty `COMMIT` dispatch
/// (`K25`, `docs/5-system.md` §5.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitPhase {
    /// Fired after all 3 writes (outbox + tick + cursor) succeeded inside the write transaction,
    /// immediately **before** `tx.commit()` is invoked.
    BeforeCommitDispatch,
}

/// Configuration for [`CronScheduler`].
#[derive(Debug, Clone)]
pub struct CronConfig {
    /// Unique identifier for this scheduler process instance (stored in `lease_owner`).
    pub owner_id: String,
    /// How long a scheduler lease lasts before another node may take over attempting ticks.
    pub lease_duration: SignedDuration,
    /// Poll interval for the scheduler background loop.
    pub poll_interval: Duration,
}

impl Default for CronConfig {
    fn default() -> Self {
        Self {
            owner_id: default_owner_id(),
            lease_duration: SignedDuration::from_secs(15),
            poll_interval: Duration::from_millis(250),
        }
    }
}

/// `scheduler-<pid>-<random>-<counter>`: the per-process random component (std `RandomState`
/// seed) keeps two containers that both run as PID 1 from colliding; the counter keeps
/// multiple configs within one process distinct.
fn default_owner_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(n);
    format!("scheduler-{}-{:016x}-{n}", std::process::id(), h.finish())
}

/// Durable cron scheduler persisting unique `(schedule_id, scheduled_for_utc)` ticks, outbox job
/// enqueues, and cursor advances atomically in one write transaction (`K25`).
#[derive(Clone)]
pub struct CronScheduler {
    db: toasty::Db,
    clock: Arc<dyn Clock>,
    registry: JobRegistry,
    schedules: Arc<Vec<CronSchedule>>,
    config: CronConfig,
}

impl std::fmt::Debug for CronScheduler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CronScheduler")
            .field("owner_id", &self.config.owner_id)
            .field("schedules", &self.schedules.len())
            .finish()
    }
}

impl CronScheduler {
    /// Builds a [`CronScheduler`] validating unique schedule IDs and positive lease duration.
    pub fn new<C: Clock>(
        db: toasty::Db,
        clock: C,
        registry: JobRegistry,
        schedules: Vec<CronSchedule>,
        config: CronConfig,
    ) -> Result<Self> {
        Self::from_shared_clock(db, Arc::new(clock), registry, schedules, config)
    }

    /// Builds a [`CronScheduler`] sharing an existing `Arc<dyn Clock>`.
    pub fn from_shared_clock(
        db: toasty::Db,
        clock: Arc<dyn Clock>,
        registry: JobRegistry,
        schedules: Vec<CronSchedule>,
        config: CronConfig,
    ) -> Result<Self> {
        if config.poll_interval.is_zero() {
            return Err(Error::msg("CronConfig::poll_interval must be positive"));
        }
        if config.lease_duration <= SignedDuration::ZERO {
            return Err(Error::msg("CronConfig::lease_duration must be positive"));
        }
        let mut seen = BTreeSet::new();
        for s in &schedules {
            if !seen.insert(s.id.as_str()) {
                return Err(Error::msg(format!("duplicate CronSchedule id `{}`", s.id)));
            }
        }
        for schedule in &schedules {
            let (id, name, version) = schedule.target();
            if registry
                .lookup(name, version)
                .is_none_or(|job| job.type_id != id)
            {
                return Err(schedule.unregistered_target());
            }
        }
        Ok(Self {
            db,
            clock,
            registry,
            schedules: Arc::new(schedules),
            config,
        })
    }

    /// Returns the schedules configured for this scheduler.
    pub fn schedules(&self) -> &[CronSchedule] {
        &self.schedules
    }

    /// Explicitly seeds (or resets) a schedule's persisted cursor row for deterministic fixtures.
    pub async fn seed_cursor(
        &self,
        schedule_id: &str,
        last_scheduled_for_utc: Timestamp,
    ) -> Result<()> {
        let mut db = self.db.clone();
        let mut tx = cadre_data::begin_write_raw(&mut db).await?;
        let now = self.clock.now_utc();
        upsert_cursor(
            &mut tx,
            schedule_id,
            last_scheduled_for_utc,
            &self.config.owner_id,
            now,
            self.config.lease_duration,
            false,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Reads the durable persisted cursor for `schedule_id`, if any.
    pub async fn load_cursor(&self, schedule_id: &str) -> Result<Option<CronCursor>> {
        let mut db = self.db.clone();
        let rows = CronCursor::filter(
            CronCursor::fields()
                .schedule_id()
                .eq(schedule_id.to_owned()),
        )
        .exec(&mut db)
        .await?;
        Ok(rows.into_iter().next())
    }

    /// Runs one deterministic evaluation pass across every registered schedule at `clock.now_utc()`.
    pub async fn tick_once(&self) -> Result<CronTickReport> {
        let mut report = CronTickReport::default();
        let now = self.clock.now_utc();
        for schedule in self.schedules.iter() {
            self.process_schedule(schedule, now, &mut report, &CancellationToken::new())
                .await?;
        }
        Ok(report)
    }

    /// Runs the background cron loop until `stop_starting` fires (stops starting new ticks while
    /// awaiting any in-flight tick commit until `force_cancel` fires at drain cutoff).
    pub async fn run(
        &self,
        stop_starting: CancellationToken,
        force_cancel: CancellationToken,
    ) -> Result<()> {
        loop {
            if stop_starting.is_cancelled() || force_cancel.is_cancelled() {
                debug!("cron scheduler stopping new ticks for shutdown drain");
                break;
            }

            let now = self.clock.now_utc();
            for schedule in self.schedules.iter() {
                if stop_starting.is_cancelled() || force_cancel.is_cancelled() {
                    break;
                }
                let mut report = CronTickReport::default();
                let res = tokio::select! {
                    biased;
                    () = force_cancel.cancelled() => {
                        warn!(schedule = %schedule.id, "cron tick cancelled at shutdown cutoff");
                        return Ok(());
                    }
                    r = self.process_schedule(schedule, now, &mut report, &stop_starting) => r,
                };
                if let Err(err) = res {
                    if find_toasty_error(&err).is_some_and(is_busy_or_locked) {
                        debug!(schedule = %schedule.id, "sqlite busy during cron tick; will retry");
                    } else {
                        warn!(
                            schedule = %schedule.id,
                            "cron schedule error: {}",
                            redacted_error_string(&err)
                        );
                    }
                }
            }

            tokio::select! {
                () = tokio::time::sleep(self.config.poll_interval) => {}
                () = stop_starting.cancelled() => break,
                () = force_cancel.cancelled() => break,
            }
        }
        Ok(())
    }

    async fn process_schedule(
        &self,
        schedule: &CronSchedule,
        now: Timestamp,
        report: &mut CronTickReport,
        stop_starting: &CancellationToken,
    ) -> Result<()> {
        // Attempt to acquire/renew the advisory schedule lease. Even if two schedulers race
        // across lease expiry, the unique `(schedule_id, scheduled_for_utc)` constraint guarantees
        // at most one committed tick.
        let cursor = self.load_cursor(&schedule.id).await?;
        if let Some(ref c) = cursor
            && let Some(ref owner) = c.lease_owner
            && owner != &self.config.owner_id
            && c.lease_until.is_some_and(|until| until > now)
        {
            return Ok(());
        }

        let Some(last_scheduled) = cursor.and_then(|c| c.last_scheduled_for_utc) else {
            // Brand-new schedule with no persisted cursor yet:
            // If `now` is itself an exact scheduled instant, commit it now; otherwise persist
            // cursor = `now` so the next tick fires at the first future instant `> now`.
            if schedule.expr.matches_exact(now)? {
                match self.commit_single_tick(schedule, now, now).await? {
                    SingleTickOutcome::Committed(id) => {
                        report.committed.push((schedule.id.clone(), now, id));
                    }
                    SingleTickOutcome::AlreadyCommitted => {
                        report.already_committed_count += 1;
                    }
                }
            } else {
                self.advance_cursor_skip(&schedule.id, now, now).await?;
            }
            return Ok(());
        };

        let (total, due) =
            schedule
                .expr
                .due_summary(last_scheduled, now, schedule.missed_policy)?;
        if total == 0 || due.is_empty() {
            return Ok(());
        }

        let is_missed = total > 1 || now.duration_since(due[0]) > schedule.misfire_grace;

        if !is_missed {
            // Single on-time tick: commit atomically regardless of missed-tick policy.
            let target = due[0];
            match self.commit_single_tick(schedule, target, now).await? {
                SingleTickOutcome::Committed(id) => {
                    report.committed.push((schedule.id.clone(), target, id));
                }
                SingleTickOutcome::AlreadyCommitted => {
                    report.already_committed_count += 1;
                }
            }
            return Ok(());
        }

        match schedule.missed_policy {
            MissedTickPolicy::Skip => {
                let skipped = total;
                info!(
                    schedule = %schedule.id,
                    skipped,
                    horizon = %now,
                    "skipping missed cron ticks per Skip policy"
                );
                self.advance_cursor_skip(&schedule.id, now, now).await?;
                report.skipped_count += skipped;
            }
            MissedTickPolicy::RunLatest => {
                let skipped = total.saturating_sub(1);
                let latest = *due.last().expect("due is non-empty");
                if skipped > 0 {
                    info!(
                        schedule = %schedule.id,
                        skipped,
                        running = %latest,
                        "running latest missed cron tick per RunLatest policy"
                    );
                }
                match self.commit_single_tick(schedule, latest, now).await? {
                    SingleTickOutcome::Committed(id) => {
                        report.committed.push((schedule.id.clone(), latest, id));
                    }
                    SingleTickOutcome::AlreadyCommitted => {
                        report.already_committed_count += 1;
                    }
                }
                report.skipped_count += skipped;
            }
            MissedTickPolicy::CatchUp { max } => {
                let max_usize = usize::try_from(max.get()).unwrap_or(usize::MAX);
                let skipped = total.saturating_sub(max_usize);
                if skipped > 0 {
                    warn!(
                        schedule = %schedule.id,
                        skipped,
                        max = max.get(),
                        "bounded CatchUp skipped oldest missed cron ticks"
                    );
                    report.skipped_count += skipped;
                }
                let to_run = &due[due.len().saturating_sub(max_usize)..];
                for &instant in to_run {
                    // Stop starting new ticks once shutdown drain begins (K25).
                    if stop_starting.is_cancelled() {
                        debug!(schedule = %schedule.id, "stop_starting fired; halting CatchUp");
                        break;
                    }
                    match self.commit_single_tick(schedule, instant, now).await? {
                        SingleTickOutcome::Committed(id) => {
                            report.committed.push((schedule.id.clone(), instant, id));
                        }
                        SingleTickOutcome::AlreadyCommitted => {
                            report.already_committed_count += 1;
                        }
                    }
                }
            }
        }

        Ok(())
    }

    /// Advances a skipped schedule while acquiring or renewing its lease.
    pub async fn advance_cursor_skip(
        &self,
        schedule_id: &str,
        horizon_utc: Timestamp,
        now: Timestamp,
    ) -> Result<()> {
        let mut db = self.db.clone();
        let mut tx = cadre_data::begin_write_raw(&mut db).await?;
        upsert_cursor(
            &mut tx,
            schedule_id,
            horizon_utc,
            &self.config.owner_id,
            now,
            self.config.lease_duration,
            true,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Commits a single atomic 3-part tick transaction `(CronTick + OutboxEntry + CronCursor)`.
    ///
    /// Exposed publicly for deterministic concurrency and shutdown-during-commit tests.
    pub async fn commit_single_tick(
        &self,
        schedule: &CronSchedule,
        scheduled_for_utc: Timestamp,
        now: Timestamp,
    ) -> Result<SingleTickOutcome> {
        self.commit_single_tick_with_hook(schedule, scheduled_for_utc, now, |_| async { Ok(()) })
            .await
    }

    /// Like [`commit_single_tick`](Self::commit_single_tick), invoking `before_commit` after all
    /// 3 writes succeed inside the open write transaction and immediately before `tx.commit()`.
    ///
    /// Allows tests to deterministically cancel/abort before `COMMIT` dispatch vs. after `COMMIT`
    /// dispatch onto Toasty's connection task (K25).
    pub async fn commit_single_tick_with_hook<F, Fut>(
        &self,
        schedule: &CronSchedule,
        scheduled_for_utc: Timestamp,
        now: Timestamp,
        before_commit: F,
    ) -> Result<SingleTickOutcome>
    where
        F: FnOnce(CommitPhase) -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        let mut db = cadre_data::DatabaseHandle::<PrimaryDb>::new(
            self.db.clone(),
            SharedClock(self.clock.clone()),
        );
        let mut tx = db.begin().await?;

        // 0. Inside the write transaction, re-read the cursor: a stale/delayed scheduler must
        //    not insert a tick at or below an already-advanced cursor, nor clobber the newer
        //    peer's lease.
        let current =
            CronCursor::filter(CronCursor::fields().schedule_id().eq(schedule.id.clone()))
                .exec(&mut tx)
                .await?
                .into_iter()
                .next();
        if current.is_some_and(|c| c.last_scheduled_for_utc >= Some(scheduled_for_utc)) {
            tx.rollback().await?;
            return Ok(SingleTickOutcome::AlreadyCommitted);
        }

        // 1. Enqueue the scheduled job inside the same write transaction.
        let outbox_id = (schedule.enqueue_job)(&self.registry, &mut tx, scheduled_for_utc).await?;

        // 2. Insert the unique `(schedule_id, scheduled_for_utc)` tick row.
        //    If another scheduler already committed this instant, UNIQUE violation rolls back
        //    the entire transaction (including the outbox row above!).
        let key = cron_tick_key(&schedule.id, scheduled_for_utc);
        let tick_res = CronTick::create()
            .tick_key(key)
            .schedule_id(schedule.id.clone())
            .scheduled_for_utc(scheduled_for_utc)
            .outbox_id(outbox_id)
            .created_at(now)
            .exec(&mut tx)
            .await;

        if let Err(err) = tick_res {
            if is_unique_violation(&err) {
                tx.rollback().await?;
                return Ok(SingleTickOutcome::AlreadyCommitted);
            }
            return Err(err.into());
        }

        // 3. Advance the durable persisted cursor monotonically in the same transaction.
        upsert_cursor(
            &mut tx,
            &schedule.id,
            scheduled_for_utc,
            &self.config.owner_id,
            now,
            self.config.lease_duration,
            true,
        )
        .await?;

        // Hook for deterministic pre-commit cancellation / barrier tests.
        before_commit(CommitPhase::BeforeCommitDispatch).await?;

        // 4. Atomic commit of (OutboxEntry + CronTick + CronCursor).
        tx.commit().await?;
        Ok(SingleTickOutcome::Committed(outbox_id))
    }
}

/// An active peer owns the durable schedule lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeaseLost;

impl std::fmt::Display for LeaseLost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cron schedule lease lost")
    }
}
impl std::error::Error for LeaseLost {}

pub(crate) async fn upsert_cursor(
    tx: &mut toasty::Transaction<'_>,
    schedule_id: &str,
    last_scheduled_for_utc: impl Into<Option<Timestamp>>,
    owner_id: &str,
    now: Timestamp,
    lease_duration: SignedDuration,
    monotonic: bool,
) -> Result<()> {
    let cap = SqlDialect::from_capability(tx.capability());
    let lease_until = now
        .checked_add(lease_duration)
        .map_err(|e| Error::msg(format!("cron lease_until overflow: {e}")))?;

    // `monotonic = false` (used only by `seed_cursor`) overwrites the cursor directly so
    // fixtures can reset it backward.
    let cursor_update = if monotonic {
        format!(
            "CASE \
               WHEN {CRON_CURSORS_TABLE_NAME}.last_scheduled_for_utc IS NULL \
                 OR excluded.last_scheduled_for_utc > {CRON_CURSORS_TABLE_NAME}.last_scheduled_for_utc \
               THEN excluded.last_scheduled_for_utc \
               ELSE {CRON_CURSORS_TABLE_NAME}.last_scheduled_for_utc \
             END"
        )
    } else {
        "excluded.last_scheduled_for_utc".to_owned()
    };
    // Lease-only claims insert a NULL horizon and preserve any existing cursor.
    let horizon = last_scheduled_for_utc.into();
    let value = if horizon.is_some() { "{5}" } else { "NULL" };
    let sql = render_sql(
        &cap,
        &format!(
            "INSERT INTO {CRON_CURSORS_TABLE_NAME} \
             (schedule_id, lease_owner, lease_until, updated_at, last_scheduled_for_utc) \
             VALUES ({{1}}, {{2}}, {{3}}, {{4}}, {value}) \
             ON CONFLICT(schedule_id) DO UPDATE SET \
               last_scheduled_for_utc = {cursor_update}, \
               lease_owner = excluded.lease_owner, \
               lease_until = excluded.lease_until, \
               updated_at = excluded.updated_at \
             WHERE {CRON_CURSORS_TABLE_NAME}.lease_owner = excluded.lease_owner \
                OR {CRON_CURSORS_TABLE_NAME}.lease_owner IS NULL \
                OR {CRON_CURSORS_TABLE_NAME}.lease_until IS NULL \
                OR {CRON_CURSORS_TABLE_NAME}.lease_until <= excluded.updated_at"
        ),
    )?;
    let mut statement = toasty::sql::statement(sql)
        .bind(schedule_id.to_owned())
        .bind(owner_id.to_owned())
        .bind(timestamp_bind_value(cap.native_timestamp, lease_until))
        .bind(timestamp_bind_value(cap.native_timestamp, now));
    if let Some(ts) = horizon {
        statement = statement.bind(timestamp_bind_value(cap.native_timestamp, ts));
    }
    let affected = statement.exec(tx).await?;
    if affected == 0 {
        return Err(LeaseLost.into());
    }
    Ok(())
}
