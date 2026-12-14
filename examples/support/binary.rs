//! Resolve a sibling CLI in this test's Cargo profile, including custom target directories.
use std::path::PathBuf;

pub fn example_bin(name: &str) -> PathBuf {
    if let Some(path) = std::env::var_os(format!("CARGO_BIN_EXE_{name}")) {
        return PathBuf::from(path);
    }
    // Cargo puts test executables in deps/ or build/<package>/<hash>/out/.
    let test = std::env::current_exe().expect("integration test executable");
    let profile = test
        .ancestors()
        .find(|path| path.ends_with("deps") || path.ends_with("build"))
        .and_then(|path| path.parent())
        .expect("Cargo profile directory");
    let bin = profile.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    assert!(bin.is_file(), "missing binary {}", bin.display());
    bin
}
