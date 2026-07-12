use serde_json::{Value, json};
use trakkin_provider_plex::PlexAdapter;
use trakkin_provider_sdk::{
    ConfigurationValue, Failure, FailureKind, LibraryProvider, ProviderControl,
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, path, query_param},
};

async fn open(server: &MockServer) -> Result<PlexAdapter, Failure> {
    let adapter = PlexAdapter::default();
    let settings = [
        ("server_url", server.uri()),
        ("access_token", "token".to_owned()),
    ];
    let settings = settings.map(|(key, value)| ConfigurationValue {
        key: key.to_owned(),
        value,
    });
    adapter.open_connection(settings.into()).await?;
    Ok(adapter)
}

async fn mount_sections(server: &MockServer) {
    Mock::given(path("/library/sections"))
        .and(header("x-plex-token", "token"))
        .respond_with(reply(json!({ "Directory": [
            { "key": "1", "title": "Films", "type": "movie" },
            { "key": "2", "title": "Music", "type": "artist" },
        ] })))
        .mount(server)
        .await;
}

fn reply(container: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({ "MediaContainer": container }))
}

#[tokio::test]
async fn offers_movie_libraries_as_sources() {
    let server = MockServer::start().await;
    mount_sections(&server).await;

    let adapter = open(&server).await.unwrap();
    let sources = adapter.discover_sources().await.unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(
        (sources[0].key.as_str(), sources[0].display_name.as_str()),
        ("1", "Films")
    );
}

#[tokio::test]
async fn lists_movies_across_pages() {
    let server = MockServer::start().await;
    mount_sections(&server).await;
    for (start, movie) in [
        (
            "0",
            json!({ "ratingKey": "10", "title": "Paprika", "viewCount": 2, "Guid": [
                { "id": "imdb://tt0851578" }, { "id": "tmdb://4977" }, { "id": "local://10" },
            ] }),
        ),
        ("1", json!({ "ratingKey": "11", "title": "Home video" })),
    ] {
        Mock::given(path("/library/sections/1/all"))
            .and(query_param("X-Plex-Container-Start", start))
            .respond_with(reply(json!({ "totalSize": 2, "Metadata": [movie] })))
            .mount(&server)
            .await;
    }

    let adapter = open(&server).await.unwrap();
    let first = adapter.list_items("1", None).await.unwrap();
    let last = adapter.list_items("1", first.cursor).await.unwrap();
    assert_eq!(last.cursor, None);
    let items = [first.items, last.items].concat();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].title, "Paprika");
    assert_eq!(
        items[0].references,
        ["com.imdb://title/tt0851578", "org.themoviedb://movie/4977"]
    );
    assert!(items[0].completed);
    assert!(items[1].references.is_empty());
    assert!(!items[1].completed);
}

#[tokio::test]
async fn a_connection_needs_a_valid_token() {
    let server = MockServer::start().await;
    Mock::given(path("/library/sections"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let error = open(&server).await.err().unwrap();
    assert_eq!(error.kind, FailureKind::Authentication);
    assert_eq!(error.field_problems[0].path, "access_token");
}
