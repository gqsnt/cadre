use cadre::Runtime;

pub fn with_targets(main: &str, analytics: &str) -> String {
    include_str!("../../cadre.toml")
        .replace(
            "'postgresql://localhost/dispatch_next_main'",
            &format!("{main:?}"),
        )
        .replace(
            "'postgresql://localhost/dispatch_next_analytics'",
            &format!("{analytics:?}"),
        )
}

pub fn for_runtime(app: &Runtime) -> String {
    let databases = app.config().unwrap().databases();
    let url = |name: &str| databases[name].url.as_ref().unwrap().expose().as_str();
    with_targets(url("main"), url("analytics"))
}
