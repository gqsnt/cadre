//! Proof-bound, dialect-portable tenant SQL (`sql` for writes, `sql_query` for reads)
//! and non-omittable affected-row CAS helpers (`exec_one_or`).

use std::fmt::Write as _;

use cadre_auth::{
    Action, AuthBackend, DelegatedProof, Proof, Read, ReadProof, Resource, TenantAction,
    TenantProof, TenantReadProof, Write,
};
use toasty::Executor;
use toasty_core::{
    driver::SqlPlaceholder,
    schema::db,
    stmt::{self, Value},
};
use topcoat::{Error, Result};

use crate::{Database, Tx};

/// Converts a tenant identifier into a [`toasty_core::stmt::Value`] for binding `{tenant}` in
/// proof-bound SQL templates.
///
/// Built-in implementations check signed-`i64` bounds on `u64` (never using wrapping `as i64`).
pub trait TenantKey {
    /// Converts `self` into a SQL bind value.
    fn to_sql_value(&self) -> Result<Value>;
}

impl TenantKey for i64 {
    fn to_sql_value(&self) -> Result<Value> {
        Ok(Value::from(*self))
    }
}

impl TenantKey for i32 {
    fn to_sql_value(&self) -> Result<Value> {
        Ok(Value::from(*self))
    }
}

impl TenantKey for u64 {
    fn to_sql_value(&self) -> Result<Value> {
        let signed = i64::try_from(*self)
            .map_err(|_| Error::msg("tenant ID exceeds SQLite signed i64 range"))?;
        Ok(Value::from(signed))
    }
}

impl TenantKey for String {
    fn to_sql_value(&self) -> Result<Value> {
        Ok(Value::from(self.clone()))
    }
}

mod sealed {
    pub trait Sealed {}
}

/// A model that can be selected by its tenant and resource identifiers together.
pub trait TenantOwned: toasty::schema::Model {
    type Id;
    type Tenant: TenantKey + Clone;

    fn in_tenant(
        tenant: Self::Tenant,
        id: Self::Id,
    ) -> toasty::stmt::Query<toasty::stmt::List<Self>>;
}

/// Loads a resource within the tenant established by its authorization proof.
pub async fn load_in_tenant<M: TenantOwned>(
    proof: &impl TenantAuthority<Tenant = M::Tenant>,
    id: M::Id,
    exec: &mut dyn Executor,
) -> Result<Option<M>> {
    Ok(M::in_tenant(proof.authorized_tenant()?.clone(), id)
        .first()
        .exec(exec)
        .await?)
}

/// Toasty 0.11's generated filtered update builder discards the returned rows in
/// `exec`. Execute its statement directly to check the optimistic write result.
pub async fn update_one(
    tx: &mut Tx<'_, impl Database>,
    update: impl toasty::stmt::IntoStatement<Returning = ()>,
) -> Result<bool> {
    let stmt = update.into_statement().into_untyped();
    let stmt::Statement::Update(stmt::Update {
        returning: Some(stmt::Returning::Changed),
        ..
    }) = &stmt
    else {
        return Err(Error::msg("expected a filtered update"));
    };
    let result = tx
        .exec_untyped(stmt)
        .await?
        .values
        .collect_as_value()
        .await?;
    match result {
        Value::List(rows) => Ok(rows.len() == 1),
        _ => Err(Error::msg("expected changed rows from a filtered update")),
    }
}

/// Any authorization proof capable of supplying an authorized `{tenant}` bind value for SQL queries.
pub trait TenantAuthority: sealed::Sealed {
    type Tenant: TenantKey;

    fn authorized_tenant(&self) -> Result<&Self::Tenant>;

    /// Returns the authorized tenant bind value, failing closed if the proof has no tenant.
    fn authorized_tenant_value(&self) -> Result<Value> {
        self.authorized_tenant()?.to_sql_value()
    }
}

/// Authorization proof for a write action.
pub trait WriteAuthority: TenantAuthority {
    /// Returns the request-scoped guarded `Tx` ID in which this write proof was minted, if any.
    fn authorized_tx_id(&self) -> Option<u64>;
}

