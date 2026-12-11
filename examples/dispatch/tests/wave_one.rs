use cadre::{
    Action, ActorId, AuthBackend, CredentialGrant, Database, Db, Decision, Result,
    auth::{BearerHash, NewSession, RotateOutcome, authorize_delegated, token_hash_hex},
};
use dispatch::{
    Account, ApproveRefund, DispatchAuth, DispatchScopes, DispatchServices, DispatchSessionMeta,
    DispatchSessionRow, Invoice, InvoiceStatus, MainDb, Membership, Role, ShipmentId, Tenant,
    TrackingStatus,
};
use jiff::{SignedDuration, Timestamp};
use topcoat::session::TokenHash;

#[tokio::test]
async fn session_rotation_preserves_device_context_and_is_atomic() -> Result<()> {
    let (mut db, account) = database().await?;
    let auth = DispatchAuth::new(db.clone());
    let now = Timestamp::UNIX_EPOCH;
    let expires_at = now + SignedDuration::from_hours(1);
    let meta = DispatchSessionMeta {
        device_fingerprint: "browser-1".into(),
        user_agent: "dispatch-test".into(),
    };
    let original = TokenHash::new([1; 32]);
    let replacement = TokenHash::new([2; 32]);
    let make_session = |token_hash| NewSession {
        user: &account,
        token_hash,
        csrf_token: "test-csrf",
        created_at: now,
        expires_at,
        meta: &meta,
    };
    auth.create_session(make_session(&original)).await?;
    assert_eq!(
        auth.rate_limit_user_key(&account),
        Some(account.id.to_string())
    );
    assert!(!format!("{account:?}").contains(&account.password_hash));

    assert!(
        auth.rotate_session(&original, make_session(&original), now)
            .await
            .is_err()
    );
    let session = auth.load_session(&original).await?.unwrap();
    assert_eq!(session.user.id, account.id);
    assert_eq!(session.revoked_at, None);

    assert_eq!(
        auth.rotate_session(&original, make_session(&replacement), now)
            .await?,
        RotateOutcome::Rotated
    );
    let old = DispatchSessionRow::filter(
        DispatchSessionRow::fields()
            .token_hash()
            .eq(token_hash_hex(&original)),
    )
    .first()
    .exec(&mut db)
    .await?
    .unwrap();
    assert_eq!(old.replaced_by, Some(token_hash_hex(&replacement)));
    let new = DispatchSessionRow::filter(
        DispatchSessionRow::fields()
            .token_hash()
            .eq(token_hash_hex(&replacement)),
    )
    .first()
    .exec(&mut db)
    .await?
    .unwrap();
    assert_eq!(new.device_fingerprint, meta.device_fingerprint);
    assert_eq!(new.user_agent, meta.user_agent);
    assert_eq!(new.reauth_at, Some(now));
    assert_eq!(
        auth.rotate_session(&original, make_session(&replacement), now)
            .await?,
        RotateOutcome::StaleOrRevoked
    );
    assert!(!auth.revoke_session(&replacement, expires_at).await?);
    assert!(auth.revoke_session(&replacement, now).await?);
    assert!(!auth.revoke_session(&replacement, now).await?);
    Ok(())
}

#[tokio::test]
async fn bearer_and_delegated_refunds_use_current_tenant_membership() -> Result<()> {
    let (mut db, account) = database().await?;
    let auth = DispatchAuth::new(db.clone());
    let now = Timestamp::UNIX_EPOCH;
    let tenant = Tenant::create().name("Test tenant").exec(&mut db).await?;
    let member = Membership::create()
        .account_id(account.id)
        .tenant_id(tenant.id)
        .role(Role::Owner)
        .exec(&mut db)
        .await?;
    let invoice = Invoice::create()
        .tenant_id(tenant.id)
        .reference("INV-1")
        .status(InvoiceStatus::Paid)
        .total_cents(1_200)
        .created_at(now)
        .exec(&mut db)
        .await?;
    let key = auth
        .create_api_key(
            &mut db,
            &account,
            "read-only",
            DispatchScopes {
                analytics_read: true,
                ..DispatchScopes::default()
            },
            None,
            now,
        )
        .await?;
    let bearer = auth
        .load_bearer(&BearerHash::from_raw(&key))
        .await?
        .unwrap();
    assert_eq!(bearer.user.id, account.id);
    assert_eq!(
        ApproveRefund.decide(
            &account,
            Some(&member),
            CredentialGrant::Bearer(&bearer.grant),
            &invoice
        ),
        Decision::Deny
    );
    let actor = ActorId::from_display(account.id);
    assert!(
        authorize_delegated(&auth, &actor, ApproveRefund, &invoice)
            .await
            .is_ok()
    );

    toasty::sql::statement("UPDATE memberships SET role = 'viewer' WHERE id = ?1")
        .bind(member.id.as_i64()?)
        .exec(&mut db)
        .await?;
    assert!(
        authorize_delegated(&auth, &actor, ApproveRefund, &invoice)
            .await
            .is_err()
    );
    Ok(())
}

#[test]
fn payment_and_carrier_retries_reuse_provider_results() -> Result<()> {
    let config =
        cadre::Config::from_toml_str_with_env(include_str!("../cadre.toml"), None, |_| None)?;
    let services = DispatchServices::from_config(&config)?;
    let payment = services
        .payments
        .charge_idempotent("charge", dispatch::InvoiceId(1), 500)?;
    assert_eq!(
        payment,
        services
            .payments
            .clone()
            .charge_idempotent("charge", payment.invoice_id, 500)?
    );
    assert!(
        services
            .payments
            .charge_idempotent("charge", payment.invoice_id, 600)
            .is_err()
    );
    assert_eq!(services.payments.receipts().len(), 1);
    let verifier = services.payments.webhook_verifier();
    let signature = verifier.sign(0, b"event");
    assert!(
        verifier
            .verify("0", &signature, b"event", Timestamp::UNIX_EPOCH)
            .is_ok()
    );

    let label = services
        .carrier
        .create_label_idempotent("label", ShipmentId(1))?;
    assert_eq!(
        label,
        services
            .carrier
            .create_label_idempotent("label", ShipmentId(1))?
    );
    services
        .carrier
        .set_tracking_status(&label.tracking_number, TrackingStatus::InTransit)?;
    assert_eq!(
        services.carrier.sync_tracking(&label.tracking_number),
        Some(TrackingStatus::InTransit)
    );
    Ok(())
}

async fn database() -> Result<(Db, Account)> {
    let mut db = Db::builder()
        .models(MainDb::models())
        .connect("sqlite::memory:")
        .await?;
    MainDb::migrations().apply(&db).await?;
    let account = Account::create()
        .email("test@dispatch.example")
        .name("Test account")
        .password_hash("example-password-hash")
        .exec(&mut db)
        .await?;
    Ok((db, account))
}
