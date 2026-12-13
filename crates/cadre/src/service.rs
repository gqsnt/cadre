//! Typed service declarations and their per-runtime startup resolver.

use std::{
    any::{Any, TypeId, type_name},
    cell::RefCell,
    collections::{HashMap, HashSet, hash_map::Entry},
    sync::Arc,
};

use crate::{
    Clock, ConfigDocument, ConfigRuntimeBuilder, ConfigSection, Database, DatabaseMap, Db, Error,
    ResolvedConfig, Result, SharedClock, StartupErrors, app::DatabaseDeclaration,
    toasty::Db as RawDb,
};

/// An application service constructed from typed startup inputs.
pub trait Service: Clone + Send + Sync + 'static {
    type Inputs: ServiceInputs;

    fn boot(inputs: <Self::Inputs as ServiceInputs>::Values) -> Result<Self>;
}

/// A declaration of the values needed to construct a service or HTTP extension.
pub trait ServiceInputs {
    type Values;

    fn resolve(resolver: &ServiceResolver<'_>) -> Result<Self::Values>;

    /// Lists typed configuration sections consumed by these inputs.
    fn sections() -> Vec<&'static str> {
        Vec::new()
    }

    /// Lists peer services in input order for graph validation.
    fn dependencies() -> Vec<TypeId> {
        Vec::new()
    }

    /// Lists peer services with names for startup diagnostics.
    fn named_dependencies() -> Vec<(TypeId, &'static str)> {
        Self::dependencies()
            .into_iter()
            .map(|id| (id, "unnamed service"))
            .collect()
    }

    /// Lists the database markers required by these inputs.
    fn database_dependencies() -> Vec<(TypeId, &'static str)> {
        Vec::new()
    }
}

/// A required typed configuration section for a service or HTTP extension.
/// Use `Option<Config<C>>` to allow an absent section. Present sections
/// must still decode successfully, including all required secrets.
#[derive(Clone)]
pub struct Config<C: ConfigSection>(pub C);

impl<C: ConfigSection> Config<C> {
    /// Takes ownership of the decoded section.
    pub fn into_inner(self) -> C {
        self.0
    }
}

impl<C: ConfigSection> From<C> for Config<C> {
    fn from(value: C) -> Self {
        Self(value)
    }
}

impl<C: ConfigSection> std::ops::Deref for Config<C> {
    type Target = C;

    fn deref(&self) -> &C {
        &self.0
    }
}

/// The clock shared by the runtime.
pub struct AppClock;

impl ServiceInputs for () {
    type Values = ();

    fn resolve(_: &ServiceResolver<'_>) -> Result<()> {
        Ok(())
    }
}

impl<C: ConfigSection> ServiceInputs for Config<C> {
    type Values = Self;
    fn sections() -> Vec<&'static str> {
        vec![C::PATH]
    }

    fn resolve(resolver: &ServiceResolver<'_>) -> Result<Self> {
        let section = match resolver.config {
            ServiceConfig::Document(config) => config.require()?,
            ServiceConfig::Resolved(config) => config.require()?,
        };
        Ok(Config(section))
    }
}

impl<C: ConfigSection> ServiceInputs for Option<Config<C>> {
    type Values = Self;
    fn sections() -> Vec<&'static str> {
        vec![C::PATH]
    }

    fn resolve(resolver: &ServiceResolver<'_>) -> Result<Self> {
        let section = match resolver.config {
            ServiceConfig::Document(config) => config.optional()?,
            ServiceConfig::Resolved(config) => config.optional()?,
        };
        Ok(section.map(Config))
    }
}

impl<D: Database> ServiceInputs for Db<D> {
    type Values = Self;

    fn resolve(resolver: &ServiceResolver<'_>) -> Result<Self::Values> {
        resolver
            .databases
            .handle::<D>(SharedClock(resolver.clock.clone()))
            .ok_or_else(|| Error::msg(format!("undeclared database input `{}`", D::NAME)))
    }

