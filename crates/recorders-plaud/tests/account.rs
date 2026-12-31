//! The account, against a simulated service.

#![allow(clippy::unwrap_used)] // clippy.toml only covers functions with #[test].

mod common;

use std::time::Duration;

use common::{Bench, block_on};
use plaud_simulator::{Cloud, Options, Reply, key_pair};
use recorders_core::{IfUnregistered, RecorderError, Result};
use recorders_plaud::testing::sign_in_with;
use rsa::pkcs8::{EncodePrivateKey, EncodePublicKey, LineEnding};
use serde_json::{Value, json};

const TOKEN: &str = "/auth/access-token";
const SIGN: &str = "/sn-sign";

fn region(address: &str) -> Value {
    json!({ "status": -302, "data": { "domains": { "api": address } } })
}

#[track_caller]
fn is_invalid<T: std::fmt::Debug>(result: Result<T>) {
    let error = result.unwrap_err();
    assert!(
        matches!(error, RecorderError::InvalidData { .. }),
        "{error:?}"
    );
}

#[test]
fn signs_in_and_fetches_the_key_pair() {
    block_on(async {
        let cloud = Cloud::new();
        let account = cloud.sign_in().await.unwrap();
        assert_eq!(account.last_serial(), None);
        assert_eq!(
            cloud.requests(),
            [
                "POST https://api.plaud.ai/user-app/no-auth/auth/access-token",
                "POST https://api.plaud.ai/device-app/e2ee/gen_key",
            ]
        );
        assert_eq!(
            cloud.body(0).unwrap(),
            "username=owner%40example.com&password=a+pass%26word&client_id=android"
        );
        let header = |request, name| cloud.header(request, name);
        assert_eq!(
            header(0, "Content-Type").unwrap(),
            "application/x-www-form-urlencoded"
        );
        assert_eq!(header(0, "Authorization"), None);
        assert_eq!(
            header(1, "Authorization").unwrap(),
            "Bearer simulated-token"
        );
        assert_eq!(header(1, "X-Encrypt-Response").unwrap(), "1");
        assert_eq!(cloud.body(1).unwrap(), "");
        let debug = format!("{account:?}");
        assert_eq!(debug, "PlaudAccount { .. }", "no secrets in logs");
    });
}

#[test]
fn follows_one_hand_over_to_a_region() {
    block_on(async {
        let cloud = Cloud::new();
        cloud.answer_json(TOKEN, &region("https://api-eu.plaud.ai"));
        cloud.sign_in().await.unwrap();
        assert_eq!(
            cloud.requests()[1..],
            [
                "POST https://api-eu.plaud.ai/user-app/no-auth/auth/access-token",
                "POST https://api-eu.plaud.ai/device-app/e2ee/gen_key",
            ]
        );

        cloud.answer_json(TOKEN, &region("https://api-eu.plaud.ai"));
        cloud.answer_json(TOKEN, &region("https://api-us.plaud.ai"));
        is_invalid(cloud.sign_in().await);
    });
}

#[test]
fn never_sends_the_password_to_another_place() {
    block_on(async {
        for address in [
            "http://api.plaud.ai",
            "https://plaud.ai",
            "https://evilplaud.ai",
            "https://api.plaud.ai.example.com",
            "https://api.plaud.ai:8443",
            "https://user@api.plaud.ai",
            "https://:secret@api.plaud.ai",
            "https://api.plaud.ai/path",
            "https://api.plaud.ai/?query",
            "https://api.plaud.ai/#fragment",
            "not an address",
        ] {
            let cloud = Cloud::new();
            cloud.answer_json(TOKEN, &region(address));
            is_invalid(cloud.sign_in().await);
            assert_eq!(cloud.requests().len(), 1, "{address}");
        }
    });
}

