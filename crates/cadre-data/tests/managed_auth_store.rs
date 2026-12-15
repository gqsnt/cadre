use cadre_auth::{
    AuthBackend, AuthRecheck, AuthSessionTx, BearerHash, NewSession, RotateOutcome, generate_token,
    token_hash_hex,
};
use cadre_data::{
    CadreBearerToken, CadreSession, ClearStaleDecision, DatabaseHandle, IdentityLoader,
    ManagedAuth, PrimaryDb, SharedClock, TestClock, with_framework_models,
};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use toasty::{Executor, Model};
use topcoat::{Result, session::TokenHash};

#[derive(Clone, Debug, Model)]
struct Account {
    #[key]
    #[auto]
    id: u64,
    password_hash: String,
}

impl cadre_data::AuthUser for Account {
    type Id = u64;

    fn id(&self) -> Self::Id {
        self.id
    }

    fn session_auth_hash(&self) -> &[u8] {
        self.password_hash.as_bytes()
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Grant {
    can_refund: bool,
}

#[derive(Default)]
struct Loader;

impl IdentityLoader for Loader {
    type User = Account;
    type TenantId = u64;
    type Membership = u64;
    type BearerGrant = Grant;
    type SessionMeta = String;

    async fn load_user(&self, exec: &mut dyn Executor, id: u64) -> Result<Option<Account>> {
        Ok(Account::filter(Account::fields().id().eq(id))
            .first()
            .exec(exec)
            .await?)
    }

    async fn load_membership(
        &self,
        exec: &mut dyn Executor,
        tenant_id: &u64,
        user: &Account,
    ) -> Result<Option<u64>> {
        Ok(self
            .load_user(exec, user.id)
            .await?
            .filter(|account| &account.id == tenant_id)
            .map(|account| account.id))
    }
}

async fn connect(url: &str) -> toasty::Db {
    let db = toasty::Db::builder()
        .models(with_framework_models(toasty::models!(Account)).unwrap())
        .connect(url)
        .await
        .unwrap();
    db.push_schema().await.unwrap();
    db
}

async fn fixture(mut db: toasty::Db) -> (ManagedAuth<Loader>, Account, Timestamp, Timestamp) {
    let user = Account::create()
        .password_hash("original".to_owned())
        .exec(&mut db)
        .await
        .unwrap();
    let now = "2026-07-01T10:00:00.123456Z".parse().unwrap();
    let expires = "2026-07-01T10:00:00.654321Z".parse().unwrap();
    (ManagedAuth::new(db, Loader), user, now, expires)
}

fn session<'a>(
    user: &'a Account,
    token_hash: &'a TokenHash,
    created_at: Timestamp,
    expires_at: Timestamp,
    meta: &'a String,
) -> NewSession<'a, Account, String> {
    NewSession {
        user,
        token_hash,
        csrf_token: "csrf",
        expires_at,
        created_at,
        meta,
    }
}

