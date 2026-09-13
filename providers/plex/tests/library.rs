use serde_json::json;
use trakkin_provider_plex::PlexAdapter;
use trakkin_provider_sdk::{
    control::{ProviderControl, model::*},
    library::{ContentAddress, FieldValue, LibraryProvider, Write, write_result::Outcome},
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, method, path, query_param},
};

async fn open(server: &MockServer, section: serde_json::Value) -> PlexAdapter {
    for (url, data) in [
        (
            "/",
            json!({"machineIdentifier":"example","friendlyName":"Example"}),
        ),
        ("/library/sections/all", json!({"Directory":[section]})),
    ] {
        Mock::given(method("GET"))
            .and(path(url))
            .and(header("x-plex-token", "fixture"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"MediaContainer":data})))
            .expect(1)
            .mount(server)
            .await;
    }
    let adapter = PlexAdapter::new("fixture");
    adapter
        .open_connection(ConnectionConfiguration {
            settings: vec![ConfigurationValue {
                key: "server_url".into(),
                value: ScalarValue::Text(server.uri()),
            }],
            secrets: vec![SecretValue {
                key: "token".into(),
                value: b"fixture".to_vec(),
            }],
        })
        .await
        .unwrap();
    adapter
}

#[tokio::test]
async fn marks_a_film_as_watched() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/:/scrobble"))
        .and(query_param("key", "10"))
        .and(query_param("identifier", "com.plexapp.plugins.library"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    for (views, times) in [(0, 1), (1, 10)] {
        let film = json!({"ratingKey":"10","type":"movie","title":"Paprika","viewCount":views});
        Mock::given(method("GET"))
            .and(path("/library/metadata/10"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"MediaContainer":{"Metadata":[film]}})),
            )
            .up_to_n_times(times)
            .mount(&server)
            .await;
    }

    let adapter = open(&server, json!({"key":"1","title":"Films","type":"movie"})).await;
    let source = Key::new("plex", "library:1");
    let write = |fields| Write {
        item: "10".to_owned(),
        fields,
        expected_revision: None,
    };
    let watched = write(vec![FieldValue::completed(true)]);
    let result = adapter
        .write(source.clone(), watched.clone())
        .await
        .unwrap();
    let Some(Outcome::Applied(item)) = result.outcome else {
        panic!("the film was not marked");
    };
    assert_eq!(item.state.unwrap().fields, [FieldValue::completed(true)]);
    let result = adapter.write(source.clone(), watched).await.unwrap();
    assert!(matches!(result.outcome, Some(Outcome::Unchanged(_))));

    let progress = write(vec![FieldValue::progress("episode", 1)]);
    let error = adapter.write(source, progress).await.unwrap_err();
    assert_eq!(error.kind, FailureKind::Unsupported);
}

#[tokio::test]
async fn reads_sparse_episodes_without_fetching_a_season_roster() {
    let server = MockServer::start().await;
    for (kind, items) in [
        (
            "2",
            vec![json!({"ratingKey":"1","type":"show","title":"Show"})],
        ),
        (
            "3",
            vec![json!({"ratingKey":"2","type":"season","title":"Season","parentRatingKey":"1"})],
        ),
        (
            "4",
            vec![
                json!({"ratingKey":"3","type":"episode","title":"First","index":1,"parentIndex":1,"parentRatingKey":"2","grandparentRatingKey":"1","viewCount":1}),
                json!({"ratingKey":"5","type":"episode","title":"Third","index":3,"parentIndex":1,"parentRatingKey":"2","grandparentRatingKey":"1","viewCount":1}),
            ],
        ),
    ] {
        Mock::given(method("GET"))
            .and(path("/library/sections/1/all"))
            .and(query_param("type", kind))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"MediaContainer":{"totalSize":items.len(),"Metadata":items}}),
            ))
            .expect(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/library/metadata/1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"MediaContainer":{
            "Metadata":[{"ratingKey":"1","type":"show","title":"Show","Guid":[{"id":"tvdb://3"}]}]
        }})))
        .expect(1)
        .mount(&server)
        .await;
    let adapter = open(&server, json!({"key":"1","title":"Shows","type":"show"})).await;
    let source = Key::new("plex", "library:1");
    let shows = adapter.list_items(source.clone(), None).await.unwrap();
    let seasons = adapter
        .list_items(source.clone(), shows.cursor)
        .await
        .unwrap();
    let episodes = adapter
        .list_items(source.clone(), seasons.cursor)
        .await
        .unwrap();
    for items in [&shows.items, &seasons.items] {
        assert_eq!(items[0].state, None);
    }
    assert_eq!(
        episodes.items[1].addresses,
        [ContentAddress::selection(
            "com.thetvdb://series/3 :: episode(season=1, episode=3)"
        )]
    );
    assert_eq!(episodes.items[1].order, [3]);
    let fields = &episodes.items[1].state.as_ref().unwrap().fields;
    assert_eq!(*fields, [FieldValue::completed(true)]);
}
