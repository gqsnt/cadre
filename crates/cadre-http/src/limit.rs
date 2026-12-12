use std::{
    borrow::Borrow,
    collections::{BTreeSet, HashMap},
    fmt,
    future::Future,
    net::{IpAddr, Ipv6Addr},
    num::{NonZeroU32, NonZeroU64},
    pin::Pin,
    sync::{Arc, Mutex},
};

use cadre_core::{Clock, RateLimitSubject};
use cadre_route::{MethodMarker, PageBinding, Params, RouteBinding};
use topcoat::{
    Error, Result,
    context::{Cx, try_context},
    router::{Body, Layer, LayerFuture, Next, Path, error::too_many_requests, request::client_ip},
};

const NANOS_PER_SEC: u128 = 1_000_000_000;
const NANOS_PER_MIN: u128 = 60 * NANOS_PER_SEC;
const DEFAULT_MAX_BUCKETS: usize = 65_536;

/// The request identity a quota is charged to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitKey {
    Ip,
    UserOrIp,
    ApiToken,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Quota {
    per_min: NonZeroU32,
    burst: NonZeroU32,
    key: LimitKey,
}

/// One or more quotas that must all admit the request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RateLimit(Vec<Quota>);

impl RateLimit {
    pub fn per_min(per_min: NonZeroU32) -> Self {
        Self(vec![Quota {
            per_min,
            burst: NonZeroU32::MIN,
            key: LimitKey::Ip,
        }])
    }

    /// Sets the burst size for each quota in this policy.
    #[must_use]
    pub fn burst(mut self, count: NonZeroU32) -> Self {
        for quota in &mut self.0 {
            quota.burst = count;
        }
        self
    }

    /// Sets the subject key for each quota in this policy.
    #[must_use]
    pub fn by(mut self, key: LimitKey) -> Self {
        for quota in &mut self.0 {
            quota.key = key;
        }
        self
    }

    /// Combines quotas in declaration order into one atomic admission check.
    pub fn both(mut first: Self, second: Self) -> Self {
        first.0.extend(second.0);
        first
    }

    /// Describes the rate, burst and subject of each quota in declaration order.
    pub fn summary(&self) -> String {
        self.0
            .iter()
            .map(|quota| {
                let key = match quota.key {
                    LimitKey::Ip => "IP",
                    LimitKey::UserOrIp => "user or IP",
                    LimitKey::ApiToken => "API token",
                };
                format!("{}/min by {key} (burst {})", quota.per_min, quota.burst)
            })
            .collect::<Vec<_>>()
            .join(" + ")
    }
}

/// A resolved quota submitted to a limiter backend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BucketCheck {
    pub bucket_key: String,
    pub per_min: NonZeroU32,
    pub burst: NonZeroU32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitDecision {
    Allowed,
    Denied { retry_after_secs: NonZeroU64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RateLimiterError {
    BackendUnavailable(String),
}

impl fmt::Display for RateLimiterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BackendUnavailable(message) => write!(f, "rate limiter unavailable: {message}"),
        }
    }
}

impl std::error::Error for RateLimiterError {}

/// The asynchronous admission decision for a group of buckets.
pub type LimitFuture<'a> =
    Pin<Box<dyn Future<Output = std::result::Result<LimitDecision, RateLimiterError>> + Send + 'a>>;

/// Checks a group of buckets atomically. A denial must leave all buckets undebited.
pub trait RateLimiter: Send + Sync {
    fn check_many(&self, checks: &[BucketCheck]) -> LimitFuture<'_>;
}

/// In-memory GCRA limiter. Clones share a bounded bucket table.
#[derive(Clone)]
pub struct LocalRateLimiter {
    clock: Arc<dyn Clock>,
    buckets: Arc<Mutex<BucketTable>>,
    max_buckets: usize,
}

#[derive(Default)]
struct BucketTable {
    tat_by_key: HashMap<Arc<str>, u128>,
    // Sort by theoretical arrival time (TAT) for expiration and saturation retries.
    by_tat: BTreeSet<(u128, Arc<str>)>,
}

impl BucketTable {
    fn set(&mut self, key: &str, tat: u128) {
        let key = if let Some((key, previous)) = self.tat_by_key.remove_entry(key) {
            self.by_tat.remove(&(previous, Arc::clone(&key)));
            key
        } else {
            Arc::from(key)
        };
        self.by_tat.insert((tat, Arc::clone(&key)));
        self.tat_by_key.insert(key, tat);
    }

