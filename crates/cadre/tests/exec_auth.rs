use cadre::{
    AuthBackend, AuthRecheck, AuthSessionTx, AuthSpec, Db, DbAuth, DelegatedAuthBackend,
    ExecAuthBackend, PrimaryDb, Result, SharedClock, TestClock,
    auth::{
        ActorId, BearerHash, BearerRecord, NewSession, RotateOutcome, SessionRecord,
        generate_token, token_hash_hex,
    },
    data::timestamp_bind_value,
    exec_sql_with_placeholders,
    jiff::{SignedDuration, Timestamp},
    toasty::{self, Executor, Model, ModelSet},
    topcoat::session::TokenHash,
};

#[derive(Model)]
#[table = "custom_sessions"]
struct Session {
    #[key]
    hash: String,
    user_id: i64,
    csrf: String,
    expires_at: Timestamp,
    revoked_at: Option<Timestamp>,
}

fn models() -> ModelSet {
    toasty::models!(Session)
}

struct Store;
impl ExecAuthBackend for Store {
    type User = i64;
    type TenantId = i64;
    type Membership = ();
    type BearerGrant = bool;
    type SessionMeta = ();

    fn rate_limit_user_key(&self, user: &i64) -> Option<String> {
        Some(user.to_string())
    }

    async fn load_session(
        &self,
        exec: &mut dyn Executor,
        hash: &TokenHash,
    ) -> Result<Option<SessionRecord<i64>>> {
        let session = Session::filter(Session::fields().hash().eq(token_hash_hex(hash)))
            .first()
            .exec(exec)
            .await?;
        Ok(session.map(|row| SessionRecord {
            user: row.user_id,
            csrf_token: row.csrf,
            expires_at: row.expires_at,
            revoked_at: row.revoked_at,
        }))
    }

    async fn load_bearer(
        &self,
        _: &mut dyn Executor,
        hash: &BearerHash,
    ) -> Result<Option<BearerRecord<i64, bool, i64>>> {
        Ok(
            (*hash == BearerHash::from_raw("fixture")).then_some(BearerRecord {
                binding: Default::default(),
                user: 7,
                grant: true,
                expires_at: None,
                revoked_at: None,
            }),
        )
    }

    async fn load_membership(
        &self,
        _: &mut dyn Executor,
        tenant_id: &i64,
        user: &i64,
    ) -> Result<Option<()>> {
        Ok((*tenant_id == 42 && *user == 7).then_some(()))
    }

    async fn create_session(
        &self,
        exec: &mut dyn Executor,
        session: NewSession<'_, i64>,
    ) -> Result<()> {
        Session::create()
            .hash(token_hash_hex(session.token_hash))
            .user_id(*session.user)
            .csrf(session.csrf_token.to_owned())
            .expires_at(session.expires_at)
            .exec(exec)
            .await?;
        Ok(())
    }

    async fn rotate_session(
        &self,
        exec: &mut dyn Executor,
        old_hash: &TokenHash,
        replacement: NewSession<'_, i64>,
        now: Timestamp,
    ) -> Result<RotateOutcome> {
        if replacement.csrf_token == "force rollback failure" {
            toasty::sql::query("ROLLBACK").exec(exec).await?;
            return Err(cadre::Error::msg("original rotation failure"));
        }
        if !self.revoke_session(exec, old_hash, now).await? {
            return Ok(RotateOutcome::StaleOrRevoked);
        }
        self.create_session(exec, replacement).await?;
        Ok(RotateOutcome::Rotated)
    }

    async fn revoke_session(
        &self,
        exec: &mut dyn Executor,
        hash: &TokenHash,
        now: Timestamp,
    ) -> Result<bool> {
        let now = timestamp_bind_value(exec.capability().native_timestamp, now);
        let rows = exec_sql_with_placeholders(
            exec,
            "UPDATE custom_sessions SET revoked_at = {1}
             WHERE hash = {2} AND revoked_at IS NULL AND expires_at > {1}",
            [now, token_hash_hex(hash).into()],
        )
        .await?;
        Ok(rows == 1)
    }

