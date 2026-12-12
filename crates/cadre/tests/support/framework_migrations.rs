use cadre::{
    BearerTokenMetadata, Result,
    auth::{AuthBackend, BearerHash, NewSession, generate_token},
    data::{AuthUser, CadreBearerToken, IdentityLoader, ManagedAuth},
    jiff::Timestamp,
    toasty::Db as RawDb,
    toasty::{Executor, sql},
};

pub(super) async fn assert_framework_tables(db: &RawDb) -> Result<()> {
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

pub(super) async fn managed_auth(mut db: RawDb, now: Timestamp, expiry: Timestamp) -> Result<()> {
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
    let label = cadre::BearerLabel::new("deploy")?;
    let issue = |tenant_id| BearerTokenMetadata {
        tenant_id,
        label: Some(label.clone()),
    };
    let mut hashes = Vec::new();
    for tenant in [Some(1), Some(1), Some(2), None] {
        let raw = auth
            .issue_bearer_with_metadata(&mut db, &user, &(), None, now, issue(tenant))
            .await?;
        hashes.push(BearerHash::from_raw(&raw));
    }
    let expired = auth
        .issue_bearer_with_metadata(&mut db, &user, &(), Some(now), now, issue(Some(1)))
        .await?;
    let binding = auth.load_bearer(&hashes[0]).await?.unwrap().binding;
    assert_eq!(binding.tenant, Some(1));
    assert_eq!(binding.label.as_ref(), Some(&label));
    assert_eq!(
        auth.revoke_bearer_by_label(&mut db, Some(&1), Some(&8), &label, now)
            .await?,
        0
    );
    let tokens = CadreBearerToken::all().exec(&mut db).await?;
    let token_with_hash = |hash: &BearerHash| {
        tokens
            .iter()
            .find(|row| row.token_hash == hash.to_hex())
            .unwrap()
    };
    let original = token_with_hash(&BearerHash::from_raw(&raw));
    assert_eq!(
        (original.tenant_id.as_deref(), original.label.as_deref()),
        (None, None)
    );
    let labeled = token_with_hash(&hashes[0]);
    assert_eq!(
        (labeled.tenant_id.as_deref(), labeled.label.as_deref()),
        (Some("1"), Some("deploy"))
    );

    assert_eq!(
        auth.revoke_bearer_by_label(&mut db, Some(&1), Some(&7), &label, now)
            .await?,
        2
    );
    assert_eq!(
        auth.revoke_bearer_by_label(&mut db, Some(&1), Some(&7), &label, expiry)
            .await?,
        0
    );
    assert_eq!(
        auth.load_bearer(&BearerHash::from_raw(&expired))
            .await?
            .unwrap()
            .revoked_at,
        None
    );
    for (hash, revoked_at) in hashes.iter().zip([Some(now), Some(now), None, None]) {
        assert_eq!(
            auth.load_bearer(hash).await?.unwrap().revoked_at,
            revoked_at
        );
    }
    assert_eq!(
        auth.revoke_bearer_by_label(&mut db, None, None, &label, now)
            .await?,
        1
    );
    assert!(auth.revoke_bearer(&mut db, &hashes[2], now).await?);
    assert!(!auth.revoke_bearer(&mut db, &hashes[2], expiry).await?);
    cadre::exec_sql_with_placeholders(
        &mut db,
        "UPDATE cadre_bearer_tokens SET tenant_id = {1} WHERE token_hash = {2}",
        ["invalid tenant".into(), hashes[0].to_hex().into()],
    )
    .await?;
    assert!(auth.load_bearer(&hashes[0]).await?.is_none());
    Ok(())
}