    fn sweep_expired(&mut self, now: u128) {
        while let Some((_, key)) = self.by_tat.first().filter(|(tat, _)| *tat <= now) {
            self.tat_by_key.remove(key);
            self.by_tat.pop_first();
        }
    }
}

fn deny_for(wait_nanos: u128) -> LimitDecision {
    let seconds = u64::try_from(wait_nanos.div_ceil(NANOS_PER_SEC))
        .expect("GCRA wait is bounded by the maximum burst times one minute");
    LimitDecision::Denied {
        retry_after_secs: NonZeroU64::new(seconds).expect("positive wait rounds up"),
    }
}

impl LocalRateLimiter {
    /// Creates a limiter with room for 65,536 buckets.
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self::with_max_buckets(clock, DEFAULT_MAX_BUCKETS)
    }

    /// Creates a limiter with the given capacity, clamped to at least one bucket.
    pub fn with_max_buckets(clock: Arc<dyn Clock>, max_buckets: usize) -> Self {
        Self {
            clock,
            buckets: Arc::new(Mutex::new(BucketTable::default())),
            max_buckets: max_buckets.max(1),
        }
    }
}

impl RateLimiter for LocalRateLimiter {
    fn check_many(&self, checks: &[BucketCheck]) -> LimitFuture<'_> {
        let checks = checks.to_vec();
        Box::pin(async move {
            let mut table = self.buckets.lock().map_err(|_| {
                RateLimiterError::BackendUnavailable("local bucket table lock poisoned".into())
            })?;
            let now = self.clock.monotonic().as_nanos();
            let mut pending = HashMap::with_capacity(checks.len());
            let mut max_wait = 0;

            for check in &checks {
                let key = check.bucket_key.as_str();
                let tat = pending
                    .get(key)
                    .or_else(|| table.tat_by_key.get(key))
                    .copied()
                    .unwrap_or(now);
                let interval = NANOS_PER_MIN / u128::from(check.per_min.get());
                let tolerance = u128::from(check.burst.get() - 1) * interval;
                let allow_at = tat.saturating_sub(tolerance);
                if now < allow_at {
                    max_wait = max_wait.max(allow_at - now);
                } else {
                    pending.insert(key, tat.max(now) + interval);
                }
            }

            if max_wait > 0 {
                return Ok(deny_for(max_wait));
            }

            let exceeds_capacity = |table: &BucketTable| {
                let available = self.max_buckets - table.tat_by_key.len();
                pending
                    .keys()
                    .filter(|&&key| !table.tat_by_key.contains_key(key))
                    .count()
                    > available
            };
            if exceeds_capacity(&table) {
                table.sweep_expired(now);
                if exceeds_capacity(&table) {
                    // An oversized batch can exceed capacity even with an empty table.
                    let wait = table.by_tat.first().map_or(1, |(tat, _)| tat - now);
                    return Ok(deny_for(wait));
                }
            }

            for (key, tat) in pending {
                table.set(key, tat);
            }
            Ok(LimitDecision::Allowed)
        })
    }
}

/// A route quota enforced after authentication.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteRateLimit {
    pub bucket: &'static str,
    pub policy: RateLimit,
}

/// A route quota enforced against the client IP before authentication.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreAuthRateLimit {
    pub bucket: &'static str,
    pub policy: RateLimit,
}

/// Attaches rate-limit metadata to a Cadre route or page.
pub trait RouteLimitExt: Sized {
    #[must_use]
    fn rate_limited(self, bucket: &'static str, policy: RateLimit) -> Self;

    #[must_use]
    fn pre_auth_rate_limited(self, bucket: &'static str, policy: RateLimit) -> Self;
}

impl<M: MethodMarker, P: Params, S: Clone + Send + Sync + 'static, N: cadre_core::List>
    RouteLimitExt for RouteBinding<M, P, S, N>
{
    fn rate_limited(self, bucket: &'static str, policy: RateLimit) -> Self {
        self.with(RouteRateLimit { bucket, policy })
    }

    fn pre_auth_rate_limited(self, bucket: &'static str, policy: RateLimit) -> Self {
        self.with(PreAuthRateLimit { bucket, policy })
    }
}

impl<P: Params, S: Clone + Send + Sync + 'static, N: cadre_core::List> RouteLimitExt
    for PageBinding<P, S, N>
{
    fn rate_limited(self, bucket: &'static str, policy: RateLimit) -> Self {
        self.with(RouteRateLimit { bucket, policy })
    }

    fn pre_auth_rate_limited(self, bucket: &'static str, policy: RateLimit) -> Self {
        self.with(PreAuthRateLimit { bucket, policy })
    }
}

/// Enforces route quotas. Register it before the auth layer to see the resolved subject.
#[derive(Clone)]
pub struct LimitLayer {
    limiter: Arc<dyn RateLimiter>,
}

impl LimitLayer {
    pub fn new(limiter: Arc<dyn RateLimiter>) -> Self {
        Self { limiter }
    }
}

impl Layer for LimitLayer {
    fn path(&self) -> Option<&Path> {
        Some(Path::ROOT)
    }

    fn handle<'a>(&'a self, cx: &'a Cx, body: Body, next: Next<'a>) -> LayerFuture<'a> {
        Box::pin(async move {
            if let Some(limit) = try_context::<RouteRateLimit>(cx) {
                check_rate_limit(cx, self.limiter.as_ref(), limit.bucket, &limit.policy).await?;
            }
            next.run(cx, body).await
        })
    }
}

