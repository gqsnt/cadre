use std::{
    fmt,
    sync::{Arc, Mutex},
};

use cadre_auth::{
    Access, Auth, AuthBackend, BearerHash, BearerRecord, BindingPolicyExt, Guard, NewSession,
    PolicyGroup, RotateOutcome, SessionRecord,
};
use cadre_core::{Format, VerifiedSignedQuery};
use cadre_forms::{
    BindingFormatExt, ErrorLayer, ErrorMapper, FlashView, HtmlErrorRenderer, IntoProblem, Problem,
    ProblemBody, Profile, Validated, ValidatedForm, ValidatedJson, ValidatedQuery, ValidationError,
    escape_html,
};
use cadre_route::{RouterBuilderExt, Scope};
use garde::Validate;
use http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use jiff::Timestamp;
use serde::Deserialize;
use topcoat::{
    Error, Result,
    context::Cx,
    cookie::{Cookie, CookieLayer, Cookies, cookies},
    router::{
        Body, BodyLimit, Router,
        error::{
            bad_request_at, forbidden, not_found, redirect, rewrite, see_other,
            service_unavailable, too_many_requests, unauthorized,
        },
        response::{IntoResponse, Response},
    },
    session::TokenHash,
};

async fn body_string(res: Response) -> String {
    let bytes = res
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    String::from_utf8(bytes.to_vec()).expect("utf8")
}

#[derive(Debug, Deserialize, Validate)]
struct RefundInput {
    #[garde(range(min = 1))]
    amount_cents: i64,
    #[garde(length(min = 3, max = 50))]
    reason: String,
}

#[derive(Debug, Deserialize, Validate)]
struct NestedOrder {
    #[garde(dive)]
    refund: RefundInput,
}

#[derive(Debug, Deserialize, Validate)]
struct ListQuery {
    #[garde(range(min = 1, max = 100))]
    per_page: u32,
    #[garde(length(min = 2))]
    q: String,
}

#[tokio::test]
async fn validated_query_uses_verified_application_pairs() {
    async fn list(_cx: &Cx, ValidatedQuery(query): ValidatedQuery<ListQuery>) -> Result<String> {
        Ok(format!("{}:{}", query.per_page, query.q))
    }

    let verified = VerifiedSignedQuery::new(vec![
        ("per_page".to_owned(), "10".to_owned()),
        ("q".to_owned(), "café + tea".to_owned()),
    ]);
    let router = Router::builder()
        .mount(Scope::root().lit("list").get().route(list).with(verified))
        .build();
    let response = router
        .handle(
            Request::builder()
                .uri("/list?per_page=0&q=raw&kid=primary&exp=123&sig=signature")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_string(response).await, "10:café + tea");
}

#[derive(Debug)]
struct BillingOverRefund;

impl fmt::Display for BillingOverRefund {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("billing over-refund")
    }
}

impl std::error::Error for BillingOverRefund {}

impl IntoProblem for BillingOverRefund {
    fn into_problem(&self) -> Problem {
        Problem::new(StatusCode::CONFLICT, "over_refund", "Over-refund")
    }
}

#[tokio::test]
async fn error_layer_renders_registered_problem_type() {
    async fn refund(_: &Cx) -> Result<&'static str> {
        Err(BillingOverRefund.into())
    }

    let endpoint = Scope::root().lit("refund").get();
    let router = Router::builder()
        .mount(ErrorLayer::new(Profile::Test).with_problem_type::<BillingOverRefund>())
        .mount(endpoint.route(refund).format(Format::Json))
        .build();
    let response = router
        .handle(
            endpoint
                .url_static()
                .request("https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let problem: ProblemBody = serde_json::from_str(&body_string(response).await).unwrap();
    assert_eq!(problem.code, "over_refund");
}

#[derive(Debug)]
struct SecretDbCrash;

impl fmt::Display for SecretDbCrash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("postgres://admin:secret-db-password@db:5432 <script>alert(1)</script>")
    }
}

impl std::error::Error for SecretDbCrash {}

#[derive(Debug)]
struct UpstreamGatewayCrash;

impl fmt::Display for UpstreamGatewayCrash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("upstream 502 secret-upstream-token")
    }
}

impl std::error::Error for UpstreamGatewayCrash {}

struct TestMapper;

impl ErrorMapper for TestMapper {
    fn map(&self, _cx: &Cx, error: &Error) -> Option<Problem> {
        if error.is::<BillingOverRefund>() {
            return Some(Problem::conflict(
                "refund_exceeds_total",
                "Refund exceeds order total.",
            ));
        }
        // Deliberately try to hijack 401/500/502 — ErrorLayer must block/redact all three!
        if error.is::<topcoat::router::error::UnauthorizedError>() {
            return Some(Problem::bad_request("hijacked", "should never run"));
        }
        if error.is::<SecretDbCrash>() {
            return Some(
                Problem::new(StatusCode::INTERNAL_SERVER_ERROR, "leaky_500", "Leak")
                    .with_detail("mapper tried to leak secret-db-password"),
            );
        }
        if error.is::<UpstreamGatewayCrash>() {
            return Some(
                Problem::new(StatusCode::BAD_GATEWAY, "upstream_failed", "Bad Gateway")
                    .with_detail("mapper tried to leak secret-upstream-token"),
            );
        }
        None
    }
}

#[derive(Clone)]
struct NoopAuthBackend;

impl AuthBackend for NoopAuthBackend {
    type User = u64;
    type TenantId = u64;
    type Membership = ();
    type BearerGrant = ();
    type SessionMeta = ();

