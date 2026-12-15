//! Domain policies for global, tenant and record operations.
use crate::{
    ActionKind, AuthBackend, CredentialGrant, Decision, Resource,
    unified::{self, Target, TenantScope},
};
use std::marker::PhantomData;

/// A tenant that the given user belongs to according to this row.
pub trait MemberOf<U, T> {
    fn tenant_for(&self, user: &U) -> Option<&T>;
}
impl<U, T> MemberOf<U, T> for () {
    fn tenant_for(&self, _: &U) -> Option<&T> {
        None
    }
}

/// Request-only policy (the default).
pub struct Request;
/// Opt a record write into worker rechecks. Delegation never implies a live session.
pub struct AllowJobs;
/// Load the record in a request command. Use `ByKey<R>` for a scoped record or
/// `ByKey<Global<B, R>>` for one without a tenant. Borrowed checks and delegated
/// workers take supplied records and cannot use this policy.
pub struct ByKey<R>(PhantomData<R>);
#[doc(hidden)]
pub struct Supplied;
#[doc(hidden)]
pub struct Key;
#[doc(hidden)]
pub struct Scoped;
#[doc(hidden)]
pub struct Unscoped;
#[doc(hidden)]
pub struct Rule<B, K, T, P, S, M>(PhantomData<(B, K, T, P, S, M)>);

/// An existing Resource with no tenant. A scoped row never qualifies as global.
pub struct Global<B, R>(PhantomData<(B, R)>);

/// A record whose backend and tenant are determined by the record itself.
/// Cadre derives the lower-level Resource implementation from this contract.
pub trait ScopedResource: Send + Sync + 'static {
    type Backend: AuthBackend;
    fn tenant(&self) -> &<Self::Backend as AuthBackend>::TenantId;
}
impl<R: ScopedResource> Resource for R {
    type TenantId = <R::Backend as AuthBackend>::TenantId;
    fn tenant_id(&self) -> Option<&Self::TenantId> {
        Some(self.tenant())
    }
}
/// A tenant collection, including creation before a record exists.
pub struct Within<B>(PhantomData<B>);
#[doc(hidden)]
pub trait Bound {
    type Auth: AuthBackend;
    type Item;
    type Scope;
    type Source;
}
impl<B: AuthBackend, R: Resource<TenantId = B::TenantId>> Bound for Global<B, R> {
    type Auth = B;
    type Item = R;
    type Source = Supplied;
    type Scope = Unscoped;
}
impl<R: ScopedResource> Bound for R {
    type Auth = R::Backend;
    type Scope = Scoped;
    type Item = R;
    type Source = Supplied;
}
impl<B: AuthBackend> Bound for Within<B> {
    type Auth = B;
    type Scope = Scoped;
    type Item = TenantScope;
    type Source = Supplied;
}
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "invalid write policy for `{Self}`",
    note = "ByKey requires a record and a request command. AllowJobs requires a supplied record."
)]
pub trait Permission<P>: Bound {
    type Target;
}
impl<T: Bound> Permission<Request> for T {
    type Target = T::Item;
}
// Workers currently receive records supplied by the job.
#[diagnostic::do_not_recommend]
impl<T: Bound<Source = Supplied, Item: Resource>> Permission<AllowJobs> for T {
    type Target = T::Item;
}

// A key changes only how the record enters a command. Keep its original
// backend and membership rules. Collections and nested keys are not records.
impl<T: Bound<Source = Supplied>> Bound for ByKey<T>
where
    T::Item: Resource,
{
    type Auth = T::Auth;
    type Scope = T::Scope;
    type Item = T::Item;
    type Source = Key;
}

#[doc(hidden)]
pub trait Readable: Bound {
    type Record;
}
impl<T: Bound<Source = Supplied>> Readable for T {
    type Record = T::Item;
}
/// Read a borrowed record or a tenant collection.
/// Check the request identity against a borrowed record or a tenant.
pub type Read<T> = Rule<
    <T as Bound>::Auth,
    crate::Read,
    <T as Readable>::Record,
    Request,
    Supplied,
    <T as Bound>::Scope,