    fn database_dependencies() -> Vec<(TypeId, &'static str)> {
        vec![(TypeId::of::<D>(), type_name::<D>())]
    }
}

impl<S: Clone + Send + Sync + 'static> ServiceInputs for crate::Service<S> {
    type Values = Self;

    fn resolve(resolver: &ServiceResolver<'_>) -> Result<Self> {
        resolver.service::<S>().map(Self::from)
    }

    fn dependencies() -> Vec<TypeId> {
        vec![TypeId::of::<S>()]
    }

    fn named_dependencies() -> Vec<(TypeId, &'static str)> {
        vec![(TypeId::of::<S>(), type_name::<S>())]
    }
}

impl ServiceInputs for AppClock {
    type Values = Arc<dyn Clock>;

    fn resolve(resolver: &ServiceResolver<'_>) -> Result<Self::Values> {
        Ok(Arc::clone(&resolver.clock))
    }
}

macro_rules! tuple_inputs {
    ($($input:ident),+) => {
        impl<$($input: ServiceInputs),+> ServiceInputs for ($($input,)+) {
            type Values = ($($input::Values,)+);

            fn resolve(resolver: &ServiceResolver<'_>) -> Result<Self::Values> {
                Ok(($($input::resolve(resolver)?,)+))
            }

            fn sections() -> Vec<&'static str> { [$($input::sections(),)+].into_iter().flatten().collect() }

            fn dependencies() -> Vec<TypeId> {
                [$($input::dependencies(),)+].into_iter().flatten().collect()
            }

            fn named_dependencies() -> Vec<(TypeId, &'static str)> {
                [$($input::named_dependencies(),)+].into_iter().flatten().collect()
            }

            fn database_dependencies() -> Vec<(TypeId, &'static str)> {
                [$($input::database_dependencies(),)+].into_iter().flatten().collect()
            }
        }
    };
}

tuple_inputs!(A);
tuple_inputs!(A, B);
tuple_inputs!(A, B, C);
tuple_inputs!(A, B, C, D);

type Value = Arc<dyn Any + Send + Sync>;
pub(crate) type ServiceValues = HashMap<TypeId, Value>;
type InstallService = fn(ConfigRuntimeBuilder, &Value) -> ConfigRuntimeBuilder;

fn install<S: Clone + Send + Sync + 'static>(
    builder: ConfigRuntimeBuilder,
    value: &Value,
) -> ConfigRuntimeBuilder {
    builder.service(
        value
            .downcast_ref::<S>()
            .expect("service type matches its registration")
            .clone(),
    )
}

type ServiceFactory = dyn Fn(&ServiceResolver<'_>) -> Result<Value> + Send + Sync;

struct Provider {
    number: usize,
    domain: &'static str,
    method: &'static str,
}

impl std::fmt::Display for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "service registration #{} in {} via {}",
            self.number, self.domain, self.method
        )
    }
}

