use trakkin_provider_myanimelist::MyAnimeListAdapter;
use trakkin_provider_sdk::control::{ProviderControl, model::*};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, path},
};

fn adapter(server: &MockServer) -> MyAnimeListAdapter {
    MyAnimeListAdapter::with_endpoint(&server.uri()).unwrap()
}

fn configuration(token: &str) -> ConnectionConfiguration {
    ConnectionConfiguration {
        settings: vec![],
        credentials: Credentials::for_testing(vec![SecretValue {
            key: "access_token".into(),
            value: token.as_bytes().to_vec(),
        }]),
    }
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
async fn credentials_are_not_forwarded_on_redirects() {
    let server = MockServer::start().await;
    let destination = MockServer::start().await;
    Mock::given(path("/v2/users/@me"))
        .respond_with(ResponseTemplate::new(307).insert_header("location", destination.uri()))
        .expect(1)
        .mount(&server)
        .await;
    let failure = adapter(&server)
        .open_connection(configuration("synthetic-secret"))
        .await
        .unwrap_err();
    assert_eq!(failure.code, "myanimelist_unavailable");
    assert!(!format!("{failure:?}").contains("synthetic-secret"));
    assert!(destination.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn token_authentication_does_not_leak_credentials() {
    let server = MockServer::start().await;
    Mock::given(header("authorization", "Bearer synthetic-secret"))
        .respond_with(ResponseTemplate::new(401).set_body_string("synthetic-secret"))
        .expect(1)
        .mount(&server)
        .await;
    let failure = adapter(&server)
        .open_connection(configuration("synthetic-secret"))
        .await
        .unwrap_err();
    assert_eq!(failure.kind, FailureKind::Authentication);
    assert_eq!(failure.code, "authentication_rejected");
    assert!(failure.message.contains("access token"));
    assert!(!format!("{failure:?}").contains("synthetic-secret"));
}
