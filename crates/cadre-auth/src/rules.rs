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
#[doc(hidden)]
pub struct Supplied;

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
}
impl<B: AuthBackend, R: Resource<TenantId = B::TenantId>> Bound for Global<B, R> {
    type Auth = B;
    type Item = R;
    type Scope = Unscoped;
}
impl<R: ScopedResource> Bound for R {
    type Auth = R::Backend;
    type Scope = Scoped;
    type Item = R;
}
impl<B: AuthBackend> Bound for Within<B> {
    type Auth = B;
    type Scope = Scoped;
    type Item = TenantScope;
}
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "invalid write policy `{Self}` for `{T}`",
    note = "use ByKey<Key> for a record lookup or AllowJobs for a supplied record"
)]
pub trait Permission<T: Bound> {
    type Source;
}
impl<T: Bound> Permission<T> for Request {
    type Source = Supplied;
}
impl<T: Bound<Item: Resource>> Permission<T> for AllowJobs {
    type Source = Supplied;
}

// Separate the argument type from the loader obligation. Even when the loader
// is missing, callers can still type-check the key and the command independently.
// The facade supplies the transaction type without an ORM dependency here.
#[doc(hidden)]
pub trait Spec<A: Action> {
    type Input: Send;
    type Tx<'a>;
}
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "no loader for `{A}` on `{R}`",
    label = "this action needs a transactional lookup",
    note = "implement Load<{A}> for {R}"
)]
pub trait Checked<A: Action, R = <<A as Action>::On as Binding>::Target>: Spec<A> {
    fn resolve(
        tx: &mut Self::Tx<'_>,
        actor: &<<A::On as Binding>::Backend as AuthBackend>::User,
        action: A,
        input: Self::Input,
    ) -> impl Future<Output = topcoat::Result<R>> + Send;
}
impl<A: Action> Spec<A> for Supplied {
    type Input = <A::On as Binding>::Target;
    type Tx<'a> = ();
}
impl<A: Action<On: Binding<Target = R>>, R: Send> Checked<A, R> for Supplied {
    async fn resolve(
        _: &mut Self::Tx<'_>,
        _: &<<A::On as Binding>::Backend as AuthBackend>::User,
        _: A,
        row: Self::Input,
    ) -> topcoat::Result<R> {
        Ok(row)
    }
}
/// Read a borrowed record or a tenant collection.
pub type Read<T> = Rule<
    <T as Bound>::Auth,
    crate::Read,
    <T as Bound>::Item,
    Request,
    Supplied,
    <T as Bound>::Scope,
>;
/// Write a supplied record, a keyed target, or a tenant collection.
/// Use `Write<Record, ByKey<Key>>` for a transactional lookup or
/// `Write<Record, AllowJobs>` for a supplied record eligible for worker rechecks.
pub type Write<T, P = Request> = Rule<
    <T as Bound>::Auth,
    crate::Write,
    <T as Bound>::Item,
    P,
    <P as Permission<T>>::Source,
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
    type Kind: ActionKind;
    type Source;
    type Backend: AuthBackend;
    type Scope;
    type Target: Subject<Self::Backend, Self::Scope>;
}
impl<B: AuthBackend, K: ActionKind, T: Subject<B, M>, P, S, M> Binding for Rule<B, K, T, P, S, M>
where
    B::Membership: MemberOf<B::User, B::TenantId>,
{
    type Kind = K;
    type Scope = M;
    type Source = S;
    type Backend = B;
    type Target = T;
}
/// Select the input and operation once. The check receives the validated subject.
pub trait Action: Copy + Send + Sync + 'static {
    type On: Binding<Source: Checked<Self>>;
    /// Choose an explicit action for a record, key or enum operation.
    fn on<'a>(self, target: ActionInput<'a, Self>) -> (Self, ActionInput<'a, Self>) {
        (self, target)
    }

    fn decide(self, check: &Check<'_, Self>) -> Decision;
}
#[doc(hidden)]
pub type ActionInput<'a, A> = <<<A as Action>::On as Binding>::Kind as ActionKind>::Argument<
    'a,
    <<<A as Action>::On as Binding>::Source as Spec<A>>::Input,
>;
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