struct Declaration {
    provider: Provider,
    name: &'static str,
    dependencies: Vec<(TypeId, &'static str)>,
    sections: Vec<&'static str>,
    databases: Vec<(TypeId, &'static str)>,
    boot: Box<ServiceFactory>,
    install: InstallService,
}

/// A reusable set of service declarations. Construction happens in a resolver.
#[derive(Default)]
pub struct ServiceGraph {
    declarations: HashMap<TypeId, Declaration>,
    order: Vec<TypeId>,
    errors: Vec<(TypeId, String)>,
}

impl ServiceGraph {
    pub fn new() -> Self {
        Self::default()
    }

    /// Declares a service. Duplicate types are reported when the graph is validated.
    pub fn register<S: Service>(&mut self) {
        self.register_in::<S>("root", ".register()");
    }

    pub(crate) fn register_in<S: Service>(&mut self, domain: &'static str, method: &'static str) {
        self.insert::<S>(Declaration {
            provider: self.provider(domain, method),
            name: type_name::<S>(),
            dependencies: S::Inputs::named_dependencies(),
            sections: S::Inputs::sections(),
            databases: S::Inputs::database_dependencies(),
            boot: Box::new(|resolver| Ok(Arc::new(S::boot(S::Inputs::resolve(resolver)?)?))),
            install: install::<S>,
        });
    }

    pub(crate) fn provide<S: Clone + Send + Sync + 'static>(
        &mut self,
        value: S,
        domain: &'static str,
    ) {
        let value: Value = Arc::new(value);
        self.insert::<S>(Declaration {
            provider: self.provider(domain, ".provide()"),
            name: type_name::<S>(),
            dependencies: vec![],
            sections: vec![],
            databases: vec![],
            boot: Box::new(move |_| Ok(value.clone())),
            install: install::<S>,
        });
    }

    fn provider(&self, domain: &'static str, method: &'static str) -> Provider {
        Provider {
            number: self.order.len() + self.errors.len() + 1,
            domain,
            method,
        }
    }

    fn insert<S: 'static>(&mut self, declaration: Declaration) {
        let id = TypeId::of::<S>();
        match self.declarations.entry(id) {
            Entry::Vacant(entry) => {
                self.order.push(id);
                entry.insert(declaration);
            }
            Entry::Occupied(entry) => self.errors.push((
                id,
                format!(
                    "duplicate service declaration for `{}`: {} and {}",
                    declaration.name,
                    entry.get().provider,
                    declaration.provider
                ),
            )),
        }
    }