impl<B, R, A> sealed::Sealed for Proof<'_, B, R, A>
where
    B: AuthBackend,
    B::TenantId: TenantKey,
    R: Resource<TenantId = B::TenantId>,
    A: Action<B, R, Kind = Write>,
{
}

impl<B, R, A> TenantAuthority for Proof<'_, B, R, A>
where
    B: AuthBackend,
    B::TenantId: TenantKey,
    R: Resource<TenantId = B::TenantId>,
    A: Action<B, R, Kind = Write>,
{
    type Tenant = B::TenantId;

    fn authorized_tenant(&self) -> Result<&Self::Tenant> {
        self.tenant_id().ok_or_else(|| {
            Error::msg("cannot bind `{tenant}` from a proof over a non-tenant resource")
        })
    }
}

impl<B, R, A> WriteAuthority for Proof<'_, B, R, A>
where
    B: AuthBackend,
    B::TenantId: TenantKey,
    R: Resource<TenantId = B::TenantId>,
    A: Action<B, R, Kind = Write>,
{
    fn authorized_tx_id(&self) -> Option<u64> {
        self.tx_id()
    }
}

impl<B, A> sealed::Sealed for TenantProof<'_, B, A>
where
    B: AuthBackend,
    B::TenantId: TenantKey,
    A: TenantAction<B, Kind = Write>,
{
}

impl<B, A> TenantAuthority for TenantProof<'_, B, A>
where
    B: AuthBackend,
    B::TenantId: TenantKey,
    A: TenantAction<B, Kind = Write>,
{
    type Tenant = B::TenantId;

    fn authorized_tenant(&self) -> Result<&Self::Tenant> {
        Ok(self.tenant_id())
    }
}

impl<B, A> WriteAuthority for TenantProof<'_, B, A>
where
    B: AuthBackend,
    B::TenantId: TenantKey,
    A: TenantAction<B, Kind = Write>,
{
    fn authorized_tx_id(&self) -> Option<u64> {
        self.tx_id()
    }
}

impl<B, R, A> sealed::Sealed for ReadProof<'_, B, R, A>
where
    B: AuthBackend,
    B::TenantId: TenantKey,
    R: Resource<TenantId = B::TenantId>,
    A: Action<B, R, Kind = Read>,
{
}

impl<B, R, A> TenantAuthority for ReadProof<'_, B, R, A>
where
    B: AuthBackend,
    B::TenantId: TenantKey,
    R: Resource<TenantId = B::TenantId>,
    A: Action<B, R, Kind = Read>,
{
    type Tenant = B::TenantId;

    fn authorized_tenant(&self) -> Result<&Self::Tenant> {
        self.tenant_id().ok_or_else(|| {
            Error::msg("cannot bind `{tenant}` from a read proof over a non-tenant resource")
        })
    }
}

impl<B, A> sealed::Sealed for TenantReadProof<'_, B, A>
where
    B: AuthBackend,
    B::TenantId: TenantKey,
    A: TenantAction<B, Kind = Read>,
{
}

impl<B, A> TenantAuthority for TenantReadProof<'_, B, A>
where
    B: AuthBackend,
    B::TenantId: TenantKey,
    A: TenantAction<B, Kind = Read>,
{
    type Tenant = B::TenantId;

    fn authorized_tenant(&self) -> Result<&Self::Tenant> {
        Ok(self.tenant_id())
    }
}

impl<B, R, A> sealed::Sealed for DelegatedProof<'_, B, R, A>
where
    B: AuthBackend,
    B::TenantId: TenantKey,
    R: Resource<TenantId = B::TenantId>,
    A: Action<B, R>,
{
}

impl<B, R, A> TenantAuthority for DelegatedProof<'_, B, R, A>
where
    B: AuthBackend,
    B::TenantId: TenantKey,
    R: Resource<TenantId = B::TenantId>,
    A: Action<B, R>,
{
    type Tenant = B::TenantId;

    fn authorized_tenant(&self) -> Result<&Self::Tenant> {
        self.tenant_id().ok_or_else(|| {
            Error::msg("cannot bind `{tenant}` from a proof over a non-tenant resource")
        })
    }
}

