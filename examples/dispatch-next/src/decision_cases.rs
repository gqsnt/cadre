use super::*;
use cadre::{CredentialGrant, auth::unified::Action as Evaluate};
mod prior {
    use super::*;
    use cadre::{
        auth::unified::{Action, TenantScope},
        auth::{Read, Write},
    };
    fn membership_for<'a>(
        user: &Account,
        membership: Option<&'a Membership>,
        tenant_id: TenantId,
    ) -> Option<&'a Membership> {
        membership.filter(|member| member.account_id == user.id && member.tenant_id == tenant_id)
    }

    fn allowed_if(condition: bool) -> Decision {
        if condition {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }

    fn scope_allows(
        grant: CredentialGrant<'_, DispatchScopes>,
        scope: impl FnOnce(&DispatchScopes) -> bool,
    ) -> bool {
        match grant {
            CredentialGrant::Session => true,
            CredentialGrant::Bearer(grant) => scope(grant),
        }
    }

    #[derive(Debug, Clone, Copy, Default)]
    pub struct CreateShipment;

    impl Action for CreateShipment {
        type Target = TenantScope;
        type Backend = DispatchAuth;
        type Kind = Write;

        fn decide(
            self,
            user: &Account,
            grant: CredentialGrant<'_, DispatchScopes>,
            membership: &Membership,
        ) -> Decision {
            allowed_if(
                membership.account_id == user.id
                    && matches!(membership.role, Role::Owner | Role::Ops)
                    && scope_allows(grant, |scopes| scopes.shipments_write),
            )
        }
    }

    #[derive(Debug, Clone, Copy, Default)]
    pub struct OperateShipment;
    impl Action for OperateShipment {
        type Backend = DispatchAuth;
        type Target = Shipment;
        type Kind = Write;

        fn decide(
            self,
            user: &Account,
            grant: CredentialGrant<'_, DispatchScopes>,
            (membership, shipment): (Option<&Membership>, &Shipment),
        ) -> Decision {
            match membership_for(user, membership, shipment.tenant_id) {
                Some(membership) => CreateShipment.decide(user, grant, membership),
                None => Decision::Hide,
            }
        }
    }

    #[derive(Debug, Clone, Copy)]
    pub struct CancelShipmentAction;

    impl Action for CancelShipmentAction {
        type Backend = DispatchAuth;
        type Target = Shipment;
        type Kind = Write;

        fn decide(
            self,
            user: &Account,
            grant: CredentialGrant<'_, DispatchScopes>,
            (membership, shipment): (Option<&Membership>, &Shipment),
        ) -> Decision {
            match OperateShipment.decide(user, grant, (membership, shipment)) {
                Decision::Allow => allowed_if(shipment.status == ShipmentStatus::Labeled),
                decision => decision,
            }
        }
    }

    #[derive(Debug, Clone, Copy, Default)]
    pub struct ApproveRefund;

    impl Action for ApproveRefund {
        type Backend = DispatchAuth;
        type Target = Invoice;
        type Kind = Write;

        fn decide(
            self,
            user: &Account,
            grant: CredentialGrant<'_, DispatchScopes>,
            (membership, invoice): (Option<&Membership>, &Invoice),
        ) -> Decision {
            match RefundAccess.decide(user, grant, (membership, invoice)) {
                Decision::Allow => allowed_if(invoice.status == InvoiceStatus::Paid),
                decision => decision,
            }
        }
    }

    /// The live authority required to retrieve a refund receipt, even after the job ran.
    #[derive(Clone, Copy)]
    pub(crate) struct RefundAccess;

    impl Action for RefundAccess {
        type Backend = DispatchAuth;
        type Target = Invoice;
        type Kind = Write;

        fn decide(
            self,
            user: &Account,
            grant: CredentialGrant<'_, DispatchScopes>,
            (membership, invoice): (Option<&Membership>, &Invoice),
        ) -> Decision {
            let Some(membership) = membership_for(user, membership, invoice.tenant_id) else {
                return Decision::Hide;
            };
            allowed_if(
                matches!(membership.role, Role::Owner | Role::Finance)
                    && scope_allows(grant, |scopes| scopes.billing_refund),
            )
        }
    }

    #[derive(Debug, Clone, Copy)]
    pub struct ReadAnalyticsAction;

    impl Action for ReadAnalyticsAction {
        type Target = TenantScope;
        type Backend = DispatchAuth;
        type Kind = Read;

        fn decide(
            self,
            user: &Account,
            grant: CredentialGrant<'_, DispatchScopes>,
            membership: &Membership,
        ) -> Decision {
            allowed_if(
                membership.account_id == user.id
                    && membership.role.finance()
                    && scope_allows(grant, |scopes| scopes.analytics_read),
            )
        }
    }

    #[derive(Debug, Clone, Copy, Default)]
    pub struct ReadSettlement;
    impl Action for ReadSettlement {
        type Backend = DispatchAuth;
        type Target = Settlement;
        type Kind = Read;

        fn decide(
            self,
            user: &Account,
            grant: CredentialGrant<'_, DispatchScopes>,
            (membership, metric): (Option<&Membership>, &Settlement),
        ) -> Decision {
            match membership_for(user, membership, metric.tenant_id) {
                Some(membership) => ReadAnalyticsAction.decide(user, grant, membership),
                None => Decision::Hide,
            }
        }
    }
    #[derive(Clone, Copy)]
    pub struct Manage;
    impl Action for Manage {
        type Target = TenantScope;
        type Backend = DispatchAuth;
        type Kind = Write;
        fn decide(
            self,
            user: &Account,
            grant: CredentialGrant<'_, DispatchScopes>,
            member: &Membership,
        ) -> Decision {
            allowed_if(
                user.id == member.account_id
                    && member.role == Role::Owner
                    && matches!(grant, CredentialGrant::Session),
            )
        }
    }
    #[derive(Clone, Copy)]
    pub struct Reconcile;
    impl Action for Reconcile {
        type Target = TenantScope;
        type Backend = DispatchAuth;
        type Kind = Write;
        fn decide(
            self,
            user: &Account,
            grant: CredentialGrant<'_, DispatchScopes>,
            member: &Membership,
        ) -> Decision {
            allowed_if(
                user.id == member.account_id
                    && member.role.finance()
                    && matches!(grant, CredentialGrant::Session),
            )
        }
    }
    #[derive(Clone, Copy)]
    pub struct ReadOrders;
    impl Action for ReadOrders {
        type Target = TenantScope;
        type Backend = DispatchAuth;
        type Kind = Read;
        fn decide(
            self,
            user: &Account,
            grant: CredentialGrant<'_, DispatchScopes>,
            member: &Membership,
        ) -> Decision {
            allowed_if(member.account_id == user.id && scope_allows(grant, |s| s.orders_read))
        }
    }
}

