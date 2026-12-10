//! Bounded Argon2id hashing and verification for stored password credentials.

use std::{fmt, sync::Arc, time::Duration};

use argon2::{
    Algorithm, Argon2, Params, Version,
    password_hash::{
        Error as PhcError, PasswordHash, PasswordHasher as _, PasswordVerifier, Salt, SaltString,
    },
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

const DUMMY_PASSWORD: &[u8] = b"cadre-auth dummy password";

/// Argon2id cost and the admission policy shared by all clones of a hasher.
#[derive(Clone, Debug)]
pub struct PasswordHasherConfig {
    pub m_cost_kib: u32,
    pub t_cost: u32,
    pub p_cost: u32,
    pub max_concurrent: usize,
    pub acquire_timeout: Duration,
    pub retry_after_secs: u64,
}

impl Default for PasswordHasherConfig {
    fn default() -> Self {
        Self {
            m_cost_kib: 19_456,
            t_cost: 2,
            p_cost: 1,
            max_concurrent: 4,
            acquire_timeout: Duration::from_millis(50),
            retry_after_secs: 1,
        }
    }
}

impl PasswordHasherConfig {
    /// Low-cost configuration for tests with immediate rejection on saturation.
    #[must_use]
    pub const fn fast_for_test() -> Self {
        Self {
            m_cost_kib: 32,
            t_cost: 1,
            p_cost: 1,
            max_concurrent: 4,
            acquire_timeout: Duration::ZERO,
            retry_after_secs: 1,
        }
    }

    #[must_use]
    pub const fn with_max_concurrent(mut self, max_concurrent: usize) -> Self {
        self.max_concurrent = max_concurrent;
        self
    }

    #[must_use]
    pub const fn with_acquire_timeout(mut self, acquire_timeout: Duration) -> Self {
        self.acquire_timeout = acquire_timeout;
        self
    }

    #[must_use]
    pub const fn with_retry_after_secs(mut self, retry_after_secs: u64) -> Self {
        self.retry_after_secs = retry_after_secs;
        self
    }

    #[must_use]
    pub const fn with_params(mut self, m_cost_kib: u32, t_cost: u32, p_cost: u32) -> Self {
        self.m_cost_kib = m_cost_kib;
        self.t_cost = t_cost;
        self.p_cost = p_cost;
        self
    }
}

/// A configuration, admission, or worker failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasswordHashError {
    InvalidConfig,
    Saturated { retry_after_secs: u64 },
    HashFailed,
    TaskPanicked,
}

impl fmt::Display for PasswordHashError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig => f.write_str("invalid password hasher configuration"),
            Self::Saturated { retry_after_secs } => {
                write!(
                    f,
                    "password hasher saturated (retry after {retry_after_secs}s)"
                )
            }
            Self::HashFailed => f.write_str("password hashing failed"),
            Self::TaskPanicked => f.write_str("password hashing task panicked"),
        }
    }
}

impl std::error::Error for PasswordHashError {}

impl PasswordHashError {
    /// Maps saturation to an HTTP 503 with a Retry-After header.
    #[must_use]
    pub fn into_topcoat_error(self) -> topcoat::Error {
        match self {
            Self::Saturated { retry_after_secs } => {
                topcoat::router::error::service_unavailable(retry_after_secs).into()
            }
            error => error.into(),
        }
    }
}

/// The result of checking a password against stored credentials.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerifyOutcome {
    Valid { needs_rehash: bool },
    Invalid,
}

/// A password hasher whose clones share a Tokio admission limit.
#[derive(Clone)]
pub struct PasswordHasher {
    argon2: Argon2<'static>,
    semaphore: Arc<Semaphore>,
    dummy_hash: Arc<str>,
    acquire_timeout: Duration,
    retry_after_secs: u64,
}

impl fmt::Debug for PasswordHasher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasswordHasher").finish_non_exhaustive()
    }
}

