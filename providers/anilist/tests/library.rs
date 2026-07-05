use futures_util::TryStreamExt;
use serde_json::{Value, json};
use trakkin_provider_anilist::{AniListClient, AniListLibrary};
use trakkin_provider_sdk::{Code, Item, LibraryProvider};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_partial_json, body_string_contains, header},
};

async fn library(server: &MockServer) -> AniListLibrary {
    Mock::given(body_string_contains("query Viewer"))
        .and(header("authorization", "Bearer token"))
        .respond_with(reply(json!({ "Viewer": { "id": 7 } })))
        .mount(server)
        .await;
    AniListLibrary::new(AniListClient::with_endpoint("token", &server.uri()).unwrap())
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
    let library = library(&server).await;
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

    let items: Vec<Item> = library
        .list_items("anime")
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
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
async fn completes_an_entry() {
    let server = MockServer::start().await;
    let library = library(&server).await;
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

    library.complete_item("anime", "1943").await.unwrap();
    let error = library.complete_item("anime", "paprika").await.unwrap_err();
    assert_eq!(error.code(), Code::NotFound);
}

#[tokio::test]
async fn reports_why_a_request_failed() {
    for (response, code) in [
        (ResponseTemplate::new(401), Code::Unauthenticated),
        (
            ResponseTemplate::new(429).insert_header("retry-after", "30"),
            Code::ResourceExhausted,
        ),
        (
            ResponseTemplate::new(200).set_body_json(json!({ "errors": [{ "message": "no" }] })),
            Code::Internal,
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(body_string_contains("query Viewer"))
            .respond_with(response)
            .mount(&server)
            .await;
        let client = AniListClient::with_endpoint("token", &server.uri()).unwrap();
        let Err(error) = AniListLibrary::new(client).list_items("anime").await else {
            panic!("the request succeeded");
        };
        assert_eq!(error.code(), code);
    }
}