    /// Checks declarations without deserializing sections or constructing services.
    pub fn validate(&self, overrides: &ServiceOverrides) -> std::result::Result<(), StartupErrors> {
        let mut errors: Vec<_> = self.errors.iter().map(|(_, error)| error.clone()).collect();
        let mut visited = HashSet::new();
        let mut stack = Vec::new();
        for &id in &self.order {
            self.visit(id, overrides, &mut visited, &mut stack, &mut errors);
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.into())
        }
    }

    pub(crate) fn contains(&self, id: TypeId, overrides: &ServiceOverrides) -> bool {
        self.declarations.contains_key(&id) || overrides.values.contains_key(&id)
    }

    pub(crate) fn descriptions(&self) -> Vec<crate::ServiceDescription> {
        let mut services: Vec<_> = self
            .declarations
            .values()
            .map(|d| {
                let mut dependencies: Vec<_> = d
                    .dependencies
                    .iter()
                    .chain(&d.databases)
                    .map(|&(_, name)| name)
                    .chain(d.sections.iter().copied())
                    .collect();
                dependencies.sort_unstable();
                dependencies.dedup();
                crate::ServiceDescription {
                    name: d.name,
                    dependencies,
                }
            })
            .collect();
        services.sort_by_key(|s| s.name);
        services
    }

    pub(crate) fn database_inputs(
        &self,
        overrides: &ServiceOverrides,
    ) -> impl Iterator<Item = (&'static str, TypeId, &'static str)> {
        self.order
            .iter()
            .filter(|id| !overrides.values.contains_key(id))
            .flat_map(|id| {
                let declaration = &self.declarations[id];
                declaration
                    .databases
                    .iter()
                    .map(|&(marker, name)| (declaration.name, marker, name))
            })
    }

    pub(crate) fn section_usage(
        &self,
        overrides: &ServiceOverrides,
        http_sections: &[&'static str],
    ) -> (Vec<&'static str>, Vec<&'static str>) {
        let mut active = http_sections.to_vec();
        let mut skipped = Vec::new();
        for (id, declaration) in &self.declarations {
            if overrides.values.contains_key(id) {
                skipped.extend_from_slice(&declaration.sections);
            } else {
                active.extend_from_slice(&declaration.sections);
            }
        }
        (active, skipped)
    }

    pub(crate) fn requested_databases(
        &self,
        roots: &[(TypeId, &'static str)],
        overrides: &ServiceOverrides,
    ) -> Result<impl Iterator<Item = (TypeId, &'static str)> + '_> {
        let mut visited = HashSet::new();
        let mut stack = Vec::new();
        let mut errors = Vec::new();
        for &(id, name) in roots {
            if !self.declarations.contains_key(&id) {
                errors.push(format!("undeclared service `{name}`"));
            }
            self.visit(id, overrides, &mut visited, &mut stack, &mut errors);
        }
        errors.extend(
            self.errors
                .iter()
                .filter(|(id, _)| visited.contains(id))
                .map(|(_, error)| error.clone()),
        );
        if !errors.is_empty() {
            return Err(StartupErrors::from(errors).into());
        }
        Ok(self
            .order
            .iter()
            .filter(move |id| visited.contains(id))
            .flat_map(|id| self.declarations[id].databases.iter().copied()))
    }

    fn visit(
        &self,
        id: TypeId,
        overrides: &ServiceOverrides,
        visited: &mut HashSet<TypeId>,
        stack: &mut Vec<TypeId>,
        errors: &mut Vec<String>,
    ) {
        if let Some(start) = stack.iter().position(|&active| active == id) {
            errors.push(cycle_message(
                stack[start..]
                    .iter()
                    .chain([&id])
                    .map(|id| self.declarations[id].name),
            ));
            return;
        }
        if let Some(declaration) = self.declarations.get(&id)
            && !overrides.values.contains_key(&id)
            && visited.insert(id)
        {
            stack.push(id);
            for &(dependency, name) in &declaration.dependencies {
                if !self.contains(dependency, overrides) {
                    errors.push(format!(
                        "service `{}` requires undeclared service `{name}`",
                        declaration.name
                    ));
                }
                self.visit(dependency, overrides, visited, stack, errors);
            }
            stack.pop();
        }
    }
}

fn cycle_message(names: impl Iterator<Item = &'static str>) -> String {
    format!(
        "service dependency cycle: {}",
        names.collect::<Vec<_>>().join(" -> ")
    )
}

/// Values supplied in place of service construction for one runtime.
#[derive(Default, Clone)]
pub struct ServiceOverrides {
    values: HashMap<TypeId, (Value, InstallService)>,
}

impl ServiceOverrides {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the value for this type, bypassing its boot function and inputs.
    #[must_use]
    pub fn replace<S: Clone + Send + Sync + 'static>(mut self, value: S) -> Self {
        self.values
            .insert(TypeId::of::<S>(), (Arc::new(value), install::<S>));
        self
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ServiceConfig<'a> {
    Document(&'a ConfigDocument<'a>),
    Resolved(&'a ResolvedConfig),
}

// A partial runtime can request only secondaries. Build a full DatabaseMap
// only when the primary declaration was opened.
#[derive(Default)]
pub(crate) struct ScopedDatabases {
    map: Option<DatabaseMap>,
    secondaries: HashMap<TypeId, RawDb>,
}

impl ScopedDatabases {
    pub(crate) fn full(map: DatabaseMap) -> Self {
        Self {
            map: Some(map),
            ..Self::default()
        }
    }

    pub(crate) fn register(&mut self, declaration: &DatabaseDeclaration, db: RawDb) {
        if declaration.is_primary {
            self.map = Some(DatabaseMap::new(db));
        } else if let Some(map) = self.map.take() {
            self.map = Some((declaration.register_map)(map, db));
        } else {
            self.secondaries.insert(declaration.marker, db);
        }
    }

    pub(crate) fn handle<D: Database>(&self, clock: SharedClock) -> Option<Db<D>> {
        match &self.map {
            Some(map) => map.handle(clock),
            None => self
                .secondaries
                .get(&TypeId::of::<D>())
                .cloned()
                .map(|db| Db::new(db, clock)),
        }
    }

    pub(crate) fn primary_map(&self) -> Result<&DatabaseMap> {
        self.map
            .as_ref()
            .ok_or_else(|| Error::msg("primary database was not requested"))
    }
}

/// Resolves requested services and their transitive inputs once for one runtime.
pub struct ServiceResolver<'a> {
    graph: &'a ServiceGraph,
    config: ServiceConfig<'a>,
    databases: ScopedDatabases,
    clock: Arc<dyn Clock>,
    overrides: &'a ServiceOverrides,
    cache: RefCell<HashMap<TypeId, Result<Value>>>,
    requested: RefCell<Vec<TypeId>>,
    active: RefCell<Vec<(TypeId, &'static str)>>,
}

impl<'a> ServiceResolver<'a> {
    /// Starts a resolver over a parsed document with lazy secret resolution.
    pub fn new(
        graph: &'a ServiceGraph,
        config: &'a ConfigDocument<'a>,
        databases: DatabaseMap,
        clock: Arc<dyn Clock>,
        overrides: &'a ServiceOverrides,
    ) -> std::result::Result<Self, StartupErrors> {
        graph.validate(overrides)?;
        Ok(Self::from_source(
            graph,
            ServiceConfig::Document(config),
            ScopedDatabases::full(databases),
            clock,
            overrides,
        ))
    }

    pub(crate) fn from_source(
        graph: &'a ServiceGraph,
        config: ServiceConfig<'a>,
        databases: ScopedDatabases,
        clock: Arc<dyn Clock>,
        overrides: &'a ServiceOverrides,
    ) -> Self {
        Self {
            graph,
            config,
            databases,
            clock,
            overrides,
            cache: RefCell::default(),
            requested: RefCell::default(),
            active: RefCell::default(),
        }
    }

    /// Returns the shared value for a service type, constructing its dependencies as needed.
    pub fn service<S: Clone + Send + Sync + 'static>(&self) -> Result<S> {
        let value = self.value(TypeId::of::<S>(), type_name::<S>())?;
        Ok(value
            .downcast_ref::<S>()
            .expect("service type matches its registration")
            .clone())
    }

    pub(crate) fn value(&self, id: TypeId, name: &'static str) -> Result<Value> {
        let cached = self.cache.borrow().get(&id).cloned();
        cached.unwrap_or_else(|| self.construct(id, name))
    }

    pub(crate) fn resolve_all(&self) -> std::result::Result<(), StartupErrors> {
        let errors: Vec<_> = self
            .graph
            .order
            .iter()
            .filter_map(|&id| {
                self.value(id, self.graph.declarations[&id].name)
                    .err()
                    .map(|error| error.to_string())
            })
            .collect();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.into())
        }
    }

    pub(crate) fn into_scope(self) -> (ScopedDatabases, ServiceValues) {
        let values = self
            .cache
            .into_inner()
            .into_iter()
            .filter_map(|(id, result)| result.ok().map(|value| (id, value)))
            .collect();
        (self.databases, values)
    }

    fn construct(&self, id: TypeId, name: &'static str) -> Result<Value> {
        let result = if let Some((value, _)) = self.overrides.values.get(&id) {
            Ok(Arc::clone(value))
        } else {
            let declaration = self
                .graph
                .declarations
                .get(&id)
                .ok_or_else(|| Error::msg(format!("undeclared service `{name}`")))?;
            {
                let mut active = self.active.borrow_mut();
                if let Some(start) = active.iter().position(|&(active, _)| active == id) {
                    return Err(Error::msg(cycle_message(
                        active[start..].iter().map(|&(_, name)| name).chain([name]),
                    )));
                }
                active.push((id, name));
            }
            let result = (declaration.boot)(self);
            self.active.borrow_mut().pop();
            result
        };
        if result.is_ok() {
            self.requested.borrow_mut().push(id);
        }
        self.cache.borrow_mut().insert(id, result.clone());
        result
    }

    pub(crate) fn install(self, mut builder: ConfigRuntimeBuilder) -> ConfigRuntimeBuilder {
        let cache = self.cache.into_inner();
        for id in self.requested.into_inner() {
            let install = match self.overrides.values.get(&id) {
                Some((_, install)) => *install,
                None => self.graph.declarations[&id].install,
            };
            let value = cache[&id]
                .as_ref()
                .expect("requested service was constructed");
            builder = install(builder, value);
        }
        builder
    }
}
