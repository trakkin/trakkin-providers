use serde_json::json;
use trakkin_provider_anilist::AniListAdapter;
use trakkin_provider_sdk::control::{ProviderControl, model::*};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_partial_json, method},
};

fn token_configuration() -> ConnectionConfiguration {
    ConnectionConfiguration {
        settings: Vec::new(),
        credentials: Credentials::for_testing(vec![SecretValue {
            key: "access_token".into(),
            value: b"synthetic-secret".to_vec(),
        }]),
    }
}

#[tokio::test]
async fn access_token_opens_the_account_and_discovers_sources() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(body_partial_json(json!({"operationName":"ViewerIdentity"})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"data":{"Viewer":{"id":20,"name":"Test owner"}}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let adapter = AniListAdapter::with_endpoint(server.uri());
    let fields = adapter.describe_connection().await.unwrap();
    assert_eq!(fields.len(), 1);
    assert_eq!(fields[0].key, "access_token");
    assert!(fields[0].secret);
    let opened = adapter
        .open_connection(token_configuration())
        .await
        .unwrap();
    assert_eq!(opened.accounts[0].key.value, "account:20");
    let sources = adapter.discover_sources().await.unwrap();
    sources
        .validate_accounts(&[opened.accounts[0].key.clone()])
        .unwrap();
    assert_eq!(sources.sources.len(), 1);
    assert_eq!(sources.sources[0].key.value, "anime:20");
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
