//! Reads borrow the resource. Writes own their target and borrow the live transaction.
use crate::auth::rules::{Action as Policy, Binding, Bound, Checked, Permission, Spec, Supplied};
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

// Only the command path can construct this adapter, after resolving its input.
#[derive(Copy, Clone)]
struct ResolvedRecord<A>(A);
impl<B, R, A> crate::auth::Action for ResolvedRecord<A>
where
    B: AuthBackend,
    R: Resource<TenantId = B::TenantId>,
    A: Action<Backend = B, Kind = Write, Target = R>,
{
    type Backend = B;
    type Resource = R;
    type Kind = Write;
    fn decide(
        self,
        user: &B::User,
        member: Option<&B::Membership>,
        grant: crate::CredentialGrant<'_, B::BearerGrant>,
        resource: &R,
    ) -> crate::Decision {
        self.0.decide(user, grant, (member, resource))
    }
}

trait Direct: Action<Kind = Write> + Policy<On: Binding<Source = Supplied>> {}
impl<A: Action<Kind = Write> + Policy<On: Binding<Source = Supplied>>> Direct for A {}

/// Resolve a write target from a key in the command's transaction.
/// Use `Write<Record, ByKey<Key>>` and implement [`Load`] on the record.
/// A secondary database requires `ByKey<Key, D>` and a backend that can
/// recheck authorization in a transaction on `D`.
pub struct ByKey<K, D = PrimaryDb>(std::marker::PhantomData<(K, D)>);
impl<T: Bound<Item: Resource>, K: Send, D: Database> Permission<T> for ByKey<K, D> {
    type Source = Self;
}
impl<A: Policy, K: Send, D: Database> Spec<A> for ByKey<K, D> {
    type Input = K;
    type Tx<'db> = Tx<'db, D>;
}
type Src<A> = <<A as Policy>::On as Binding>::Source;
type Actor<A> = <<<A as Policy>::On as Binding>::Backend as AuthBackend>::User;
type Input<A> = <Src<A> as Spec<A>>::Input;
#[doc(hidden)]
pub trait Storage {
    type Db: Database;
}
impl<K, D: Database> Storage for ByKey<K, D> {
    type Db = D;
}
impl Storage for Supplied {
    type Db = PrimaryDb;
}
#[doc(hidden)]
pub trait Keyed: Storage {}
impl<K, D: Database> Keyed for ByKey<K, D> {}

type DbFor<A> = <Src<A> as Storage>::Db;

/// Look up and optionally lock the record before the live authorization check.
/// The admitted actor may be stale. Leave mutations to the authorized command.
/// The action selects the key type, database, actor and returned record.
pub trait Load<A: Policy<On: Binding<Target = Self>>>: Resource + Sized
where
    Src<A>: Keyed,
{
    fn load(
        tx: &mut Tx<'_, DbFor<A>>,
        actor: &Actor<A>,
        action: A,
        input: Input<A>,
    ) -> impl Future<Output = Result<Self>> + Send;
}
#[diagnostic::do_not_recommend]
impl<K: Send, D: Database, R: Resource, A: Policy<On: Binding<Source = Self, Target = R>>>
    Checked<A, R> for ByKey<K, D>
where
    R: Load<A>,
{
    async fn resolve(tx: &mut Self::Tx<'_>, actor: &Actor<A>, action: A, key: K) -> Result<R> {
        R::load(tx, actor, action, key).await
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
#[must_use = "pass the proof to a command or explicitly discard it for a check-only operation"]
pub struct Proof<'a, 'b, A: Action, D: Database = DbFor<A>>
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
impl<'a, A: Action<Kind = Read, Target = TenantScope>> Proof<'a, '_, A, PrimaryDb> {
    pub fn tenant_id(&self) -> &'a <A::Backend as AuthBackend>::TenantId {
        self.state.0
    }
}
#[doc(hidden)]
pub struct Implied;
pub struct Explicit;
pub trait ReadInput<'a, A: Action<Kind = Read>, Form> {
    fn check(self, auth: &Auth<A::Backend>, cx: &'a Cx) -> Result<Proof<'a, 'a, A, PrimaryDb>>;
}
impl<'a, A: Action<Kind = Read, Target = TenantScope>> ReadInput<'a, A, Explicit> for A
where
    <A::Backend as AuthBackend>::Membership:
        crate::MemberOf<<A::Backend as AuthBackend>::User, <A::Backend as AuthBackend>::TenantId>,
{
    fn check(self, auth: &Auth<A::Backend>, cx: &'a Cx) -> Result<Proof<'a, 'a, A, PrimaryDb>> {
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
    A: Action<Backend = B, Kind = Read, Target = R> + Policy<On: Binding<Source = Supplied>>,
> ReadInput<'a, A, Explicit> for (A, &'a R)
{
    fn check(self, auth: &Auth<B>, cx: &'a Cx) -> Result<Proof<'a, 'a, A, PrimaryDb>> {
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
    A: Default + Action<Backend = B, Kind = Read, Target = R> + Policy<On: Binding<Source = Supplied>>,
> ReadInput<'a, A, Implied> for &'a R
{
    fn check(self, auth: &Auth<B>, cx: &'a Cx) -> Result<Proof<'a, 'a, A, PrimaryDb>> {
        (A::default(), self).check(auth, cx)
    }
}
impl<B: AuthBackend> Auth<B> {
    /// Authorize a borrowed read using the request identity.
    pub fn read<'a, A: Action<Backend = B, Kind = Read>, Form>(
        &self,
        cx: &'a Cx,
        input: impl ReadInput<'a, A, Form>,
    ) -> Result<Proof<'a, 'a, A, PrimaryDb>> {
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
    note = "pass the owned record for Write or the declared key for ByKey"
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
        auth.prove_as(cx, tx.authorization_context(cx)?, tx, A::default(), self)
            .await
    }
}
#[diagnostic::do_not_recommend]
impl<
    B: AuthBackend,
    R: Resource<TenantId = B::TenantId>,
    A: Direct<Backend = B, Target = R>,
    D: Database,
> WriteInput<B, A, D, ByAction> for (A, R)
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
        auth.prove_as(cx, tx.authorization_context(cx)?, tx, self.0, self.1)
            .await
    }
}
#[doc(hidden)]
pub struct ById;
#[diagnostic::do_not_recommend]
impl<B: AuthBackend, R: Resource<TenantId = B::TenantId>, A, D: Database, K: Send>
    WriteInput<B, A, D, ById> for (A, K)
