use std::str;

use cadre::{
    CancellationToken, DefaultQueue, Profile, RequestId, Runtime, TraceLayer, WorkerPool,
    data::OutboxEntry,
    enqueue_in,
    forms::ProblemBody,
    jobs::{JobAuthKind, ProcessOutcome},
    prelude::*,
    toasty::Db as RawDb,
    topcoat::router::{
        Body, Router, StatusCode,
        error::{rewrite, service_unavailable},
        request::{Request, headers, uri},
        response::Response,
    },
    with_framework_models,
};
use http_body_util::BodyExt;
use serde::{Deserialize, Serialize};

const REQUEST_ID: &str = "x-request-id";

async fn echo_id(cx: &Cx) -> Result<String> {
    let id = request_id(cx).unwrap();
    if let Some(before) = uri(cx)
        .query()
        .and_then(|query| query.strip_prefix("before="))
    {
        assert_eq!(id.as_str(), before);
    }
    Ok(id.to_string())
}

fn trace_router(layer: TraceLayer) -> Router {
    Router::builder()
        .mount(Scope::root().lit("id").get().route(echo_id))
        .mount(Scope::root().lit("rewrite").get().route(rewrite_to_id))
        .layer(layer)
        .build()
}

async fn rewrite_to_id(cx: &Cx) -> Result<String> {
    let mut headers = headers(cx).clone();
    headers.insert(REQUEST_ID, "replacement".parse().unwrap());
    let path = format!("/id?before={}", request_id(cx).unwrap());
    Err(rewrite(path, Body::empty()).headers(headers).into())
}

async fn get(router: &Router, path: &str, incoming: &[&str]) -> Response {
    let mut request = Request::builder().uri(path);
    for value in incoming {
        request = request.header(REQUEST_ID, *value);
    }
    router.handle(request.body(Body::empty()).unwrap()).await
}

async fn assert_echo(response: Response) -> String {
    assert_eq!(response.status(), StatusCode::OK);
    let id = response.headers()[REQUEST_ID].to_str().unwrap().to_owned();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(str::from_utf8(&body).unwrap(), id);
    id
}

fn assert_generated(id: &str) {
    let random = id.strip_prefix("req_").unwrap();
    assert_eq!(random.len(), 32);
    assert!(random.bytes().all(|byte| byte.is_ascii_hexdigit()));
}

#[test]
fn validates_trusted_request_ids() {
    for value in ["", "has space", "tab\t", "cr\r", "lf\n", "\0", "é", "a/b"] {
        assert!(RequestId::parse_trusted(value).is_none());
    }
    assert!(RequestId::parse_trusted(&"a".repeat(129)).is_none());
    for value in ["A", "A.b_c-019", &"z".repeat(128)] {
        assert_eq!(RequestId::parse_trusted(value).unwrap().as_str(), value);
    }
}

#[tokio::test]
async fn generates_and_echoes_request_ids_and_only_trusts_opted_in_headers() {
    let router = trace_router(TraceLayer::default());
    let first = assert_echo(get(&router, "/id", &[]).await).await;
    let second = assert_echo(get(&router, "/id", &["client.id"]).await).await;
    assert_generated(&first);
    assert_generated(&second);
    assert_ne!(first, second);
    assert_generated(&assert_echo(get(&router, "/rewrite", &[]).await).await);

    let router = trace_router(TraceLayer::new().with_trust_incoming_header(true));
    let trusted = assert_echo(get(&router, "/id", &["edge.Request_1"]).await).await;
    assert_eq!(trusted, "edge.Request_1");
    assert_eq!(
        assert_echo(get(&router, "/rewrite", &["edge.Request_1"]).await).await,
        trusted,
    );
    for values in [&["invalid id"][..], &[""][..], &["first", "second"][..]] {
        assert_generated(&assert_echo(get(&router, "/id", values).await).await);
    }
    let missing = get(&router, "/missing", &["edge.missing"]).await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert_eq!(missing.headers()[REQUEST_ID], "edge.missing");
}

async fn fixture_db() -> RawDb {
    let db = RawDb::builder()
        .models(with_framework_models(cadre::toasty::models!()).unwrap())
        .connect("sqlite::memory:")
        .await
        .unwrap();
    db.push_schema().await.unwrap();
    db
}

async fn internal_error(_: &Cx) -> Result<&'static str> {
    Err(Error::msg("internal failure"))
}

