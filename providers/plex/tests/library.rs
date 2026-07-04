use futures_util::TryStreamExt;
use serde_json::{Value, json};
use trakkin_provider_plex::{PlexClient, PlexLibrary};
use trakkin_provider_sdk::{Code, Item, LibraryProvider};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, path, query_param},
};

fn library(server: &MockServer) -> PlexLibrary {
    PlexLibrary::new(PlexClient::new(&server.uri(), "token").unwrap())
}

fn reply(container: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({ "MediaContainer": container }))
}

#[tokio::test]
async fn offers_movie_libraries_as_sources() {
    let server = MockServer::start().await;
    Mock::given(path("/library/sections"))
        .and(header("x-plex-token", "token"))
        .respond_with(reply(json!({ "Directory": [
            { "key": "1", "title": "Films", "type": "movie" },
            { "key": "2", "title": "Music", "type": "artist" },
        ] })))
        .mount(&server)
        .await;

    let sources = library(&server).list_sources().await.unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(
        (sources[0].key.as_str(), sources[0].name.as_str()),
        ("1", "Films")
    );
}

#[tokio::test]
async fn lists_movies_across_pages() {
    let server = MockServer::start().await;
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

    let items: Vec<Item> = library(&server)
        .list_items("1")
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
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
async fn reports_a_rejected_token() {
    let server = MockServer::start().await;
    Mock::given(path("/library/sections"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let error = library(&server).list_sources().await.unwrap_err();
    assert_eq!(error.code(), Code::Unauthenticated);
}
