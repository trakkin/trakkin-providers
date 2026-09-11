use serde_json::{Value, json};
use trakkin_provider_plex::PlexAdapter;
use trakkin_provider_sdk::{
    ConfigurationValue, ContentAddress, Failure, FailureKind, FieldValue, Item, LibraryProvider,
    ProviderControl, State, Write, library::write_result::Outcome,
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, path, query_param},
};

async fn open(server: &MockServer) -> Result<PlexAdapter, Failure> {
    let adapter = PlexAdapter::new("fixture");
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
            { "key": "2", "title": "Shows", "type": "show" },
            { "key": "3", "title": "Music", "type": "artist" },
        ] })))
        .mount(server)
        .await;
}

fn reply(container: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({ "MediaContainer": container }))
}

async fn mount_page(server: &MockServer, section: u32, media_type: &str, start: &str, page: Value) {
    Mock::given(path(format!("/library/sections/{section}/all")))
        .and(query_param("type", media_type))
        .and(query_param("X-Plex-Container-Start", start))
        .respond_with(reply(page))
        .mount(server)
        .await;
}

async fn list(adapter: &PlexAdapter, source: &str) -> Vec<Item> {
    let mut items = Vec::new();
    let mut cursor = None;
    loop {
        let page = adapter.list_items(source, cursor).await.unwrap();
        items.extend(page.items);
        cursor = page.cursor;
        if cursor.is_none() {
            return items;
        }
    }
}

fn completed(completed: bool) -> State {
    State {
        fields: vec![FieldValue::completed(completed)],
        revision: None,
    }
}

#[tokio::test]
async fn offers_film_and_show_libraries_as_sources() {
    let server = MockServer::start().await;
    mount_sections(&server).await;

    let adapter = open(&server).await.unwrap();
    let sources = adapter.discover_sources().await.unwrap();
    let sources: Vec<_> = sources
        .iter()
        .map(|source| (source.key.as_str(), source.display_name.as_str()))
        .collect();
    assert_eq!(sources, [("1", "Films"), ("2", "Shows")]);
}

#[tokio::test]
async fn lists_films_across_pages() {
    let server = MockServer::start().await;
    mount_sections(&server).await;
    let paprika = json!({ "ratingKey": "10", "type": "movie", "title": "Paprika", "viewCount": 2, "Guid": [
        { "id": "imdb://tt0851578" }, { "id": "tmdb://4977" }, { "id": "local://10" },
    ] });
    let video = json!({ "ratingKey": "11", "type": "movie", "title": "Home video" });
    for (start, movie) in [("0", paprika), ("1", video)] {
        let page = json!({ "totalSize": 2, "Metadata": [movie] });
        mount_page(&server, 1, "1", start, page).await;
    }

    let adapter = open(&server).await.unwrap();
    let items = list(&adapter, "1").await;
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].title, "Paprika");
    assert_eq!(
        items[0].addresses,
        [
            ContentAddress::reference("com.imdb://title/tt0851578"),
            ContentAddress::reference("org.themoviedb://movie/4977")
        ]
    );
    assert_eq!(items[0].state, Some(completed(true)));
    assert!(items[1].addresses.is_empty());
    assert_eq!(items[1].state, Some(completed(false)));
}

#[tokio::test]
async fn lists_shows_with_their_seasons_and_episodes() {
    let server = MockServer::start().await;
    mount_sections(&server).await;
    let show = json!({ "ratingKey": "20", "type": "show", "title": "Mononoke", "Guid": [{ "id": "tvdb://80644" }] });
    let season = json!({ "ratingKey": "21", "parentRatingKey": "20", "type": "season", "title": "Season 1", "index": 1 });
    let episode = json!({
        "ratingKey": "22", "parentRatingKey": "21", "grandparentRatingKey": "20",
        "type": "episode", "title": "Zashiki-warashi", "parentIndex": 1, "index": 1, "viewCount": 1,
    });
    for (media_type, metadata) in [("2", &show), ("3", &season), ("4", &episode)] {
        let page = json!({ "totalSize": 1, "Metadata": [metadata] });
        mount_page(&server, 2, media_type, "0", page).await;
    }
    Mock::given(path("/library/metadata/20"))
        .respond_with(reply(json!({ "Metadata": [show] })))
        .expect(1)
        .mount(&server)
        .await;

    let adapter = open(&server).await.unwrap();
    let [show, season, episode] = list(&adapter, "2").await.try_into().unwrap();
    assert_eq!(
        show.addresses,
        [ContentAddress::reference("com.thetvdb://series/80644")]
    );
    assert_eq!((show.state, season.state), (None, None));
    assert_eq!(season.parent, Some(show.key));
    assert_eq!(episode.parent, Some(season.key));
    assert_eq!(
        episode.addresses,
        [ContentAddress::selection(
            "com.thetvdb://series/80644 :: episode(season=1, episode=1)"
        )]
    );
    assert_eq!(episode.state, Some(completed(true)));
}

#[tokio::test]
async fn marks_a_film_as_watched() {
    let server = MockServer::start().await;
    mount_sections(&server).await;
    Mock::given(path("/:/scrobble"))
        .and(query_param("key", "10"))
        .and(query_param("identifier", "com.plexapp.plugins.library"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    for (views, times) in [(0, 1), (1, 10)] {
        let film =
            json!({ "ratingKey": "10", "type": "movie", "title": "Paprika", "viewCount": views });
        Mock::given(path("/library/metadata/10"))
            .respond_with(reply(json!({ "Metadata": [film] })))
            .up_to_n_times(times)
            .mount(&server)
            .await;
    }

    let adapter = open(&server).await.unwrap();
    let write = |fields| Write {
        item: "10".to_owned(),
        fields,
        expected_revision: None,
    };
    let watched = write(vec![FieldValue::completed(true)]);
    let result = adapter.write("1", watched.clone()).await.unwrap();
    let Some(Outcome::Applied(item)) = result.outcome else {
        panic!("the film was not marked");
    };
    assert_eq!(item.state, Some(completed(true)));
    let result = adapter.write("1", watched).await.unwrap();
    assert!(matches!(result.outcome, Some(Outcome::Unchanged(_))));

    let progress = write(vec![FieldValue::progress("episode", 1)]);
    let error = adapter.write("1", progress).await.unwrap_err();
    assert_eq!(error.kind, FailureKind::Unsupported);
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