    async fn load_delegated_actor(
        &self,
        _: &mut dyn Executor,
        actor: &ActorId,
    ) -> Result<Option<(i64, Option<bool>)>> {
        Ok((actor.as_str() == "7").then_some((7, Some(true))))
    }
}

#[tokio::test]
async fn executor_backend_supports_admission_transactions_and_delegation() -> Result<()> {
    let runtime = cadre::advanced::UncheckedAppBuilder::new()
        .database::<PrimaryDb>(cadre::Schema::sqlite(models, Default::default()))
        .auth(AuthSpec::exec(Store))
        .finish()
        .test()
        .open()
        .await?;
    let db = runtime.db().raw().unwrap();
    let auth = DbAuth::new(db.clone(), Store);
    let now: Timestamp = "2026-06-01T12:00:00Z".parse()?;
    let expires_at = now.checked_add(SignedDuration::from_secs(60))?;
    let clock = TestClock::new(now);
    let old = generate_token()?.hash();
    let next = generate_token()?.hash();
    let last = generate_token()?.hash();
    let session = |hash| NewSession {
        user: &7,
        token_hash: hash,
        csrf_token: "fixture",
        expires_at,
        created_at: now,
        meta: &(),
    };
    let bearer = BearerHash::from_raw("fixture");

    let mut broken = session(&next);
    broken.csrf_token = "force rollback failure";
    let error = auth.rotate_session(&old, broken, now).await.unwrap_err();
    assert_eq!(error.to_string(), "original rotation failure");

    auth.create_session(session(&old)).await?;
    assert_eq!(auth.load_session(&old).await?.unwrap().user, 7);
    assert!(auth.load_bearer(&bearer).await?.unwrap().grant);
    assert_eq!(auth.rate_limit_user_key(&7).as_deref(), Some("7"));
    assert_eq!(auth.load_membership(&42, &7).await?, Some(()));
    assert!(auth.rotate_session(&old, session(&old), now).await.is_err());
    assert_eq!(auth.load_session(&old).await?.unwrap().revoked_at, None);
    assert_eq!(
        auth.rotate_session(&old, session(&next), now).await?,
        RotateOutcome::Rotated,
    );

    let mut handle =
        Db::<PrimaryDb>::new(db.clone(), SharedClock(std::sync::Arc::new(clock.clone())));
    let mut tx = handle.begin().await?;
    assert_eq!(
        auth.rotate_session_in_tx(&mut tx, &old, session(&last), now)
            .await?,
        RotateOutcome::StaleOrRevoked,
    );
    assert!(
        auth.rotate_session_in_tx(&mut tx, &next, session(&old), now)
            .await
            .is_err()
    );
    assert_eq!(
        auth.recheck_session_in_tx(&mut tx, &next)
            .await?
            .unwrap()
            .revoked_at,
        None
    );
    assert_eq!(
        auth.rotate_session_in_tx(&mut tx, &next, session(&last), now)
            .await?,
        RotateOutcome::Rotated,
    );
    tx.commit().await?;

    let mut tx = handle.begin().await?;
    assert_eq!(
        auth.recheck_session_in_tx(&mut tx, &next)
            .await?
            .unwrap()
            .revoked_at,
        Some(now)
    );
    assert_eq!(
        auth.recheck_session_in_tx(&mut tx, &last)
            .await?
            .unwrap()
            .revoked_at,
        None
    );
    assert!(
        auth.recheck_bearer_in_tx(&mut tx, &bearer)
            .await?
            .unwrap()
            .grant
    );
    assert_eq!(
        auth.load_membership_in_tx(&mut tx, &42, &7).await?,
        Some(())
    );
    tx.commit().await?;
    assert!(auth.revoke_session(&last, now).await?);

    let actor = auth
        .load_delegated_actor(&ActorId::new("7"))
        .await?
        .unwrap();
    assert_eq!((actor.user, actor.grant), (7, Some(true)));
    assert_eq!(
        auth.load_delegated_membership(&42, &actor.user).await?,
        Some(())
    );
    Ok(())
}
