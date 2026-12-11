use std::{marker::PhantomData, num::NonZeroU32};

use crate::{CronPattern, CronSchedule, Job, MissedTickPolicy, Queue, ScheduleExpr};
use cadre_data::PrimaryDb;
use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use topcoat::{Error, Result};

/// Schedules whose payload factory produces the declaring job.
///
/// ```compile_fail,E0308
/// use cadre_jobs::{JobSchedules, PurgeExpiredFlash, PurgeExpiredIdempotency};
/// fn schedules(s: &mut JobSchedules<PurgeExpiredFlash>) {
///     s.every_minutes("purge", 15, |_| PurgeExpiredIdempotency);
/// }
/// ```
pub struct JobSchedules<'a, J> {
    schedules: &'a mut Schedules,
    marker: PhantomData<fn() -> J>,
}

impl<J: Job> JobSchedules<'_, J> {
    pub fn every_minutes(
        &mut self,
        id: impl Into<String>,
        mins: i64,
        make_job: impl Fn(Timestamp) -> J + Send + Sync + 'static,
    ) -> SchedulePolicy<'_> {
        self.schedules.add_minutes(id, mins, make_job)
    }

    pub fn every_seconds(
        &mut self,
        id: impl Into<String>,
        seconds: i64,
        make_job: impl Fn(Timestamp) -> J + Send + Sync + 'static,
    ) -> SchedulePolicy<'_> {
        self.schedules.add(
            id,
            ScheduleExpr::every(SignedDuration::from_secs(seconds)),
            make_job,
        )
    }

    pub fn daily_at(
        &mut self,
        id: impl Into<String>,
        hour: u8,
        minute: u8,
        second: u8,
        tz: &str,
        make_job: impl Fn(Timestamp) -> J + Send + Sync + 'static,
    ) -> SchedulePolicy<'_> {
        self.schedules.add(
            id,
            ScheduleExpr::daily_at(hour, minute, second, tz),
            make_job,
        )
    }

    pub fn cron(
        &mut self,
        id: impl Into<String>,
        expr: &str,
        tz: &str,
        make_job: impl Fn(Timestamp) -> J + Send + Sync + 'static,
    ) -> SchedulePolicy<'_> {
        self.schedules.add_cron(id, expr, tz, make_job)
    }
}

/// Checked schedule declarations. Input errors are collected during startup.
#[derive(Default)]
pub struct Schedules {
    entries: Vec<CronSchedule>,
    errors: Vec<String>,
}

impl Schedules {
    #[doc(hidden)]
    pub fn for_job<J: Job>(&mut self) {
        J::schedules(&mut JobSchedules {
            schedules: self,
            marker: PhantomData,
        });
    }

    #[doc(hidden)]
    pub fn into_parts(self) -> (Vec<CronSchedule>, Vec<String>) {
        (self.entries, self.errors)
    }

    /// Schedules a job on a positive whole-minute interval.
    pub fn every_minutes<J>(
        &mut self,
        id: impl Into<String>,
        mins: i64,
        make_job: impl Fn(Timestamp) -> J + Send + Sync + 'static,
    ) -> SchedulePolicy<'_>
    where
        J: Job<Queue: Queue<Db = PrimaryDb>>,
    {
        self.add_minutes(id, mins, make_job)
    }

    fn add_minutes<J: Job>(
        &mut self,
        id: impl Into<String>,
        mins: i64,
        make_job: impl Fn(Timestamp) -> J + Send + Sync + 'static,
    ) -> SchedulePolicy<'_> {
        let expr = mins
            .checked_mul(60)
            .ok_or_else(|| Error::msg("minute interval is out of range"))
            .and_then(|seconds| ScheduleExpr::every(SignedDuration::from_secs(seconds)));
        self.add(id, expr, make_job)
    }

    /// Schedules a job with a five-field cron expression and an IANA timezone.
    pub fn cron<J>(
        &mut self,
        id: impl Into<String>,
        expr: &str,
        tz: &str,
        make_job: impl Fn(Timestamp) -> J + Send + Sync + 'static,
    ) -> SchedulePolicy<'_>
    where
        J: Job<Queue: Queue<Db = PrimaryDb>>,
    {
        self.add_cron(id, expr, tz, make_job)
    }

    fn add_cron<J: Job>(
        &mut self,
        id: impl Into<String>,
        expr: &str,
        tz: &str,
        make_job: impl Fn(Timestamp) -> J + Send + Sync + 'static,
    ) -> SchedulePolicy<'_> {
        let id = id.into();
        let pattern = CronPattern::parse(expr);
        let zone = TimeZone::get(tz);
        if let Err(error) = &zone {
            self.errors.push(format!(
                "cron schedule `{id}`: unknown IANA timezone `{tz}`: {error}"
            ));
        }
        let expr = pattern.map(|pattern| zone.ok().map(|tz| ScheduleExpr::Cron { pattern, tz }));
        self.add_checked(id, expr, make_job)
    }

    fn add<J>(
        &mut self,
        id: impl Into<String>,
        expr: Result<ScheduleExpr>,
        make_job: impl Fn(Timestamp) -> J + Send + Sync + 'static,
    ) -> SchedulePolicy<'_>
    where
        J: Job,
    {
        self.add_checked(id.into(), expr.map(Some), make_job)
    }

    fn add_checked<J>(
        &mut self,
        id: String,
        expr: Result<Option<ScheduleExpr>>,
        make_job: impl Fn(Timestamp) -> J + Send + Sync + 'static,
    ) -> SchedulePolicy<'_>
    where
        J: Job,
    {
        let valid_id = !id.trim().is_empty();
        if !valid_id {
            self.errors
                .push("cron schedule id must not be empty".into());
        }
        let index = match expr {
            Ok(Some(expr)) if valid_id => {
                let index = self.entries.len();
                self.entries.push(CronSchedule::for_registered_job(
                    id.clone(),
                    expr,
                    move |ts| (make_job(ts), Default::default()),
                ));
                Some(index)
            }
            Err(error) => {
                self.errors.push(format!("cron schedule `{id}`: {error}"));
                None
            }
            Ok(_) => None,
        };
        SchedulePolicy {
            schedules: self,
            id,
            index,
        }
    }
}

/// Sets the missed-tick policy for a schedule.
pub struct SchedulePolicy<'a> {
    schedules: &'a mut Schedules,
    id: String,
    index: Option<usize>,
}

impl SchedulePolicy<'_> {
    pub fn skip_missed(self) {
        self.set(MissedTickPolicy::Skip);
    }

    pub fn run_latest(self) {
        self.set(MissedTickPolicy::RunLatest);
    }

    pub fn catch_up(self, max: u32) {
        match NonZeroU32::new(max) {
            Some(max) => self.set(MissedTickPolicy::CatchUp { max }),
            None => self.schedules.errors.push(format!(
                "cron schedule `{}`: catch_up max must be positive",
                self.id
            )),
        }
    }

    fn set(self, policy: MissedTickPolicy) {
        if let Some(index) = self.index {
            let schedule = &mut self.schedules.entries[index];
            *schedule = schedule.clone().missed_policy(policy);
        }
    }
}