async fn supplied_correlation_id(_: &Cx) -> Result<&'static str> {
    Err(
        Problem::new(StatusCode::BAD_GATEWAY, "upstream", "Bad Gateway")
            .with_correlation_id("other-id")
            .into(),
    )
}

async fn unavailable(_: &Cx) -> Result<&'static str> {
    Err(service_unavailable(1).into())
}

#[tokio::test]
async fn managed_errors_use_the_request_id_for_correlation() {
    let app = Runtime::builder(fixture_db().await, Profile::Test)
        .mount(
            Scope::root()
                .lit("error")
                .get()
                .route(internal_error)
                .format(Format::Json),
        )
        .mount(
            Scope::root()
                .lit("upstream")
                .get()
                .route(supplied_correlation_id)
                .format(Format::Json),
        )
        .mount(
            Scope::root()
                .lit("unavailable")
                .get()
                .route(unavailable)
                .format(Format::Json),
        )
        .build_or_panic();

    for (path, status) in [
        ("/error", StatusCode::INTERNAL_SERVER_ERROR),
        ("/upstream", StatusCode::BAD_GATEWAY),
        ("/unavailable", StatusCode::SERVICE_UNAVAILABLE),
    ] {
        let response = get(app.router(), path, &[]).await;
        assert_eq!(response.status(), status);
        let id = response.headers()[REQUEST_ID].to_str().unwrap().to_owned();
        assert_generated(&id);
        assert_eq!(response.headers()["x-correlation-id"], id);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let problem: ProblemBody = serde_json::from_slice(&body).unwrap();
        assert_eq!(problem.correlation_id.as_deref(), Some(id.as_str()));
    }
}

#[derive(Serialize, Deserialize)]
struct RecordRequest {
    expected_id: String,
    enqueue_follow_up: bool,
}

impl define::Job for RecordRequest {
    type Inputs = Job<Self>;
    const NAME: &'static str = "test.record_request";

    async fn run(self, cx: &JobCx, delivery: Delivery, follow_up: Job<Self>) -> Result<()> {
        assert_eq!(cx.caused_by_request_id(), Some(self.expected_id.as_str()));
        if self.enqueue_follow_up {
            assert_eq!(
                cx.auth().kind(),
                JobAuthKind::Delegated(&cadre::ActorId::new("42"))
            );
            let mut db = cx.db();
            let mut tx = db.begin().await?;
            follow_up
                .enqueue_with(
                    &mut tx,
                    Self {
                        enqueue_follow_up: false,
                        ..self
                    },
                    JobEnqueueOptions::default().max_attempts(2),
                )
                .await?;
            tx.commit().await?;
        } else {
            assert_eq!(cx.auth().kind(), JobAuthKind::Service);
            assert_eq!(delivery.max_attempts(), 2);
        }
        Ok(())
    }
}

async fn queue_job(cx: &Cx, mut db: Db) -> Result<&'static str> {
    let mut tx = db.begin().await?;
    enqueue_in(
        cx,
        &mut tx,
        RecordRequest {
            expected_id: request_id(cx).unwrap().to_string(),
            enqueue_follow_up: true,
        },
        JobEnqueueOptions::default().delegated(cadre::ActorId::new("42")),
    )
    .await?;
    tx.commit().await?;
    Ok("queued")
}

async fn assert_acked(pool: &WorkerPool) {
    let result = pool.process_one(CancellationToken::new()).await.unwrap();
    assert!(matches!(result, ProcessOutcome::Acked { .. }), "{result:?}");
}

#[tokio::test]
async fn persists_the_request_id_and_delivers_it_to_jobs_and_follow_ups() {
    let app = Runtime::builder(fixture_db().await, Profile::Test)
        .queue::<DefaultQueue>()
        .jobs(|jobs| jobs.register_on::<DefaultQueue, RecordRequest>())
        .mount(
            Scope::root()
                .lit("enqueue")
                .get()
                .route_deps(queue_job)
                .format(Format::Html),
        )
        .build_or_panic();

    let response = get(app.router(), "/enqueue", &[]).await;
    assert_eq!(response.status(), StatusCode::OK);
    let id = response.headers()[REQUEST_ID].to_str().unwrap();
    let mut db = app.db();
    let rows = OutboxEntry::all().exec(&mut db).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].caused_by_request_id.as_deref(), Some(id));

    let pool = app.worker_pool_for::<DefaultQueue>().unwrap();
    assert_acked(pool).await;
    let rows = OutboxEntry::all().exec(&mut db).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .all(|row| row.caused_by_request_id.as_deref() == Some(id))
    );
    assert_acked(pool).await;
}