async fn stored_session(exec: &mut dyn Executor, hash: &TokenHash) -> CadreSession {
    CadreSession::filter(CadreSession::fields().token_hash().eq(token_hash_hex(hash)))
        .first()
        .exec(exec)
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn session_create_load_recheck_and_password_change() {
    check_session(connect("sqlite::memory:").await).await;
}

async fn check_session(db: toasty::Db) {
    let (auth, mut user, now, expires) = fixture(db).await;
    let hash = generate_token().unwrap().hash();
    let meta = "test device".to_owned();
    auth.create_session(session(&user, &hash, now, expires, &meta))
        .await
        .unwrap();
    let loaded = auth.load_session(&hash).await.unwrap().unwrap();
    assert_eq!(loaded.user.id, user.id);
    assert_eq!(loaded.csrf_token, "csrf");
    assert_eq!(loaded.expires_at, expires);
    assert_eq!(loaded.revoked_at, None);
    assert_eq!(auth.load_reauth_at(&hash).await.unwrap(), Some(now));
    assert_eq!(auth.rate_limit_user_key(&user), Some(user.id.to_string()));
    assert_eq!(
        auth.load_membership(&user.id, &user).await.unwrap(),
        Some(user.id)
    );

    let mut db = auth.db();
    let mut handle = DatabaseHandle::<PrimaryDb>::new(
        db.clone(),
        SharedClock(std::sync::Arc::new(TestClock::new(now))),
    );
    let mut tx = handle.begin().await.unwrap();
    let stored = stored_session(&mut tx, &hash).await;
    assert_eq!(stored.user_id, user.id.to_string());
    assert_eq!(stored.created_at, now);
    assert_eq!(stored.meta_json, serde_json::to_string(&meta).unwrap());
    assert_eq!(
        stored.auth_hash,
        format!("{:x}", Sha256::digest("original"))
    );
    assert!(
        auth.recheck_session_in_tx(&mut tx, &hash)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        auth.load_membership_in_tx(&mut tx, &user.id, &user)
            .await
            .unwrap(),
        Some(user.id)
    );
    let before_reset = user.clone();
    user.update()
        .password_hash("changed".to_owned())
        .exec(&mut tx)
        .await
        .unwrap();
    assert!(
        auth.recheck_session_in_tx(&mut tx, &hash)
            .await
            .unwrap()
            .is_none()
    );
    tx.commit().await.unwrap();
    assert!(auth.load_session(&hash).await.unwrap().is_none());
    assert_eq!(
        auth.check_clear_stale_lineage(&hash, now).await.unwrap(),
        ClearStaleDecision::Clearable
    );

    for credentials in [&before_reset, &user] {
        let next = generate_token().unwrap().hash();
        assert_eq!(
            auth.rotate_session(&hash, session(credentials, &next, now, expires, &meta), now)
                .await
                .unwrap(),
            RotateOutcome::StaleOrRevoked
        );
        assert!(auth.load_session(&next).await.unwrap().is_none());
    }
    let hash = generate_token().unwrap().hash();
    auth.create_session(session(&user, &hash, now, expires, &meta))
        .await
        .unwrap();
    assert_eq!(
        auth.check_clear_stale_lineage(&hash, now).await.unwrap(),
        ClearStaleDecision::ActiveOrSuperseded
    );
    user.delete().exec(&mut db).await.unwrap();
    assert_eq!(
        auth.check_clear_stale_lineage(&hash, now).await.unwrap(),
        ClearStaleDecision::Clearable
    );
}

#[tokio::test]
async fn rotation_preserves_login_time_and_step_up_requires_a_live_session() {
    let (auth, user, login, expires) = fixture(connect("sqlite::memory:").await).await;
    let later = login + jiff::SignedDuration::from_millis(100);
    let old = generate_token().unwrap().hash();
    let next = generate_token().unwrap().hash();
    let meta = String::new();
    auth.create_session(session(&user, &old, login, expires, &meta))
        .await
        .unwrap();
    assert_eq!(
        auth.rotate_session(&old, session(&user, &next, later, expires, &meta), later)
            .await
            .unwrap(),
        RotateOutcome::Rotated
    );
    assert_eq!(auth.load_reauth_at(&next).await.unwrap(), Some(login));
    assert_eq!(auth.load_reauth_at(&old).await.unwrap(), None);
    assert!(!auth.mark_reauthenticated(&old, later).await.unwrap());
    assert!(auth.mark_reauthenticated(&next, later).await.unwrap());
    assert_eq!(auth.load_reauth_at(&next).await.unwrap(), Some(later));
    assert!(!auth.mark_reauthenticated(&next, expires).await.unwrap());
}

#[tokio::test]
async fn reset_protects_lineages_that_extend_past_the_walk_limit() {
    let (auth, user, now, expires) = fixture(connect("sqlite::memory:").await).await;
    let initial = generate_token().unwrap().hash();
    let meta = String::new();
    auth.create_session(session(&user, &initial, now, expires, &meta))
        .await
        .unwrap();

    let mut current = initial.clone();
    for _ in 0..33 {
        let next = generate_token().unwrap().hash();
        assert_eq!(
            auth.rotate_session(&current, session(&user, &next, now, expires, &meta), now)
                .await
                .unwrap(),
            RotateOutcome::Rotated
        );
        current = next;
    }

    assert_eq!(
        auth.check_clear_stale_lineage(&initial, now).await.unwrap(),
        ClearStaleDecision::ActiveOrSuperseded
    );
}

// A waiting SQLite writer blocks one runtime worker in Toasty's SQLite driver.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rotation_has_one_winner_and_protects_active_lineage() {
    let path = std::env::temp_dir().join(format!(
        "cadre-auth-{}.db",
        generate_token().unwrap().encode()
    ));
    let db = connect(&format!("sqlite://{}", path.display())).await;
    check_rotation(db).await;
    std::fs::remove_file(path).unwrap();
}

