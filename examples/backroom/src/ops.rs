use cadre::{PasswordHasher, Result, RuntimeScope, auth::PasswordHasherConfig};

use crate::models::{Membership, Order, OrderStatus, Org, Role, User};

/// Installs the demo organization, administrator, and order once.
pub async fn seed_demo(runtime: &RuntimeScope) -> Result<()> {
    const ORG_NAME: &str = "Backroom Demo";
    const ADMIN_EMAIL: &str = "admin@backroom.test";
    const ORDER_REFERENCE: &str = "DEMO-1001";

    runtime.require_non_production()?;
    let mut db = runtime.db()?;
    let mut tx = db.begin().await?;
    let now = tx.now_utc();
    let org = match Org::filter(Org::fields().name().eq(ORG_NAME))
        .first()
        .exec(&mut tx)
        .await?
    {
        Some(org) => org,
        None => Org::create().name(ORG_NAME).exec(&mut tx).await?,
    };
    let admin = match User::filter(User::fields().email().eq(ADMIN_EMAIL))
        .first()
        .exec(&mut tx)
        .await?
    {
        Some(user) => user,
        None => {
            let hasher = PasswordHasher::new(PasswordHasherConfig::default())?;
            // Demo credentials are installed only by the development/test seed command.
            let password_hash = hasher.hash_password("backroom-demo").await?;
            User::create()
                .email(ADMIN_EMAIL)
                .name("Demo Admin")
                .password_hash(password_hash)
                .exec(&mut tx)
                .await?
        }
    };
    let membership = Membership::filter(Membership::fields().org_id().eq(org.id))
        .filter(Membership::fields().user_id().eq(admin.id));
    if membership.first().exec(&mut tx).await?.is_none() {
        Membership::create()
            .org_id(org.id)
            .user_id(admin.id)
            .role(Role::Admin)
            .exec(&mut tx)
            .await?;
    }
    let order = Order::filter(Order::fields().org_id().eq(org.id))
        .filter(Order::fields().reference().eq(ORDER_REFERENCE));
    if order.first().exec(&mut tx).await?.is_none() {
        Order::create()
            .org_id(org.id)
            .reference(ORDER_REFERENCE)
            .status(OrderStatus::Paid)
            .total_cents(1_000)
            .version(1)
            .created_at(now)
            .exec(&mut tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}
