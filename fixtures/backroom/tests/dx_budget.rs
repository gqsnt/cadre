use std::{fs, path::Path, process::Command};

fn workspace_metadata() -> serde_json::Value {
    let output = Command::new(std::env::var_os("CARGO").expect("Cargo executable"))
        .args([
            "metadata",
            "--offline",
            "--no-deps",
            "--format-version",
            "1",
        ])
        .output()
        .expect("run Cargo metadata for examples");
    assert!(
        output.status.success(),
        "Cargo metadata failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    serde_json::from_slice(&output.stdout).expect("parse Cargo metadata")
}

fn assert_facade_dependency(metadata: &serde_json::Value, manifest: &Path) {
    let dependencies = metadata["packages"]
        .as_array()
        .expect("workspace packages")
        .iter()
        .find(|package| package["manifest_path"].as_str().map(Path::new) == Some(manifest))
        .expect("find example by its manifest path")["dependencies"]
        .as_array()
        .expect("example dependencies");
    for dependency in dependencies {
        assert!(
            !manifest.ends_with("backroom/Cargo.toml")
                || !dependency["kind"].is_null()
                || !matches!(dependency["name"].as_str(), Some("clap" | "toasty-core")),
            "unexpected dependency {dependency}"
        );
    }

    let framework: Vec<_> = dependencies
        .iter()
        .filter(|dep| {
            let name = dep["name"].as_str().expect("package name");
            name == "cadre" || name.starts_with("cadre-")
        })
        .map(|dep| (dep["name"].as_str(), dep["kind"].as_str()))
        .collect();
    assert_eq!(framework, [(Some("cadre"), None)], "{}", manifest.display());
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
            let tokens = signature
                .split(|character: char| !character.is_alphanumeric() && character != '_')
                .filter(|token| !token.is_empty());
            (name_and_generics.contains('<') && tokens.clone().any(|token| token == "Clock"))
                || tokens
                    .clone()
                    .zip(tokens.skip(1))
                    .any(|pair| pair == ("impl", "Clock"))
        })
        .count()
}