impl PasswordHasher {
    /// Validates configuration and computes the dummy hash synchronously at startup.
    pub fn new(config: PasswordHasherConfig) -> Result<Self, PasswordHashError> {
        if !(1..=Semaphore::MAX_PERMITS).contains(&config.max_concurrent)
            || config.retry_after_secs == 0
        {
            return Err(PasswordHashError::InvalidConfig);
        }

        let params = Params::new(config.m_cost_kib, config.t_cost, config.p_cost, None)
            .map_err(|_| PasswordHashError::InvalidConfig)?;
        let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
        let dummy_hash = hash_with_fresh_salt(&argon2, DUMMY_PASSWORD)?.into();

        Ok(Self {
            argon2,
            semaphore: Arc::new(Semaphore::new(config.max_concurrent)),
            dummy_hash,
            acquire_timeout: config.acquire_timeout,
            retry_after_secs: config.retry_after_secs,
        })
    }

    /// Hashes a password with a fresh salt and returns its PHC string.
    ///
    /// Run this method on a Tokio runtime with time enabled when using a nonzero timeout.
    pub async fn hash_password(&self, password: &str) -> Result<String, PasswordHashError> {
        let permit = self.acquire().await?;
        let password = password.to_owned();
        let argon2 = self.argon2.clone();
        run_blocking(permit, move || {
            hash_with_fresh_salt(&argon2, password.as_bytes())
        })
        .await
    }

    /// Checks a stored PHC hash and reports whether a successful match needs rehashing.
    /// Missing and malformed hashes incur a dummy verification at the configured cost.
    ///
    /// Run this method on a Tokio runtime with time enabled when using a nonzero timeout.
    pub async fn verify_password(
        &self,
        password: &str,
        stored_hash: Option<&str>,
    ) -> Result<VerifyOutcome, PasswordHashError> {
        self.verify(password, stored_hash, false)
            .await
            .map(|(outcome, _)| outcome)
    }

    /// Checks a password and supplies a fresh Argon2id hash when its verified hash needs upgrading.
    /// Missing credentials still perform dummy verification.
    pub async fn verify_and_upgrade(
        &self,
        password: &str,
        stored_hash: Option<&str>,
    ) -> Result<(VerifyOutcome, Option<String>), PasswordHashError> {
        self.verify(password, stored_hash, true).await
    }

    async fn verify(
        &self,
        password: &str,
        stored_hash: Option<&str>,
        upgrade: bool,
    ) -> Result<(VerifyOutcome, Option<String>), PasswordHashError> {
        let permit = self.acquire().await?;
        let password = password.to_owned();
        let stored_hash = stored_hash.map(str::to_owned);
        let hasher = self.clone();
        run_blocking(permit, move || {
            let outcome = hasher.verify_in_worker(password.as_bytes(), stored_hash.as_deref())?;
            let replacement =
                if upgrade && matches!(outcome, VerifyOutcome::Valid { needs_rehash: true }) {
                    Some(hash_with_fresh_salt(&hasher.argon2, password.as_bytes())?)
                } else {
                    None
                };
            Ok((outcome, replacement))
        })
        .await
    }

    fn verify_in_worker(
        &self,
        password: &[u8],
        stored_hash: Option<&str>,
    ) -> Result<VerifyOutcome, PasswordHashError> {
        if let Some(hash) = stored_hash.and_then(|phc| PasswordHash::new(phc).ok())
            && hash.salt.is_some()
            && hash.hash.is_some()
        {
            match self.argon2.verify_password(password, &hash) {
                Ok(()) => {
                    let params = self.argon2.params();
                    let needs_rehash = hash.algorithm != Algorithm::Argon2id.ident()
                        || hash.version != Some(Version::V0x13.into())
                        || hash.params.get_decimal("m") != Some(params.m_cost())
                        || hash.params.get_decimal("t") != Some(params.t_cost())
                        || hash.params.get_decimal("p") != Some(params.p_cost());
                    return Ok(VerifyOutcome::Valid { needs_rehash });
                }
                Err(PhcError::Password) => return Ok(VerifyOutcome::Invalid),
                Err(_) => {} // Unusable algorithm, version, salt, or parameters.
            }
        }

        let dummy =
            PasswordHash::new(&self.dummy_hash).map_err(|_| PasswordHashError::HashFailed)?;
        match self.argon2.verify_password(password, &dummy) {
            Ok(()) | Err(PhcError::Password) => Ok(VerifyOutcome::Invalid),
            Err(_) => Err(PasswordHashError::HashFailed),
        }
    }