impl<B, R, A> WriteAuthority for DelegatedProof<'_, B, R, A>
where
    B: AuthBackend,
    B::TenantId: TenantKey,
    R: Resource<TenantId = B::TenantId>,
    A: Action<B, R, Kind = Write>,
{
    fn authorized_tx_id(&self) -> Option<u64> {
        None
    }
}

#[derive(Debug, Clone)]
enum BindParam {
    Infer(Value),
    Typed(Value, db::Type),
}

/// Starts a proof-bound mutating SQL statement (`UPDATE` / `DELETE` / `INSERT`) that:
/// - requires a write [`Proof`], [`TenantProof`], or [`DelegatedProof`],
/// - requires a static SQL template (`&'static str`),
/// - requires `{tenant}` to appear in `template` and binds it from `proof`,
/// - rewrites `{tenant}` and `{1}`, `{2}`, ... to the active driver's placeholder syntax, and
/// - executes request-scoped proofs in their original guarded [`Tx`] and delegated proofs in a
///   detached [`Tx`].
///
/// Note: `{tenant}` presence is enforced automatically, while the SQL semantics of the `WHERE`
/// clause remain the caller's responsibility.
#[must_use]
pub fn sql<A: WriteAuthority>(proof: &A, template: &'static str) -> TenantStatement {
    TenantStatement {
        template,
        tenant: proof.authorized_tenant_value(),
        proof_tx_id: proof.authorized_tx_id(),
        params: Vec::new(),
    }
}

/// Starts a proof-bound read-only SQL query (`SELECT` / `WITH ... SELECT`) accepting either
/// a read or write proof.
///
/// Because `template` is `&'static str`, the pre-execution validator is a guard against accidental
/// developer mistakes (mutations or locking clauses in `sql_query`), not a SQL-injection barrier:
/// - requires `template` to start with `SELECT` or `WITH`,
/// - forbids top-level statement separators (`;`),
/// - forbids mutating DML/DDL keywords (`INSERT`, `UPDATE`, `DELETE`, `INTO`, `DROP`, `ALTER`,
///   `CREATE`, `ATTACH`, `DETACH`, `PRAGMA`, `VACUUM`, `REINDEX`, non-function `REPLACE`) and
///   locking clauses (`FOR UPDATE`, `FOR SHARE`, `FOR NO KEY UPDATE`) outside literals/comments,
///   while allowing read-only string functions like `replace(col, 'a', 'b')`.
#[must_use]
pub fn sql_query<A: TenantAuthority>(proof: &A, template: &'static str) -> TenantQuery {
    TenantQuery {
        template,
        tenant: proof.authorized_tenant_value(),
        params: Vec::new(),
        column_types: None,
    }
}

/// Builder for a proof-bound tenant SQL statement returning an affected-row count.
pub struct TenantStatement {
    template: &'static str,
    tenant: Result<Value>,
    proof_tx_id: Option<u64>,
    params: Vec<BindParam>,
}

impl TenantStatement {
    /// Binds positional parameter `{1}`, `{2}`, ... in call order.
    #[must_use]
    pub fn bind(mut self, value: impl Into<Value>) -> Self {
        self.params.push(BindParam::Infer(value.into()));
        self
    }

    /// Binds positional parameter `{1}`, `{2}`, ... with an explicit database column type.
    #[must_use]
    pub fn bind_typed(mut self, value: impl Into<Value>, ty: db::Type) -> Self {
        self.params.push(BindParam::Typed(value.into(), ty));
        self
    }