async fn check_rotation(db: toasty::Db) {
    use ClearStaleDecision::{ActiveOrSuperseded, Clearable};
    use RotateOutcome::{Rotated, StaleOrRevoked};

    let (auth, user, now, expires) = fixture(db).await;
    let old = generate_token().unwrap().hash();
    let first = generate_token().unwrap().hash();
    let second = generate_token().unwrap().hash();
    let last = generate_token().unwrap().hash();
    let unknown = generate_token().unwrap().hash();
    let meta = String::new();
    auth.create_session(session(&user, &old, now, expires, &meta))
        .await
        .unwrap();
    assert_eq!(
        auth.check_clear_stale_lineage(&old, now).await.unwrap(),
        ActiveOrSuperseded
    );
    assert_eq!(
        auth.check_clear_stale_lineage(&old, expires).await.unwrap(),
        Clearable
    );
    assert_eq!(
        auth.check_clear_stale_lineage(&unknown, now).await.unwrap(),
        Clearable
    );
    assert_eq!(
        auth.rotate_session(
            &old,
            session(&user, &first, expires, expires, &meta),
            expires
        )
        .await
        .unwrap(),
        StaleOrRevoked
    );

    let (one, two) = tokio::join!(
        auth.rotate_session(&old, session(&user, &first, now, expires, &meta), now),
        auth.rotate_session(&old, session(&user, &second, now, expires, &meta), now),
    );
    let (winner, loser) = match (one.unwrap(), two.unwrap()) {
        (Rotated, StaleOrRevoked) => (&first, &second),
        (StaleOrRevoked, Rotated) => (&second, &first),
        outcomes => panic!("expected exactly one rotation winner, got {outcomes:?}"),
    };
    assert!(auth.load_session(loser).await.unwrap().is_none());
    assert_eq!(auth.load_reauth_at(winner).await.unwrap(), Some(now));
    let old_row = stored_session(&mut auth.db(), &old).await;
    assert_eq!(old_row.revoked_at, Some(now));
    assert_eq!(old_row.replaced_by, Some(token_hash_hex(winner)));
    assert_eq!(
        auth.check_clear_stale_lineage(&old, now).await.unwrap(),
        ActiveOrSuperseded
    );

    let mut handle = DatabaseHandle::<PrimaryDb>::new(
        auth.db(),
        SharedClock(std::sync::Arc::new(TestClock::new(now))),
    );
    let mut tx = handle.begin().await.unwrap();
    assert!(
        auth.rotate_session_in_tx(
            &mut tx,
            winner,
            session(&user, &old, now, expires, &meta),
            now
        )
        .await
        .is_err()
    );
    let row = stored_session(&mut tx, winner).await;
    assert_eq!(row.revoked_at, None);
    assert_eq!(row.replaced_by, None);
    assert_eq!(
        auth.rotate_session_in_tx(
            &mut tx,
            winner,
            session(&user, &last, now, expires, &meta),
            now
        )
        .await
        .unwrap(),
        Rotated
    );
    tx.commit().await.unwrap();
    assert_eq!(auth.load_reauth_at(&last).await.unwrap(), Some(now));
    assert_eq!(
        auth.check_clear_stale_lineage(&old, now).await.unwrap(),
        ActiveOrSuperseded
    );

    assert!(auth.revoke_session(&last, now).await.unwrap());
    assert!(!auth.revoke_session(&last, now).await.unwrap());
    assert_eq!(
        auth.check_clear_stale_lineage(&last, now).await.unwrap(),
        Clearable
    );
    assert_eq!(
        auth.check_clear_stale_lineage(&old, now).await.unwrap(),
        Clearable
    );
}

#[tokio::test]
async fn bearer_token_create_load_and_recheck() {
    check_bearer(connect("sqlite::memory:").await).await;
}