>;
/// Write a supplied record, a keyed target, or a tenant collection.
/// Check live authority in a transaction. Record writes can opt in to jobs.
pub type Write<T, P = Request> = Rule<
    <T as Bound>::Auth,
    crate::Write,
    <T as Permission<P>>::Target,
    P,
    <T as Bound>::Source,
    <T as Bound>::Scope,
>;
pub(crate) mod eligible {
    use super::*;
    pub trait Sealed {}
    #[diagnostic::do_not_recommend]
    impl<B, T, M, A: Action<On = Rule<B, crate::Write, T, AllowJobs, Supplied, M>>> Sealed for A {}
}
#[diagnostic::do_not_recommend]
impl<
    B: AuthBackend,
    T: Resource<TenantId = B::TenantId>
        + Subject<B, M>
        + for<'a> Target<B, View<'a> = (Option<&'a B::Membership>, &'a T)>,
    M,
    A: Action<On = Rule<B, crate::Write, T, AllowJobs, Supplied, M>>,
> crate::DelegatedAction for A
where
    B::Membership: MemberOf<B::User, B::TenantId>,
{
    fn decide_delegated(
        self,
        user: &B::User,
        member: Option<&B::Membership>,
        scope: Option<&B::BearerGrant>,
        target: &T,
    ) -> Decision {
        let (member, target) = match <T as Subject<B, M>>::split((member, target), user) {
            Ok(pair) => pair,
            Err(d) => return d,
        };
        Action::decide(
            self,
            &Context {
                user,
                member,
                target,
                authority: Authority::Delegated(scope),
            },
        )
    }
}
#[doc(hidden)]
pub trait Binding {
    type Source;
    type Backend: AuthBackend;
    type Scope;
    type Target: Subject<Self::Backend, Self::Scope>;
}
impl<B: AuthBackend, K: ActionKind, T: Subject<B, M>, P, S, M> Binding for Rule<B, K, T, P, S, M>
where
    B::Membership: MemberOf<B::User, B::TenantId>,
{
    type Scope = M;
    type Source = S;
    type Backend = B;
    type Target = T;
}
/// Select the input and operation once. The check receives the validated subject.
pub trait Action: Copy + Send + Sync + 'static {
    type On: Binding;
    /// Choose an explicit action for a record, key or enum operation.
    fn on<T>(self, target: T) -> (Self, T) {
        (self, target)
    }

    fn decide(self, check: &Check<'_, Self>) -> Decision;
}
pub type Check<'a, A> = Input<'a, <A as Action>::On>;
pub type Input<'a, S> =
    Context<'a, <S as Binding>::Backend, <S as Binding>::Target, <S as Binding>::Scope>;
