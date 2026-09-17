use serde_json::json;
use trakkin_provider_plex::PlexAdapter;
use trakkin_provider_sdk::{
    control::{ProviderControl, model::*},
    library::{ContentAddress, FieldValue, LibraryProvider, Write, write_result},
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
async fn interrupted_mutation_reports_uncertainty_without_replaying_the_call() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/library/metadata/3"))
        .and(header("x-plex-token", "fixture"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"MediaContainer":{"Metadata":[{
                "ratingKey": "3", "librarySectionID": "1", "type": "movie", "title": "Film",
                "viewCount": 0
            }]}}),
        ))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/:/scrobble"))
        .and(query_param("key", "3"))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&server)
        .await;
    let adapter = open(&server, json!({"key":"1","title":"Films","type":"movie"})).await;
    let source = Key::new("plex", "library:1");
    let write = Write {
        item: "3".into(),
        fields: vec![FieldValue::completed(true)],
        expected_revision: None,
    };
    let batch = adapter.write(source, vec![write]).await.unwrap();
    assert!(matches!(
        batch.results[0].outcome,
        Some(write_result::Outcome::Uncertain(_))
    ));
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
    let shows = adapter.list_items(source.clone(), None, 50).await.unwrap();
    let seasons = adapter
        .list_items(source.clone(), shows.cursor, 50)
        .await
        .unwrap();
    let episodes = adapter
        .list_items(source.clone(), seasons.cursor, 50)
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
