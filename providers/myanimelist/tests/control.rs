use std::{
    collections::HashMap,
    pin::pin,
    task::{Context, Waker},
};

use reqwest::Url;
use serde_json::json;
use tokio::process::Command;
use trakkin_provider_myanimelist::MyAnimeListAdapter;
use trakkin_provider_sdk::{
    control::{ProviderControl, model::*},
    library::LibraryProvider,
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_string_contains, header, method, path},
};

const CLIENT_ID: &str = "c34a0d2a062fb81bbeec35594edbb23b";

fn input(key: &str, value: &str) -> Vec<ConfigurationValue> {
    vec![ConfigurationValue {
        key: key.into(),
        value: ScalarValue::Text(value.into()),
    }]
}

fn adapter(server: &MockServer) -> MyAnimeListAdapter {
    MyAnimeListAdapter::with_endpoint(&server.uri()).unwrap()
}

async fn start(adapter: &MyAnimeListAdapter) -> (String, HashMap<String, String>) {
    let progress = adapter
        .start_authentication(StartAuthenticationRequest {
            credentials: Credentials::for_testing(vec![]),
            method: "oauth".into(),
            values: Vec::new(),
        })
        .await
        .unwrap();
    let AuthenticationState::InputRequired { prompt, .. } = progress.state else {
        panic!()
    };
    assert!(prompt.fields[0].secret);
    let url = Url::parse(&prompt.verification_url).unwrap();
    assert_eq!(
        url.origin().ascii_serialization(),
        "https://myanimelist.net"
    );
    assert_eq!(url.path(), "/v1/oauth2/authorize");
    let params = url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    (progress.authentication_id, params)
}

#[tokio::test]
async fn packaged_provider_accepts_a_session_before_sign_in() {
    let metadata: toml::Table = toml::from_str(include_str!("../provider.toml")).unwrap();
    trakkin_provider_sdk::testing::check(
        &mut Command::new(env!("CARGO_BIN_EXE_trakkin-provider-myanimelist")),
        metadata["id"].as_str().unwrap(),
        metadata["version"].as_str().unwrap(),
    )
    .await
    .unwrap();
}

#[test]
fn rejects_remote_test_endpoints() {
    for endpoint in [
        "http://api.myanimelist.net",
        "http://127.0.0.1@attacker.example",
        "http://127.0.0.1/path",
    ] {
        assert!(MyAnimeListAdapter::with_endpoint(endpoint).is_err());
    }
}

