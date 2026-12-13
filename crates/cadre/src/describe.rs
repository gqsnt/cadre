//! Structured inventory of a built Cadre application.

use std::fmt;

use cadre_auth::{Access, Guard, RoutePolicy};
use cadre_core::{Format, LeafSecurityClass};
use cadre_http::{
    BodyLimitBytes, CorsPolicy, PreAuthRateLimit, RateLimit, RouteRateLimit, WebhookResolver,
    WebhookVerifier,
};
use serde::Serialize;
use topcoat::router::{Methods, RegisteredRoute};

use crate::{CronSchedule, JobRegistry, MissedTickPolicy, Profile, Runtime, ScheduleExpr};

#[derive(Serialize, Debug, Clone)]
pub struct ServiceDescription {
    pub name: &'static str,
    pub dependencies: Vec<&'static str>,
}

#[derive(Serialize, Debug, Clone)]
pub struct AuthDescription {
    pub mode: &'static str,
    pub delegated: bool,
}

impl Default for AuthDescription {
    fn default() -> Self {
        Self {
            mode: "none",
            delegated: false,
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct Metadata {
    pub jobs: Vec<JobDescription>,
    pub services: Vec<ServiceDescription>,
    pub limits: Vec<LimitDescription>,
    pub routines: Vec<RoutineDescription>,
    pub auth: AuthDescription,
    pub extensions: Vec<&'static str>,
}

/// A snapshot of the routes and services registered on an application.
#[derive(Serialize, Debug, Clone)]
pub struct AppDescription {
    pub profile: &'static str,
    pub primary_database: &'static str,
    pub services: Vec<ServiceDescription>,
    pub limits: Vec<LimitDescription>,
    pub routines: Vec<RoutineDescription>,
    pub auth: AuthDescription,
    pub extensions: Vec<&'static str>,
    /// Route trees whose factory needs a service and can only run during application startup.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub runtime_route_trees: Vec<&'static str>,
    pub routes: Vec<RouteDescription>,
    pub databases: Vec<String>,
    pub queues: Vec<QueueDescription>,
    pub jobs: Vec<JobDescription>,
    pub crons: Vec<CronDescription>,
}

/// Public path, methods, and attached policy of a registered route.
#[derive(Serialize, Debug, Clone)]
pub struct RouteDescription {
    /// Comma-separated HTTP methods, or `*` for any method.
    pub method: String,
    pub path: String,
    pub guard: Option<&'static str>,
    pub access: Option<&'static str>,
    pub security_class: Option<&'static str>,
    pub format: Option<&'static str>,
    pub rate_limit: Option<String>,
    pub body_limit_bytes: Option<usize>,
    pub cors_origins: Vec<String>,
    pub webhook: bool,
}

/// A named queue and its worker concurrency.
#[derive(Serialize, Debug, Clone)]
pub struct QueueDescription {
    pub name: String,
    pub concurrency: usize,
}

/// A registered job revision and its queue.
#[derive(Serialize, Debug, Clone)]
pub struct JobDescription {
    pub name: String,
    pub version: u32,
    pub queue: String,
    pub cap: Option<usize>,
    pub limit: Option<&'static str>,
    pub priority: &'static str,
    pub execution: &'static str,
}

#[derive(Serialize, Debug, Clone)]
pub struct LimitDescription {
    pub name: &'static str,
    pub max: usize,
    pub scope: &'static str,
}

#[derive(Serialize, Debug, Clone)]
pub struct RoutineDescription {
    pub name: &'static str,
    pub lease: &'static str,
    pub cursor: String,
    pub cadence: String,
    /// Installed automatically by the framework.
    pub housekeeping: bool,
    pub lease_duration_secs: u64,
    pub enabled: bool,
}

/// A registered durable schedule and its missed-tick policy.
#[derive(Serialize, Debug, Clone)]
pub struct CronDescription {
    pub id: String,
    pub job: &'static str,
    pub version: u32,
    pub expression: ScheduleDescription,
    pub missed_tick_policy: PolicyDescription,
}

#[derive(Serialize, Debug, Clone)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleDescription {
    Every {
        interval: String,
        anchor_utc: String,
    },
    DailyAt {
        hour: u8,
        minute: u8,
        second: u8,
        timezone: String,
    },
    Cron {
        pattern: String,
        timezone: String,
    },
}

#[derive(Serialize, Debug, Clone)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PolicyDescription {
    Skip,
    RunLatest,
    CatchUp { max: u32 },
}

impl From<&CronSchedule> for CronDescription {
    fn from(schedule: &CronSchedule) -> Self {
        let (_, job, version) = schedule.target();
        let expression = match schedule.expr() {
            ScheduleExpr::Every {
                interval,
                anchor_utc,
            } => ScheduleDescription::Every {
                interval: interval.to_string(),
                anchor_utc: anchor_utc.to_string(),
            },
            ScheduleExpr::DailyAt {
                hour,
                minute,
                second,
                tz,
            } => ScheduleDescription::DailyAt {
                hour: *hour,
                minute: *minute,
                second: *second,
                timezone: jiff::fmt::temporal::DateTimePrinter::new()
                    .time_zone_to_string(tz)
                    .unwrap_or_else(|_| "unnamed".into()),
            },
            ScheduleExpr::Cron { pattern, tz } => ScheduleDescription::Cron {
                pattern: pattern.to_string(),
                timezone: jiff::fmt::temporal::DateTimePrinter::new()
                    .time_zone_to_string(tz)
                    .unwrap_or_else(|_| "unnamed".into()),
            },
        };
        let missed_tick_policy = match schedule.policy() {
            MissedTickPolicy::Skip => PolicyDescription::Skip,
            MissedTickPolicy::RunLatest => PolicyDescription::RunLatest,
            MissedTickPolicy::CatchUp { max } => PolicyDescription::CatchUp { max: max.get() },
        };
        Self {
            id: schedule.id().into(),
            job,
            version,
            expression,
            missed_tick_policy,
        }
    }
}

impl AppDescription {
    pub(crate) fn assemble(
        profile: Profile,
        metadata: Metadata,
        router: &crate::Router,
        mut databases: Vec<String>,
        mut queues: Vec<QueueDescription>,
        jobs: &JobRegistry,
        schedules: &[CronSchedule],
    ) -> Self {
        let mut routes: Vec<_> = router.routes().map(RouteDescription::from).collect();
        routes.sort_by(|a, b| (&a.path, &a.method).cmp(&(&b.path, &b.method)));
        databases.sort();
        queues.sort_by(|a, b| a.name.cmp(&b.name));
        let mut crons: Vec<_> = schedules.iter().map(CronDescription::from).collect();
        crons.sort_by(|a, b| a.id.cmp(&b.id));
        Self {
            profile: match profile {
                Profile::Development => "development",
                Profile::Test => "test",
                Profile::Production => "production",
            },
            primary_database: "main",
            auth: metadata.auth,
            extensions: metadata.extensions,
            services: metadata.services,
            limits: metadata.limits,
            routines: metadata.routines,
            runtime_route_trees: Vec::new(),
            routes,
            databases,
            queues,
            crons,
            jobs: jobs
                .registered_jobs()
                .into_iter()
                .map(|(name, version, queue)| {
                    metadata
                        .jobs
                        .iter()
                        .find(|j| j.name == name && j.version == version)
                        .cloned()
                        .unwrap_or(JobDescription {
                            name: name.into(),
                            version,
                            queue: queue.into(),
                            cap: None,
                            limit: None,
                            priority: "normal",
                            execution: "async",
                        })
                })
                .collect(),
        }
    }

