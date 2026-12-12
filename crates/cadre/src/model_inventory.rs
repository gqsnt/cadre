//! Read-only comparison of application schemas with linked Toasty roots.

use std::{collections::HashMap, io::Write};

use serde::Serialize;
use toasty::ModelSet;

use crate::app::DatabaseDeclaration;

// Pinned to Toasty 0.11.0's models!(crate::*) expansion in schema/register.rs.
// The macro itself would select Cadre's package here instead of the caller's.
fn linked_models(package: &str) -> ModelSet {
    let mut models = ModelSet::new();
    toasty::codegen_support::DiscoverItem::add_all_from_crate_to(&mut models, package);
    models
}

#[derive(Serialize)]
struct Inventory {
    package: Option<&'static str>,
    discovery: &'static str,
    models: Vec<Root>,
}

#[derive(Serialize, Eq, PartialEq, Ord, PartialOrd)]
struct Root {
    name: String,
    table: String,
    owners: Vec<&'static str>,
    candidate: Option<bool>,
    advisory: Option<&'static str>,
}

pub(crate) fn write_to(
    databases: &[DatabaseDeclaration],
    package: Option<&'static str>,
    json: bool,
    mut out: impl Write,
) -> crate::Result<()> {
    // Read each factory once, before any framework additions. Model IDs are
    // process-local join keys only, never labels or sort keys.
    let schemas: Vec<_> = databases
        .iter()
        .map(|db| (db.name, db.schema.models()))
        .collect();
    let linked = package.map(linked_models);
    let mut roots = HashMap::new();
    for set in schemas.iter().map(|(_, set)| set).chain(&linked) {
        for model in set {
            if let Some(root) = model.as_root() {
                roots.entry(model.id()).or_insert(root);
            }
        }
    }
    let mut models = Vec::new();
    for (id, root) in roots {
        let mut owners: Vec<_> = schemas
            .iter()
            .filter(|(_, set)| set.contains(id))
            .map(|(name, _)| *name)
            .collect();
        owners.sort_unstable();
        models.push(Root {
            name: root.name.upper_camel_case(),
            table: root.table_name.clone(),
            advisory: match owners.len() {
                0 => Some("unassigned"),
                1 => None,
                _ => Some("multiple_owners"),
            },
            owners,
            candidate: linked.as_ref().map(|set| set.contains(id)),
        });
    }
    models.sort_unstable();
    if json {
        serde_json::to_writer_pretty(
            &mut out,
            &Inventory {
                package,
                discovery: if package.is_some() {
                    "available"
                } else {
                    "unavailable"
                },
                models,
            },
        )?;
        writeln!(out)?;
    } else {
        match package {
            Some(name) => writeln!(out, "Toasty model discovery for package {name} (advisory)")?,
            None => writeln!(
                out,
                "Toasty model discovery unavailable (no caller package)"
            )?,
        }
        for model in models {
            let owners = model.owners.join(", ");
            write!(
                out,
                "{}  table={}  owners=[{}]",
                model.name, model.table, owners
            )?;
            if model.candidate == Some(true) {
                write!(out, "  linked candidate")?;
            }
            if let Some(advisory) = model.advisory {
                write!(out, "  advisory: {}", advisory.replace('_', " "))?;
            }
            writeln!(out)?;
        }
    }
    Ok(())
}
