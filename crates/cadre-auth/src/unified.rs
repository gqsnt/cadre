use crate::{ActionKind, AuthBackend, CredentialGrant, Decision, Resource};
pub struct TenantScope;
#[doc(hidden)]
pub trait Target<B: AuthBackend>: Send + Sync + 'static {
    type View<'a>;
    type Value: Send + Sync + 'static;
}
impl<B: AuthBackend> Target<B> for TenantScope {
    type View<'a> = &'a B::Membership;
    type Value = B::TenantId;
}
impl<B: AuthBackend, R: Resource<TenantId = B::TenantId>> Target<B> for R {
    type View<'a> = (Option<&'a B::Membership>, &'a R);
    type Value = R;
}
pub trait Action: Copy + Send + Sync + 'static {
    type Backend: AuthBackend;
    type Kind: ActionKind;
    type Target: Target<Self::Backend>;
    fn decide<'a>(
        self,
        user: &'a <Self::Backend as AuthBackend>::User,
        grant: CredentialGrant<'a, <Self::Backend as AuthBackend>::BearerGrant>,
        target: <Self::Target as Target<Self::Backend>>::View<'a>,
    ) -> Decision;
}
impl<A: Action<Target = TenantScope>> crate::TenantAction for A
where
    <A::Backend as AuthBackend>::Membership: crate::rules::MemberOf<
            <A::Backend as AuthBackend>::User,
            <A::Backend as AuthBackend>::TenantId,
        >,
{
    fn matches_tenant(
        user: &<Self::Backend as AuthBackend>::User,
        member: &<Self::Backend as AuthBackend>::Membership,
        tenant: &<Self::Backend as AuthBackend>::TenantId,
    ) -> bool {
        crate::rules::MemberOf::tenant_for(member, user) == Some(tenant)
    }

    type Backend = A::Backend;
    type Kind = A::Kind;
    fn decide(
        self,
        user: &<Self::Backend as AuthBackend>::User,
        m: &<Self::Backend as AuthBackend>::Membership,
        g: CredentialGrant<'_, <Self::Backend as AuthBackend>::BearerGrant>,
    ) -> Decision {
        Action::decide(self, user, g, m)
    }
}
// Only policies that accept caller-supplied records can mint borrowed proofs.
// A keyed policy must first go through the facade's transaction-bound loader.
#[diagnostic::do_not_recommend]
impl<B: AuthBackend, R: Resource<TenantId = B::TenantId>, A> crate::Action for A
where
    A: Action<Backend = B, Target = R>
        + crate::rules::Action<On: crate::rules::Binding<Source = crate::rules::Supplied>>,
{
    type Backend = A::Backend;
    type Kind = A::Kind;
    type Resource = A::Target;
    fn decide(
        self,
        user: &<Self::Backend as AuthBackend>::User,
        m: Option<&<Self::Backend as AuthBackend>::Membership>,
        g: CredentialGrant<'_, <Self::Backend as AuthBackend>::BearerGrant>,
        r: &Self::Resource,
    ) -> Decision {
        <A as Action>::decide(self, user, g, (m, r))
    }
}
