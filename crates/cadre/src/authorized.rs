//! Reads borrow the resource. Writes own their target and borrow the live transaction.
use crate::auth::unified::{Action, Target, TenantScope};
use crate::{
    Auth, AuthBackend, AuthRecheck, Cx, Database, IdempotencyKey, PrimaryDb, Result, Tx,
    data::IdempotencyOperation,
};
use crate::{
    Resource,
    auth::{Read, Write},
};
use serde::{Serialize, de::DeserializeOwned};

/// A checked write action selects exactly one input path.
mod private {
    use super::*;
    pub trait Resolved<D> {}
    impl<A: Action<Kind = Write, Target = R> + Source, R: Load<A, D, A::Strategy>, D: Database>
        Resolved<D> for A
    {
    }
}
pub trait Resolve<D: Database = PrimaryDb>: Action<Kind = Write> + private::Resolved<D> {
    type Input: Send;
    fn resolve(
        self,
        tx: &mut Tx<'_, D>,
        actor: &<Self::Backend as AuthBackend>::User,
        input: Self::Input,
    ) -> impl Future<Output = Result<Self::Target>> + Send;
}
use crate::auth::rules::{Action as Policy, Binding, Key, Supplied};
#[doc(hidden)]
pub trait Source {
    type Strategy;
}
impl<A: Policy> Source for A {
    type Strategy = <A::On as Binding>::Source;
}
pub trait Direct: Action<Kind = Write> + Source<Strategy = Supplied> {}
impl<R: Resource, A: Action<Kind = Write, Target = R> + Source<Strategy = Supplied>> Direct for A {}
/// Each (action, resource, database) pair has at most one input.
#[diagnostic::on_unimplemented(
    message = "no loader for `{A}` on `{Self}` in `{D}`",
    note = "implement Load<{A}, {D}> on the target of ByKey"
)]
pub trait Load<
    A: Action<Kind = Write, Target = Self> + Source<Strategy = S>,
    D: Database = PrimaryDb,
    S = Key,
