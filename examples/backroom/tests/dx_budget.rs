use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn cadre_dependencies(manifest: &Path) -> usize {
    let output = Command::new(env!("CARGO"))
        .args([
            "metadata",
            "--offline",
            "--no-deps",
            "--format-version",
            "1",
            "--manifest-path",
        ])
        .arg(manifest)
        .output()
        .expect("run Cargo metadata for Backroom");
    assert!(
        output.status.success(),
        "Cargo metadata failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let metadata: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("parse Cargo metadata");
    metadata["packages"]
        .as_array()
        .expect("workspace packages")
        .iter()
        .find(|package| package["manifest_path"].as_str().map(Path::new) == Some(manifest))
        .expect("find Backroom by its manifest path")["dependencies"]
        .as_array()
        .expect("Backroom dependencies")
        .iter()
        .filter(|dependency| {
            let name = dependency["name"]
                .as_str()
                .expect("dependency package name");
            name == "cadre" || name.starts_with("cadre-")
        })
        .count()
}

fn code_lines(source: &str) -> impl Iterator<Item = &str> {
    source
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
}

fn delegated_auth_turbofish(source: &str) -> usize {
    let code = code_lines(source).collect::<Vec<_>>().join("\n");
    code.match_indices("authorize_delegated")
        .filter(|&(offset, name)| {
            !code[..offset]
                .ends_with(|character: char| character.is_alphanumeric() || character == '_')
                && code[offset + name.len()..]
                    .trim_start()
                    .strip_prefix("::")
                    .is_some_and(|suffix| suffix.trim_start().starts_with('<'))
        })
        .count()
}

fn generic_clock_builders(source: &str) -> usize {
    let code = code_lines(source).collect::<Vec<_>>().join(" ");
    code.split("fn ")
        .skip(1)
        .filter(|function| {
            let signature = function.split(['{', ';']).next().unwrap_or_default();
            let name_and_generics = signature.split('(').next().unwrap_or_default();
            name_and_generics.contains('<')
                && signature
                    .split(|character: char| !character.is_alphanumeric() && character != '_')
                    .any(|token| token == "Clock")
        })
        .count()
}

#[test]
fn backroom_dx_budget_does_not_regress() {
    let backroom = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    let mut total = 0;
    let mut routes = 0;
    let mut main = 0;
    let mut lib = 0;
    let mut auth = 0;
    let mut turbofish = 0;
    let mut clock_builders = 0;

    for entry in fs::read_dir(backroom.join("src")).expect("read Backroom src") {
        let path = entry.expect("read Backroom src entry").path();
        if !path.is_file()
            || path.extension().and_then(|extension| extension.to_str()) != Some("rs")
        {
            continue;
        }

        let source = fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        let lines = source.lines().count();
        total += lines;
        turbofish += delegated_auth_turbofish(&source);
        match path.file_name().and_then(|name| name.to_str()) {
            Some("routes.rs") => routes = lines,
            Some("main.rs") => main = lines,
            Some("lib.rs") => {
                lib = lines;
                clock_builders = generic_clock_builders(&source);
            }
            Some("auth.rs") => auth = lines,
            _ => {}
        }
    }

    // R0 ceilings. R1–R8 can lower each ceiling as its simplification lands.
    let measurements = [
        ("total LOC", total, 2091),
        ("LOC excluding routes.rs", total - routes, 1870),
        ("main.rs LOC", main, 96),
        ("lib.rs LOC", lib, 202),
        ("auth.rs LOC", auth, 371),
        (
            "Cadre dependencies",
            cadre_dependencies(&backroom.join("Cargo.toml")),
            7,
        ),
        ("authorize_delegated turbofish", turbofish, 1),
        ("generic Clock builders in lib.rs", clock_builders, 4),
    ];
    let regressions: Vec<_> = measurements
        .into_iter()
        .filter(|&(_, actual, limit)| actual > limit)
        .map(|(metric, actual, limit)| format!("{metric}: {actual} > {limit}"))
        .collect();
    assert!(
        regressions.is_empty(),
        "Backroom DX budget exceeded:\n{}",
        regressions.join("\n")
    );
}