#[derive(Default)]
struct Counts {
    allow: usize,
    deny: usize,
    hide: usize,
}
impl Counts {
    fn compare(&mut self, old: Decision, new: Decision, action: &str) {
        assert_eq!(old, new, "{action}");
        match new {
            Decision::Allow => self.allow += 1,
            Decision::Deny => self.deny += 1,
            Decision::Hide => self.hide += 1,
        }
    }
    fn finish(self) {
        assert!(self.allow > 0 && self.deny > 0 && self.hide > 0);
        println!(
            "DECISIONS dispatch-next {} allow={} deny={} hide={}",
            self.allow + self.deny + self.hide,
            self.allow,
            self.deny,
            self.hide
        )
    }
}
macro_rules! compare {
    ($counts:expr,$user:expr,$grant:expr,$subject:expr,$($act:ident $(($arg:expr))?),+) => {$(
        $counts.compare(Evaluate::decide(prior::$act $(($arg))?, &$user,$grant,$subject),Evaluate::decide($act $(($arg))?, &$user,$grant,$subject),stringify!($act));
    )+};
}
#[test]
fn same_decisions() -> Result<()> {
    use crate::models::{InvoiceId, MembershipId, OrderId, ShipmentId};
    let user = Account {
        id: AccountId::try_from(1)?,
        name: String::new(),
        email: String::new(),
        password_hash: String::new(),
        disabled_at: None,
    };
    let mut counts = Counts::default();
    let mut jobs = 0;
    let tenant_id = TenantId::try_from(4)?;
    let shipment_id = ShipmentId::try_from(1)?;
    let invoice_id = InvoiceId::try_from(1)?;
    for flags in 0..=16 {
        let scopes = DispatchScopes {
            shipments_write: flags & 1 != 0,
            billing_refund: flags & 2 != 0,
            analytics_read: flags & 4 != 0,
            orders_read: flags & 8 != 0,
        };
        let grant = || {
            if flags == 16 {
                CredentialGrant::Session
            } else {
                CredentialGrant::Bearer(&scopes)
            }
        };
        for role in [Role::Finance, Role::Ops, Role::Viewer, Role::Owner] {
            for pair in [None, Some((4, 1)), Some((5, 1)), Some((4, 2))] {
                let member = match pair {
                    None => None,
                    Some((t, u)) => Some(Membership {
                        id: MembershipId::try_from(1)?,
                        tenant_id: TenantId::try_from(t)?,
                        account_id: AccountId::try_from(u)?,
                        role,
                    }),
                };
                if let Some(m) = &member {
                    compare!(
                        counts,
                        user,
                        grant(),
                        m,
                        CreateShipment,
                        ReadAnalyticsAction,
                        Manage,
                        Reconcile,
                        ReadOrders
                    );
                }
                for status in [
                    InvoiceStatus::Open,
                    InvoiceStatus::Paid,
                    InvoiceStatus::Refunded,
                ] {
                    let inv = Invoice {
                        id: invoice_id,
                        tenant_id,
                        reference: String::new(),
                        status,
                        total_cents: 500,
                        shipment_id,
                        version: 1,
                        created_at: jiff::Timestamp::UNIX_EPOCH,
                    };
                    jobs += 1;
                    assert_eq!(
                        Evaluate::decide(
                            prior::ApproveRefund,
                            &user,
                            grant(),
                            (member.as_ref(), &inv)
                        ),
                        cadre::DelegatedAction::decide_delegated(
                            ApproveRefund,
                            &user,
                            member.as_ref(),
                            (flags != 16).then_some(&scopes),
                            &inv
                        )
                    );
                    compare!(
                        counts,
                        user,
                        grant(),
                        (member.as_ref(), &inv),
                        ApproveRefund,
                        RefundAccess
                    );
                }
                for status in [
                    ShipmentStatus::Labeled,
                    ShipmentStatus::Collected,
                    ShipmentStatus::InTransit,
                    ShipmentStatus::Delivered,
                    ShipmentStatus::Cancelled,
                ] {
                    let s = Shipment {
                        id: shipment_id,
                        tenant_id,
                        reference: String::new(),
                        status,
                        tracking_number: String::new(),
                        order_id: OrderId::try_from(1)?,
                        version: 1,
                        created_at: jiff::Timestamp::UNIX_EPOCH,
                    };
                    compare!(
                        counts,
                        user,
                        grant(),
                        (member.as_ref(), &s),
                        OperateShipment,
                        CancelShipmentAction
                    );
                }
                let metric = Settlement {
                    id: 1,
                    tenant_id,
                    event_id: 1,
                    invoice_id,
                    cents: 100,
                    occurred_at: jiff::Timestamp::UNIX_EPOCH,
                };
                compare!(
                    counts,
                    user,
                    grant(),
                    (member.as_ref(), &metric),
                    ReadSettlement
                );
            }
        }
    }
    assert_eq!(jobs, 816);
    println!("WORKER dispatch {jobs}");
    counts.finish();
    Ok(())
}
