use serde_json::json;
use trakkin_provider_anilist::client::{AniListClient, AniListError};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, method},
};

#[tokio::test]
async fn authenticated_post_preserves_typed_data_and_never_interpolates_credentials() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(header("authorization", "Bearer synthetic-secret"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"data":{"Viewer":{"id":12,"name":"Test"}}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let client = AniListClient::with_endpoint("synthetic-secret", &server.uri()).unwrap();
    let viewer = client.viewer().await.unwrap();
    assert_eq!(viewer.id, 12);
    assert_eq!(viewer.name, "Test");
    let requests = server.received_requests().await.unwrap();
    let body = requests[0].body_json::<serde_json::Value>().unwrap();
    assert_eq!(body["operationName"], "ViewerIdentity");
    assert!(!body.to_string().contains("synthetic-secret"));
}

#[tokio::test]
async fn graphql_errors_and_null_data_never_become_partial_success_or_leak_payloads() {
    for (body, expected) in [
        (
            json!({"data":{"Viewer":{"id":1,"name":"Test"}}, "errors":[{"message":"synthetic-secret"}]}),
            AniListError::Graphql,
        ),
        (json!({"data":null}), AniListError::InvalidResponse),
        (
            json!({"data":null,"errors":[{"status":401,"message":"synthetic-secret"}]}),
            AniListError::Authentication,
        ),
        (
            json!({"errors":[{"extensions":{"status":403}}]}),
            AniListError::Permission,
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .expect(1)
            .mount(&server)
            .await;
        let client = AniListClient::with_endpoint("synthetic-secret", &server.uri()).unwrap();
        let result = client.viewer().await.unwrap_err();
        assert_eq!(result, expected);
        assert!(!format!("{result:?} {result}").contains("synthetic-secret"));
    }
}

#[tokio::test]
async fn redirects_fail_without_forwarding_authorization() {
    let destination = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&destination)
        .await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(307).insert_header("location", destination.uri()))
        .mount(&server)
        .await;
    let client = AniListClient::with_endpoint("synthetic-secret", &server.uri()).unwrap();
    assert_eq!(client.viewer().await, Err(AniListError::Http(307)));
    for endpoint in [
        "https://unrelated.example/graphql",
        "http://anilist.co",
        "https://token@graphql.anilist.co",
        "https://graphql.anilist.co?token=secret",
    ] {
        assert!(matches!(
            AniListClient::with_endpoint("synthetic-secret", endpoint),
            Err(AniListError::Configuration)
        ));
    }
}