>: Resource + Sized
{
    type Input: Send;
    fn load(
        tx: &mut Tx<'_, D>,
        actor: &<A::Backend as AuthBackend>::User,
        action: A,
        input: Self::Input,
    ) -> impl Future<Output = Result<Self>> + Send;
}
impl<R: Resource, A: Direct<Target = R>, D: Database> Load<A, D, Supplied> for R {
    type Input = R;
    async fn load(
        _: &mut Tx<'_, D>,
        _: &<A::Backend as AuthBackend>::User,
        _: A,
        row: R,
    ) -> Result<Self> {
        Ok(row)
    }
}
impl<A: Action<Kind = Write, Target = R> + Source, R: Load<A, D, A::Strategy>, D: Database>
    Resolve<D> for A
{
    type Input = <R as Load<A, D, A::Strategy>>::Input;
    async fn resolve(
        self,
        tx: &mut Tx<'_, D>,
        actor: &<A::Backend as AuthBackend>::User,
        input: Self::Input,
    ) -> Result<R> {
        R::load(tx, actor, self, input).await
    }
}
type User<A> = <<A as Action>::Backend as AuthBackend>::User;
type Value<A> = <<A as Action>::Target as Target<<A as Action>::Backend>>::Value;
#[doc(hidden)]
pub trait Mode {
    fn pair<'s, 'a: 's, T: 'static, U: 'static, X>(
        data: &'s Self::State<'a, T, U, X>,
    ) -> (&'s T, &'s U);

    type State<'a, T: 'static, U: 'static, X>;
}
impl Mode for Read {
    fn pair<'s, 'a: 's, T: 'static, U: 'static, X>(
        data: &'s Self::State<'a, T, U, X>,
    ) -> (&'s T, &'s U) {
        *data
    }
    type State<'a, T: 'static, U: 'static, X> = (&'a T, &'a U);
}
impl Mode for Write {
    fn pair<'s, 'a: 's, T: 'static, U: 'static, X>(
        data: &'s Self::State<'a, T, U, X>,
    ) -> (&'s T, &'s U) {
        (&data.1, &data.2)
    }
    type State<'a, T: 'static, U: 'static, X> = (X, T, U);
}
/// Evidence for one action. Reads borrow admission state. Writes own the target
/// and actor, borrowing the transaction exclusively until the command consumes it.
/// The lifetimes describe the operation and the underlying database transaction.
pub struct Proof<'a, 'b, A: Action, D: Database = PrimaryDb>
where
    A::Kind: Mode,
{
    state: <A::Kind as Mode>::State<'a, Value<A>, User<A>, &'a mut Tx<'b, D>>,
    action: A,
    cx: &'a Cx,
}
impl<'a, 'b, A: Action, D: Database> Proof<'a, 'b, A, D>
where
    A::Kind: Mode,
{
    pub fn resource(&self) -> &Value<A>
    where
        A::Target: Resource,
    {
        A::Kind::pair::<Value<A>, User<A>, &'a mut Tx<'b, D>>(&self.state).0
    }
    pub fn user(&self) -> &User<A> {
        A::Kind::pair::<Value<A>, User<A>, &'a mut Tx<'b, D>>(&self.state).1
    }
}
impl<'a, A: Action<Kind = Read, Target = TenantScope>> Proof<'a, '_, A> {
    pub fn tenant_id(&self) -> &'a <A::Backend as AuthBackend>::TenantId {
        self.state.0
    }
}
#[doc(hidden)]
pub struct Implied;
pub struct Explicit;
pub trait ReadInput<'a, A: Action<Kind = Read>, Form> {
    fn check(self, auth: &Auth<A::Backend>, cx: &'a Cx) -> Result<Proof<'a, 'a, A>>;
}
impl<'a, A: Action<Kind = Read, Target = TenantScope>> ReadInput<'a, A, Explicit> for A
where
    <A::Backend as AuthBackend>::Membership:
        crate::MemberOf<<A::Backend as AuthBackend>::User, <A::Backend as AuthBackend>::TenantId>,
{
    fn check(self, auth: &Auth<A::Backend>, cx: &'a Cx) -> Result<Proof<'a, 'a, A>> {
        let checked = auth.authorize_tenant_read(cx, self)?;
        Ok(Proof {
            state: (checked.tenant_id(), auth.user(cx)?),
            action: self,
            cx,
        })
    }
}
impl<
    'a,
    B: AuthBackend,
    R: Resource<TenantId = B::TenantId>,
    A: Action<Backend = B, Kind = Read, Target = R>,
> ReadInput<'a, A, Explicit> for (A, &'a R)
{
    fn check(self, auth: &Auth<B>, cx: &'a Cx) -> Result<Proof<'a, 'a, A>> {
        let checked = auth.authorize_read(cx, self.0, self.1)?;
        Ok(Proof {
            state: (checked.resource(), auth.user(cx)?),
            action: self.0,
            cx,
        })
    }
}
impl<
    'a,
    B: AuthBackend,
    R: Resource<TenantId = B::TenantId>,
    A: Default + Action<Backend = B, Kind = Read, Target = R>,
> ReadInput<'a, A, Implied> for &'a R
{
    fn check(self, auth: &Auth<B>, cx: &'a Cx) -> Result<Proof<'a, 'a, A>> {
        (A::default(), self).check(auth, cx)
    }
}
impl<B: AuthBackend> Auth<B> {
    /// Authorize a borrowed read using the request identity.
    pub fn read<'a, A: Action<Backend = B, Kind = Read>, Form>(
        &self,
        cx: &'a Cx,
        input: impl ReadInput<'a, A, Form>,
    ) -> Result<Proof<'a, 'a, A>> {
        input.check(self, cx)
    }
}
#[doc(hidden)]
pub struct ByName;
#[doc(hidden)]
pub struct ByScope;
#[doc(hidden)]
pub struct ByRecord;
#[doc(hidden)]
pub struct ByAction;
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "invalid write input `{Self}` for this action",
    label = "this action cannot take that input",
    note = "pass the owned record for Write or the declared Load::Input key for ByKey"
)]
pub trait WriteInput<B: AuthBackend, A: Action<Backend = B, Kind = Write>, D: Database, Form>:
    Send + Sized
{
    fn check_write<'a, 'b>(
        self,
        auth: &Auth<B>,
        cx: &'a Cx,
        tx: &'a mut Tx<'b, D>,
    ) -> impl Future<Output = Result<Proof<'a, 'b, A, D>>> + Send
    where
        B: for<'db> AuthRecheck<Tx<'db, D>>;
}
#[diagnostic::do_not_recommend]
impl<B: AuthBackend, A: Action<Backend = B, Kind = Write, Target = TenantScope>, D: Database>
    WriteInput<B, A, D, ByName> for A
