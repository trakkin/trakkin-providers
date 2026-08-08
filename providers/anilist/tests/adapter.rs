use std::time::Duration;

use serde_json::{Value, json};
use trakkin_provider_anilist::AniListAdapter;
use trakkin_provider_sdk::{
    ConfigurationValue, ContentAddress, FailureKind, FieldValue, Item, LibraryProvider,
    ProviderControl, Write, library::write_result::Outcome,
};
use wiremock::{
    Mock, MockServer, Request, ResponseTemplate,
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

fn completed(item: &Item) -> bool {
    item.state.as_ref().unwrap().fields[0] == FieldValue::completed(true)
}

fn reply(data: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({ "data": data }))
}

fn entry(id: u32, status: &str) -> Value {
    json!({ "status": status, "progress": 2, "media": {
        "id": id, "episodes": 12, "title": { "userPreferred": format!("Title {id}") },
    } })
}

async fn mount_media(server: &MockServer, id: u32, status: &str) {
    let mut media = entry(id, status)["media"].clone();
    media["mediaListEntry"] = json!({ "status": status, "progress": 0, "updatedAt": 10 });
    Mock::given(body_partial_json(json!({ "variables": { "ids": [id] } })))
        .respond_with(reply(json!({ "Page": { "media": [media] } })))
        .mount(server)
        .await;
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
        .map(|item| (item.title.as_str(), completed(item)))
        .collect();
    assert_eq!(
        summary,
        [("Title 1", true), ("Title 2", false), ("Title 3", true)]
    );
    assert_eq!(
        items[1].addresses,
        [
            ContentAddress::reference("co.anilist://media/2"),
            ContentAddress::counter("co.anilist://media/2", "episode"),
        ]
    );
    assert_eq!(items[1].extents[0].count, 12);
    assert_eq!(
        items[1].state.as_ref().unwrap().fields[1],
        FieldValue::progress("episode", 2)
    );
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
    assert!(items.iter().all(|item| !completed(item)));

    let items = adapter.lookup("anime", &references[2..]).await.unwrap();
    assert!(items.is_empty());
}

#[tokio::test]
async fn progress_moves_a_planned_title_to_watching() {
    let server = MockServer::start().await;
    let adapter = adapter(&server).await;
    for (id, status) in [(1, "PLANNING"), (2, "CURRENT")] {
        mount_media(&server, id, status).await;
    }
    for variables in [
        json!({ "mediaId": 1, "progress": 3, "status": "CURRENT" }),
        json!({ "mediaId": 2, "progress": 3 }),
        json!({ "mediaId": 2, "progress": 12, "status": "COMPLETED" }),
    ] {
        let mut saved = entry(1, "CURRENT");
        saved["progress"] = variables["progress"].clone();
        Mock::given(body_string_contains("SaveMediaListEntry"))
            .and(move |request: &Request| {
                let body: Value = request.body_json().unwrap();
                body["variables"] == variables
            })
            .respond_with(reply(json!({ "SaveMediaListEntry": saved })))
            .expect(1)
            .mount(&server)
            .await;
    }

    let progress = |count| FieldValue::progress("episode", count);
    let write = |item: &str, fields, revision: &str| Write {
        item: item.to_owned(),
        fields,
        expected_revision: Some(revision.to_owned()),
    };
    let completed = vec![progress(12), FieldValue::completed(true)];
    for write in [
        write("1", vec![progress(3)], "10"),
        write("2", vec![progress(3)], "10"),
        write("2", completed, "10"),
    ] {
        let result = adapter.write("anime", write).await.unwrap();
        assert!(matches!(result.outcome, Some(Outcome::Applied(_))));
    }
    let outdated = write("2", vec![progress(3)], "9");
    let result = adapter.write("anime", outdated).await.unwrap();
    assert!(matches!(result.outcome, Some(Outcome::Conflicted(_))));

    let error = adapter.write("anime", write("paprika", Vec::new(), "10"));
    assert_eq!(error.await.unwrap_err().kind, FailureKind::InvalidInput);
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