#[tokio::test]
async fn oauth_validates_callback_and_refreshes_expired_credentials_on_open() {
    let server = MockServer::start().await;
    let adapter = adapter(&server);
    let methods = adapter.list_authentication_methods().await.unwrap();
    assert_eq!(methods[0].key, "oauth");
    assert!(methods[0].fields.is_empty());
    let (id, params) = start(&adapter).await;
    assert_eq!(params["client_id"], CLIENT_ID);
    assert_eq!(params["redirect_uri"], "http://localhost");
    assert_eq!(params["response_type"], "code");
    assert_eq!(params["code_challenge_method"], "plain");
    assert!((43..=128).contains(&params["code_challenge"].len()));
    let request = |url: &str| ContinueAuthenticationRequest {
        credentials: Credentials::for_testing(vec![]),
        authentication_id: id.clone(),
        values: input("redirect_url", url),
    };
    let redirect = format!(
        "{}?code=secret%2Bcode&state={}",
        params["redirect_uri"], params["state"]
    );
    for invalid in [
        redirect.replace("localhost", "malicious.example"),
        redirect.replace(&params["state"], "other"),
        format!("{redirect}&code=extra"),
    ] {
        let failure = adapter
            .continue_authentication(request(&invalid))
            .await
            .unwrap_err();
        assert_eq!(failure.kind, FailureKind::InvalidInput);
        assert!(!format!("{failure:?}").contains("secret"));
    }
    assert!(server.received_requests().await.unwrap().is_empty());
    Mock::given(method("POST"))
        .and(path("/v1/oauth2/token"))
        .and(header("content-type", "application/x-www-form-urlencoded"))
        .and(body_string_contains("grant_type=authorization_code"))
        .and(body_string_contains("redirect_uri=http%3A%2F%2Flocalhost"))
        .and(body_string_contains(format!("client_id={CLIENT_ID}")))
        .and(body_string_contains(format!(
            "code_verifier={}",
            params["code_challenge"]
        )))
        .and(body_string_contains("code=secret%2Bcode"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"access_token":"first","refresh_token":"refresh-1"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/oauth2/token"))
        .and(body_string_contains("grant_type=refresh_token"))
        .and(body_string_contains("refresh_token=refresh-1"))
        .and(body_string_contains(format!("client_id={CLIENT_ID}")))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"access_token":"second","refresh_token":"refresh-2"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    for token in ["first", "second"] {
        let owner = json!({
            "id": 9,
            "name": "Owner",
            "picture": "https://cdn.myanimelist.net/images/userimages/9.jpg"
        });
        Mock::given(method("GET"))
            .and(path("/v2/users/@me"))
            .and(header("authorization", format!("Bearer {token}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(owner))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/v2/users/@me"))
        .and(header("authorization", "Bearer first"))
        .respond_with(ResponseTemplate::new(401))
        .expect(1)
        .mount(&server)
        .await;
    let request_to_finish = request(&redirect);
    let credentials = request_to_finish.credentials.clone();
    let completed = adapter
        .continue_authentication(request_to_finish)
        .await
        .unwrap();
    assert!(
        adapter
            .continue_authentication(request(&redirect))
            .await
            .is_err()
    );
    let AuthenticationState::Completed { accounts } = completed.state else {
        panic!()
    };
    assert_eq!(accounts[0].key, Key::new("myanimelist", "account:9"));
    let config = ConnectionConfiguration {
        settings: vec![],
        credentials: credentials.clone(),
    };
    assert_eq!(credentials.current().values.len(), 2);
    assert!(
        credentials
            .current()
            .values
            .iter()
            .all(|secret| secret.key != "client_id")
    );
    assert!(
        adapter
            .validate_connection(config.clone())
            .await
            .unwrap()
            .is_empty()
    );
    let opened = adapter.open_connection(config).await.unwrap();
    assert_eq!(opened.accounts, accounts);
    assert_eq!(
        opened.icon.as_deref(),
        Some("https://cdn.myanimelist.net/images/userimages/9.jpg")
    );
    for (name, token) in [("refresh_token", "refresh-2"), ("access_token", "second")] {
        assert!(credentials.current().values.contains(&SecretValue {
            key: name.into(),
            value: token.as_bytes().to_vec()
        }));
    }
    let discovered = adapter.discover_sources().await.unwrap();
    assert_eq!(credentials.current().revision, 2);
    discovered
        .validate_accounts(&[accounts[0].key.clone()])
        .unwrap();
    assert_eq!(
        discovered
            .sources
            .iter()
            .map(|s| s.key.value.as_str())
            .collect::<Vec<_>>(),
        ["anime:9", "manga:9"]
    );
}

#[tokio::test]
async fn oauth_rejections_distinguish_the_app_from_the_code_without_exposing_the_response() {
    for (status, reason, expected) in [
        (401, "invalid_client", "oauth_client_rejected"),
        (400, "unauthorized_client", "oauth_client_rejected"),
        (400, "invalid_grant", "authorization_code_rejected"),
        (400, "synthetic-secret", "token_request_rejected"),
    ] {
        let server = MockServer::start().await;
        let adapter = adapter(&server);
        let (authentication_id, params) = start(&adapter).await;
        Mock::given(method("POST"))
            .and(path("/v1/oauth2/token"))
            .respond_with(ResponseTemplate::new(status).set_body_json(json!({
                "error": reason, "message": "synthetic-secret", "error_description": "synthetic-secret"
            })))
            .expect(1).mount(&server).await;
        let redirect = format!(
            "http://localhost/?code=synthetic-secret&state={}",
            params["state"]
        );
        let error = adapter
            .continue_authentication(ContinueAuthenticationRequest {
                credentials: Credentials::for_testing(vec![]),
                authentication_id,
                values: input("redirect_url", &redirect),
            })
            .await
            .unwrap_err();
        assert_eq!(error.kind, FailureKind::Authentication);
        assert_eq!(error.code, expected);
        assert!(!format!("{error:?}").contains("synthetic-secret"));
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }
}

#[tokio::test]
async fn failed_refreshes_keep_the_previous_credentials() {
    for (response, code) in [
        (
            ResponseTemplate::new(400).set_body_json(json!({"error": "invalid_grant"})),
            "refresh_token_rejected",
        ),
        (
            ResponseTemplate::new(200).set_body_json(json!({"access_token": "incomplete"})),
            "invalid_myanimelist_response",
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(path("/v2/users/@me"))
            .respond_with(ResponseTemplate::new(401))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path("/v1/oauth2/token"))
            .and(body_string_contains("grant_type=refresh_token"))
            .respond_with(response)
            .expect(1)
            .mount(&server)
            .await;

        let config = refresh_config();
        let credentials = config.credentials.clone();
        let before = credentials.current();
        let error = adapter(&server).open_connection(config).await.unwrap_err();
        assert_eq!(error.code, code);
        assert_eq!(credentials.current(), before);
    }
}

fn refresh_config() -> ConnectionConfiguration {
    ConnectionConfiguration {
        settings: vec![],
        credentials: Credentials::for_testing(
            [("access_token", "original"), ("refresh_token", "refresh")]
                .into_iter()
                .map(|(key, value)| SecretValue {
                    key: key.into(),
                    value: value.as_bytes().to_vec(),
                })
                .collect(),
        ),
    }
}

async fn mock_different_accounts(server: &MockServer) {
    for (id, token) in [(1, "original"), (2, "wrong-account")] {
        Mock::given(path("/v2/users/@me"))
            .and(header("authorization", format!("Bearer {token}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":id,"name":"User"})))
            .expect(1)
            .mount(server)
            .await;
    }
}

#[tokio::test]
async fn an_open_session_rechecks_replaced_credentials_before_reading() {
    let server = MockServer::start().await;
    mock_different_accounts(&server).await;
    let adapter = adapter(&server);
    let config = refresh_config();
    let credentials = config.credentials.clone();
    adapter.open_connection(config).await.unwrap();
    let source = Key::new("myanimelist", "anime:1");
    credentials
        .update(vec![SecretPatch::Set {
            key: "access_token".into(),
            value: b"wrong-account".to_vec(),
        }])
        .await
        .unwrap();
    let error = adapter
        .list_items(source.clone(), None, 5)
        .await
        .unwrap_err();
    assert_eq!(error.code, "account_changed");
    credentials
        .update(vec![SecretPatch::Remove {
            key: "access_token".into(),
        }])
        .await
        .unwrap();
    let error = adapter.list_items(source, None, 5).await.unwrap_err();
    assert_eq!(error.message, "Invalid MyAnimeList credentials");
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_refresh_cannot_redirect_an_open_session_to_another_account() {
    let server = MockServer::start().await;
    let adapter = adapter(&server);
    mock_different_accounts(&server).await;
    Mock::given(path("/v2/users/@me/animelist"))
        .and(header("authorization", "Bearer original"))
        .respond_with(ResponseTemplate::new(401))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/v1/oauth2/token"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"access_token":"wrong-account","refresh_token":"new"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let config = refresh_config();
    let credentials = config.credentials.clone();
    adapter.open_connection(config).await.unwrap();
    let error = adapter
        .list_items(Key::new("myanimelist", "anime:1"), None, 5)
        .await
        .unwrap_err();
    assert_eq!(error.kind, FailureKind::Authentication);
    adapter.discover_sources().await.unwrap();
    assert_eq!(credentials.current().revision, 0);
    assert_eq!(server.received_requests().await.unwrap().len(), 4);
}

#[tokio::test]
async fn concurrent_callbacks_cannot_reuse_a_code_or_publish_secrets_after_cancellation() {
    let server = MockServer::start().await;
    let adapter = adapter(&server);
    let (id, params) = start(&adapter).await;
    let (_, other) = start(&adapter).await;
    assert_ne!(params["state"], other["state"]);
    assert_ne!(params["code_challenge"], other["code_challenge"]);
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"access_token":"token","refresh_token":"refresh"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":5,"name":"User"})))
        .mount(&server)
        .await;
    let request = ContinueAuthenticationRequest {
        credentials: Credentials::for_testing(vec![]),
        authentication_id: id.clone(),
        values: input(
            "redirect_url",
            &format!("http://localhost/?code=abc&state={}", params["state"]),
        ),
    };
    let mut first = pin!(adapter.continue_authentication(request.clone()));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(first.as_mut().poll(&mut cx).is_pending());
    let duplicate = adapter.continue_authentication(request).await.unwrap_err();
    assert_eq!(duplicate.kind, FailureKind::Conflict);
    adapter
        .cancel_authentication(CancelAuthenticationRequest {
            authentication_id: id,
            credentials: Credentials::for_testing(vec![]),
        })
        .await
        .unwrap();
    assert_eq!(first.await.unwrap().state, AuthenticationState::Cancelled);
}

#[tokio::test]
async fn credentials_are_not_forwarded_on_redirects_and_oversized_responses_are_bounded() {
    let server = MockServer::start().await;
    let destination = MockServer::start().await;
    let adapter = adapter(&server);
    for (response, code) in [
        (
            ResponseTemplate::new(307).insert_header("location", destination.uri()),
            "myanimelist_unavailable",
        ),
        (
            ResponseTemplate::new(200).set_body_bytes(vec![b'x'; 4 * 1024 * 1024 + 1]),
            "response_limit",
        ),
    ] {
        Mock::given(path("/v2/users/@me"))
            .respond_with(response)
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        let failure = adapter
            .start_authentication(StartAuthenticationRequest {
                credentials: Credentials::for_testing(vec![]),
                method: "token".into(),
                values: input("access_token", "synthetic-secret"),
            })
            .await
            .unwrap_err();
        assert_eq!(failure.code, code);
        assert!(!format!("{failure:?}").contains("synthetic-secret"));
    }
    assert!(destination.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn token_authentication_does_not_leak_credentials_or_follow_untrusted_images() {
    let server = MockServer::start().await;
    let adapter = adapter(&server);
    let request = |token| StartAuthenticationRequest {
        credentials: Credentials::for_testing(vec![]),
        method: "token".into(),
        values: input("access_token", token),
    };
    Mock::given(header("authorization", "Bearer synthetic-secret"))
        .respond_with(ResponseTemplate::new(401).set_body_string("synthetic-secret"))
        .expect(1)
        .mount(&server)
        .await;
    let failure = adapter
        .start_authentication(request("synthetic-secret"))
        .await
        .unwrap_err();
    assert_eq!(failure.kind, FailureKind::Authentication);
    assert_eq!(failure.code, "authentication_rejected");
    assert!(failure.message.contains("access token"));
    assert!(!format!("{failure:?}").contains("synthetic-secret"));
    Mock::given(header("authorization", "Bearer valid-token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"id":4,"name":"User","picture":format!("{}/images/profile.png", server.uri())}),
        ))
        .expect(2)
        .mount(&server)
        .await;
    let request = request("valid-token");
    let credentials = request.credentials.clone();
    let progress = adapter.start_authentication(request).await.unwrap();
    let AuthenticationState::Completed { .. } = progress.state else {
        panic!()
    };
    let config = ConnectionConfiguration {
        settings: vec![],
        credentials: credentials.clone(),
    };
    assert_eq!(credentials.current().values.len(), 1);
    let opened = adapter.open_connection(config).await.unwrap();
    let result = adapter
        .read_image(ReadImageRequest {
            image: ImageReference::ConnectionIcon(opened.icon.unwrap()),
            maximum_bytes: 1024,
        })
        .await
        .unwrap_err();
    assert_eq!(result.kind, FailureKind::InvalidInput);
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
}
