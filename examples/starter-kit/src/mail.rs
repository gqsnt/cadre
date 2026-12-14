//! Local development mailbox, sealed outbox tokens, and transactional account mail delivery.
//!
//! Raw challenge tokens are never written to `auth_challenges`, ordinary logs, or `cadre_outbox`
//! payloads. Instead, the outbox job stores an authenticated ciphertext sealed with the mail
//! service's key and unseals it only when rendering the local mailbox message after re-checking
//! that the challenge and account are still active.

use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::Aead};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use cadre::{Error, JobError, Secret, prelude::*};
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    models::{
        Account, AuthChallenge, ChallengeId, ChallengePurpose, ChallengeToken, hash_challenge_token,
    },
    routes::AppRoutes,
};

const DEFAULT_FROM: &str = "Starter <no-reply@starter.local>";
const DEFAULT_ORIGIN: &str = "http://127.0.0.1:4100";

const SEAL_VERSION_PREFIX: &str = "v1.";
const NONCE_LEN: usize = 12;

/// Configuration for `[services.mail]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailConfig {
    #[serde(default = "default_from")]
    pub from: String,
    #[serde(default)]
    pub mailbox_path: Option<PathBuf>,
    #[serde(default)]
    pub public_origin: Option<String>,
    #[serde(default)]
    pub seal_key: Option<Secret<String>>,
}

fn default_from() -> String {
    DEFAULT_FROM.to_owned()
}

impl define::Config for MailConfig {
    const PATH: &'static str = "services.mail";
}

/// A message written to the local development mailbox (file or in-memory test sink).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailboxMessage {
    pub idempotency_key: String,
    pub to: String,
    pub from: String,
    pub subject: String,
    pub purpose: String,
    pub action_url: String,
    pub action_path: String,
    pub text_body: String,
    pub expires_at: String,
    pub delivered_at: String,
}

#[derive(Default)]
struct MailboxState {
    seen_keys: HashSet<String>,
    messages: Vec<MailboxMessage>,
    dispatch_attempts: usize,
}

/// Local development mail adapter with token sealing and idempotent file or in-memory delivery.
#[derive(Clone)]
pub struct MailboxService {
    from: String,
    public_origin: String,
    mailbox_path: Option<PathBuf>,
    cipher: Aes256Gcm,
    state: Arc<Mutex<MailboxState>>,
}

impl Default for MailboxService {
    fn default() -> Self {
        Self::in_memory(DEFAULT_ORIGIN)
    }
}

impl define::Service for MailboxService {
    type Inputs = Option<Config<MailConfig>>;

    fn boot(config: Self::Inputs) -> Result<Self> {
        let Some(cfg) = config.map(Config::into_inner) else {
            return Ok(Self::in_memory(DEFAULT_ORIGIN));
        };
        let origin = cfg
            .public_origin
            .unwrap_or_else(|| DEFAULT_ORIGIN.to_owned());
        let key = match cfg.seal_key {
            Some(secret) if secret.expose().len() >= 32 => {
                Sha256::digest(secret.expose().as_bytes()).into()
            }
            Some(_) => {
                return Err(Error::msg(
                    "services.mail.seal_key must contain at least 32 bytes",
                ));
            }
            None => local_key(cfg.mailbox_path.as_deref())?,
        };
        Ok(Self::build(cfg.from, origin, cfg.mailbox_path, key))
    }
}

impl MailboxService {
    /// Creates an in-memory mailbox for isolated tests.
    #[must_use]
    pub fn in_memory(public_origin: impl Into<String>) -> Self {
        Self::build(
            DEFAULT_FROM.to_owned(),
            public_origin.into(),
            None,
            local_key(None).expect("initialize test mailbox"),
        )
    }

    /// Creates a file-backed local mailbox writing JSONL entries to `mailbox_path`.
    #[must_use]
    pub fn file_backed(mailbox_path: PathBuf, public_origin: impl Into<String>) -> Self {
        let key = local_key(Some(&mailbox_path)).expect("initialize test mailbox");
        Self::build(
            DEFAULT_FROM.to_owned(),
            public_origin.into(),
            Some(mailbox_path),
            key,
        )
    }