    async fn acquire(&self) -> Result<OwnedSemaphorePermit, PasswordHashError> {
        let saturated = PasswordHashError::Saturated {
            retry_after_secs: self.retry_after_secs,
        };
        let semaphore = Arc::clone(&self.semaphore);

        if self.acquire_timeout.is_zero() {
            semaphore.try_acquire_owned().map_err(|_| saturated)
        } else {
            tokio::time::timeout(self.acquire_timeout, semaphore.acquire_owned())
                .await
                .map_err(|_| saturated)?
                .map_err(|_| saturated)
        }
    }
}

fn hash_with_fresh_salt(argon2: &Argon2<'_>, password: &[u8]) -> Result<String, PasswordHashError> {
    let mut bytes = [0; Salt::RECOMMENDED_LENGTH];
    getrandom::fill(&mut bytes).map_err(|_| PasswordHashError::HashFailed)?;
    let salt = SaltString::encode_b64(&bytes).map_err(|_| PasswordHashError::HashFailed)?;
    let hash = argon2
        .hash_password(password, &salt)
        .map_err(|_| PasswordHashError::HashFailed)?;
    Ok(hash.to_string())
}

async fn run_blocking<T: Send + 'static>(
    permit: OwnedSemaphorePermit,
    operation: impl FnOnce() -> Result<T, PasswordHashError> + Send + 'static,
) -> Result<T, PasswordHashError> {
    tokio::task::spawn_blocking(move || {
        // The worker retains admission even when the caller drops its future.
        let _permit = permit;
        operation()
    })
    .await
    .map_err(|error| {
        if error.is_panic() {
            PasswordHashError::TaskPanicked
        } else {
            PasswordHashError::HashFailed
        }
    })?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dummy_hash_verifies_at_the_configured_cost_and_never_authenticates() {
        let hasher =
            PasswordHasher::new(PasswordHasherConfig::fast_for_test().with_params(64, 2, 2))
                .unwrap();
        let dummy = PasswordHash::new(&hasher.dummy_hash).unwrap();
        assert_eq!(dummy.algorithm, Algorithm::Argon2id.ident());
        assert_eq!(dummy.version, Some(Version::V0x13.into()));
        assert_eq!(dummy.params.get_decimal("m"), Some(64));
        assert_eq!(dummy.params.get_decimal("t"), Some(2));
        assert_eq!(dummy.params.get_decimal("p"), Some(2));
        assert_eq!(
            hasher.argon2.verify_password(DUMMY_PASSWORD, &dummy),
            Ok(())
        );
        assert_eq!(
            hasher.verify_in_worker(DUMMY_PASSWORD, None),
            Ok(VerifyOutcome::Invalid)
        );
    }

    #[test]
    fn an_active_worker_keeps_admission_after_its_future_is_cancelled() {
        let hasher =
            PasswordHasher::new(PasswordHasherConfig::fast_for_test().with_max_concurrent(1))
                .unwrap();
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(async {
                let (started, ready) = tokio::sync::oneshot::channel();
                let (release, blocked) = std::sync::mpsc::channel();
                let permit = hasher.acquire().await.unwrap();
                let worker = tokio::spawn(run_blocking(permit, move || {
                    started.send(()).unwrap();
                    let _ = blocked.recv();
                    Ok(())
                }));
                ready.await.unwrap();
                worker.abort();
                assert!(worker.await.unwrap_err().is_cancelled());
                assert_eq!(
                    hasher.verify_password("password", None).await,
                    Err(PasswordHashError::Saturated {
                        retry_after_secs: 1
                    })
                );

                release.send(()).unwrap();
                let permit = tokio::time::timeout(
                    Duration::from_secs(5),
                    Arc::clone(&hasher.semaphore).acquire_owned(),
                )
                .await;
                assert!(matches!(permit, Ok(Ok(_))));
            });
    }
}
