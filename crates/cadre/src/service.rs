//! Typed service declarations and their per-runtime startup resolver.

use std::{
    any::{Any, TypeId, type_name},
    cell::RefCell,
    collections::{HashMap, HashSet, hash_map::Entry},
    marker::PhantomData,
    sync::Arc,
};

use crate::{
    Clock, Config, ConfigAppBuilder, ConfigDocument, ConfigSection, Database, DatabaseHandle,
    DatabaseMap, Error, Result, StartupErrors,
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

    /// Lists peer services in input order for graph validation.
    fn dependencies() -> Vec<TypeId> {
        Vec::new()
    }
}

/// A required configuration section.
pub struct Section<C: ConfigSection>(PhantomData<C>);
/// A configuration section that can be absent.
pub struct OptionalSection<C: ConfigSection>(PhantomData<C>);
/// A handle to a declared database.
pub struct DatabaseInput<D: Database>(PhantomData<D>);
/// A shared value from the service graph or its overrides.
pub struct Shared<S: Clone + Send + Sync + 'static>(PhantomData<S>);
/// The clock shared by the runtime.
pub struct AppClock;

impl ServiceInputs for () {
    type Values = ();

    fn resolve(_: &ServiceResolver<'_>) -> Result<()> {
        Ok(())
    }
}

impl<C: ConfigSection> ServiceInputs for Section<C> {
    type Values = C;

    fn resolve(resolver: &ServiceResolver<'_>) -> Result<C> {
        Ok(match resolver.config {
            ServiceConfig::Document(config) => config.require()?,
            ServiceConfig::Resolved(config) => config.require()?,
        })
    }
}

impl<C: ConfigSection> ServiceInputs for OptionalSection<C> {
    type Values = Option<C>;

    fn resolve(resolver: &ServiceResolver<'_>) -> Result<Option<C>> {
        Ok(match resolver.config {
            ServiceConfig::Document(config) => config.optional()?,
            ServiceConfig::Resolved(config) => config.optional()?,
        })
    }
}

impl<D: Database> ServiceInputs for DatabaseInput<D> {
    type Values = DatabaseHandle<D>;

    fn resolve(resolver: &ServiceResolver<'_>) -> Result<Self::Values> {
        resolver
            .databases
            .handle_for::<D>()
            .ok_or_else(|| Error::msg(format!("undeclared database input `{}`", D::NAME)))
    }
}

impl<S: Clone + Send + Sync + 'static> ServiceInputs for Shared<S> {
    type Values = S;

    fn resolve(resolver: &ServiceResolver<'_>) -> Result<S> {
        resolver.service()
    }

    fn dependencies() -> Vec<TypeId> {
        vec![TypeId::of::<S>()]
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

            fn dependencies() -> Vec<TypeId> {
                [$($input::dependencies(),)+].into_iter().flatten().collect()
            }
        }
    };
}

tuple_inputs!(A, B);
tuple_inputs!(A, B, C);
tuple_inputs!(A, B, C, D);

type Value = Arc<dyn Any + Send + Sync>;
type InstallService = fn(ConfigAppBuilder, &Value) -> ConfigAppBuilder;

fn install<S: Clone + Send + Sync + 'static>(
    builder: ConfigAppBuilder,
    value: &Value,
) -> ConfigAppBuilder {
    builder.service(
        value
            .downcast_ref::<S>()
            .expect("service type matches its registration")
            .clone(),
    )
}

struct Declaration {
    name: &'static str,
    dependencies: Vec<TypeId>,
    boot: fn(&ServiceResolver<'_>) -> Result<Value>,
    install: InstallService,
}

/// A reusable set of service declarations. Construction happens in a resolver.
#[derive(Default)]
pub struct ServiceGraph {
    declarations: HashMap<TypeId, Declaration>,
    order: Vec<TypeId>,
    errors: Vec<String>,
}

impl ServiceGraph {
    pub fn new() -> Self {
        Self::default()
    }

    /// Declares a service. Duplicate types are reported when the graph is validated.
    pub fn register<S: Service>(&mut self) {
        let id = TypeId::of::<S>();
        match self.declarations.entry(id) {
            Entry::Vacant(entry) => {
                self.order.push(id);
                entry.insert(Declaration {
                    name: type_name::<S>(),
                    dependencies: S::Inputs::dependencies(),
                    boot: |resolver| Ok(Arc::new(S::boot(S::Inputs::resolve(resolver)?)?)),
                    install: install::<S>,
                });
            }
            Entry::Occupied(_) => self.errors.push(format!(
                "duplicate service declaration for `{}`",
                type_name::<S>()
            )),
        }
    }

    /// Checks declarations without deserializing sections or constructing services.
    pub fn validate(&self, overrides: &ServiceOverrides) -> std::result::Result<(), StartupErrors> {
        let mut errors = self.errors.clone();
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
            for &dependency in &declaration.dependencies {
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
    Resolved(&'a Config),
}

/// Resolves requested services and their transitive inputs once for one runtime.
pub struct ServiceResolver<'a> {
    graph: &'a ServiceGraph,
    config: ServiceConfig<'a>,
    databases: DatabaseMap,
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
            databases,
            clock,
            overrides,
        ))
    }

    pub(crate) fn from_source(
        graph: &'a ServiceGraph,
        config: ServiceConfig<'a>,
        databases: DatabaseMap,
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
        let id = TypeId::of::<S>();
        let cached = self.cache.borrow().get(&id).cloned();
        let value = match cached {
            Some(result) => result?,
            None => self.construct(id, type_name::<S>())?,
        };
        Ok(value
            .downcast_ref::<S>()
            .expect("service type matches its registration")
            .clone())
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

    pub(crate) fn install(self, mut builder: ConfigAppBuilder) -> ConfigAppBuilder {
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