async fn check_bearer(db: toasty::Db) {
    let (auth, user, now, expires) = fixture(db).await;
    let mut handle = DatabaseHandle::<PrimaryDb>::new(
        auth.db(),
        SharedClock(std::sync::Arc::new(TestClock::new(now))),
    );
    let mut tx = handle.begin().await.unwrap();
    let grant = Grant { can_refund: true };
    let raw = auth
        .create_bearer_token(&mut tx, &user, &grant, Some(expires), now)
        .await
        .unwrap();
    let hash = BearerHash::from_raw(&raw);
    let stored = CadreBearerToken::all().exec(&mut tx).await.unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].token_hash, hash.to_hex());
    assert_ne!(stored[0].token_hash, raw);
    assert_eq!(stored[0].grant_json, serde_json::to_string(&grant).unwrap());
    let record = auth
        .recheck_bearer_in_tx(&mut tx, &hash)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.user.id, user.id);
    assert_eq!(record.grant, grant);
    assert_eq!(record.expires_at, Some(expires));
    assert_eq!(record.revoked_at, None);
    tx.commit().await.unwrap();
    let loaded = auth.load_bearer(&hash).await.unwrap().unwrap();
    assert_eq!(loaded.user.id, user.id);
    assert_eq!(loaded.grant, grant);
    assert_eq!(loaded.expires_at, Some(expires));
    assert!(
        auth.load_bearer(&BearerHash::from_raw("unknown"))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
#[ignore = "requires an empty PostgreSQL test database via CADRE_TEST_POSTGRES_URL"]
async fn managed_auth_postgresql() {
    let url = std::env::var("CADRE_TEST_POSTGRES_URL").unwrap();
    let db = connect(&url).await;
    check_session(db.clone()).await;
    check_rotation(db.clone()).await;
    check_bearer(db).await;
}

impl cadre_auth::rules::MemberOf<Account, u64> for u64 {
    fn tenant_for(&self, user: &Account) -> Option<&u64> {
        (*self == user.id).then_some(self)
    }
}

#[derive(Default)]
struct FixedRow(u64, u64);
struct Row {
    user: u64,
    tenant: u64,
}
impl cadre_auth::rules::MemberOf<Account, u64> for Row {
    fn tenant_for(&self, user: &Account) -> Option<&u64> {
        (user.id == self.user).then_some(&self.tenant)
    }
}
impl IdentityLoader for FixedRow {
    type User = Account;
    type Membership = Row;
    type TenantId = u64;
    type BearerGrant = Grant;
    type SessionMeta = ();
    async fn load_user(&self, exec: &mut dyn Executor, id: u64) -> Result<Option<Account>> {
        Loader.load_user(exec, id).await
    }
    async fn load_membership(
        &self,
        _: &mut dyn Executor,
        _: &u64,
        _: &Account,
    ) -> Result<Option<Row>> {
        Ok(Some(Row {
            user: self.0,
            tenant: self.1,
        }))
    }
}
#[tokio::test]
async fn managed_membership_checks_rows_at_every_entry_point() {
    use cadre_auth::DelegatedAuthBackend;
    let (a, user, now, expires) = fixture(connect("sqlite::memory:").await).await;
    let tenant = 9;
    for (account, org, ok) in [
        (user.id + 1, tenant, false),
        (user.id, tenant + 1, false),
        (user.id, tenant, true),
    ] {
        let auth = ManagedAuth::new(a.db(), FixedRow(account, org));
        assert_eq!(
            auth.load_membership(&tenant, &user)
                .await
                .unwrap()
                .is_some(),
            ok
        );
        assert_eq!(
            auth.load_delegated_membership(&tenant, &user)
                .await
                .unwrap()
                .is_some(),
            ok
        );
        let mut handle = DatabaseHandle::<PrimaryDb>::new(
            a.db(),
            SharedClock(std::sync::Arc::new(TestClock::new(now))),
        );
        let mut tx = handle.begin().await.unwrap();
        assert_eq!(
            auth.load_membership_in_tx(&mut tx, &tenant, &user)
                .await
                .unwrap()
                .is_some(),
            ok
        );
        let key = auth
            .issue_api_key_in_tx(
                &mut tx,
                &user,
                &Grant { can_refund: true },
                "test".parse().unwrap(),
                Some(tenant),
                Some(expires),
            )
            .await;
        assert_eq!(key.is_ok(), ok);
        assert_eq!(
            CadreBearerToken::all().exec(&mut tx).await.unwrap().len(),
            usize::from(ok)
        );
        tx.commit().await.unwrap();
    }
}