    async fn load_session(&self, _: &TokenHash) -> Result<Option<SessionRecord<u64>>> {
        Ok(None)
    }
    async fn load_bearer(&self, _: &BearerHash) -> Result<Option<BearerRecord<u64, (), u64>>> {
        Ok(None)
    }
    async fn load_membership(&self, _: &u64, _: &u64) -> Result<Option<()>> {
        Ok(None)
    }
    async fn create_session(&self, _: NewSession<'_, u64>) -> Result<()> {
        Ok(())
    }
    async fn rotate_session(
        &self,
        _: &TokenHash,
        _: NewSession<'_, u64>,
        _: Timestamp,
    ) -> Result<RotateOutcome> {
        Ok(RotateOutcome::StaleOrRevoked)
    }
    async fn revoke_session(&self, _: &TokenHash, _: Timestamp) -> Result<bool> {
        Ok(false)
    }
}

#[test]
fn pure_validated_check_collects_all_flat_and_nested_field_errors_without_tokio() {
    let ok = Validated::check(RefundInput {
        amount_cents: 500,
        reason: "damaged".into(),
    })
    .expect("valid input passes");
    assert_eq!(ok.amount_cents, 500);
    assert_eq!(ok.into_inner().reason, "damaged");

    let err = Validated::check(NestedOrder {
        refund: RefundInput {
            amount_cents: 0,
            reason: "x".into(),
        },
    })
    .expect_err("invalid nested input must fail");
    let val = err
        .downcast_ref::<ValidationError>()
        .expect("ValidationError");
    assert_eq!(val.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(val.errors().len(), 2, "got: {:?}", val.errors());
    assert!(
        val.errors()
            .iter()
            .any(|e| e.field == "refund.amount_cents")
    );
    assert!(val.errors().iter().any(|e| e.field == "refund.reason"));
}

#[test]
#[should_panic(expected = "Format already attached")]
fn double_format_panics_loudly() {
    let root = Scope::root();
    let ep = root.lit("dup-format").get();
    async fn ok(_cx: &Cx) -> Result<&'static str> {
        Ok("ok")
    }
    let _ = ep.route(ok).format(Format::Html).format(Format::Json);
}

#[test]
#[should_panic(expected = "PolicyGroup::format was already set")]
fn policy_group_double_format_panics_loudly() {
    let _ = PolicyGroup::new(Guard::None, Access::Public)
        .format(Format::Html)
        .format(Format::Json);
}

#[test]
#[should_panic(expected = "call PolicyGroup::format(...) before calling .mount(...)")]
fn policy_group_format_after_mount_panics_loudly() {
    let root = Scope::root();
    let ep = root.lit("late-format").get();
    async fn ok(_cx: &Cx) -> Result<&'static str> {
        Ok("ok")
    }
    let _ = PolicyGroup::new(Guard::None, Access::Public)
        .mount(ep.route(ok))
        .format(Format::Html);
}

#[test]
#[should_panic(expected = "Format already attached")]
fn policy_group_format_conflict_with_child_format_panics_loudly() {
    let root = Scope::root();
    let ep = root.lit("child-conflict").get();
    async fn ok(_cx: &Cx) -> Result<&'static str> {
        Ok("ok")
    }
    let _ = PolicyGroup::new(Guard::None, Access::Public)
        .format(Format::Html)
        .mount(ep.route(ok).format(Format::Json));
}

#[test]
fn verify_formats_reports_routes_missing_explicit_format() {
    let errors = ErrorLayer::new(Profile::Test);
    let root = Scope::root();
    let ep_ok = root.lit("has-format").get();
    let ep_missing = root.lit("missing-format").post();

    async fn ok_get(_cx: &Cx) -> Result<&'static str> {
        Ok("ok")
    }
    async fn ok_post(_cx: &Cx) -> Result<&'static str> {
        Ok("ok")
    }

    let router = Router::builder()
        .mount(&errors)
        .mount(ep_ok.route(ok_get).format(Format::Html))
        .mount(ep_missing.route(ok_post))
        .build();

    let err = errors
        .verify_formats(&router)
        .expect_err("missing Format must be caught at startup");
    assert_eq!(err.errors().len(), 1);
    assert_eq!(err.errors()[0].path, "/missing-format");
}

