//! Registration order and proof order are both deterministic. Keep the proof's
//! original labels even when a registration cannot be identified uniquely.
use std::{any::type_name, collections::BTreeSet, io::Write};

use serde::{Serialize, Serializer};

use crate::{AppDescription, DependencyKind, Result, Satisfies};

#[derive(Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Database,
    Service,
    Provided,
    Auth,
    Limit,
    Job,
    Routine,
    HttpExtension,
    Routes,
    Catalog,
}

impl Kind {
    fn provides(self) -> Option<DependencyKind> {
        Some(match self {
            Self::Database => DependencyKind::Database,
            Self::Service | Self::Provided => DependencyKind::Service,
            Self::Auth => DependencyKind::Auth,
            Self::Job => DependencyKind::Enqueue,
            _ => return None,
        })
    }

    fn label(self) -> &'static str {
        match self {
            Self::Database => "database",
            Self::Service => "service",
            Self::Provided => "provided service",
            Self::Auth => "auth",
            Self::Limit => "limit",
            Self::Job => "job",
            Self::Routine => "routine",
            Self::HttpExtension => "HTTP extension",
            Self::Routes => "routes",
            Self::Catalog => "catalog",
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Domain {
    #[default]
    Root,
    Explicit(&'static str),
    Module(&'static str),
}

impl Domain {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Explicit(name) | Self::Module(name) => name,
        }
    }

    fn short(self) -> &'static str {
        match self {
            Self::Module(path) => label(path),
            _ => self.name(),
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Node {
    #[serde(skip)]
    origin: Domain,
    domain: &'static str,
    kind: Kind,
    rust_type: &'static str,
    name: Option<&'static str>,
    pub(crate) opaque: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    priority: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cap: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    enabled: Option<bool>,
}

impl Node {
    fn can_own(&self, owner: &str) -> bool {
        self.rust_type == owner
            && !self.opaque
            && matches!(
                self.kind,
                Kind::Service | Kind::Job | Kind::Routine | Kind::HttpExtension | Kind::Routes
            )
    }
}

#[derive(Serialize)]
struct Edge {
    owner: &'static str,
    owner_domain: Option<&'static str>,
    #[serde(serialize_with = "serialize_dependency_kind")]
    kind: DependencyKind,
    target: &'static str,
    target_domain: Option<&'static str>,
}

fn serialize_dependency_kind<S: Serializer>(
    kind: &DependencyKind,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    let name = match kind {
        DependencyKind::Database => "database",
        DependencyKind::Service => "service",
        DependencyKind::Auth => "auth",
        DependencyKind::Enqueue => "enqueue",
    };
    serializer.serialize_str(name)
}

#[derive(Default, Serialize)]
pub(crate) struct Graph {
    #[serde(skip)]
    pub(crate) domain: Domain,
    nodes: Vec<Node>,
    edges: Vec<Edge>,
}

impl Graph {
    pub(crate) fn add<T>(&mut self, kind: Kind, name: Option<&'static str>) -> &mut Node {
        self.nodes.push(Node {
            origin: self.domain,
            domain: self.domain.name(),
            kind,
            rust_type: type_name::<T>(),
            name,
            opaque: false,
            priority: None,
            cap: None,
            limit: None,
            max: None,
            enabled: None,
        });
        self.nodes.last_mut().unwrap()
    }

    pub(crate) fn collect<P: Satisfies<R, I>, R, I>(&mut self) {
        P::visit_needs(&mut |owner, kind, target| self.push_edge(owner, kind, target));
    }

    // Only coalesce edges from this set, even if another registration
    // has the same Rust owner.
    pub(crate) fn collect_bindings<P: Satisfies<R, I>, R, I>(&mut self) {
        let start = self.edges.len();
        P::visit_needs(&mut |owner, kind, target| {
            if !self.edges[start..]
                .iter()
                .any(|e| e.kind == kind && e.target == target)
            {
                self.push_edge(owner, kind, target);
            }
        });
    }

    fn push_edge(&mut self, owner: &'static str, kind: DependencyKind, target: &'static str) {
        self.edges.push(Edge {
            owner,
            kind,
            target,
            owner_domain: None,
            target_domain: None,
        });
    }

    fn resolve(&mut self, plan: &AppDescription) {
        // Resolve labels once for both formats before assigning edge endpoints.
        let domains = self.nodes.iter().map(|n| n.origin).collect::<BTreeSet<_>>();
        for node in &mut self.nodes {
            let short = node.origin.short();
            if !domains
                .iter()
                .any(|&other| other != node.origin && other.short() == short)
            {
                node.domain = short;
            }
            match node.kind {
                Kind::Job => {
                    if let Some(job) = plan
                        .jobs
                        .iter()
                        .find(|j| Some(j.name.as_str()) == node.name)
                    {
                        node.priority = Some(job.priority);
                        node.cap = job.cap;
                        node.limit = job.limit;
                    }
                }
                Kind::Routine => {
                    node.enabled = plan
                        .routines
                        .iter()
                        .find(|r| Some(r.name) == node.name)
                        .map(|r| r.enabled);
                }
                Kind::Limit => {
                    node.max = plan
                        .limits
                        .iter()
                        .find(|l| Some(l.name) == node.name)
                        .map(|l| l.max)
                }
                _ => {}
            }
        }
        // A type can implement several consumer traits. The proof tags the
        // type, not its role, so even two matches in one domain are ambiguous.
        for edge in &mut self.edges {
            edge.owner_domain = unique_domain(self.nodes.iter().filter(|n| n.can_own(edge.owner)));
            edge.target_domain =
                unique_domain(self.nodes.iter().filter(|n| {
                    n.rust_type == edge.target && n.kind.provides() == Some(edge.kind)
                }));
        }
    }

    // Shorten labels only for display and only when they remain distinct.
    fn label(&self, path: &'static str) -> &'static str {
        let short = label(path);
        if self
            .nodes
            .iter()
            .any(|n| n.rust_type != path && label(n.rust_type) == short)
        {
            path
        } else {
            short
        }
    }

    pub(crate) fn write_to(
        mut self,
        plan: &AppDescription,
        json: bool,
        mut out: impl Write,
    ) -> Result<()> {
        self.resolve(plan);
        if json {
            serde_json::to_writer_pretty(&mut out, &self)?;
            writeln!(out)?;
            return Ok(());
        }
        writeln!(out, "Application dependencies ({})", plan.profile)?;
        let domains = self.nodes.iter().map(|n| n.domain).collect::<BTreeSet<_>>();
        for domain in domains {
            writeln!(out, "{domain}")?;
            for node in self.nodes.iter().filter(|n| n.domain == domain) {
                write!(
                    out,
                    "  {} {}",
                    node.kind.label(),
                    self.label(node.rust_type)
                )?;
                if let Some(name) = node.name {
                    write!(out, " ({name})")?;
                }
                if let Some(priority) = node.priority {
                    write!(out, " priority={priority}")?;
                }
                if let Some(cap) = node.cap {
                    write!(out, " cap={cap}")?;
                }
                if let Some(limit) = node.limit {
                    write!(out, " limit={limit}")?;
                }
                if let Some(max) = node.max {
                    write!(out, " max={max}")?;
                }
                if node.enabled == Some(false) {
                    write!(out, " [disabled]")?;
                }
                if node.opaque {
                    write!(out, " [opaque]")?;
                }
                writeln!(out)?;
                for edge in self
                    .edges
                    .iter()
                    .filter(|e| e.owner_domain == Some(domain) && node.can_own(e.owner))
                {
                    edge.write(&mut out, self.label(edge.target))?;
                }
            }
        }
        for edge in self.edges.iter().filter(|e| e.owner_domain.is_none()) {
            writeln!(out, "  unresolved owner {}", edge.owner)?;
            edge.write(&mut out, self.label(edge.target))?;
        }
        Ok(())
    }
}

fn unique_domain<'a>(mut nodes: impl Iterator<Item = &'a Node>) -> Option<&'static str> {
    let first = nodes.next()?;
    nodes.next().is_none().then_some(first.domain)
}

impl Edge {
    fn write(&self, out: &mut impl Write, target: &str) -> Result<()> {
        let relation = match self.kind {
            DependencyKind::Database => "needs database",
            DependencyKind::Service => "needs service",
            DependencyKind::Auth => "needs auth",
            DependencyKind::Enqueue => "enqueues",
        };
        write!(out, "    {relation} ")?;
        match self.target_domain {
            Some(domain) if Some(domain) != self.owner_domain => write!(out, "{domain}::")?,
            None => write!(out, "[unresolved] ")?,
            _ => {}
        }
        writeln!(out, "{target}")?;
        Ok(())
    }
}

fn label(path: &str) -> &str {
    if path.contains('<') {
        path
    } else {
        path.rsplit("::").next().unwrap_or(path)
    }
}

#[cfg(test)]
mod tests {
    use super::{DependencyKind, Edge};

    #[test]
    fn serializes_all_edge_kind_names() {
        for (kind, expected) in [
            (DependencyKind::Database, "database"),
            (DependencyKind::Service, "service"),
            (DependencyKind::Auth, "auth"),
            (DependencyKind::Enqueue, "enqueue"),
        ] {
            let edge = Edge {
                owner: "Owner",
                owner_domain: None,
                kind,
                target: "Target",
                target_domain: None,
            };
            let json = serde_json::to_value(edge).unwrap();
            assert_eq!(json["kind"], expected);
        }
    }
}
