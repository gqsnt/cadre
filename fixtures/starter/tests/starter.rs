use cadre::Profile;
use http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use topcoat::router::{Body, response::Response};

const ORIGIN: &str = "http://127.0.0.1:3000";

#[tokio::test]
async fn starter_cli_and_http_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("cadre.toml");
    let settings = include_str!("../cadre.toml").replace(
        "starter.db",
        dir.path().join("starter.db").to_str().unwrap(),
    );
    std::fs::write(&config, settings).unwrap();
    let config = config.to_str().unwrap();

    let mut output = Vec::new();
    starter::app()
        .run_with(["starter", "--config", config, "migrate"], &mut output)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&output).contains("1 app migrations applied"));

    output.clear();
    starter::app()
        .run_with(["starter", "--config", config, "check"], &mut output)
        .await
        .unwrap();
    assert_eq!(output, b"OK\n");

    output.clear();
    starter::app()
        .run_with(
            ["starter", "--config", config, "describe", "--json"],
            &mut output,
        )
        .await
        .unwrap();
    let description: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(description["databases"], json!(["main"]));
    for field in ["queues", "jobs", "crons"] {
        assert_eq!(description[field], json!([]));
    }
    let routes = description["routes"].as_array().unwrap();
    assert_eq!(routes.len(), 5);
    for (method, path, format) in [
        ("GET", "/", "html"),
        ("POST", "/notes", "html"),
        ("GET", "/api/notes", "json"),
        ("GET", "/livez", "json"),
        ("GET", "/readyz", "json"),
    ] {
        assert!(
            routes.iter().any(|route| {
                route["path"] == path && route["method"] == method && route["format"] == format
            }),
            "missing {method} {path} ({format}) in {routes:?}"
        );
    }

    let app = starter::app()
        .test()
        .profile(Profile::Development)
        .config(|config| config.set_public_origin(Some(ORIGIN.into())))
        .open()
        .await
        .unwrap();
    for _ in 0..2 {
        starter::seed_demo(app.db().raw().unwrap(), app.clock().now_utc())
            .await
            .unwrap();
    }

    let router = app.router();
    let get = |path| Request::get(format!("{ORIGIN}{path}"));
    for path in ["/livez", "/readyz"] {
        let response = router.handle(get(path).body(Body::empty()).unwrap()).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
    }

    let response = router.handle(get("/").body(Body::empty()).unwrap()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/html; charset=utf-8"
    );
    let html = body_string(response).await;
    assert!(html.contains("Welcome to Starter"));
    assert!(html.contains("action=\"/notes\""));

    let post_note = |title, body| {
        let form = serde_urlencoded::to_string([("title", title), ("body", body)]).unwrap();
        Request::post(format!("{ORIGIN}/notes"))
            .header(header::ORIGIN, ORIGIN)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(form))
            .unwrap()
    };

    let response = router
        .handle(post_note("First note", "Hello from the test."))
        .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let location = response.headers()[header::LOCATION].to_str().unwrap();
    assert_eq!(location, "/");
    let cookies = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|value| value.to_str().unwrap().split(';').next().unwrap())
        .collect::<Vec<_>>()
        .join("; ");
    assert!(!cookies.is_empty());
    let response = router
        .handle(
            get(location)
                .header(header::COOKIE, cookies)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let html = body_string(response).await;
    assert!(html.contains("data-flash=\"message\">Note created."));
    assert!(html.contains("First note"));

    let response = router.handle(post_note("", "")).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/html; charset=utf-8"
    );
    let html = body_string(response).await;
    assert!(html.contains("data-field=\"title\""));
    assert!(html.contains("data-field=\"body\""));

    let response = router
        .handle(get("/api/notes").body(Body::empty()).unwrap())
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
    let notes: Vec<Value> = serde_json::from_str(&body_string(response).await).unwrap();
    assert_eq!(notes.len(), 2);
    assert_eq!(notes[0]["title"], "Welcome to Starter");
    assert_eq!(notes[1]["title"], "First note");
    assert_eq!(notes[1]["body"], "Hello from the test.");
    assert!(notes[1]["id"].is_u64());
    assert!(notes[1]["created_at"].is_string());
}

async fn body_string(response: Response) -> String {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[tokio::test]
async fn model_schema_matches_migrations() -> cadre::Result<()> {
    cadre::verify_schema_matches_migrations(&starter::PRIMARY_SCHEMA, &Default::default(), true)
        .await
}

#[test]
fn all_migration_files_are_embedded() -> cadre::Result<()> {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").expect("Cargo manifest directory");
    let dir = std::path::Path::new(&manifest_dir).join("migrations");
    let files = starter::PRIMARY_SCHEMA.migrations();
    assert_eq!(dir.read_dir()?.count(), files.migrations().len());
    for file in files.migrations() {
        let path = dir.join(format!("{:04}_{}.sql", file.id(), file.name()));
        assert_eq!(std::fs::read_to_string(path)?, file.sql());
    }
    Ok(())
}