enum Authority<'a, G> {
    Session,
    Bearer(&'a G),
    Delegated(Option<&'a G>),
}
#[non_exhaustive]
pub struct Context<'a, B: AuthBackend, T: Subject<B, M>, M> {
    pub user: &'a B::User,
    pub member: T::Member<'a>,
    pub target: &'a T,
    authority: Authority<'a, B::BearerGrant>,
}
impl<'a, B: AuthBackend, T: Subject<B, Scoped, Member<'a> = &'a B::Membership>>
    Context<'a, B, T, Scoped>
{
    pub fn check_tenant<A: Action>(&self, action: A) -> Decision
    where
        A::On: Binding<Backend = B, Target = TenantScope, Scope = Scoped>,
    {
        Action::decide(
            action,
            &Context {
                user: self.user,
                member: self.member,
                target: &TenantScope,
                authority: match self.authority {
                    Authority::Session => Authority::Session,
                    Authority::Bearer(scope) => Authority::Bearer(scope),
                    Authority::Delegated(scope) => Authority::Delegated(scope),
                },
            },
        )
    }
}
impl<B: AuthBackend, T: Subject<B, M>, M> Context<'_, B, T, M> {
    /// A browser session. A delegated account does not count as a session.
    pub fn is_session(&self) -> bool {
        matches!(self.authority, Authority::Session)
    }
    /// True only for a bearer presented on this request, including when a job
    /// could carry equivalent scope restrictions.
    pub fn is_bearer(&self) -> bool {
        matches!(self.authority, Authority::Bearer(_))
    }
    /// A worker acting for a user without additional grant restrictions.
    pub fn is_delegated_user(&self) -> bool {
        matches!(self.authority, Authority::Delegated(None))
    }
    /// Apply a scope predicate to bearer credentials and scoped delegations.
    /// Full-user authority skips this predicate. Check the user or role separately.
    pub fn allows(&self, test: impl FnOnce(&B::BearerGrant) -> bool) -> bool {
        match self.authority {
            Authority::Session | Authority::Delegated(None) => true,
            Authority::Bearer(scope) | Authority::Delegated(Some(scope)) => test(scope),
        }
    }
}
impl Decision {
    pub fn allow_if(ok: bool) -> Self {
        if ok { Self::Allow } else { Self::Deny }
    }
    pub fn require(self, ok: bool) -> Self {
        match self {
            Self::Allow => Self::allow_if(ok),
            other => other,
        }
    }
}
#[doc(hidden)]
pub trait Subject<B: AuthBackend, M>: Target<B> + Sized {
    type Member<'a>;
    fn split<'a>(
        view: Self::View<'a>,
        user: &B::User,
    ) -> Result<(Self::Member<'a>, &'a Self), Decision>
    where
        B::Membership: MemberOf<B::User, B::TenantId>;
}
impl<B: AuthBackend> Subject<B, Scoped> for TenantScope {
    type Member<'a> = &'a B::Membership;
    fn split<'a>(
        view: Self::View<'a>,
        user: &B::User,
    ) -> Result<(Self::Member<'a>, &'a Self), Decision>
    where
        B::Membership: MemberOf<B::User, B::TenantId>,
    {
        view.tenant_for(user).ok_or(Decision::Deny)?;
        Ok((view, &TenantScope))
    }
}
impl<B: AuthBackend, T: Resource<TenantId = B::TenantId>> Subject<B, Unscoped> for T {
    type Member<'a> = ();
    fn split<'a>(
        (member, record): Self::View<'a>,
        _: &B::User,
    ) -> Result<((), &'a Self), Decision> {
        if member.is_some() || record.tenant_id().is_some() {
            return Err(Decision::Hide);
        }
        Ok(((), record))
    }
}
impl<B: AuthBackend, T: Resource<TenantId = B::TenantId>> Subject<B, Scoped> for T {
    type Member<'a> = &'a B::Membership;
    fn split<'a>(
        (member, record): Self::View<'a>,
        user: &B::User,
    ) -> Result<(Self::Member<'a>, &'a Self), Decision>
    where
        B::Membership: MemberOf<B::User, B::TenantId>,
    {
        let tenant = record.tenant_id().ok_or(Decision::Hide)?;
        let member = member
            .filter(|m| m.tenant_for(user) == Some(tenant))
            .ok_or(Decision::Hide)?;
        Ok((member, record))
    }
}
impl<
    A: Action<On = Rule<B, K, T, P, S, M>>,
    B: AuthBackend,
    K: ActionKind,
    T: Subject<B, M>,
    P,
    S,
    M,
> unified::Action for A
where
    B::Membership: MemberOf<B::User, B::TenantId>,
{
    type Backend = B;
    type Kind = K;
    type Target = T;
    fn decide<'a>(
        self,
        user: &'a B::User,
        grant: CredentialGrant<'a, B::BearerGrant>,
        target: T::View<'a>,
    ) -> Decision {
        let (member, target) = match <T as Subject<B, M>>::split(target, user) {
            Ok(pair) => pair,
            Err(d) => return d,
        };
        Action::decide(
            self,
            &Context {
                user,
                member,
                target,
                authority: match grant {
                    CredentialGrant::Session => Authority::Session,
                    CredentialGrant::Bearer(g) => Authority::Bearer(g),
                },
            },
        )
    }
}