    /// Executes the statement inside `tx` and returns the affected-row count.
    ///
    /// Requires the original transaction for a request-scoped proof, or a detached transaction
    /// for a delegated proof.
    pub async fn exec(self, tx: &mut Tx<'_, impl Database>) -> Result<u64> {
        if self.proof_tx_id != tx.tx_id() {
            return Err(Error::msg(format!(
                "write proof was minted in transaction {:?} and cannot execute on transaction {:?}; re-authorize inside the active `Tx`",
                self.proof_tx_id,
                tx.tx_id(),
            )));
        }
        let tenant_val = self.tenant?;
        let placeholder = tx.capability().sql_placeholder.ok_or_else(|| {
            Error::msg("active database driver does not support SQL placeholders")
        })?;
        let (rendered_sql, ordered_params) =
            render_tenant_sql(self.template, placeholder, tenant_val, &self.params)?;

        execute_statement(tx, rendered_sql, ordered_params).await
    }

    /// Executes a conditional/CAS statement inside `tx` and requires **exactly one** affected row:
    /// - `1` → `Ok(())`
    /// - `0` → `Err(on_miss().into())` (typically a domain conflict error like `OrderConflict`)
    /// - `> 1` → `500` internal error (invariant violation; `tx` will roll back on drop)
    pub async fn exec_one_or<E>(
        self,
        tx: &mut Tx<'_, impl Database>,
        on_miss: impl FnOnce() -> E,
    ) -> Result<()>
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        let changed = self.exec(tx).await?;
        match changed {
            1 => Ok(()),
            0 => Err(on_miss().into()),
            other => Err(Error::msg(format!(
                "expected conditional SQL statement to update 1 row, but it updated {other} rows"
            ))),
        }
    }
}

/// Builder for a proof-bound tenant SQL query returning dynamic [`Value`] rows.
pub struct TenantQuery {
    template: &'static str,
    tenant: Result<Value>,
    params: Vec<BindParam>,
    column_types: Option<Vec<stmt::Type>>,
}

impl TenantQuery {
    /// Binds positional parameter `{1}`, `{2}`, ... in call order.
    #[must_use]
    pub fn bind(mut self, value: impl Into<Value>) -> Self {
        self.params.push(BindParam::Infer(value.into()));
        self
    }

    /// Binds positional parameter `{1}`, `{2}`, ... with an explicit database column type.
    #[must_use]
    pub fn bind_typed(mut self, value: impl Into<Value>, ty: db::Type) -> Self {
        self.params.push(BindParam::Typed(value.into(), ty));
        self
    }

    /// Supplies explicit result column types when driver inference is ambiguous.
    #[must_use]
    pub fn column_types(mut self, types: impl Into<Vec<stmt::Type>>) -> Self {
        self.column_types = Some(types.into());
        self
    }

    /// Executes the query on `executor` (`Db`, `Connection`, or `Tx`) and returns dynamic rows.
    pub async fn exec(self, executor: &mut dyn Executor) -> Result<Vec<Value>> {
        validate_read_only_query(self.template)?;
        let tenant_val = self.tenant?;
        let placeholder = executor.capability().sql_placeholder.ok_or_else(|| {
            Error::msg("active database driver does not support SQL placeholders")
        })?;
        let (rendered_sql, ordered_params) =
            render_tenant_sql(self.template, placeholder, tenant_val, &self.params)?;

        let mut query = toasty::sql::query(rendered_sql);
        if let Some(types) = self.column_types {
            query = query.column_types(types);
        }
        for param in ordered_params {
            query = match param {
                BindParam::Infer(v) => query.bind(v),
                BindParam::Typed(v, ty) => query.bind_typed(v, ty),
            };
        }
        let rows = query.exec(executor).await?;
        Ok(rows)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TemplateError {
    MissingTenant,
    MalformedBrace,
    UnknownPlaceholder(String),
    OutOfRangePlaceholder { index: usize, bound: usize },
    UnusedBind { index: usize },
    NonReadOnlyQuery,
    U64OutOfSignedRange(u64),
}

impl std::fmt::Display for TemplateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingTenant => {
                f.write_str("tenant SQL template must reference `{tenant}` at least once")
            }
            Self::MalformedBrace => {
                f.write_str("tenant SQL template contains unmatched `{` or `}`")
            }
            Self::UnknownPlaceholder(tok) => {
                write!(
                    f,
                    "unknown placeholder `{{{tok}}}` in tenant SQL template (expected `{{tenant}}` or `{{1}}`, `{{2}}`, ...)"
                )
            }
            Self::OutOfRangePlaceholder { index, bound } => {
                write!(
                    f,
                    "placeholder `{{{index}}}` out of range: only {bound} parameter(s) were bound"
                )
            }
            Self::UnusedBind { index } => {
                write!(
                    f,
                    "bound parameter `{{{index}}}` is never referenced in tenant SQL template"
                )
            }
            Self::NonReadOnlyQuery => f.write_str(
                "sql_query only accepts single read-only SELECT/WITH queries; use `cadre_data::sql` inside a write `Tx` for mutations",
            ),
            Self::U64OutOfSignedRange(val) => write!(
                f,
                "bound u64 value {val} exceeds SQLite signed i64::MAX range (use checked i64::try_from)"
            ),
        }
    }
}