where
    B::Membership: crate::MemberOf<B::User, B::TenantId>,
{
    async fn check_write<'a, 'b>(
        self,
        auth: &Auth<B>,
        cx: &'a Cx,
        tx: &'a mut Tx<'b, D>,
    ) -> Result<Proof<'a, 'b, A, D>>
    where
        B: for<'db> AuthRecheck<Tx<'db, D>>,
    {
        let scoped = tx.authorization_context(cx)?;
        let checked = auth.authorize_tenant_in_tx(&scoped, tx, self).await?;
        let tenant = checked.tenant_id().clone();
        Ok(Proof {
            state: (tx, tenant, checked.into_user()),
            cx,
            action: self,
        })
    }
}
#[diagnostic::do_not_recommend]
impl<
    B: AuthBackend,
    A: Default + Action<Backend = B, Kind = Write, Target = TenantScope>,
    D: Database,
> WriteInput<B, A, D, ByScope> for TenantScope
where
    B::Membership: crate::MemberOf<B::User, B::TenantId>,
{
    async fn check_write<'a, 'b>(
        self,
        auth: &Auth<B>,
        cx: &'a Cx,
        tx: &'a mut Tx<'b, D>,
    ) -> Result<Proof<'a, 'b, A, D>>
    where
        B: for<'db> AuthRecheck<Tx<'db, D>>,
    {
        A::default().check_write(auth, cx, tx).await
    }
}
#[diagnostic::do_not_recommend]
impl<
    B: AuthBackend,
    R: Resource<TenantId = B::TenantId>,
    A: Default + Direct<Backend = B, Target = R>,
    D: Database,
> WriteInput<B, A, D, ByRecord> for R
{
    async fn check_write<'a, 'b>(
        self,
        auth: &Auth<B>,
        cx: &'a Cx,
        tx: &'a mut Tx<'b, D>,
    ) -> Result<Proof<'a, 'b, A, D>>
    where
        B: for<'db> AuthRecheck<Tx<'db, D>>,
    {
        auth.prove_as(cx, tx, A::default(), self).await
    }
}
#[diagnostic::do_not_recommend]
impl<
    B: AuthBackend,
    R: Resource<TenantId = B::TenantId>,
    A: Resolve<D, Backend = B, Target = R>,
    D: Database,
> WriteInput<B, A, D, ByAction> for (A, A::Input)
{
    async fn check_write<'a, 'b>(
        self,
        auth: &Auth<B>,
        cx: &'a Cx,
        tx: &'a mut Tx<'b, D>,
    ) -> Result<Proof<'a, 'b, A, D>>
    where
        B: for<'db> AuthRecheck<Tx<'db, D>>,
    {
        auth.prove_as(cx, tx, self.0, self.1).await
    }
}
impl<B: AuthBackend> Auth<B> {
    /// Recheck live authority, take the target, and lend the transaction to one command.
    pub fn write<'a, 'b, A: Action<Kind = Write, Backend = B>, D: Database, Form>(
        &self,
        cx: &'a Cx,
        tx: &'a mut Tx<'b, D>,
        input: impl WriteInput<B, A, D, Form>,
    ) -> impl Future<Output = Result<Proof<'a, 'b, A, D>>> + Send
    where
        B: for<'db> AuthRecheck<Tx<'db, D>>,
    {
        input.check_write(self, cx, tx)
    }
}