fn check_sources(dir: &Path, example: &str) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            check_sources(&path, example);
            continue;
        }
        if path.extension().is_none_or(|ext| ext != "rs") {
            continue;
        }
        let source = fs::read_to_string(&path).unwrap();
        let code: String = code_lines(&source)
            .flat_map(str::split_whitespace)
            .collect();
        let forbid = |patterns: &[&str]| {
            for pattern in patterns {
                assert!(
                    !code.contains(&pattern.replace(' ', "")),
                    "{} contains {pattern}",
                    path.display()
                );
            }
        };
        forbid(&[
            ".plan()",
            ".into_builder()",
            "PlanRoutes",
            "PlanConcurrency",
            "AuthCx",
            "DelegatedFor",
            "impl Queue",
            "On<",
            "BackroomWork",
            "DispatchWork",
            "fn schedules(",
            ".routes(|_| Ok(AppRoutes::new()))",
            ".routes_typed",
            "Jobs::", // Includes Jobs::<...>::from_http in handlers.
            ".queue::",
            ".cron(",
            "fn needs(",
            "MainDb",
            "DatabaseInput",
            "DatabaseHandle",
            "begin_immediate",
            "as_i64",
            "validate_id_captures",
            "reconcile_dead",
            "const OPEN_DATABASES",
        ]);
        if path.ends_with("src/lib.rs") {
            assert_eq!(
                code.matches(".bind_routes(|r:AppRoutes|").count(),
                1,
                "{example} must finalize with checked bind_routes"
            );
            assert!(code.contains("RouteSet::new(&r.root).mount("));
        }
        let shipping_handlers = example == "dispatch" && path.ends_with("src/shipping/handlers.rs");
        let handlers = path.ends_with("src/handlers.rs") || shipping_handlers;
        if handlers {
            forbid(&[
                "Conn<",
                ":Conn",
                "(Conn,",
                "cx.db(",
                "cx.db_for",
                "cx.database",
                "cx.service::<",
                "cx.jobs(",
                "Auth::",
                "Auth::<",
                "auth::Auth",
                "cadre_auth::",
                "AppAuth::",
                "cx.identity::<",
                "cx.try_identity::<",
                "clear_stale_session_response::<",
            ]);
        }
        if matches!(example, "backroom" | "dispatch") {
            let app = if example == "backroom" {
                "Backroom"
            } else {
                "Dispatch"
            };
            if path.ends_with("src/lib.rs") {
                assert_eq!(code.matches(".register::<").count(), 1, "{example}");
                let (databases, registrations) = code
                    .split_once(".register::<(")
                    .expect("register an inline tuple after the databases");
                assert!(databases.contains(".database::<"));
                assert!(!registrations.contains(".database::<"));
                let (capabilities, schedules) = registrations
                    .split_once(")>()")
                    .expect("close the registration tuple");
                let (routines, _) = schedules
                    .split_once(".auth_managed::<")
                    .expect("keep routines before managed auth");
                if example == "dispatch" {
                    assert!(capabilities.contains("shipping::Registrations"));
                    let expected = [
                        "shipping::TrackingSweep",
                        "DailyRollupTrigger",
                        "PruneAuditTrail",
                    ];
                    assert_eq!(code.matches(".routine::<").count(), expected.len());
                    for name in expected {
                        assert!(
                            routines.contains(&format!(".routine::<{name}>(")),
                            "register {name} after capabilities and before managed auth"
                        );
                    }
                }
                forbid(&[".module::<", ".domain(", "impl define::Module"]);
            }
            if path.ends_with("src/shipping.rs") {
                let (_, alias) = code
                    .split_once("pub(crate)typeRegistrations=(")
                    .expect("keep shipping capabilities in a crate-private tuple");
                let (members, _) = alias.split_once(';').expect("end of shipping alias");
                assert!(
                    !members.contains("Routine<"),
                    "schedule routines at the root"
                );
            }
            let extractor = format!("Auth<{app}Auth>");
            if path.ends_with("src/auth.rs") {
                let alias = format!("type{app}Auth=ManagedAuth<{app}Identity>;");
                assert!(
                    code.replace("cadre::", "").contains(&alias),
                    "{example} needs {alias}"
                );
                forbid(&["type AppAuth="]);
            }
            if handlers {
                assert!(code.contains(&extractor));
            }
            let shipping_jobs = example == "dispatch" && path.ends_with("src/shipping/jobs.rs");
            if path.ends_with("src/jobs.rs") || shipping_jobs {
                assert!(code.contains("impldefine::Jobfor"));
                assert!(code.contains(&format!("Delegated<{app}Auth>")));
                if example == "dispatch" && !shipping_jobs {
                    assert!(
                        code.contains(
                            "typeInputs=(Service<PaymentGateway>,Delegated<DispatchAuth>);"
                        )
                    );
                    assert!(code.contains("(payments,auth):Self::Inputs"));
                } else {
                    assert!(code.contains("auth:Self::Inputs"));
                    if shipping_jobs {
                        assert!(code.contains("typeInputs=Delegated<DispatchAuth>;"));
                    }
                }
                forbid(&["impl Job for", "auth:Delegated<"]);
            }
            forbid(&[
                "impl TypedRouteTree for AppRoutes",
                "impl TypedMountable for AppRoutes",
                "AppRoutes::Needs",
                ".routes::<AppRoutes>",
                ".routes_with(",
                ".routes_unchecked_with(",
            ]);
            // No single route needs jobs from both of these independent handlers.
            // Check aliases and helper signatures as well as associated types.
            let (first, second) = if example == "dispatch" {
                ("Job<CreateShippingLabel>", "Job<IssueRefund>")
            } else {
                ("Job<SendWelcomeEmail>", "Job<NotifyRefund>")
            };
            for declaration in code.split([';', '{', '}']) {
                assert!(
                    !(declaration.contains(&extractor)
                        && declaration.contains(first)
                        && declaration.contains(second)),
                    "{} repeats the root route requirements",
                    path.display()
                );
            }
            if path.ends_with("src/shipping/routes.rs") {
                assert!(code.contains("typeNeeds=RouteNeeds<handlers::CreateInputs>;"));
            }
        }
        if path.ends_with("main.rs") {
            forbid(&["#[rustfmt::skip]", "env::var"]);
        }
        if example == "dispatch" {
            forbid(&[
                "CriticalQueue",
                "AnalyticsQueue",
                "NotificationsQueue",
                "DefaultQueue",
                ".work::",
                ".housekeeping(",
                "JobEnqueueOptions",
                "JobSchedules",
                "CronTick",
                "jobs_for::",
                "worker_pool_for::",
                "SyncCarrierTracking",
                "RollupDailyMetrics",
            ]);
            if shipping_handlers {
                assert_eq!(code.matches(".enqueue(").count(), 1);
                assert!(code.contains("labels.enqueue("));
            } else if handlers {
                assert_eq!(code.matches(".enqueue(").count(), 2);
                assert_eq!(
                    code.matches(
                        "refunds.delegated(ActorId::from_display(proof.user().id)).enqueue("
                    )
                    .count(),
                    1
                );
            }
        }
        if example == "dispatch" && path.ends_with("src/auth.rs") {
            forbid(&[
                "cadre_sessions",
                "cadre_bearer_tokens",
                "constant_time_eq",
                "token_hash_hex",
                "exec_sql_with_placeholders",
            ]);
        }
        if example == "backroom" {
            forbid(&[
                "MailQueue",
                ".work::",
                ".housekeeping(",
                "JobEnqueueOptions",
            ]);
            if handlers {
                assert_eq!(code.matches(".enqueue(").count(), 2);
            }
            if path.ends_with("src/lib.rs") {
                forbid(&["connect_memory", "build_app_with"]);
            }
            assert_eq!(
                delegated_auth_turbofish(&source),
                0,
                "authorize_delegated should infer its types"
            );
            assert_eq!(
                generic_clock_builders(&source),
                0,
                "clock builders should use concrete handles"
            );
        }
    }
}

fn check_database_layout(dir: &Path) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let path = entry.path();
        if entry.file_type().unwrap().is_dir() {
            assert!(
                !name.ends_with("_postgres"),
                "legacy migration directory {}",
                path.display()
            );
            check_database_layout(&path);
        } else if name.starts_with("cadre.") && name.ends_with(".toml") {
            let config = fs::read_to_string(&path).unwrap();
            for line in config.lines() {
                let header: String = line.split_whitespace().collect();
                assert!(
                    !header.starts_with("[jobs.queues."),
                    "legacy queue configuration in {}",
                    path.display()
                );
                if let Some((key, _)) = line.split_once('=') {
                    assert_ne!(
                        key.trim(),
                        "driver",
                        "driver belongs in Schema: {}",
                        path.display()
                    );
                }
            }
        }
    }
}

#[test]
fn examples_follow_facade_conventions() {
    let manifest = std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo manifest directory");
    let examples = Path::new(&manifest).parent().unwrap();
    let metadata = workspace_metadata();
    for example in ["starter", "backroom", "dispatch"] {
        let root = examples.join(example);
        assert_facade_dependency(&metadata, &root.join("Cargo.toml"));
        check_database_layout(&root);
        check_sources(&root.join("src"), example);
    }
}