impl std::error::Error for TemplateError {}

fn validate_bind_value(value: &Value) -> Result<()> {
    match value {
        Value::U64(n) => {
            if i64::try_from(*n).is_err() {
                return Err(TemplateError::U64OutOfSignedRange(*n).into());
            }
        }
        Value::List(items) => {
            for item in items {
                validate_bind_value(item)?;
            }
        }
        Value::Record(rec) => {
            for field in &rec.fields {
                validate_bind_value(field)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn next_non_ws_byte(bytes: &[u8], mut i: usize) -> Option<u8> {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    bytes.get(i).copied()
}

fn validate_read_only_query(template: &str) -> Result<()> {
    const FORBIDDEN: &[&str] = &[
        "INSERT", "UPDATE", "DELETE", "INTO", "DROP", "ALTER", "CREATE", "ATTACH", "DETACH",
        "PRAGMA", "VACUUM", "REINDEX",
    ];

    let bytes = template.as_bytes();
    let mut i = 0;
    let mut first_word: Option<String> = None;
    let mut prev_was_for = false;

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comment: -- ...
        if b == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment: /* ... */
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            let mut closed = false;
            while i + 1 < bytes.len() {
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(TemplateError::NonReadOnlyQuery.into());
            }
            continue;
        }
        // Single-quoted string literal (with '' escape)
        if b == b'\'' {
            prev_was_for = false;
            i += 1;
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b'\'' {
                    if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(TemplateError::NonReadOnlyQuery.into());
            }
            continue;
        }
        // Double-quoted identifier (with "" escape)
        if b == b'"' {
            prev_was_for = false;
            i += 1;
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b'"' {
                    if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(TemplateError::NonReadOnlyQuery.into());
            }
            continue;
        }
        // Backtick-quoted identifier (SQLite, with `` escape)
        if b == b'`' {
            prev_was_for = false;
            i += 1;
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b'`' {
                    if i + 1 < bytes.len() && bytes[i + 1] == b'`' {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(TemplateError::NonReadOnlyQuery.into());
            }
            continue;
        }
        // Bracket-quoted identifier (SQLite: [column])
        if b == b'[' {
            prev_was_for = false;
            i += 1;
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b']' {
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(TemplateError::NonReadOnlyQuery.into());
            }
            continue;
        }
        // PostgreSQL dollar-quoted string: $$...$$ or $tag$...$tag$
        if b == b'$' {
            let mut tag_end = i + 1;
            while tag_end < bytes.len()
                && (bytes[tag_end].is_ascii_alphanumeric() || bytes[tag_end] == b'_')
            {
                tag_end += 1;
            }
            if tag_end < bytes.len() && bytes[tag_end] == b'$' {
                prev_was_for = false;
                let tag = &bytes[i..=tag_end];
                i = tag_end + 1;
                let mut closed = false;
                while i + tag.len() <= bytes.len() {
                    if &bytes[i..i + tag.len()] == tag {
                        i += tag.len();
                        closed = true;
                        break;
                    }
                    i += 1;
                }
                if !closed {
                    return Err(TemplateError::NonReadOnlyQuery.into());
                }
                continue;
            }
        }
        if b == b';' {
            return Err(TemplateError::NonReadOnlyQuery.into());
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            // PostgreSQL C-style escape string: E'...' / e'...'
            if (b == b'E' || b == b'e') && i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                prev_was_for = false;
                i += 2;
                let mut closed = false;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == b'\'' {
                        if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                            i += 2;
                            continue;
                        }
                        i += 1;
                        closed = true;
                        break;
                    }
                    i += 1;
                }
                if !closed {
                    return Err(TemplateError::NonReadOnlyQuery.into());
                }
                continue;
            }

            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = template[start..i].to_ascii_uppercase();
            if first_word.is_none() {
                if word != "SELECT" && word != "WITH" {
                    return Err(TemplateError::NonReadOnlyQuery.into());
                }
                first_word = Some(word);
                prev_was_for = false;
            } else if FORBIDDEN.contains(&word.as_str()) {
                return Err(TemplateError::NonReadOnlyQuery.into());
            } else if word == "REPLACE" {
                // Allow SQLite/SQL read-only string function `replace(a, b, c)`, but reject
                // DML/DDL `REPLACE INTO` or `OR REPLACE`.
                if next_non_ws_byte(bytes, i) != Some(b'(') {
                    return Err(TemplateError::NonReadOnlyQuery.into());
                }
                prev_was_for = false;
            } else if prev_was_for && matches!(word.as_str(), "UPDATE" | "SHARE" | "NO" | "KEY") {
                // Reject row-locking clauses (`FOR UPDATE`, `FOR SHARE`, `FOR NO KEY UPDATE`).
                return Err(TemplateError::NonReadOnlyQuery.into());
            } else {
                prev_was_for = word == "FOR";
            }
            continue;
        }
        prev_was_for = false;
        i += 1;
    }

    if first_word.is_none() {
        return Err(TemplateError::NonReadOnlyQuery.into());
    }
    Ok(())
}