    fn build(
        from: String,
        public_origin: String,
        mailbox_path: Option<PathBuf>,
        key: [u8; 32],
    ) -> Self {
        let cipher = Aes256Gcm::new(&key.into());
        let mut initial_state = MailboxState::default();
        if let Some(path) = &mailbox_path
            && let Ok(existing) = read_mailbox_file(path)
        {
            for msg in existing {
                initial_state.seen_keys.insert(msg.idempotency_key.clone());
                initial_state.messages.push(msg);
            }
        }
        Self {
            from,
            public_origin: public_origin.trim_end_matches('/').to_owned(),
            mailbox_path,
            cipher,
            state: Arc::new(Mutex::new(initial_state)),
        }
    }

    #[must_use]
    pub fn from_address(&self) -> &str {
        &self.from
    }

    #[must_use]
    pub fn public_origin(&self) -> &str {
        &self.public_origin
    }

    #[must_use]
    pub fn mailbox_path(&self) -> Option<&Path> {
        self.mailbox_path.as_deref()
    }

    /// Seals an opaque challenge token so the raw value never appears in `cadre_outbox`.
    pub fn seal_token(&self, token: &ChallengeToken) -> Result<String> {
        let plaintext = token.as_str().as_bytes();
        let mut nonce = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce)
            .map_err(|err| Error::msg(format!("OS CSPRNG failed for mail seal nonce: {err}")))?;

        let ciphertext = self
            .cipher
            .encrypt(&nonce.into(), plaintext)
            .map_err(|_| Error::msg("could not seal account email"))?;
        let mut packet = nonce.to_vec();
        packet.extend(ciphertext);
        Ok(format!(
            "{SEAL_VERSION_PREFIX}{}",
            URL_SAFE_NO_PAD.encode(packet)
        ))
    }

    /// Authenticates and decrypts a sealed challenge token from an outbox payload.
    pub fn unseal_token(&self, sealed: &str) -> Result<ChallengeToken> {
        let encoded = sealed
            .strip_prefix(SEAL_VERSION_PREFIX)
            .ok_or_else(|| Error::msg("unsupported sealed mail token version"))?;
        let packet = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| Error::msg("malformed sealed mail token"))?;
        let (prefix, ciphertext) = packet
            .split_at_checked(NONCE_LEN)
            .ok_or_else(|| Error::msg("truncated sealed mail token"))?;
        let nonce: [u8; NONCE_LEN] = prefix.try_into().expect("checked nonce length");
        let plaintext = self
            .cipher
            .decrypt(&Nonce::from(nonce), ciphertext)
            .map_err(|_| Error::msg("sealed mail token authentication failed"))?;
        let raw = String::from_utf8(plaintext)
            .map_err(|_| Error::msg("sealed mail token was not valid UTF-8"))?;
        ChallengeToken::parse(raw)
    }

    /// Delivers a message idempotently after verifying the job deadline.
    pub fn deliver_idempotent(
        &self,
        cx: &JobCx,
        delivery: &Delivery,
        message: MailboxMessage,
    ) -> Result<()> {
        delivery.ensure_before_deadline(cx)?;

        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.dispatch_attempts += 1;
        if guard.seen_keys.contains(&message.idempotency_key) {
            return Ok(());
        }

        if let Some(path) = &self.mailbox_path {
            if let Ok(existing) = read_mailbox_file(path)
                && existing
                    .iter()
                    .any(|item| item.idempotency_key == message.idempotency_key)
            {
                guard.seen_keys.insert(message.idempotency_key.clone());
                return Ok(());
            }
            append_mailbox_file(path, &message)?;
        }

        guard.seen_keys.insert(message.idempotency_key.clone());
        guard.messages.push(message);
        Ok(())
    }

    /// Returns all unique messages delivered through this service instance.
    #[must_use]
    pub fn messages(&self) -> Vec<MailboxMessage> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .messages
            .clone()
    }

    /// Returns total delivery attempts that reached the provider boundary (including replays).
    #[must_use]
    pub fn dispatch_attempts(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .dispatch_attempts
    }
}

/// Keep local HTTP and worker processes on the same key across restarts.
/// A deployment can supply services.mail.seal_key instead.
fn local_key(mailbox: Option<&Path>) -> Result<[u8; 32]> {
    let mut key = [0; 32];
    getrandom::fill(&mut key)
        .map_err(|e| Error::msg(format!("mail key generation failed: {e}")))?;
    let Some(mailbox) = mailbox else {
        return Ok(key);
    };
    let mut key_path = mailbox.as_os_str().to_owned();
    key_path.push(".key");
    if let Some(dir) = mailbox.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(&key_path) {
        Ok(mut f) => {
            f.write_all(&key)?;
            f.sync_all()?;
            Ok(key)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => fs::read(&key_path)?
            .try_into()
            .map_err(|_| Error::msg("local mailbox key is incomplete")),
        Err(e) => Err(e.into()),
    }
}

fn append_mailbox_file(path: &Path, message: &MailboxMessage) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    serde_json::to_writer(&mut file, message)?;
    file.write_all(b"\n")?;
    file.flush()?;
    Ok(())
}