impl<B: AuthBackend> Auth<B> {
    /// Run a keyed command in its own transaction. Errors drop the uncommitted transaction.
    pub async fn execute<A, D, T, R>(
        &self,
        cx: &Cx,
        db: &mut crate::Db<D>,
        key: A::Input,
        f: impl AsyncFnOnce(Proof<'_, '_, A, D>, T) -> Result<R>
        + for<'op, 'db> Invoke<Proof<'op, 'db, A, D>, T, R>
        + Send,
        input: T,
    ) -> Result<R>
    where
        A::Target: Resource<TenantId = B::TenantId> + Target<B, Value = A::Target>,
        A: Resolve<D, Backend = B> + Default + Source<Strategy = Key>,
        D: Database,
        for<'db> B: AuthRecheck<Tx<'db, D>>,
        R: Send,
        T: Send,
    {
        let mut tx = db.begin().await?;
        let proof = self.prove(cx, &mut tx, key).await?;
        let output = f.invoke(proof, input).await?;
        tx.commit().await?;
        Ok(output)
    }
    async fn prove<'op, 'db, A, D>(
        &self,
        cx: &'op Cx,
        tx: &'op mut Tx<'db, D>,
        input: A::Input,
    ) -> Result<Proof<'op, 'db, A, D>>
    where
        A::Target: Resource<TenantId = B::TenantId> + Target<B, Value = A::Target>,
        A: Resolve<D, Backend = B> + Default,
        D: Database,
        B: AuthRecheck<Tx<'db, D>>,
    {
        self.prove_as(cx, tx, A::default(), input).await
    }
    async fn prove_as<'op, 'db, A, D>(
        &self,
        cx: &'op Cx,
        tx: &'op mut Tx<'db, D>,
        action: A,
        input: A::Input,
    ) -> Result<Proof<'op, 'db, A, D>>
    where
        A::Target: Resource<TenantId = B::TenantId> + Target<B, Value = A::Target>,
        A: Resolve<D, Backend = B>,
        D: Database,
        B: AuthRecheck<Tx<'db, D>>,
    {
        let scoped = tx.authorization_context(cx)?;
        let resource = action.resolve(tx, self.user(cx)?, input).await?;
        let proof = self.authorize_in_tx(&scoped, tx, action, &resource).await?;
        let user = proof.into_user();
        Ok(Proof {
            state: (tx, resource, user),
            cx,
            action,
        })
    }
}
impl<'op, 'db, A: Action<Kind = Write>, D: Database> Proof<'op, 'db, A, D> {
    pub fn action(&self) -> A {
        self.action
    }
    /// Consume this grant and return the writer, checked resource or tenant ID,
    /// and actor. The application still controls which queries run on the writer.
    pub fn into_parts(
        self,
    ) -> (
        &'op mut Tx<'db, D>,
        Value<A>,
        <A::Backend as AuthBackend>::User,
    ) {
        self.state
    }

    /// Run once in a savepoint, or return the existing receipt. Include actor,
    /// target and request data in the binding when they affect replay identity.
    /// The caller commits the enclosing transaction.
    pub async fn idempotent<R>(
        self,
        key: IdempotencyKey,
        input: &(impl Serialize + ?Sized),
        f: impl AsyncFnOnce(Proof<'_, '_, A, D>) -> Result<R>
        + for<'a, 'b> IdempotencyOperation<Proof<'a, 'b, A, D>, R>
        + Send,
    ) -> Result<R>
    where
        R: Serialize + DeserializeOwned + Send,
    {
        let Self {
            state: (tx, resource, user),
            cx,
            action,
        } = self;
        tx.idempotent(cx, key, input, async move |nested| {
            f.run(Proof {
                state: (nested, resource, user),
                cx,
                action,
            })
            .await
        })
        .await
    }
}