/// Executes an application-authored SQL statement with numbered binds (`{1}`,
/// `{2}`, etc.) using the executor's placeholder syntax. Double braces escape
/// literal braces. Pass untrusted values through `params`.
pub async fn exec_sql_with_placeholders(
    exec: &mut dyn Executor,
    template: &str,
    params: impl IntoIterator<Item = Value>,
) -> Result<u64> {
    let style = exec
        .capability()
        .sql_placeholder
        .ok_or_else(|| Error::msg("active database driver does not support SQL placeholders"))?;
    let params: Vec<_> = params.into_iter().map(BindParam::Infer).collect();
    let (rendered, ordered) = render_sql(template, style, None, &params)?;
    execute_statement(exec, rendered, ordered).await
}

async fn execute_statement(
    exec: &mut dyn Executor,
    rendered: String,
    ordered: Vec<BindParam>,
) -> Result<u64> {
    let mut statement = toasty::sql::statement(rendered);
    for bind in ordered {
        statement = match bind {
            BindParam::Infer(value) => statement.bind(value),
            BindParam::Typed(value, ty) => statement.bind_typed(value, ty),
        };
    }
    Ok(statement.exec(exec).await?)
}

fn render_tenant_sql(
    template: &str,
    style: SqlPlaceholder,
    tenant_val: Value,
    params: &[BindParam],
) -> Result<(String, Vec<BindParam>)> {
    render_sql(template, style, Some(tenant_val), params)
}

