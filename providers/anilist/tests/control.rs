use std::time::Duration;

use serde_json::json;
use tokio::process::Command;
use trakkin_provider_anilist::{AniListAdapter, mapping};
use trakkin_provider_sdk::control::{ProviderControl, model::*};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_partial_json, method},
};

#[tokio::test]
async fn packaged_provider_accepts_a_session_before_sign_in() {
    let metadata: toml::Table = toml::from_str(include_str!("../provider.toml")).unwrap();
    trakkin_provider_sdk::testing::check(
        &mut Command::new(env!("CARGO_BIN_EXE_trakkin-provider-anilist")),
        metadata["id"].as_str().unwrap(),
        metadata["version"].as_str().unwrap(),
    )
    .await
    .unwrap();
}

fn token_configuration() -> ConnectionConfiguration {
    ConnectionConfiguration {
        settings: Vec::new(),
        credentials: Credentials::for_testing(vec![SecretValue {
            key: "access_token".into(),
            value: b"synthetic-secret".to_vec(),
        }]),
    }
}

fn start_request() -> StartAuthenticationRequest {
    StartAuthenticationRequest {
        credentials: Credentials::for_testing(vec![]),
        method: "token".into(),
        values: Vec::new(),
    }
}

fn continue_request(authentication_id: String) -> ContinueAuthenticationRequest {
    ContinueAuthenticationRequest {
        credentials: Credentials::for_testing(vec![]),
        authentication_id,
        values: vec![ConfigurationValue {
            key: "access_token".into(),
            value: ScalarValue::Text("synthetic-secret".into()),
        }],
    }
}

#[tokio::test]
async fn oauth_pin_authentication_links_to_anilist_and_saves_the_access_token() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(body_partial_json(json!({"operationName":"ViewerIdentity"})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"data":{"Viewer":{"id":20,"name":"Test owner"}}})),
        )
        .expect(2)
        .mount(&server)
        .await;
    let adapter = AniListAdapter::with_endpoint(server.uri());
    let methods = adapter.list_authentication_methods().await.unwrap();
    assert_eq!(methods.len(), 1);
    assert_eq!(methods[0].key, "token");
    let start = adapter.start_authentication(start_request()).await.unwrap();
    let AuthenticationState::InputRequired { prompt, .. } = start.state else {
        panic!("authentication prompt expected")
    };
    assert_eq!(
        prompt.verification_url,
        "https://anilist.co/api/v2/oauth/authorize?client_id=46146&response_type=token"
    );
    assert!(prompt.fields[0].secret);
    let request = continue_request(start.authentication_id);
    let credentials = request.credentials.clone();
    let completed = adapter.continue_authentication(request).await.unwrap();
    let AuthenticationState::Completed { accounts } = completed.state else {
        panic!("authenticated result expected")
    };
    assert_eq!(accounts[0].key.value, "account:20");
    assert!(
        matches!(credentials.current().values.as_slice(), [SecretValue { key, value }] if key == "access_token" && value == b"synthetic-secret")
    );
    let opened = adapter
        .open_connection(token_configuration())
        .await
        .unwrap();
    assert_eq!(opened.accounts, accounts);
    let sources = adapter.discover_sources().await.unwrap();
    sources
        .validate_accounts(&[opened.accounts[0].key.clone()])
        .unwrap();
    assert_eq!(sources.sources.len(), 2);
    assert_eq!(sources.sources[0].key.value, "anime:20");
    assert_eq!(sources.sources[1].key.value, "manga:20");
}

#[tokio::test]
async fn cancelling_pending_token_validation_cannot_publish_a_late_secret_patch() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_millis(300))
                .set_body_json(json!({"data":{"Viewer":{"id":20,"name":"Owner"}}})),
        )
        .mount(&server)
        .await;
    let adapter = AniListAdapter::with_endpoint(server.uri());
    let started = adapter.start_authentication(start_request()).await.unwrap();
    let request = continue_request(started.authentication_id.clone());
    let candidate = adapter.clone();
    let validating =
        tokio::spawn(async move { candidate.continue_authentication(request).await.unwrap() });
    tokio::time::timeout(Duration::from_secs(2), async {
        while server.received_requests().await.unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    adapter
        .cancel_authentication(CancelAuthenticationRequest {
            authentication_id: started.authentication_id.clone(),
            credentials: Credentials::for_testing(vec![]),
        })
        .await
        .unwrap();
    let response = validating.await.unwrap();
    assert_eq!(response.authentication_id, started.authentication_id);
    assert_eq!(response.state, AuthenticationState::Cancelled);
}

#[tokio::test]
async fn rejected_tokens_produce_structured_safe_authentication_failures() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401).set_body_string("synthetic-secret"))
        .mount(&server)
        .await;
    let adapter = AniListAdapter::with_endpoint(server.uri());
    let error = adapter
        .open_connection(token_configuration())
        .await
        .unwrap_err();
    assert_eq!(error.kind, FailureKind::Authentication);
    assert!(!format!("{error:?}").contains("synthetic-secret"));
}

#[tokio::test]
async fn read_asset_checks_the_owner_and_rejects_an_untrusted_artwork_host() {
    let server = MockServer::start().await;
    let artwork_url = format!("{}/avatar.png", server.uri());
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {"Viewer": {"id": 20, "name": "Owner", "avatar": {"large": artwork_url}}}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let adapter = AniListAdapter::with_endpoint(server.uri());
    let opened = adapter
        .open_connection(token_configuration())
        .await
        .unwrap();
    let asset_key = opened.artwork[0].key.clone();
    let request = |owner, asset_key| ReadAssetRequest {
        owner,
        asset_key,
        maximum_bytes: 1024,
    };
    for (owner, asset_key) in [
        (
            AssetOwner::Connection,
            mapping::key("artwork:icon:unregistered"),
        ),
        (
            AssetOwner::Source(mapping::key("anime:20")),
            asset_key.clone(),
        ),
        (
            AssetOwner::Item {
                source: mapping::key("anime:21"),
                entity: mapping::media_key(1),
            },
            asset_key.clone(),
        ),
    ] {
        let error = adapter
            .read_asset(request(owner, asset_key))
            .await
            .unwrap_err();
        assert_eq!(error.code, "invalid_artwork_owner");
    }
    let error = adapter
        .read_asset(request(AssetOwner::Connection, asset_key))
        .await
        .unwrap_err();
    assert_eq!(error.code, "invalid_configuration");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}