#[doc(hidden)]
pub trait Invoke<P, T, R> {
    fn invoke(self, p: P, t: T) -> impl Future<Output = Result<R>> + Send;
}
impl<F, Fut, P, T, R> Invoke<P, T, R> for F
where
    F: FnOnce(P, T) -> Fut,
    Fut: Future<Output = Result<R>> + Send,
{
    fn invoke(self, p: P, t: T) -> impl Future<Output = Result<R>> + Send {
        self(p, t)
    }
}

#[doc(hidden)]
pub trait CaseAt<const TAG: u8>: Action<Kind = Write> {
    type Checked<'op, 'db, D: Database>
    where
        'db: 'op;
    fn check_case<'op, 'db, D: Database>(
        grant: Proof<'op, 'db, Self, D>,
    ) -> Result<Self::Checked<'op, 'db, D>>;
}
#[doc(hidden)]
pub type CaseParts<'op, 'db, A, D> = (&'op mut Tx<'db, D>, Value<A>, User<A>);

/// Declare fieldless operations with distinct proof types.
#[macro_export]
macro_rules! action_cases {
    ($(#[$meta:meta])* $vis:vis enum $action:ident { $($(#[$attr:meta])* $v:ident),+ $(,)? }) => {
        $(#[$meta])*
        #[repr(u8)]
        $vis enum $action { $($(#[$attr])* $v),+ }
        const _: () = {
            mod proofs {
                use super::$action;
                $(
                    #[doc = concat!("A checked ", stringify!($action), "::", stringify!($v), " operation.")]
                    pub struct $v<'op, 'db, D: $crate::Database = $crate::PrimaryDb> {
                        proof: $crate::Proof<'op, 'db, $action, D>,
                    }
                    impl<'op, 'db, D: $crate::Database> $v<'op, 'db, D> {
                        /// Consume the proof to recover its transaction, target and actor.
                        pub fn into_parts(self) -> $crate::CaseParts<'op, 'db, $action, D> {
                            self.proof.into_parts()
                        }
                    }
                    impl $crate::CaseAt<{ $action::$v as u8 }> for $action {
                        type Checked<'op, 'db, D: $crate::Database> = $v<'op, 'db, D> where 'db: 'op;
                        fn check_case<'op, 'db, D: $crate::Database>(
                            grant: $crate::Proof<'op, 'db, Self, D>
                        ) -> $crate::Result<Self::Checked<'op, 'db, D>> {
                            match grant.action() {
                                $action::$v => Ok($v { proof: grant }),
                                _ => Err($crate::topcoat::router::error::forbidden().into()),
                            }
                        }
                    }
                )+
            }
        };
    };
}
/// The proof for one variant of a write action. Defaults to the primary database.
#[macro_export]
macro_rules! case {
    ($action:ident :: $v:ident) => {
        <$action as $crate::CaseAt<{ $action::$v as u8 }>>::Checked<'_, '_, $crate::PrimaryDb>
    };
    ($action:ident :: $v:ident, $db:ty) => {
        <$action as $crate::CaseAt<{ $action::$v as u8 }>>::Checked<'_, '_, $db>
    };
}
/// Match an authorized operation. Each arm gets its own proof type.
#[macro_export]
macro_rules! match_case {
    ($proof:ident as $binding:ident; $($action:ident :: $v:ident => $body:expr),+ $(,)?) => {{
        match $proof.action() {
            $($action::$v => {
                let $binding = <_ as $crate::CaseAt<{ $action::$v as u8 }>>::check_case($proof)?;
                $body
            }),+
        }
    }};

    ($proof:ident as $binding:ident; $($action:ident :: $v:ident => $body:expr,)* _ => $fallback:expr $(,)?) => {{
        ::core::compile_error!("expected Action::Variant => expression in each arm, without a wildcard");
    }};

    // Keep an incomplete arm visible to the editor, but never accept it as a valid dispatch.
    ($proof:ident as $binding:ident; $($tail:tt)*) => {{
        ::core::compile_error!("expected Action::Variant => expression in each arm");
        match $proof.action() { $($tail)* }
    }};
}