/// Enforces pre-auth quotas using only the trusted client IP.
/// Register it after the auth layer so a rejection skips authentication.
#[derive(Clone)]
pub struct PreAuthLimitLayer {
    limiter: Arc<dyn RateLimiter>,
}

impl PreAuthLimitLayer {
    pub fn new(limiter: Arc<dyn RateLimiter>) -> Self {
        Self { limiter }
    }
}

impl Layer for PreAuthLimitLayer {
    fn path(&self) -> Option<&Path> {
        Some(Path::ROOT)
    }

    fn handle<'a>(&'a self, cx: &'a Cx, body: Body, next: Next<'a>) -> LayerFuture<'a> {
        Box::pin(async move {
            if let Some(limit) = try_context::<PreAuthRateLimit>(cx) {
                enforce(cx, self.limiter.as_ref(), limit.bucket, &limit.policy, true).await?;
            }
            next.run(cx, body).await
        })
    }
}

/// Enforces an explicit quota using the resolved request identity.
pub async fn check_rate_limit(
    cx: &Cx,
    limiter: &dyn RateLimiter,
    bucket: &str,
    policy: impl Borrow<RateLimit>,
) -> Result<()> {
    enforce(cx, limiter, bucket, policy.borrow(), false).await
}

async fn enforce(
    cx: &Cx,
    limiter: &dyn RateLimiter,
    bucket: &str,
    policy: &RateLimit,
    pre_auth: bool,
) -> Result<()> {
    let subject = try_context::<RateLimitSubject>(cx);
    let ip = client_ip(cx);
    let ip_key = || {
        ip.map(|ip| {
            let identity = match ip {
                IpAddr::V6(ip) if !ip.is_loopback() => {
                    let [a, b, c, d, ..] = ip.segments();
                    let prefix = Ipv6Addr::new(a, b, c, d, 0, 0, 0, 0);
                    format!("{prefix}/64")
                }
                _ => ip.to_string(),
            };
            ("ip", identity)
        })
    };
    let mut checks = Vec::with_capacity(policy.0.len());
    for (index, quota) in policy.0.iter().enumerate() {
        let key = if pre_auth { LimitKey::Ip } else { quota.key };
        let (kind, identity) = match key {
            LimitKey::Ip => ip_key(),
            LimitKey::UserOrIp => subject
                .and_then(|subject| subject.user_id.as_ref())
                .map(|id| ("user", id.clone()))
                .or_else(ip_key),
            LimitKey::ApiToken => subject
                .and_then(|subject| subject.api_token_hash.as_ref())
                .map(|hash| ("token", hash.clone())),
        }
        .ok_or_else(|| Error::msg(format!("missing request identity for {key:?} rate limit")))?;

        let stage = if pre_auth { "pre-auth" } else { "route" };
        // Length-prefix the application bucket so separator characters cannot cause collisions.
        let bucket_key = format!(
            "{stage}:{}:{bucket}:{index}:{kind}:{identity}",
            bucket.len()
        );
        checks.push(BucketCheck {
            bucket_key,
            per_min: quota.per_min,
            burst: quota.burst,
        });
    }

    match limiter.check_many(&checks).await.map_err(Error::from)? {
        LimitDecision::Allowed => Ok(()),
        LimitDecision::Denied { retry_after_secs } => {
            Err(too_many_requests(retry_after_secs.get()).into())
        }
    }
}
