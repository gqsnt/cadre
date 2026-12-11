use cadre::{
    Db, Result,
    auth::{AuthBackend, BearerHash, NewSession, generate_token},
    data::{AuthUser, IdentityLoader, ManagedAuth},
    jiff::Timestamp,
    toasty::{Executor, sql},
};

pub(super) async fn assert_framework_tables(db: &Db) -> Result<()> {
    for table in [
        "cadre_bearer_tokens",
        "cadre_cron_cursors",
        "cadre_cron_ticks",
        "cadre_flash",
        "cadre_idempotency",
        "cadre_outbox",
        "cadre_sessions",
    ] {
        sql::query(format!("SELECT COUNT(*) FROM {table}"))
            .exec(&mut db.clone())
            .await?;
    }
    Ok(())
}

#[derive(Clone)]
struct User(u64);

impl AuthUser for User {
    type Id = u64;

    fn id(&self) -> u64 {
        self.0
    }
}

#[derive(Default)]
struct Loader;

impl IdentityLoader for Loader {
    type User = User;
    type TenantId = u64;
    type Membership = ();
    type BearerGrant = ();
    type SessionMeta = ();

    async fn load_user(&self, _: &mut dyn Executor, id: u64) -> Result<Option<User>> {
        Ok(Some(User(id)))
    }

    async fn load_membership(&self, _: &mut dyn Executor, _: &u64, _: &User) -> Result<Option<()>> {
        Ok(None)
    }
}

pub(super) async fn managed_auth(mut db: Db, now: Timestamp, expiry: Timestamp) -> Result<()> {
    let auth = ManagedAuth::new(db.clone(), Loader);
    let user = User(7);
    let token_hash = generate_token()?.hash();
    auth.create_session(NewSession {
        user: &user,
        token_hash: &token_hash,
        csrf_token: "csrf",
        expires_at: expiry,
        created_at: now,
        meta: &(),
    })
    .await?;
    let session = auth.load_session(&token_hash).await?.unwrap();
    assert_eq!((session.user.id(), session.expires_at), (7, expiry));
    let raw = auth
        .create_bearer_token(&mut db, &user, &(), Some(expiry), now)
        .await?;
    let bearer = auth
        .load_bearer(&BearerHash::from_raw(&raw))
        .await?
        .unwrap();
    assert_eq!((bearer.user.id(), bearer.expires_at), (7, Some(expiry)));
    Ok(())
}