#[test]
fn reports_why_a_sign_in_failed() {
    block_on(async {
        let sign_in = async |reply| {
            let cloud = Cloud::new();
            cloud.answer(TOKEN, reply);
            cloud.sign_in().await.unwrap_err()
        };
        let refused = sign_in(Reply::Text(r#"{"status":-1}"#.into())).await;
        assert!(matches!(refused, RecorderError::Refused { reason } if reason.contains("-1")));
        let unauthorized = RecorderError::Unauthorized;
        assert_eq!(sign_in(Reply::Http(401)).await, unauthorized);
        let unknown = sign_in(Reply::Text(r#"{"status":401}"#.into())).await;
        assert_eq!(unknown, unauthorized);
        for reply in [Reply::Http(307), Reply::Http(503), Reply::Unreachable] {
            let error = sign_in(reply.clone()).await;
            assert!(matches!(error, RecorderError::Platform { .. }), "{reply:?}");
        }
        for text in [
            "<html>",
            r#"{"status":0,"uid":"","access_token":"token"}"#,
            r#"{"status":0,"uid":"user","access_token":""}"#,
            r#"{"status":0,"uid":"user","access_token":"line\nbreak"}"#,
        ] {
            let error = sign_in(Reply::Text(text.into())).await;
            assert!(matches!(error, RecorderError::InvalidData { .. }), "{text}");
        }
    });
}

#[test]
fn checks_the_response_key_before_any_request() {
    block_on(async {
        for key in ["", "AAEC", "no base64!"] {
            let cloud = Cloud::new();
            let (email, password) = Cloud::LOGIN;
            let error = sign_in_with(cloud.clone(), email.into(), password.into(), key.into())
                .await
                .unwrap_err();
            assert!(matches!(error, RecorderError::InvalidInput { .. }));
            assert!(cloud.requests().is_empty());
        }
    });
}

#[test]
fn rejects_an_unusable_key_pair() {
    block_on(async {
        let cloud = Cloud::new();
        let answer = json!({ "status": 0, "data": {
            "public_key": "-----BEGIN PUBLIC KEY-----", "private_key": "",
        }});
        cloud.answer_json("/gen_key", &answer);
        is_invalid(cloud.sign_in().await);
        let public = key_pair(0)
            .as_public_key()
            .to_public_key_pem(LineEnding::LF);
        let private = key_pair(1).to_pkcs8_pem(LineEnding::LF).unwrap();
        let answer = json!({ "status": 0, "data": {
            "public_key": public.unwrap(), "private_key": *private,
        }});
        cloud.answer_json("/gen_key", &answer);
        is_invalid(cloud.sign_in().await);
        // Encrypted by somebody who does not have the response key.
        cloud.answer("/gen_key", Reply::Text(Cloud::new().encrypt("{}")));
        is_invalid(cloud.sign_in().await);
        // Quoted as a JSON string, and refused.
        let refusal = cloud.encrypt(r#"{"status":-5}"#);
        cloud.answer("/gen_key", Reply::Text(format!("{refusal:?}")));
        let error = cloud.sign_in().await.unwrap_err();
        assert!(matches!(error, RecorderError::Refused { reason } if reason.contains("-5")));
    });
}

#[test]
fn opens_the_known_encrypted_reply() {
    // Made by another Fernet implementation. It signs the serial "test-serial".
    const KEY: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";
    const REPLY: &str = "gAAAAABlU_EAEBESExQVFhcYGRobHB0eH18-RQL37n7g8WEolQsDY1_37HDyD-QGkA-7AycrTXwWnvkPvewtjBfaekt8pRPA3D6yC9rJliVCmvjZh2UFD1LKf3XbDv8RPlckYGbfGOuBOzVahKHer_8df7l21qgfsQ";
    block_on(async {
        let mut bench = Bench::new(Options::default()).await;
        let saved = bench.account.save().unwrap();
        let mut saved: Value = serde_json::from_slice(&saved).unwrap();
        saved["response_key"] = KEY.into();
        let account = bench.cloud.restore(saved.to_string().into_bytes()).unwrap();
        bench.use_account(account);
        let connect = async |reply: &str| {
            bench.cloud.answer(SIGN, Reply::Text(reply.into()));
            match bench.connect(IfUnregistered::Fail).await.unwrap_err() {
                RecorderError::InvalidData { reason } => reason,
                error => panic!("{error:?}"),
            }
        };
        assert_eq!(
            connect(REPLY).await,
            "the account service signed another serial number"
        );
        let damaged = REPLY.replace("8WEol", "8WEom");
        assert_eq!(
            connect(&damaged).await,
            "the response key does not open the reply"
        );
    });
}

#[test]
fn a_restored_account_connects_without_the_service() {
    block_on(async {
        let mut bench = Bench::new(Options::default()).await;
        bench.connected().await.disconnect().await;
        assert_eq!(
            bench.account.last_serial().as_deref(),
            Some("8810000000000001")
        );
        let account = bench.cloud.restore(bench.account.save().unwrap()).unwrap();
        assert_eq!(account.last_serial(), bench.account.last_serial());
        bench.use_account(account);
        let before = bench.cloud.requests().len();
        bench.connected().await;
        assert_eq!(bench.cloud.requests().len(), before);
    });
}

#[test]
fn a_damaged_saved_account_is_rejected() {
    block_on(async {
        let bench = Bench::new(Options::default()).await;
        bench.connected().await;
        let saved = bench.account.save().unwrap();
        let saved: Value = serde_json::from_slice(&saved).unwrap();
        let signature =
            |serial: &str, bytes: &[u8]| json!({ "serial": serial, "signature": bytes });
        for (field, value) in [
            ("format", json!(2)),
            ("account_id", json!(" ")),
            ("private_key", json!("AAAA")),
            ("api_origin", json!("https://api.example.com")),
            ("access_token", json!("two words")),
            ("response_key", json!("AAAA")),
            ("device", signature("881", &[1])),
            ("device", signature("8810000000000001", &[])),
        ] {
            let mut saved = saved.clone();
            saved[field] = value;
            let restored = bench.cloud.restore(saved.to_string().into_bytes());
            assert!(restored.is_err(), "{field}");
        }
        assert!(bench.cloud.restore(b"nothing".into()).is_err());
    });
}

#[test]
fn registers_a_new_recorder_only_when_asked() {
    block_on(async {
        let new = Options {
            account: None,
            ..Options::default()
        };
        let bench = Bench::new(new).await;
        bench.cloud.set_bound(false);
        // Any connection would make the account its owner.
        for policy in [IfUnregistered::Fail, IfUnregistered::ConnectAnyway] {
            let error = bench.connect(policy).await.unwrap_err();
            assert_eq!(error, RecorderError::NotRegistered);
        }
        assert_eq!(bench.air.connections(), 0);
        assert_eq!(bench.cloud.requests().len(), 2, "only the sign-in");

        bench.connect(IfUnregistered::Register).await.unwrap();
        assert!(bench.cloud.is_bound());
        let address = "POST https://api.plaud.ai/device-app/device";
        assert_eq!(
            bench.cloud.requests()[2..],
            ["sn-sign", "check-sn-info", "bind"].map(|path| format!("{address}/{path}"))
        );
        let body =
            |index| -> Value { serde_json::from_str(&bench.cloud.body(index).unwrap()).unwrap() };
        let serial = "8810000000000001";
        assert_eq!(body(2), json!({ "sns": [serial] }));
        assert_eq!(body(3), json!({ "sn": serial, "model": "881" }));
        assert_eq!(
            body(4),
            json!({
                "sn": serial, "name": "Plaud Note Pro", "model": "881", "version_number": "67585",
            })
        );
        let owner = bench
            .air
            .with(|recorder, _| recorder.account().map(str::to_owned));
        assert_eq!(owner.unwrap(), format!("{:0<32}", "simulated-account"));
    });
}

#[test]
fn a_refused_registration_leaves_the_recorder_alone() {
    block_on(async {
        let new = Options {
            account: None,
            ..Options::default()
        };
        let bench = Bench::new(new).await;
        bench.cloud.set_bound(false);
        bench.cloud.answer_json("/bind", &json!({ "status": -7 }));
        let error = bench.connect(IfUnregistered::Register).await.unwrap_err();
        assert!(matches!(error, RecorderError::Refused { reason } if reason.contains("-7")));
        assert_eq!(bench.air.connections(), 0);

        // The service knows it as bound already.
        bench.cloud.set_bound(true);
        let before = bench.cloud.requests().len();
        bench.connect(IfUnregistered::Register).await.unwrap();
        let requests = bench.cloud.requests().split_off(before);
        assert!(!requests.iter().any(|request| request.ends_with("/bind")));
    });
}

#[test]
fn offers_only_a_newer_firmware() {
    block_on(async {
        let bench = Bench::new(Options::default()).await;
        let (_, plaud) = bench.plaud().await;
        let newer = async || plaud.newer_firmware().await;
        assert_eq!(newer().await.unwrap(), None, "the same one");
        assert_eq!(
            bench.cloud.requests().last().unwrap(),
            "GET https://api.plaud.ai/device-app/device/version/881?version_code=V67585"
        );
        let request = bench.cloud.requests().len() - 1;
        let version = bench.cloud.header(request, "app-versionNumber");
        assert_eq!(version.as_deref(), Some("4.8.0"));
        bench.cloud.set_newest("V66000", 66_000);
        assert_eq!(newer().await.unwrap(), None, "an older one");
        bench.cloud.set_newest("V67600", 67_600);
        assert_eq!(newer().await.unwrap().as_deref(), Some("V67600"));

        let other = json!({ "status": 0, "data_version": null, "data": {
            "version_code": "V70000", "version_number": 70_000,
        }});
        bench.cloud.answer_json("/version/881", &other);
        assert_eq!(newer().await.unwrap().as_deref(), Some("V70000"));
        bench.cloud.answer("/version/881", Reply::Http(401));
        assert_eq!(newer().await.unwrap_err(), RecorderError::Unauthorized);
        // The connection survived all of this.
        assert_eq!(newer().await.unwrap().as_deref(), Some("V67600"));
    });
}

#[test]
fn a_cancelled_connection_does_not_wait_for_the_service() {
    // The simulated service never answers this one.
    struct Silent;
    impl recorders_plaud::testing::Http for Silent {
        fn send(
            &self,
            _: &recorders_plaud::testing::Request,
        ) -> Result<recorders_plaud::testing::Response> {
            std::thread::park_timeout(Duration::from_secs(5));
            Err(RecorderError::NoReply)
        }
    }
    block_on(async {
        let mut bench = Bench::new(Options::default()).await;
        let saved = bench.account.save().unwrap();
        let silent = std::sync::Arc::new(Silent);
        bench.use_account(recorders_plaud::testing::restore_with(silent, saved).unwrap());
        let start = std::time::Instant::now();
        let token = recorders_core::CancelToken::new();
        let client = bench.client.with_cancel(token.clone());
        let found = client.discover(Duration::ZERO).await.unwrap().remove(0);
        let connect = client.connect(found, IfUnregistered::Fail);
        let cancel = async {
            token.cancel();
        };
        let (connected, ()) = futures_lite::future::zip(connect, cancel).await;
        assert_eq!(connected.unwrap_err(), RecorderError::Cancelled);
        assert!(start.elapsed() < Duration::from_secs(4));
    });
}