/// Reads all delivered messages from a local JSONL mailbox file.
pub fn read_mailbox_file(path: &Path) -> Result<Vec<MailboxMessage>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let content = fs::read_to_string(path)?;
    let mut out = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        out.push(serde_json::from_str::<MailboxMessage>(trimmed)?);
    }
    Ok(out)
}

/// Clears a local development mailbox file.
pub fn clear_mailbox_file(path: &Path) -> Result<()> {
    if path.exists() {
        fs::remove_file(path)?;
    }
    Ok(())
}

/// Shared concurrency limit for outbound account emails.
pub struct Mailer;

impl define::Limit for Mailer {
    const NAME: &'static str = "mailer";
}

/// Transactional outbox job for delivering verification and password recovery messages.
///
/// The payload carries only the challenge ID and an authenticated sealed token — never the raw
/// secret — and re-reads current account and challenge state before delivering.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeliverAccountMail {
    pub challenge_id: ChallengeId,
    pub sealed_token: String,
}

impl define::Job for DeliverAccountMail {
    type Inputs = Service<MailboxService>;
    const NAME: &'static str = "starter_kit.deliver_account_mail";
    const VERSION: u32 = 1;
    const MAX_ATTEMPTS: u32 = 5;
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(23));

    async fn run(self, cx: &JobCx, delivery: Delivery, mail: Self::Inputs) -> Result<()> {
        let mut db = cx.db();
        let Some(challenge) =
            AuthChallenge::filter(AuthChallenge::fields().id().eq(self.challenge_id))
                .first()
                .exec(&mut db)
                .await?
        else {
            return Ok(());
        };
        let Some(account) = Account::filter(Account::fields().id().eq(challenge.account_id))
            .first()
            .exec(&mut db)
            .await?
        else {
            return Ok(());
        };

        let now = cx.now_utc();
        if !challenge.is_usable_for(challenge.purpose, &account, now) {
            // Re-read showed the challenge is already consumed, invalidated, expired, or the
            // account changed email / was deleted. Skip sending stale mail cleanly.
            return Ok(());
        }

        let token = mail
            .unseal_token(&self.sealed_token)
            .map_err(|_| JobError::dead_letter("invalid_sealed_token"))?;
        if hash_challenge_token(token.as_str()) != challenge.token_hash {
            return Err(JobError::dead_letter("challenge_token_mismatch").into());
        }

        let routes = AppRoutes::new();
        let (subject, action_path, text_body) = match challenge.purpose {
            ChallengePurpose::VerifyEmail => {
                let path = routes.verify_confirm.url(token)?.as_str().to_owned();
                let url = format!("{}{}", mail.public_origin(), path);
                let body = format!(
                    "Hello {},\n\nConfirm your email address ({}) by opening the link below within 24 hours:\n\n{}\n\nIf you did not request this, you can safely ignore this message.\n",
                    account.display_name, challenge.email, url
                );
                ("Confirm your email address".to_owned(), path, body)
            }
            ChallengePurpose::PasswordReset => {
                let path = routes.reset_password.url(token)?.as_str().to_owned();
                let url = format!("{}{}", mail.public_origin(), path);
                let body = format!(
                    "Hello {},\n\nA password reset was requested for {}. Open the link below within 30 minutes to choose a new password:\n\n{}\n\nIf you did not request a reset, your password has not changed.\n",
                    account.display_name, challenge.email, url
                );
                ("Reset your password".to_owned(), path, body)
            }
        };

        let action_url = format!("{}{}", mail.public_origin(), action_path);
        let message = MailboxMessage {
            idempotency_key: delivery.idempotency_key(),
            to: challenge.email,
            from: mail.from_address().to_owned(),
            subject,
            purpose: challenge.purpose.sql_value().to_owned(),
            action_url,
            action_path,
            text_body,
            expires_at: challenge.expires_at.to_string(),
            delivered_at: now.to_string(),
        };

        mail.deliver_idempotent(cx, &delivery, message)
    }
}