fn render_sql(
    template: &str,
    style: SqlPlaceholder,
    tenant_val: Option<Value>,
    params: &[BindParam],
) -> Result<(String, Vec<BindParam>)> {
    if let Some(tenant) = &tenant_val {
        validate_bind_value(tenant)?;
    }
    let tenant_offset = usize::from(tenant_val.is_some());
    for p in params {
        match p {
            BindParam::Infer(v) | BindParam::Typed(v, _) => validate_bind_value(v)?,
        }
    }
    let mut out = String::with_capacity(template.len() + 16);
    let mut saw_tenant = false;
    let mut used = vec![false; params.len()];
    let mut positional_binds: Vec<BindParam> = Vec::new();

    let bytes = template.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                    out.push('{');
                    i += 2;
                    continue;
                }
                let Some(rel_end) = template[i + 1..].find('}') else {
                    return Err(TemplateError::MalformedBrace.into());
                };
                let token = &template[i + 1..i + 1 + rel_end];
                if token == "tenant"
                    && let Some(tenant) = &tenant_val
                {
                    saw_tenant = true;
                    match style {
                        SqlPlaceholder::NumberedQuestionMark => out.push_str("?1"),
                        SqlPlaceholder::DollarNumber => out.push_str("$1"),
                        SqlPlaceholder::QuestionMark => {
                            out.push('?');
                            positional_binds.push(BindParam::Infer(tenant.clone()));
                        }
                    }
                } else if !token.is_empty() && token.bytes().all(|b| b.is_ascii_digit()) {
                    let idx: usize = token
                        .parse()
                        .map_err(|_| TemplateError::UnknownPlaceholder(token.to_owned()))?;
                    if idx == 0 || idx > params.len() {
                        return Err(TemplateError::OutOfRangePlaceholder {
                            index: idx,
                            bound: params.len(),
                        }
                        .into());
                    }
                    used[idx - 1] = true;
                    match style {
                        SqlPlaceholder::NumberedQuestionMark => {
                            let _ = write!(out, "?{}", idx + tenant_offset);
                        }
                        SqlPlaceholder::DollarNumber => {
                            let _ = write!(out, "${}", idx + tenant_offset);
                        }
                        SqlPlaceholder::QuestionMark => {
                            out.push('?');
                            positional_binds.push(params[idx - 1].clone());
                        }
                    }
                } else {
                    return Err(TemplateError::UnknownPlaceholder(token.to_owned()).into());
                }
                i += rel_end + 2;
            }
            b'}' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'}' {
                    out.push('}');
                    i += 2;
                } else {
                    return Err(TemplateError::MalformedBrace.into());
                }
            }
            _ => {
                let ch = template[i..].chars().next().expect("valid utf8");
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }

    if tenant_val.is_some() && !saw_tenant {
        return Err(TemplateError::MissingTenant.into());
    }
    for (idx, was_used) in used.iter().enumerate() {
        if !was_used {
            return Err(TemplateError::UnusedBind { index: idx + 1 }.into());
        }
    }

    let ordered = match style {
        SqlPlaceholder::NumberedQuestionMark | SqlPlaceholder::DollarNumber => {
            let mut v = Vec::with_capacity(tenant_offset + params.len());
            v.extend(tenant_val.map(BindParam::Infer));
            v.extend(params.iter().cloned());
            v
        }
        SqlPlaceholder::QuestionMark => positional_binds,
    };

    Ok((out, ordered))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_numbered_and_positional_placeholders_accurately() {
        let params = vec![
            BindParam::Infer(Value::from("refunded")),
            BindParam::Infer(Value::from(2_i64)),
            BindParam::Infer(Value::from(99_i64)),
        ];
        let tpl = "UPDATE orders SET status = {1}, version = {2} WHERE org_id = {tenant} AND id = {3} AND org_id = {tenant}";

        let (sqlite, sqlite_binds) = render_tenant_sql(
            tpl,
            SqlPlaceholder::NumberedQuestionMark,
            Value::from(7_i64),
            &params,
        )
        .unwrap();
        assert_eq!(
            sqlite,
            "UPDATE orders SET status = ?2, version = ?3 WHERE org_id = ?1 AND id = ?4 AND org_id = ?1"
        );
        assert_eq!(sqlite_binds.len(), 4);

        let (pg, pg_binds) = render_tenant_sql(
            tpl,
            SqlPlaceholder::DollarNumber,
            Value::from(7_i64),
            &params,
        )
        .unwrap();
        assert_eq!(
            pg,
            "UPDATE orders SET status = $2, version = $3 WHERE org_id = $1 AND id = $4 AND org_id = $1"
        );
        assert_eq!(pg_binds.len(), 4);

        let (positional, positional_binds) = render_tenant_sql(
            tpl,
            SqlPlaceholder::QuestionMark,
            Value::from(7_i64),
            &params,
        )
        .unwrap();
        assert_eq!(
            positional,
            "UPDATE orders SET status = ?, version = ? WHERE org_id = ? AND id = ? AND org_id = ?"
        );
        // Positional `?` duplicates `{tenant}` in exact textual occurrence order:
        // [status, version, tenant, id, tenant].
        let positional_values: Vec<Value> = positional_binds
            .into_iter()
            .map(|b| match b {
                BindParam::Infer(v) | BindParam::Typed(v, _) => v,
            })
            .collect();
        assert_eq!(
            positional_values,
            vec![
                Value::from("refunded"),
                Value::from(2_i64),
                Value::from(7_i64),
                Value::from(99_i64),
                Value::from(7_i64),
            ]
        );
    }

    #[test]
    fn rejects_u64_overflow_and_mutating_read_queries() {
        // u64 above i64::MAX must be rejected before reaching SQLite's wrapping cast.
        assert!(
            render_tenant_sql(
                "UPDATE orders SET total = {1} WHERE org_id = {tenant}",
                SqlPlaceholder::NumberedQuestionMark,
                Value::from(1_i64),
                &[BindParam::Infer(Value::U64(u64::MAX))],
            )
            .is_err()
        );
        assert!(
            render_tenant_sql(
                "UPDATE orders SET total = {1} WHERE org_id = {tenant}",
                SqlPlaceholder::NumberedQuestionMark,
                Value::from(1_i64),
                &[BindParam::Infer(Value::U64(i64::MAX as u64))],
            )
            .is_ok()
        );

        // Read-only query guard allows SELECT / WITH...SELECT (even with 'update' inside string literal)
        assert!(
            validate_read_only_query(
                "/* comment */ SELECT id FROM orders WHERE org_id = {tenant} AND note = 'update delete'"
            )
            .is_ok()
        );
        assert!(
            validate_read_only_query(
                "WITH active AS (SELECT id FROM orders WHERE org_id = {tenant}) SELECT id FROM active"
            )
            .is_ok()
        );

        // Read-only query guard blocks UPDATE...RETURNING, writable CTEs, and multi-statement SQL!
        for bad in [
            "UPDATE orders SET status = 'refunded' WHERE org_id = {tenant} RETURNING id",
            "DELETE FROM orders WHERE org_id = {tenant} RETURNING id",
            "WITH x AS (DELETE FROM orders WHERE org_id = {tenant} RETURNING id) SELECT id FROM x",
            "SELECT id FROM orders WHERE org_id = {tenant}; DROP TABLE orders",
            "PRAGMA user_version",
        ] {
            assert!(
                validate_read_only_query(bad).is_err(),
                "expected non-read-only query to be rejected: {bad}"
            );
        }
    }

    #[test]
    fn rejects_invalid_templates_before_execution() {
        let p1 = vec![BindParam::Infer(Value::from(1_i64))];
        assert!(
            render_tenant_sql(
                "UPDATE orders SET version = {1}",
                SqlPlaceholder::NumberedQuestionMark,
                Value::from(1_i64),
                &p1,
            )
            .is_err()
        );
        assert!(
            render_tenant_sql(
                "UPDATE orders SET version = {2} WHERE org_id = {tenant}",
                SqlPlaceholder::NumberedQuestionMark,
                Value::from(1_i64),
                &p1,
            )
            .is_err()
        );
        assert!(
            render_tenant_sql(
                "SELECT id FROM orders WHERE org_id = {tenant}",
                SqlPlaceholder::NumberedQuestionMark,
                Value::from(1_i64),
                &p1,
            )
            .is_err()
        );
        assert!(
            render_tenant_sql(
                "SELECT id FROM orders WHERE org_id = {tenant} AND x = {bogus}",
                SqlPlaceholder::NumberedQuestionMark,
                Value::from(1_i64),
                &[],
            )
            .is_err()
        );
        assert!(
            render_tenant_sql(
                "SELECT id FROM orders WHERE org_id = {tenant",
                SqlPlaceholder::NumberedQuestionMark,
                Value::from(1_i64),
                &[],
            )
            .is_err()
        );
    }
}