    pub(crate) fn write_to(&self, json: bool, mut out: impl std::io::Write) -> crate::Result<()> {
        if json {
            serde_json::to_writer_pretty(&mut out, self)?;
            writeln!(out)?;
        } else {
            write!(out, "{self}")?;
        }
        Ok(())
    }
}

impl Runtime {
    pub fn describe(&self) -> AppDescription {
        AppDescription::assemble(
            self.profile(),
            self.metadata.clone(),
            self.router(),
            self.database_names()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            self.queue_descriptions.clone(),
            self.jobs(),
            &self.cron_schedules,
        )
    }
}

impl From<RegisteredRoute<'_>> for RouteDescription {
    fn from(route: RegisteredRoute<'_>) -> Self {
        let context = route.context();
        let method = match route.methods() {
            Methods::Any => "*".to_owned(),
            Methods::Only(methods) => methods
                .iter()
                .map(|method| method.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        };
        let policy = context.get::<RoutePolicy>();
        let guard = policy.map(|policy| match policy.guard() {
            Guard::None => "none",
            Guard::Session => "session",
            Guard::Bearer => "bearer",
        });
        let access = policy.map(|policy| match policy.access() {
            Access::Public => "public",
            Access::Authenticated => "authenticated",
            Access::Tenant(_) => "tenant",
            Access::SignedUrl { .. } => "signed_url",
        });
        let security_class = context.get::<LeafSecurityClass>().map(|class| match class {
            LeafSecurityClass::Public => "public",
            LeafSecurityClass::Authenticated => "authenticated",
            LeafSecurityClass::Signed => "signed",
        });
        let format = context.get::<Format>().map(|format| match format {
            Format::Html => "html",
            Format::Json => "json",
        });
        let rate_limit = context
            .get::<RouteRateLimit>()
            .map(|limit| &limit.policy)
            .or_else(|| context.get::<RateLimit>())
            .map(RateLimit::summary);
        let rate_limit = match context.get::<PreAuthRateLimit>() {
            Some(limit) => {
                let pre_auth = format!("pre-auth {}", limit.policy.summary());
                Some(match rate_limit {
                    Some(rate_limit) => format!("{pre_auth}; {rate_limit}"),
                    None => pre_auth,
                })
            }
            None => rate_limit,
        };
        let path = route.path().as_str();
        Self {
            method,
            path: if path.is_empty() { "/" } else { path }.to_owned(),
            guard,
            access,
            security_class,
            format,
            rate_limit,
            body_limit_bytes: context.get::<BodyLimitBytes>().map(|bytes| bytes.0),
            cors_origins: context
                .get::<CorsPolicy>()
                .map_or_else(Vec::new, |policy| policy.allowed_origins().to_vec()),
            webhook: context.get::<WebhookVerifier>().is_some()
                || context.get::<WebhookResolver>().is_some(),
        }
    }
}

impl fmt::Display for AppDescription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let headers = [
            "METHOD",
            "PATH",
            "GUARD",
            "ACCESS",
            "CLASS",
            "FORMAT",
            "LIMIT",
            "BODY",
            "CORS/WEBHOOK",
        ];
        let rows: Vec<_> = self
            .routes
            .iter()
            .map(|route| {
                let cors = route.cors_origins.join(", ");
                let integration = match (cors.is_empty(), route.webhook) {
                    (true, false) => "-".to_owned(),
                    (true, true) => "webhook".to_owned(),
                    (false, false) => cors,
                    (false, true) => format!("{cors}; webhook"),
                };
                [
                    route.method.clone(),
                    route.path.clone(),
                    route.guard.unwrap_or("-").to_owned(),
                    route.access.unwrap_or("-").to_owned(),
                    route.security_class.unwrap_or("-").to_owned(),
                    route.format.unwrap_or("-").to_owned(),
                    route.rate_limit.as_deref().unwrap_or("-").to_owned(),
                    route
                        .body_limit_bytes
                        .map_or_else(|| "-".to_owned(), |bytes| bytes.to_string()),
                    integration,
                ]
            })
            .collect();