where
    A: Action<Kind = Write, Backend = B, Target = R> + Policy<On: Binding<Backend = B, Target = R>>,
    Src<A>: for<'db> Spec<A, Input = K, Tx<'db> = Tx<'db, D>>,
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
        let row = Src::<A>::resolve(tx, auth.user(cx)?, self.0, self.1).await?;
        auth.prove_as(cx, scoped, tx, self.0, row).await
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

    async fn prove_as<'op, 'db, A, D>(
        &self,
        cx: &'op Cx,
        scoped: Cx,
        tx: &'op mut Tx<'db, D>,
        action: A,
        resource: A::Target,
    ) -> Result<Proof<'op, 'db, A, D>>
    where
        A::Target: Resource<TenantId = B::TenantId> + Target<B, Value = A::Target>,
        A: Action<Kind = Write, Backend = B>,
        D: Database,
        B: AuthRecheck<Tx<'db, D>>,
    {
        let proof = self
            .authorize_in_tx(&scoped, tx, ResolvedRecord(action), &resource)
            .await?;
        let user = proof.into_user();
        Ok(Proof {
            state: (tx, resource, user),
            cx,
            action,
        })
    }
}

#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "cx.execute requires a keyed action",
    label = "use auth.write with a supplied record, or declare ByKey on the action"
)]
pub trait CommandInput<A: Action<Kind = Write>, D: Database>:
    WriteInput<A::Backend, A, D, ById>
{
}
#[diagnostic::do_not_recommend]
impl<A: Action<Kind = Write>, D: Database, K> CommandInput<A, D> for (A, K) where
    (A, K): WriteInput<A::Backend, A, D, ById>
{
}

/// Transactional commands on the request context, available through the prelude.
pub trait Execute {
    /// Load the target, recheck authorization, then run the command in one transaction.
    /// The command's [`Proof`] selects its action, auth backend, database and key type.
    /// Cadre commits only on success. Use [`Auth::write`] with an existing transaction.
    ///
    /// For example, `cx.execute(revise, auth, &mut db, path, edit).await?` uses the
    /// policy declared by the first argument of `revise`.
    fn execute<A, T, R>(
        &self,
        command: impl AsyncFnOnce(Proof<'_, '_, A, DbFor<A>>, T) -> Result<R>
        + for<'op, 'db> Invoke<Proof<'op, 'db, A, DbFor<A>>, T, R>
        + Send,
        auth: Auth<A::Backend>,
        db: &mut crate::Db<DbFor<A>>,
        key: Input<A>,
        input: T,
    ) -> impl Future<Output = Result<R>> + Send
    where
        A: Action<Kind = Write> + Default + Policy,
        Src<A>: Storage,
        (A, Input<A>): CommandInput<A, DbFor<A>>,
        for<'db> A::Backend: AuthRecheck<Tx<'db, DbFor<A>>>,
        R: Send,
        T: Send;
}

impl Execute for Cx {
    async fn execute<A, T, R>(
        &self,
        command: impl AsyncFnOnce(Proof<'_, '_, A, DbFor<A>>, T) -> Result<R>
        + for<'op, 'db> Invoke<Proof<'op, 'db, A, DbFor<A>>, T, R>
        + Send,
        auth: Auth<A::Backend>,
        db: &mut crate::Db<DbFor<A>>,
        key: Input<A>,
        input: T,
    ) -> Result<R>
    where
        A: Action<Kind = Write> + Default + Policy,
        Src<A>: Storage,
        (A, Input<A>): CommandInput<A, DbFor<A>>,
        for<'db> A::Backend: AuthRecheck<Tx<'db, DbFor<A>>>,
        R: Send,
        T: Send,
    {
        let mut tx = db.begin().await?;
        let proof = auth
            .write::<A, _, ById>(self, &mut tx, (A::default(), key))
            .await?;
        let output = command.invoke(proof, input).await?;
        tx.commit().await?;
        Ok(output)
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
