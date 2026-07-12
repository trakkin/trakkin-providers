use std::time::Duration;

use serde_json::{Value, json};
use trakkin_provider_anilist::AniListAdapter;
use trakkin_provider_sdk::{ConfigurationValue, FailureKind, LibraryProvider, ProviderControl};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_partial_json, body_string_contains, header},
};

async fn adapter(server: &MockServer) -> AniListAdapter {
    Mock::given(body_string_contains("query Viewer"))
        .and(header("authorization", "Bearer token"))
        .respond_with(reply(json!({ "Viewer": { "id": 7 } })))
        .mount(server)
        .await;
    let adapter = AniListAdapter::with_endpoint(server.uri());
    adapter.open_connection(settings()).await.unwrap();
    adapter
}

fn settings() -> Vec<ConfigurationValue> {
    vec![ConfigurationValue {
        key: "access_token".to_owned(),
        value: "token".to_owned(),
    }]
}

fn reply(data: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({ "data": data }))
}

fn entry(id: u32, status: &str) -> Value {
    json!({ "status": status, "media": { "id": id, "title": { "userPreferred": format!("Title {id}") } } })
}

async fn mount_page(server: &MockServer, chunk: u32, more: bool, lists: Value) {
    Mock::given(body_partial_json(
        json!({ "variables": { "userId": 7, "chunk": chunk } }),
    ))
    .respond_with(reply(
        json!({ "MediaListCollection": { "hasNextChunk": more, "lists": lists } }),
    ))
    .mount(server)
    .await;
}

#[tokio::test]
async fn lists_every_entry_once() {
    let server = MockServer::start().await;
    let adapter = adapter(&server).await;
    mount_page(
        &server,
        1,
        true,
        json!([
            { "entries": [entry(1, "COMPLETED"), entry(2, "CURRENT")] },
            { "entries": [entry(1, "COMPLETED")] },
        ]),
    )
    .await;
    mount_page(
        &server,
        2,
        false,
        json!([{ "entries": [entry(3, "REPEATING")] }]),
    )
    .await;

    let first = adapter.list_items("anime", None).await.unwrap();
    let last = adapter.list_items("anime", first.cursor).await.unwrap();
    assert_eq!(last.cursor, None);
    let items = [first.items, last.items].concat();
    let summary: Vec<_> = items
        .iter()
        .map(|item| (item.references[0].as_str(), item.completed))
        .collect();
    assert_eq!(
        summary,
        [
            ("co.anilist://media/1", true),
            ("co.anilist://media/2", false),
            ("co.anilist://media/3", true),
        ]
    );
    assert_eq!(items[0].title, "Title 1");
}

#[tokio::test]
async fn looks_up_titles_that_are_not_on_the_list() {
    let server = MockServer::start().await;
    let adapter = adapter(&server).await;
    Mock::given(body_partial_json(
        json!({ "variables": { "ids": [437, 1943] } }),
    ))
    .respond_with(reply(json!({ "Page": { "media": [
        { "id": 437, "title": { "userPreferred": "Perfect Blue" }, "mediaListEntry": null },
        { "id": 1943, "title": { "userPreferred": "Paprika" }, "mediaListEntry": { "status": "PLANNING" } },
    ] } })))
    .expect(1)
    .mount(&server)
    .await;

    let references = [
        "co.anilist://media/437",
        "co.anilist://media/1943",
        "com.imdb://title/tt0851578",
    ]
    .map(str::to_owned);
    let items = adapter.lookup("anime", &references).await.unwrap();
    let titles: Vec<_> = items.iter().map(|item| item.title.as_str()).collect();
    assert_eq!(titles, ["Perfect Blue", "Paprika"]);
    assert!(items.iter().all(|item| !item.completed));

    let items = adapter.lookup("anime", &references[2..]).await.unwrap();
    assert!(items.is_empty());
}

#[tokio::test]
async fn completes_an_entry() {
    let server = MockServer::start().await;
    let adapter = adapter(&server).await;
    Mock::given(body_partial_json(
        json!({ "variables": { "mediaId": 1943 } }),
    ))
    .and(body_string_contains("SaveMediaListEntry"))
    .respond_with(reply(
        json!({ "SaveMediaListEntry": { "status": "COMPLETED" } }),
    ))
    .expect(1)
    .mount(&server)
    .await;

    adapter.complete_item("anime", "1943").await.unwrap();
    let error = adapter.complete_item("anime", "paprika").await.unwrap_err();
    assert_eq!(error.kind, FailureKind::InvalidInput);
}

#[tokio::test]
async fn reports_why_a_connection_did_not_open() {
    for (response, kind, delay) in [
        (
            ResponseTemplate::new(401),
            FailureKind::Authentication,
            None,
        ),
        (
            ResponseTemplate::new(429).insert_header("retry-after", "30"),
            FailureKind::RateLimited,
            Some(Duration::from_secs(30)),
        ),
        (
            ResponseTemplate::new(200).set_body_json(json!({ "errors": [{ "message": "no" }] })),
            FailureKind::InvalidData,
            None,
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(body_string_contains("query Viewer"))
            .respond_with(response)
            .mount(&server)
            .await;
        let adapter = AniListAdapter::with_endpoint(server.uri());
        let error = adapter.open_connection(settings()).await.unwrap_err();
        assert_eq!((error.kind, error.retry.delay()), (kind, delay));
    }
}