        let mut widths = headers.map(str::len);
        for row in &rows {
            for (width, cell) in widths.iter_mut().zip(row) {
                *width = (*width).max(cell.chars().count());
            }
        }
        for row in std::iter::once(headers)
            .chain(rows.iter().map(|row| row.each_ref().map(String::as_str)))
        {
            for (index, (cell, width)) in row.into_iter().zip(widths).enumerate() {
                if index + 1 == widths.len() {
                    writeln!(f, "{cell}")?;
                } else {
                    write!(f, "{cell:<width$}  ")?;
                }
            }
        }

        for name in &self.runtime_route_trees {
            writeln!(f, "Routes available at runtime: {name}")?;
        }
        writeln!(f, "\nProfile: {}", self.profile)?;
        writeln!(f, "Primary database: {}", self.primary_database)?;
        writeln!(
            f,
            "Auth: {} (delegated: {})",
            self.auth.mode, self.auth.delegated
        )?;
        for service in &self.services {
            writeln!(
                f,
                "Service: {} (dependencies: {})",
                service.name,
                service.dependencies.join(", ")
            )?;
        }
        for extension in &self.extensions {
            writeln!(f, "Extension: {extension}")?;
        }
        writeln!(f, "\nDatabases ({})", self.databases.len())?;
        for database in &self.databases {
            writeln!(f, "  {database}")?;
        }
        writeln!(f, "\nQueues ({})", self.queues.len())?;
        for queue in &self.queues {
            writeln!(f, "  {} (concurrency {})", queue.name, queue.concurrency)?;
        }
        writeln!(f, "\nJobs ({})", self.jobs.len())?;
        for job in &self.jobs {
            writeln!(
                f,
                "  {}@v{} ({}) cap {:?} limit {} priority {} execution {}",
                job.name,
                job.version,
                job.queue,
                job.cap,
                job.limit.unwrap_or("-"),
                job.priority,
                job.execution
            )?;
        }
        writeln!(f, "\nLimits ({})", self.limits.len())?;
        for l in &self.limits {
            writeln!(f, "  {} max {} scope {}", l.name, l.max, l.scope)?;
        }
        writeln!(f, "\nRoutines ({})", self.routines.len())?;
        for r in &self.routines {
            writeln!(
                f,
                "  {} lease {} cursor {} cadence {} enabled {}{}",
                r.name,
                r.lease,
                r.cursor,
                r.cadence,
                r.enabled,
                if r.housekeeping {
                    " (framework housekeeping)"
                } else {
                    ""
                }
            )?;
        }
        writeln!(f, "\nCrons ({})", self.crons.len())?;
        for cron in &self.crons {
            writeln!(
                f,
                "  {}  {}@v{} {} ({})",
                cron.id,
                cron.job,
                cron.version,
                serde_json::to_value(&cron.expression).map_err(|_| fmt::Error)?,
                serde_json::to_value(&cron.missed_tick_policy).map_err(|_| fmt::Error)?
            )?;
        }
        Ok(())
    }
}
