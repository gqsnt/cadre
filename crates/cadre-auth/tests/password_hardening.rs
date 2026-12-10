use std::{
    sync::mpsc,
    task::{Context, Waker},
    time::Duration,
};

use argon2::{
    Algorithm, Argon2, Params, Version,
    password_hash::{PasswordHash, PasswordHasher as _, SaltString},
};
use cadre_auth::{PasswordHashError, PasswordHasher, PasswordHasherConfig, VerifyOutcome};
use http::{StatusCode, header::RETRY_AFTER};
use tokio::{runtime::Builder, sync::oneshot};
use topcoat::{context::Cx, router::response::IntoResponse};

#[test]
fn default_and_test_configs_have_the_expected_cost_and_admission_settings() {
    let default = PasswordHasherConfig::default();
    assert_eq!(
        (default.m_cost_kib, default.t_cost, default.p_cost),
        (19_456, 2, 1)
    );
    assert_eq!(default.max_concurrent, 4);
    assert_eq!(default.acquire_timeout, Duration::from_millis(50));
    assert_eq!(default.retry_after_secs, 1);

    let fast = PasswordHasherConfig::fast_for_test();
    assert_eq!((fast.m_cost_kib, fast.t_cost, fast.p_cost), (32, 1, 1));
    assert_eq!(fast.max_concurrent, 4);
    assert_eq!(fast.acquire_timeout, Duration::ZERO);
    assert_eq!(fast.retry_after_secs, 1);

    for config in [
        fast.clone().with_max_concurrent(0),
        fast.clone()
            .with_max_concurrent(tokio::sync::Semaphore::MAX_PERMITS + 1),
        fast.clone().with_retry_after_secs(0),
        fast.clone().with_params(7, 1, 1),
        fast.clone().with_params(32, 0, 1),
        fast.with_params(32, 1, 0),
    ] {
        assert_eq!(
            PasswordHasher::new(config).unwrap_err(),
            PasswordHashError::InvalidConfig
        );
    }
}

#[test]
fn passwords_round_trip_with_fresh_salts_and_invalid_credentials_share_an_outcome() {
    Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(async {
            let hasher = PasswordHasher::new(PasswordHasherConfig::fast_for_test()).unwrap();
            let password = "valid pɑssword";
            let first = hasher.hash_password(password).await.unwrap();
            let second = hasher.hash_password(password).await.unwrap();
            let first_phc = PasswordHash::new(&first).unwrap();
            let second_phc = PasswordHash::new(&second).unwrap();
            assert_ne!(first_phc.salt, second_phc.salt);
            assert_eq!(first_phc.algorithm, Algorithm::Argon2id.ident());
            assert_eq!(first_phc.version, Some(19));
            assert_eq!(first_phc.params.get_decimal("m"), Some(32));
            assert_eq!(first_phc.params.get_decimal("t"), Some(1));
            assert_eq!(first_phc.params.get_decimal("p"), Some(1));
            assert_eq!(
                hasher
                    .verify_password(password, Some(&first))
                    .await
                    .unwrap(),
                VerifyOutcome::Valid {
                    needs_rehash: false
                }
            );
            assert_eq!(
                hasher
                    .verify_password("wrong password", Some(&first))
                    .await
                    .unwrap(),
                VerifyOutcome::Invalid
            );
            let invalid_params = first.replace("m=32", "m=1");
            for stored_hash in [
                None,
                Some("bad PHC"),
                Some("$argon2id"),
                Some(&invalid_params),
            ] {
                assert_eq!(
                    hasher.verify_password(password, stored_hash).await.unwrap(),
                    VerifyOutcome::Invalid
                );
            }

            assert_eq!(format!("{hasher:?}"), "PasswordHasher { .. }");
        });
}

#[test]
fn changes_to_any_cost_algorithm_or_version_require_rehashing() {
    Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(async {
            let config = PasswordHasherConfig::fast_for_test();
            let hasher = PasswordHasher::new(config.clone()).unwrap();
            let stored = hasher.hash_password("password").await.unwrap();

            for (m, t, p) in [(64, 1, 1), (32, 2, 1), (32, 1, 2)] {
                let updated = PasswordHasher::new(config.clone().with_params(m, t, p)).unwrap();
                assert_eq!(
                    updated
                        .verify_password("password", Some(&stored))
                        .await
                        .unwrap(),
                    VerifyOutcome::Valid { needs_rehash: true }
                );
            }

            let salt = SaltString::encode_b64(b"legacy test salt").unwrap();
            for (algorithm, version) in [
                (Algorithm::Argon2i, Version::V0x13),
                (Algorithm::Argon2id, Version::V0x10),
            ] {
                let legacy = Argon2::new(algorithm, version, Params::new(32, 1, 1, None).unwrap())
                    .hash_password(b"password", &salt)
                    .unwrap()
                    .to_string();
                assert_eq!(
                    hasher
                        .verify_password("password", Some(&legacy))
                        .await
                        .unwrap(),
                    VerifyOutcome::Valid { needs_rehash: true }
                );
            }
        });
}

#[test]
fn dropping_a_verification_keeps_its_slot_and_saturation_renders_as_503() {
    for timeout in [Duration::ZERO, Duration::from_millis(5)] {
        let runtime = Builder::new_current_thread()
            .enable_time()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        let hasher = PasswordHasher::new(
            PasswordHasherConfig::fast_for_test()
                .with_max_concurrent(1)
                .with_acquire_timeout(timeout)
                .with_retry_after_secs(7),
        )
        .unwrap();
        let (release, blocked) = mpsc::channel::<()>();
        runtime.block_on(async {
            let (started, ready) = oneshot::channel();
            tokio::task::spawn_blocking(move || {
                started.send(()).unwrap();
                let _ = blocked.recv();
            });
            ready.await.unwrap();

            // Hold the only blocking thread so the verification stays queued.
            let mut in_flight = Box::pin(hasher.verify_password("unknown account", None));
            assert!(
                in_flight
                    .as_mut()
                    .poll(&mut Context::from_waker(Waker::noop()))
                    .is_pending()
            );
            drop(in_flight);

            let other = hasher.clone();
            let error = tokio::time::timeout(
                Duration::from_secs(2),
                other.hash_password("another password"),
            )
            .await
            .expect("saturation must return while the blocking thread is held")
            .unwrap_err();
            assert_eq!(
                error,
                PasswordHashError::Saturated {
                    retry_after_secs: 7
                }
            );
            let response = error
                .into_topcoat_error()
                .into_response(&Cx::new())
                .unwrap();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(response.headers()[RETRY_AFTER], "7");

            release.send(()).unwrap();
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    match other.hash_password("admission recovered").await {
                        Ok(_) => break,
                        Err(PasswordHashError::Saturated { .. }) => {
                            tokio::time::sleep(Duration::from_millis(1)).await;
                        }
                        Err(error) => panic!("unexpected hashing failure: {error}"),
                    }
                }
            })
            .await
            .expect("admission must recover after the detached worker completes");
        });
    }
}
