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

use crate::Runtime;

/// A snapshot of the routes and services registered on an application.
#[derive(Serialize, Debug, Clone)]
pub struct AppDescription {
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
}

/// A registered durable schedule and its missed-tick policy.
#[derive(Serialize, Debug, Clone)]
pub struct CronDescription {
    pub id: String,
    pub expression: String,
    pub missed_tick_policy: String,
}

impl Runtime {
    /// Reads the app's registered routes and services without performing I/O.
    pub fn describe(&self) -> AppDescription {
        AppDescription {
            routes: self.router().routes().map(RouteDescription::from).collect(),
            databases: self
                .database_names()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            queues: self.queue_descriptions.clone(),
            jobs: self
                .jobs()
                .registered_jobs()
                .into_iter()
                .map(|(name, version, queue)| JobDescription {
                    name: name.to_owned(),
                    version,
                    queue: queue.to_owned(),
                })
                .collect(),
            crons: self
                .cron_schedules
                .iter()
                .map(|schedule| CronDescription {
                    id: schedule.id().to_owned(),
                    expression: format!("{:?}", schedule.expr()),
                    missed_tick_policy: format!("{:?}", schedule.policy()),
                })
                .collect(),
        }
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
            writeln!(f, "  {}@v{} ({})", job.name, job.version, job.queue)?;
        }
        writeln!(f, "\nCrons ({})", self.crons.len())?;
        for cron in &self.crons {
            writeln!(
                f,
                "  {}  {} ({})",
                cron.id, cron.expression, cron.missed_tick_policy
            )?;
        }
        Ok(())
    }
}