#[tokio::test]
async fn validated_extractors_formats_error_layer_headers_rewrites_and_cookies() {
    let observed: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let observed_sink = Arc::clone(&observed);

    // Cloning ErrorLayer before calling builder methods must work without panicking!
    let base_errors = ErrorLayer::new(Profile::Test);
    let _shared_copy = base_errors.clone();
    let errors = base_errors.with_mapper(TestMapper).with_observer(
        move |_cx: &Cx, cid: &str, err: &Error| {
            observed_sink
                .lock()
                .unwrap()
                .push((cid.to_owned(), err.to_string()));
        },
    );
    let auth = Auth::new(NoopAuthBackend, Profile::Test, "test_session");

    let root = Scope::root();
    let ep_form = root.lit("refund-form").post();
    let ep_json = root.lit("refund-json").post();
    let ep_bodyless_post = root.lit("bodyless-post").post();
    let ep_session_json_before = root.lit("session-json-before").get();
    let ep_session_json_after = root.lit("session-json-after").get();
    let ep_bearer = root.lit("api-secret").get();
    let ep_query = root.lit("search").get();
    let ep_domain_conflict = root.lit("conflict").get();
    let ep_crash = root.lit("crash").get();
    let ep_direct_500 = root.lit("direct-500").get();
    let ep_mapped_502 = root.lit("mapped-502").get();
    let ep_protocol = root.lit("proto").param::<String>("kind").get();
    let ep_rewrite_src = root.lit("old-path").get();
    let ep_rewrite_dst = root.lit("new-path").get();
    let ep_cookie_err = root.lit("cookie-then-err").get();

    async fn handle_form(
        _cx: &Cx,
        ValidatedForm(input): ValidatedForm<RefundInput>,
    ) -> Result<String> {
        Ok(format!("form:{}:{}", input.amount_cents, input.reason))
    }

    async fn handle_json(
        _cx: &Cx,
        ValidatedJson(input): ValidatedJson<RefundInput>,
    ) -> Result<String> {
        Ok(format!("json:{}:{}", input.amount_cents, input.reason))
    }

    async fn handle_bodyless_post(_cx: &Cx) -> Result<&'static str> {
        Ok("bodyless-ok")
    }

    async fn fail_not_found(_cx: &Cx) -> Result<&'static str> {
        Err(not_found().into())
    }

    async fn handle_query(
        _cx: &Cx,
        ValidatedQuery(q): ValidatedQuery<ListQuery>,
    ) -> Result<String> {
        Ok(format!("{}:{}", q.per_page, q.q))
    }

    async fn handle_conflict(_cx: &Cx) -> Result<&'static str> {
        Err(BillingOverRefund.into())
    }

    async fn handle_crash(_cx: &Cx) -> Result<&'static str> {
        Err(SecretDbCrash.into())
    }

    async fn handle_direct_500(_cx: &Cx) -> Result<&'static str> {
        Err(
            Problem::new(StatusCode::INTERNAL_SERVER_ERROR, "raw_db", "DB Failed")
                .with_detail("direct-500-secret-leak")
                .into(),
        )
    }

    async fn handle_mapped_502(_cx: &Cx) -> Result<&'static str> {
        Err(UpstreamGatewayCrash.into())
    }

    async fn handle_proto(_cx: &Cx, kind: String) -> Result<&'static str> {
        match kind.as_str() {
            "400" => Err(bad_request_at("email", "bad email syntax").into()),
            "401" => Err(unauthorized().into()),
            "403" => Err(forbidden().into()),
            "429" => Err(too_many_requests(30).into()),
            "503" => Err(service_unavailable(120).into()),
            "303" => Err(see_other("/after").into()),
            "307" => Err(redirect("/temp").into()),
            _ => Ok("ok"),
        }
    }

    async fn handle_rewrite_src(_cx: &Cx) -> Result<&'static str> {
        Err(rewrite("/new-path", Body::empty()).into())
    }

    async fn handle_rewrite_dst(_cx: &Cx) -> Result<&'static str> {
        Ok("rewritten-ok")
    }

    async fn handle_cookie_err(cx: &Cx) -> Result<&'static str> {
        cookies(cx).add(
            Cookie::build(("staged_flash", "nonce123"))
                .path("/")
                .build(),
        );
        Err(Problem::unprocessable("bad_form", "Try again").into())
    }

    let router = Router::builder()
        .with(BodyLimit::max(256))
        .mount(&errors)
        .mount(&auth)
        // Group-level explicit Format::Html via PolicyGroup::format(...)
        .mount(
            PolicyGroup::new(Guard::None, Access::Public)
                .format(Format::Html)
                .mount(ep_form.route(handle_form))
                .mount(ep_bodyless_post.route(handle_bodyless_post))
                .mount(ep_rewrite_src.route(handle_rewrite_src))
                .mount(ep_rewrite_dst.route(handle_rewrite_dst))
                .mount(ep_cookie_err.route(handle_cookie_err)),
        )
        .mount(
            ep_json
                .route(handle_json)
                .protected(Guard::None, Access::Public)
                .format(Format::Json),
        )
        // Explicit `.format(Format::Json)` works cleanly with `Guard::Session` in BOTH call orders!
        .mount(
            ep_session_json_before
                .route(fail_not_found)
                .format(Format::Json)
                .protected(Guard::Session, Access::Public),
        )
        .mount(
            ep_session_json_after
                .route(fail_not_found)
                .protected(Guard::Session, Access::Public)
                .format(Format::Json),
        )
        // Explicit `.format(Format::Json)` on Guard::Bearer route (no hidden Guard -> Format magic).
        .mount(
            ep_bearer
                .route(fail_not_found)
                .protected(Guard::Bearer, Access::Authenticated)
                .format(Format::Json),
        )
        // Group-level explicit Format::Json via PolicyGroup::format(...)
        .mount(
            PolicyGroup::new(Guard::None, Access::Public)
                .format(Format::Json)
                .mount(ep_query.route(handle_query))
                .mount(ep_domain_conflict.route(handle_conflict))
                .mount(ep_crash.route(handle_crash))
                .mount(ep_direct_500.route(handle_direct_500))
                .mount(ep_mapped_502.route(handle_mapped_502))
                .mount(ep_protocol.route(handle_proto)),
        )
        .build();
    root.assert_all_mounted(&router);
    auth.assert_policies_valid(&router);
    errors.assert_formats_valid(&router);

    // 0. Valid form, JSON, and bodyless POST routes succeed via Axum-style extractors!
    let ok_form = router
        .handle(
            ep_form
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from("amount_cents=250&reason=damaged"))
                .unwrap(),
        )
        .await;
    assert_eq!(ok_form.status(), StatusCode::OK);
    assert_eq!(body_string(ok_form).await, "form:250:damaged");

    let ok_json = router
        .handle(
            ep_json
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"amount_cents":500,"reason":"duplicate"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(ok_json.status(), StatusCode::OK);
    assert_eq!(body_string(ok_json).await, "json:500:duplicate");

    let ok_bodyless = router
        .handle(
            ep_bodyless_post
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(ok_bodyless.status(), StatusCode::OK);
    assert_eq!(body_string(ok_bodyless).await, "bodyless-ok");

    // 1. Form route renders HTML 422 with ALL collected field errors even if Accept: application/json!
    let bad_form = router
        .handle(
            ep_form
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::ACCEPT, "application/json")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from("amount_cents=0&reason=x"))
                .unwrap(),
        )
        .await;
    assert_eq!(bad_form.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        bad_form.headers()[header::CONTENT_TYPE],
        "text/html; charset=utf-8"
    );
    let form_html = body_string(bad_form).await;
    assert!(
        form_html.contains("data-field=\"amount_cents\""),
        "got: {form_html}"
    );
    assert!(
        form_html.contains("data-field=\"reason\""),
        "got: {form_html}"
    );

    // 2. JSON route renders RFC 9457 application/problem+json 422 with ALL collected errors even if Accept: text/html!
    let bad_json = router
        .handle(
            ep_json
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::ACCEPT, "text/html")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"amount_cents":-5,"reason":"a"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(bad_json.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        bad_json.headers()[header::CONTENT_TYPE],
        "application/problem+json"
    );
    let body: ProblemBody = serde_json::from_str(&body_string(bad_json).await).unwrap();
    assert_eq!(body.status, 422);
    assert_eq!(body.code, "validation_failed");
    assert_eq!(body.errors.len(), 2);

    // Oversized JSON hits BodyLimit -> 413 Problem JSON!
    let huge_json = router
        .handle(
            ep_json
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(format!(
                    r#"{{"amount_cents":10,"reason":"{}"}}"#,
                    "x".repeat(512)
                )))
                .unwrap(),
        )
        .await;
    assert_eq!(huge_json.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(
        huge_json.headers()[header::CONTENT_TYPE],
        "application/problem+json"
    );

    // 3. `.format(Format::Json)` wins over Guard::Session in BOTH call orders!
    for ep in [&ep_session_json_before, &ep_session_json_after] {
        let res = router
            .handle(
                ep.url_static()
                    .request("https://app.test")
                    .header(header::ACCEPT, "text/html")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            res.headers()[header::CONTENT_TYPE],
            "application/problem+json"
        );
    }

    // 4. Guard::Bearer with explicit Format::Json renders Problem JSON and ErrorMapper CANNOT hijack 401!
    let bearer_401 = router
        .handle(
            ep_bearer
                .url_static()
                .request("https://app.test")
                .header(header::ACCEPT, "text/html")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(bearer_401.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        bearer_401.headers()[header::CONTENT_TYPE],
        "application/problem+json"
    );
    let p401: ProblemBody = serde_json::from_str(&body_string(bearer_401).await).unwrap();
    assert_eq!(p401.code, "unauthorized");

    // 5. Invalid query DTO returns 400 (NOT 422!) with all collected field errors!
    let bad_q = router
        .handle(
            Request::builder()
                .method(Method::GET)
                .uri("https://app.test/search?per_page=9999&q=a")
                .header(header::HOST, "app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(bad_q.status(), StatusCode::BAD_REQUEST);
    let pq: ProblemBody = serde_json::from_str(&body_string(bad_q).await).unwrap();
    assert_eq!(pq.code, "invalid_query");
    assert_eq!(pq.errors.len(), 2);

    let ok_q = router
        .handle(
            Request::builder()
                .method(Method::GET)
                .uri("https://app.test/search?per_page=25&q=inv")
                .header(header::HOST, "app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(ok_q.status(), StatusCode::OK);
    assert_eq!(body_string(ok_q).await, "25:inv");

    // Malformed percent-encoding or invalid UTF-8 in query returns 400 (never U+FFFD)!
    for bad_q_uri in [
        "https://app.test/search?per_page=25&q=%FF",
        "https://app.test/search?per_page=25&q=%2",
        "https://app.test/search?per_page=25&q=%ZZ",
    ] {
        let res = router
            .handle(
                Request::builder()
                    .method(Method::GET)
                    .uri(bad_q_uri)
                    .header(header::HOST, "app.test")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "uri={bad_q_uri}");
    }

    // 6. Custom ErrorMapper maps domain BillingOverRefund -> 409 Conflict!
    let conflict = router
        .handle(
            ep_domain_conflict
                .url_static()
                .request("https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    let p409: ProblemBody = serde_json::from_str(&body_string(conflict).await).unwrap();
    assert_eq!(p409.code, "refund_exceeds_total");

    // 7. Redacted 5xx in Profile::Test: correlation ID set + observer receives exact ID & error,
    //    and secrets NEVER leak (unhandled 500, direct 500 Problem, AND mapped 502 Problem)!
    let crash = router
        .handle(
            ep_crash
                .url_static()
                .request("https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(crash.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let cid_hdr = crash.headers()["x-correlation-id"]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(cid_hdr.starts_with("cor_"));
    let crash_text = body_string(crash).await;
    assert!(
        !crash_text.contains("secret-db-password"),
        "leaked secret: {crash_text}"
    );
    let p500: ProblemBody = serde_json::from_str(&crash_text).unwrap();
    assert_eq!(p500.correlation_id.as_deref(), Some(cid_hdr.as_str()));
    assert!(
        observed
            .lock()
            .unwrap()
            .iter()
            .any(|(cid, msg)| cid == &cid_hdr && msg.contains("secret-db-password")),
        "ErrorObserver must receive matching correlation_id and underlying error"
    );

    let direct_500 = router
        .handle(
            ep_direct_500
                .url_static()
                .request("https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(direct_500.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(direct_500.headers().contains_key("x-correlation-id"));
    let direct_text = body_string(direct_500).await;
    assert!(
        !direct_text.contains("direct-500-secret-leak"),
        "direct 500 Problem must be redacted in Test/Production: {direct_text}"
    );

    let mapped_502 = router
        .handle(
            ep_mapped_502
                .url_static()
                .request("https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(mapped_502.status(), StatusCode::BAD_GATEWAY);
    assert!(mapped_502.headers().contains_key("x-correlation-id"));
    let mapped_text = body_string(mapped_502).await;
    assert!(
        !mapped_text.contains("secret-upstream-token"),
        "mapped 502 Problem must be redacted in Test/Production: {mapped_text}"
    );

    // 8. Protocol headers preserved (400 field path, 429/503 Retry-After, 303/307 Location)!
    let r400 = router
        .handle(
            ep_protocol
                .url("400".into())
                .unwrap()
                .request("https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(r400.status(), StatusCode::BAD_REQUEST);
    let p400: ProblemBody = serde_json::from_str(&body_string(r400).await).unwrap();
    assert_eq!(p400.errors.len(), 1);
    assert_eq!(p400.errors[0].field, "email");

    let r429 = router
        .handle(
            ep_protocol
                .url("429".into())
                .unwrap()
                .request("https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(r429.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(r429.headers()[header::RETRY_AFTER], "30");

    let r503 = router
        .handle(
            ep_protocol
                .url("503".into())
                .unwrap()
                .request("https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(r503.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(r503.headers()[header::RETRY_AFTER], "120");

    let r303 = router
        .handle(
            ep_protocol
                .url("303".into())
                .unwrap()
                .request("https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(r303.status(), StatusCode::SEE_OTHER);
    assert_eq!(r303.headers()[header::LOCATION], "/after");

    let r307 = router
        .handle(
            ep_protocol
                .url("307".into())
                .unwrap()
                .request("https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(r307.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(r307.headers()[header::LOCATION], "/temp");

    // 9. Unmatched 404 and 405 negotiate from Accept, and 405 preserves Allow header!
    let unmatched_404_json = router
        .handle(
            Request::builder()
                .method(Method::GET)
                .uri("https://app.test/does-not-exist")
                .header(header::HOST, "app.test")
                .header(header::ACCEPT, "application/json")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(unmatched_404_json.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        unmatched_404_json.headers()[header::CONTENT_TYPE],
        "application/problem+json"
    );

    let unmatched_404_html = router
        .handle(
            Request::builder()
                .method(Method::GET)
                .uri("https://app.test/does-not-exist")
                .header(header::HOST, "app.test")
                .header(header::ACCEPT, "text/html,application/xhtml+xml,*/*;q=0.8")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(unmatched_404_html.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        unmatched_404_html.headers()[header::CONTENT_TYPE],
        "text/html; charset=utf-8"
    );

    // Wildcards and explicit `q=0` refusals per RFC 9110:
    for (accept, expected_ct) in [
        ("application/*", "application/problem+json"),
        ("text/html;q=0, */*", "application/problem+json"),
        ("application/json;q=0, */*", "text/html; charset=utf-8"),
        ("*/*", "text/html; charset=utf-8"),
    ] {
        let res = router
            .handle(
                Request::builder()
                    .method(Method::GET)
                    .uri("https://app.test/does-not-exist")
                    .header(header::HOST, "app.test")
                    .header(header::ACCEPT, accept)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            res.headers()[header::CONTENT_TYPE],
            expected_ct,
            "Accept: {accept}"
        );
    }

    let unmatched_405 = router
        .handle(
            Request::builder()
                .method(Method::GET)
                .uri("https://app.test/refund-form")
                .header(header::HOST, "app.test")
                .header(header::ACCEPT, "application/json")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(unmatched_405.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(
        unmatched_405.headers()[header::CONTENT_TYPE],
        "application/problem+json"
    );
    assert!(
        unmatched_405.headers()[header::ALLOW]
            .to_str()
            .unwrap()
            .contains("POST")
    );

    // 10. RewriteError passes through ErrorLayer unmoved (refcount == 1) and dispatches /new-path!
    let rew = router
        .handle(
            ep_rewrite_src
                .url_static()
                .request("https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(rew.status(), StatusCode::OK);
    assert_eq!(body_string(rew).await, "rewritten-ok");

    // 11. Set-Cookie staged inside CookieLayer before returning Err(Problem) survives onto outer ErrorLayer response!
    let c_err = router
        .handle(
            ep_cookie_err
                .url_static()
                .request("https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(c_err.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        c_err
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .any(|v| v.to_str().unwrap().contains("staged_flash=nonce123")),
        "staged cookie must survive ErrorLayer response conversion"
    );
}

#[tokio::test]
async fn development_profile_escapes_html_error_chain_and_custom_renderer_hook_works() {
    let errors_dev = ErrorLayer::new(Profile::Development);
    let root = Scope::root();
    let ep_crash = root.lit("crash").get();
    let ep_panic = root.lit("panic").get();
    let ep_post = root.lit("origin-check").post();

    async fn crash(_cx: &Cx) -> Result<&'static str> {
        Err(SecretDbCrash.into())
    }
    async fn do_panic(_cx: &Cx) -> Result<&'static str> {
        panic!("boom")
    }
    async fn ok_post(_cx: &Cx, _body: Body) -> Result<&'static str> {
        Ok("ok")
    }

    let router = Router::builder()
        .mount(&errors_dev)
        .layer(CookieLayer::new())
        .mount(ep_crash.route(crash).format(Format::Html))
        .mount(ep_panic.route(do_panic).format(Format::Json))
        .mount(ep_post.route(ok_post).format(Format::Json))
        .build();

    // Development profile exposes the error chain, strictly HTML-escaped (no reflected XSS)!
    let res = router
        .handle(
            ep_crash
                .url_static()
                .request("https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let html = body_string(res).await;
    assert!(
        html.contains("secret-db-password"),
        "dev profile shows detail"
    );
    assert!(
        !html.contains("<script>"),
        "HTML must escape <script>: {html}"
    );
    assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));

    // Pinned upstream boundaries NOT covered by ErrorLayer (docs/4-forms-data.md §4.3):
    // A. Handler panic falls back to Topcoat's catch_unwind plain 500.
    let panicked = router
        .handle(
            ep_panic
                .url_static()
                .request("https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(panicked.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body_string(panicked).await, "internal server error");

    // B. Pre-layer OriginPolicy mismatch returns Topcoat's upstream 403 before ErrorLayer runs.
    let bad_origin = router
        .handle(
            ep_post
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://evil.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(bad_origin.status(), StatusCode::FORBIDDEN);
    assert_ne!(
        bad_origin
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/problem+json"),
        "OriginPolicy runs before ErrorLayer in Topcoat 0.12.1"
    );

    // Custom HtmlErrorRenderer hook works cleanly with public `escape_html`!
    assert_eq!(escape_html("<a&\"'>"), "&lt;a&amp;&quot;&#x27;&gt;");
    struct BrandRenderer;
    impl HtmlErrorRenderer for BrandRenderer {
        fn render(&self, _cx: &Cx, problem: &Problem) -> String {
            format!(
                "<custom code=\"{}\">{}</custom>",
                escape_html(problem.code()),
                problem.status().as_u16()
            )
        }
    }
    let custom_router = Router::builder()
        .mount(ErrorLayer::new(Profile::Production).with_html_renderer(BrandRenderer))
        .mount(ep_crash.route(crash).format(Format::Html))
        .build();
    let custom_res = custom_router
        .handle(
            ep_crash
                .url_static()
                .request("https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(custom_res.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        body_string(custom_res).await,
        "<custom code=\"internal_error\">500</custom>"
    );
    let _ = IntoResponse::into_response("ok", &Cx::new());
}

#[tokio::test]
async fn flash_hardening_max_age_zero_db_prefilter_fail_open_standalone_flash_form_decode_and_garde_ctx()
 {
    use cadre_core::TestClock;
    use cadre_forms::{
        Flash, FlashConfigError, FlashForm, FlashOldInput, FlashPayload, FlashStore, Flashable,
        NewFlashEntry, flash_field_errors, flash_message, flash_old,
    };
    use jiff::{SignedDuration, Timestamp};
    use std::collections::HashMap;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    // 1. Validated::check_with supports dynamic per-tenant garde context!
    struct OrgLimit {
        max_cents: i64,
    }
    fn check_under_org_limit(value: &i64, ctx: &OrgLimit) -> garde::Result {
        if *value > ctx.max_cents {
            return Err(garde::Error::new("exceeds org limit"));
        }
        Ok(())
    }
    #[derive(Validate)]
    #[garde(context(OrgLimit))]
    struct TenantRefund {
        #[garde(custom(check_under_org_limit))]
        amount_cents: i64,
    }
    assert!(
        Validated::check_with(
            TenantRefund { amount_cents: 500 },
            &OrgLimit { max_cents: 1000 }
        )
        .is_ok()
    );
    assert!(
        Validated::check_with(
            TenantRefund { amount_cents: 1500 },
            &OrgLimit { max_cents: 1000 }
        )
        .is_err()
    );

    // 2. Counting / injectable-failure in-memory FlashStore.
    #[derive(Clone, Default)]
    struct MockStore {
        rows: Arc<Mutex<HashMap<String, NewFlashEntry>>>,
        consume_calls: Arc<AtomicUsize>,
        fail_consume: Arc<AtomicBool>,
    }
    impl FlashStore for MockStore {
        async fn put(&self, entry: NewFlashEntry) -> Result<()> {
            self.rows
                .lock()
                .unwrap()
                .insert(entry.nonce_hash.clone(), entry);
            Ok(())
        }
        async fn consume(
            &self,
            nonce_hash: &str,
            recipient_hash: &str,
            destination: &str,
            now: Timestamp,
        ) -> Result<Option<String>> {
            self.consume_calls.fetch_add(1, Ordering::SeqCst);
            if self.fail_consume.load(Ordering::SeqCst) {
                return Err(Error::msg("flash store unavailable"));
            }
            let mut map = self.rows.lock().unwrap();
            let matches = map.get(nonce_hash).is_some_and(|e| {
                e.recipient_hash == recipient_hash
                    && e.destination == destination
                    && e.expires_at > now
            });
            if matches {
                Ok(map.remove(nonce_hash).map(|e| e.payload_json))
            } else {
                Ok(None)
            }
        }
    }

    let store = MockStore::default();
    let clock = TestClock::new(Timestamp::new(1_750_000_000, 0).unwrap());

    // Production profile WITHOUT explicit key fails Flash::verify_config!
    let prod_ephemeral = Flash::new(store.clone(), Profile::Production);
    assert_eq!(
        prod_ephemeral.verify_config(),
        Err(FlashConfigError::MissingProductionKey)
    );

    // Standalone Flash WITH `.with_cookie_layer()` works WITHOUT Auth!
    let observed_errors = Arc::new(AtomicUsize::new(0));
    let obs_clone = Arc::clone(&observed_errors);
    let flash = Flash::new(store.clone(), Profile::Test)
        .with_clock(clock.clone())
        .with_key([7u8; 32])
        .with_ttl(SignedDuration::from_secs(120))
        .with_cookie_layer()
        .with_error_observer(move |_cx: &Cx, _err: &Error| {
            obs_clone.fetch_add(1, Ordering::SeqCst);
        });

    #[derive(Deserialize, Validate)]
    struct PayForm {
        #[garde(range(min = 1))]
        amount_cents: i64,
        #[garde(length(min = 3))]
        reason: String,
        #[serde(default)]
        #[garde(skip)]
        #[allow(dead_code)]
        otp: String,
    }
    impl Flashable for PayForm {
        const ALLOWED_RAW_FIELDS: &'static [&'static str] = &["amount_cents", "reason", "otp"];
        fn write_flash_old_input(&self, out: &mut FlashOldInput) {
            let Self {
                amount_cents,
                reason,
                otp,
            } = self;
            out.insert("amount_cents", amount_cents.to_string());
            out.insert("reason", reason);
            out.insert("otp", otp); // Defense-in-depth MUST strip `otp`!
        }
    }

    let root = Scope::root();
    let ep_dest = root.lit("pay").get();
    let ep_other = root.lit("other").get();
    let ep_submit = root.lit("pay").post();

    async fn handle_dest(cx: &Cx) -> Result<String> {
        let flash = FlashView::from_cx(cx);
        assert_eq!(flash.message(), flash_message(cx));
        assert_eq!(
            flash.old("reason").unwrap_or_default(),
            flash_old(cx, "reason")
        );
        assert_eq!(flash.old("otp"), None);
        assert_eq!(flash.errors("_form"), flash_field_errors(cx, "_form"));
        assert_eq!(flash.has_errors(), !flash.errors("_form").is_empty());
        Ok(format!(
            "msg={:?};amt={};reason={};otp={};errs={}",
            flash_message(cx),
            flash_old(cx, "amount_cents"),
            flash_old(cx, "reason"),
            flash_old(cx, "otp"),
            flash_field_errors(cx, "_form").len()
        ))
    }

    async fn handle_other(cx: &Cx) -> Result<String> {
        let flash = FlashView::from_cx(cx);
        assert_eq!(flash.message(), None);
        assert_eq!(flash.old("reason"), None);
        assert!(flash.errors("_form").is_empty());
        assert!(!flash.has_errors());
        Ok(format!("other={:?}", flash_message(cx)))
    }

    async fn handle_submit(
        cx: &Cx,
        target: cadre_route::RouteUrl<cadre_route::Get>,
        form: FlashForm<PayForm>,
    ) -> Result<topcoat::router::error::SeeOther> {
        match form.validate() {
            Ok(_) => Flash::put_redirect(cx, target, FlashPayload::message("ok")).await,
            Err(inv) => Flash::redirect_invalid(cx, target, inv).await,
        }
    }

    let router = Router::builder()
        .mount(ErrorLayer::new(Profile::Test))
        .mount(&flash)
        .mount(ep_dest.route(handle_dest).format(Format::Html))
        .mount(ep_other.route(handle_other).format(Format::Html))
        .mount(
            ep_submit
                .route_with(ep_dest.url_static(), handle_submit)
                .format(Format::Html),
        )
        .build();
    flash.assert_valid(&router);

    fn extract_cookie_header(
        res: &topcoat::router::response::Response,
        name: &str,
    ) -> Option<String> {
        for v in res.headers().get_all(header::SET_COOKIE) {
            let s = v.to_str().ok()?;
            if s.starts_with(&format!("{name}=")) {
                return Some(s.to_owned());
            }
        }
        None
    }
    fn cookie_pair(set_cookie: &str) -> String {
        set_cookie.split(';').next().unwrap().trim().to_owned()
    }

    // 3. FlashForm decode error (`amount_cents=abc`) turns into 303 PRG flash preserving
    //    allowlisted `amount_cents` & `reason`, stripping `otp`, and setting Max-Age=120!
    let post_bad = router
        .handle(
            ep_submit
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from("amount_cents=abc&reason=damaged&otp=999111"))
                .unwrap(),
        )
        .await;
    assert_eq!(post_bad.status(), StatusCode::SEE_OTHER);
    let flash_sc = extract_cookie_header(&post_bad, flash.flash_cookie_name()).unwrap();
    let guest_sc = extract_cookie_header(&post_bad, flash.guest_cookie_name()).unwrap();
    assert!(flash_sc.contains("Max-Age=120"), "got: {flash_sc}");
    let cookies_hdr = format!("{}; {}", cookie_pair(&guest_sc), cookie_pair(&flash_sc));

    // 4. Wrong-destination GET triggers ZERO DB calls and leaves flash untouched!
    let wrong_dest = router
        .handle(
            ep_other
                .url_static()
                .request("https://app.test")
                .header(header::COOKIE, &cookies_hdr)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(wrong_dest.status(), StatusCode::OK);
    assert_eq!(store.consume_calls.load(Ordering::SeqCst), 0);

    // 5. Corrupt/tampered cookie triggers ZERO DB calls and auto-clears with Max-Age=0!
    let corrupt = router
        .handle(
            ep_dest
                .url_static()
                .request("https://app.test")
                .header(
                    header::COOKIE,
                    format!("{}=tampered_garbage", flash.flash_cookie_name()),
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(corrupt.status(), StatusCode::OK);
    assert_eq!(store.consume_calls.load(Ordering::SeqCst), 0);
    assert!(
        extract_cookie_header(&corrupt, flash.flash_cookie_name())
            .unwrap()
            .contains("Max-Age=0")
    );

    // 6. Store outage during GET fails OPEN (200 OK, observer notified, not 500)!
    store.fail_consume.store(true, Ordering::SeqCst);
    let outage = router
        .handle(
            ep_dest
                .url_static()
                .request("https://app.test")
                .header(header::COOKIE, &cookies_hdr)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(outage.status(), StatusCode::OK);
    assert_eq!(observed_errors.load(Ordering::SeqCst), 1);
    store.fail_consume.store(false, Ordering::SeqCst);

    // 7. Real destination GET consumes flash once (preserving reason & amount_cents, stripping otp)!
    let good_get = router
        .handle(
            ep_dest
                .url_static()
                .request("https://app.test")
                .header(header::COOKIE, &cookies_hdr)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(good_get.status(), StatusCode::OK);
    let rendered = body_string(good_get).await;
    assert!(rendered.contains("amt=abc"), "got: {rendered}");
    assert!(rendered.contains("reason=damaged"), "got: {rendered}");
    assert!(
        rendered.contains("otp=;"),
        "otp MUST be stripped: {rendered}"
    );
    assert!(rendered.contains("errs=1"), "got: {rendered}");

    // 8. Replaying already-consumed cookie hits store once and auto-clears cookie (Max-Age=0)!
    let replay = router
        .handle(
            ep_dest
                .url_static()
                .request("https://app.test")
                .header(header::COOKIE, &cookies_hdr)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(replay.status(), StatusCode::OK);
    assert!(
        extract_cookie_header(&replay, flash.flash_cookie_name())
            .unwrap()
            .contains("Max-Age=0")
    );

    // 9. Expired cookie after TTL triggers ZERO DB calls and auto-clears!
    clock.advance(SignedDuration::from_secs(121));
    let before = store.consume_calls.load(Ordering::SeqCst);
    let expired = router
        .handle(
            ep_dest
                .url_static()
                .request("https://app.test")
                .header(header::COOKIE, &cookies_hdr)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(expired.status(), StatusCode::OK);
    assert_eq!(store.consume_calls.load(Ordering::SeqCst), before);
    assert!(
        extract_cookie_header(&expired, flash.flash_cookie_name())
            .unwrap()
            .contains("Max-Age=0")
    );
}

#[tokio::test]
async fn error_layer_bearer_www_authenticate_html_401_redirect_and_chainable_mappers() {
    #[derive(Debug)]
    struct DomainA;
    impl fmt::Display for DomainA {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("domain a")
        }
    }
    impl std::error::Error for DomainA {}

    #[derive(Debug)]
    struct DomainB;
    impl fmt::Display for DomainB {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("domain b")
        }
    }
    impl std::error::Error for DomainB {}

    struct MapperA;
    impl ErrorMapper for MapperA {
        fn map(&self, _cx: &Cx, err: &Error) -> Option<Problem> {
            err.is::<DomainA>()
                .then(|| Problem::conflict("domain_a", "mapped by A"))
        }
    }
    struct MapperB;
    impl ErrorMapper for MapperB {
        fn map(&self, _cx: &Cx, err: &Error) -> Option<Problem> {
            err.is::<DomainB>()
                .then(|| Problem::unprocessable("domain_b", "mapped by B"))
        }
    }

    let root = Scope::root();
    let ep_login = root.lit("login").get();
    let ep_html_priv = root.lit("private").get();
    let ep_html_post = root.lit("private").post();
    let ep_api_bearer = root.lit("api").lit("secret").get();
    let ep_a = root.lit("err-a").get();
    let ep_b = root.lit("err-b").get();

    let auth = Auth::new(NoopAuthBackend, Profile::Test, "app");
    let errors = ErrorLayer::new(Profile::Test)
        .with_html_unauthorized_redirect(ep_login.url_static())
        .with_mapper(MapperA)
        .with_mapper(MapperB);

    async fn handle_login(_cx: &Cx) -> Result<&'static str> {
        Ok("login page")
    }
    async fn handle_secret(_cx: &Cx) -> Result<&'static str> {
        Ok("secret")
    }
    async fn handle_err_a(_cx: &Cx) -> Result<&'static str> {
        Err(DomainA.into())
    }
    async fn handle_err_b(_cx: &Cx) -> Result<&'static str> {
        Err(DomainB.into())
    }

    let router = Router::builder()
        .mount(&errors)
        .mount(&auth)
        .mount(
            ep_login
                .route(handle_login)
                .protected(Guard::None, Access::Public)
                .format(Format::Html),
        )
        .mount(
            ep_html_priv
                .route(handle_secret)
                .protected(Guard::Session, Access::Authenticated)
                .format(Format::Html),
        )
        .mount(
            ep_html_post
                .route(handle_secret)
                .protected(Guard::Session, Access::Authenticated)
                .format(Format::Html),
        )
        .mount(
            ep_api_bearer
                .route(handle_secret)
                .protected(Guard::Bearer, Access::Authenticated)
                .format(Format::Json),
        )
        .mount(
            ep_a.route(handle_err_a)
                .protected(Guard::None, Access::Public)
                .format(Format::Json),
        )
        .mount(
            ep_b.route(handle_err_b)
                .protected(Guard::None, Access::Public)
                .format(Format::Json),
        )
        .build();

    // 1. HTML GET 401 redirects to typed `/login`!
    let html_get = router
        .handle(
            ep_html_priv
                .url_static()
                .request("https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(html_get.status(), StatusCode::SEE_OTHER);
    assert_eq!(html_get.headers()[header::LOCATION], "/login");

    // 2. HTML POST 401 does NOT redirect (stays 401)!
    let html_post = router
        .handle(
            ep_html_post
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(html_post.status(), StatusCode::UNAUTHORIZED);

    // 3. Bearer API 401 returns 401 Problem JSON WITH `WWW-Authenticate: Bearer`!
    let api_401 = router
        .handle(
            ep_api_bearer
                .url_static()
                .request("https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(api_401.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(api_401.headers()[header::WWW_AUTHENTICATE], "Bearer");

    // 4. Chained mappers BOTH run (MapperA is NOT overwritten by MapperB)!
    let res_a = router
        .handle(
            ep_a.url_static()
                .request("https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(res_a.status(), StatusCode::CONFLICT);
    let res_b = router
        .handle(
            ep_b.url_static()
                .request("https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(res_b.status(), StatusCode::UNPROCESSABLE_ENTITY);
}
