use serde_json::json;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, method},
};

use super::*;

#[test]
fn quota_delay_respects_http_dates_and_later_reset_times() {
    let now = UNIX_EPOCH + Duration::from_millis(1250);
    let mut headers = HeaderMap::new();
    headers.insert(
        "retry-after",
        "Thu, 01 Jan 1970 00:00:06 GMT".parse().unwrap(),
    );
    assert_eq!(retry_seconds(&headers, now), 5);
    headers.insert("x-ratelimit-reset", "12".parse().unwrap());
    assert_eq!(retry_seconds(&headers, now), 11);
    headers.insert("retry-after", u64::MAX.into());
    assert_eq!(retry_seconds(&headers, now), 3600);
}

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
async fn library_pages_keep_null_state_unknown_and_validate_owner_and_completion_boundary() {
    let entry = json!({"id":11,"userId":12,"mediaId":13,"status":null,"progress":null,"score":null,"repeat":null,"updatedAt":null,
        "media":{"id":13,"idMal":null,"type":"ANIME","episodes":null,"status":"RELEASING","title":{"userPreferred":"Title","romaji":null,"english":null}}});
    let server = MockServer::start().await;
    Mock::given(method("POST")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":{"MediaListCollection":{
        "hasNextChunk":false,"lists":[{"entries":[entry.clone()]},{"entries":[entry.clone()]}]
    }}}))).mount(&server).await;
    let client = AniListClient::with_endpoint("synthetic-secret", &server.uri()).unwrap();
    let (entries, next) = client.library_page(12, "ANIME", 1, 500).await.unwrap();
    assert_eq!(entries.len(), 1);
    assert!(!next);
    assert_eq!(entries[0].progress, None);
    assert_eq!(entries[0].status, None);
    assert_eq!(entries[0].score, None);
    let mut foreign = entry.clone();
    foreign["userId"] = json!(99);
    for collection in [
        json!({"hasNextChunk":null,"lists":[]}),
        json!({"hasNextChunk":true,"lists":[]}),
        json!({"hasNextChunk":false,"lists":null}),
        json!({"hasNextChunk":false,"lists":[null]}),
        json!({"hasNextChunk":false,"lists":[{"entries":[null]}]}),
        json!({"hasNextChunk":false,"lists":[{"entries":[foreign]}]}),
    ] {
        server.reset().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"data":{"MediaListCollection":collection}})),
            )
            .mount(&server)
            .await;
        assert_eq!(
            client.library_page(12, "ANIME", 1, 500).await.unwrap_err(),
            AniListError::InvalidResponse
        );
    }
}

#[tokio::test]
async fn rate_limit_headers_stop_cloned_clients_without_repeating_a_request() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "25"))
        .expect(1)
        .mount(&server)
        .await;
    let client = AniListClient::with_endpoint("synthetic-secret", &server.uri()).unwrap();
    assert_eq!(client.viewer().await, Err(AniListError::RateLimited(25)));
    assert!(
        matches!(client.clone().viewer().await, Err(AniListError::QuotaHold(delay)) if delay>=24)
    );
}

#[tokio::test]
async fn redirects_and_oversized_bodies_fail_without_forwarding_authorization() {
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
    server.reset().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'x'; 16 * 1024 * 1024 + 1]))
        .mount(&server)
        .await;
    assert_eq!(client.viewer().await, Err(AniListError::ResponseTooLarge));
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

#[tokio::test]
async fn current_list_reader_rejects_conflicting_custom_group_duplicates_and_foreign_lookup_entries()
 {
    let entry = json!({"id":11,"userId":12,"mediaId":13,"status":"CURRENT","progress":1,"media":{"id":13,"type":"MANGA"}});
    let mut conflicting = entry.clone();
    conflicting["progress"] = json!(2);
    let server = MockServer::start().await;
    Mock::given(method("POST")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":{"MediaListCollection":{"hasNextChunk":false,"lists":[{"entries":[entry]},{"entries":[conflicting]}]}}}))).mount(&server).await;
    let client = AniListClient::with_endpoint("synthetic-secret", &server.uri()).unwrap();
    assert_eq!(
        client.library_page(12, "MANGA", 1, 20).await.unwrap_err(),
        AniListError::InvalidResponse
    );
    server.reset().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"data":{"Media":{"id":13,"mediaListEntry":{"id":11,"userId":99,"mediaId":13}}}}),
        ))
        .mount(&server)
        .await;
    assert_eq!(
        client.resolve_media(12, 13).await.unwrap_err(),
        AniListError::InvalidResponse
    );
}
