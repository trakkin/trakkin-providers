use serde_json::json;
use trakkin_provider_plex::PlexAdapter;
use trakkin_provider_sdk::{
    control::{ProviderControl, model::*},
    library::{
        ContentAddress, Field, Item, LibraryProvider, content_address, field, item_result, value,
    },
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
            credentials: Credentials::for_testing(vec![SecretValue {
                key: "token".into(),
                value: b"fixture".to_vec(),
            }]),
        })
        .await
        .unwrap();
    adapter
}

#[tokio::test]
async fn interrupted_mutation_reports_uncertainty_without_replaying_the_call() {
    use trakkin_provider_sdk::library::{FieldValue, Write, field, write_result};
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
        .expect(2)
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
    let done = FieldValue::new(field::Kind::Completed(()), value::Kind::Flag(true));
    let write = Write {
        operation: trakkin_provider_sdk::library::Operation::Update as i32,
        item: "3".into(),
        fields: vec![done.clone()],
        ..Default::default()
    };
    let batch = adapter.write(source.clone(), vec![write]).await.unwrap();
    assert!(matches!(
        batch.results[0].outcome,
        Some(write_result::Outcome::Uncertain(_))
    ));
    let profile = adapter.describe(source.clone()).await.unwrap();
    let observed = adapter.get_items(source, vec!["3".into()]).await.unwrap();
    let Some(item_result::Outcome::Found(item)) = &observed.items[0].outcome else {
        panic!("missing item after mutation")
    };
    assert_eq!(item.capability_profile, profile.capability_profiles[0].id);
    let fields = &item.state.as_ref().unwrap().fields;
    assert!(
        !fields
            .iter()
            .any(|field| field.field == done.field && field.value == done.value)
    );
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
                json!({"ratingKey":"3","type":"episode","title":"First","index":1,"parentRatingKey":"2","viewCount":1,"Guid":[{"id":"tvdb://31"}]}),
                json!({"ratingKey":"5","type":"episode","title":"Third","index":3,"parentRatingKey":"2","viewCount":1,"Guid":[{"id":"tvdb://33"}]}),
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
        .and(path("/library/metadata/5"))
        .respond_with(ResponseTemplate::new(503))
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
    assert!(episodes.complete);
    let profile = adapter.describe(source.clone()).await.unwrap();
    assert_eq!(profile.capability_profiles.len(), 2);
    assert_eq!(
        shows.items[0].capability_profile,
        seasons.items[0].capability_profile
    );
    assert_ne!(
        shows.items[0].capability_profile,
        episodes.items[0].capability_profile
    );
    for (item, playable) in [
        (&shows.items[0], false),
        (&seasons.items[0], false),
        (&episodes.items[0], true),
    ] {
        let capabilities = profile
            .capability_profiles
            .iter()
            .find(|p| p.id == item.capability_profile)
            .unwrap();
        let completed = Some(Field::new(field::Kind::Completed(())));
        assert_eq!(
            capabilities.fields.iter().any(|f| f.field == completed),
            playable
        );
    }
    assert_eq!(
        episodes.items[1].addresses,
        [
            ContentAddress::reference("dev.trakkin.plex://server/example/item/5"),
            ContentAddress::selection(
                "\"dev.trakkin.plex://server/example/item/2\" :: episode(episode=3)"
            ),
        ]
    );
    assert_eq!(alternates(&episodes.items[1]), ["com.thetvdb://episode/33"]);
    assert_eq!(episodes.items[1].order, [3]);
    assert!(
        episodes.items[1]
            .state
            .as_ref()
            .unwrap()
            .fields
            .iter()
            .any(|field| field
                .value
                .as_ref()
                .is_some_and(|value| value.kind == Some(value::Kind::Flag(true))))
    );
    let results = adapter.get_items(source, vec!["5".into()]).await.unwrap();
    assert!(matches!(
        results.items[0].outcome,
        Some(item_result::Outcome::Unavailable(_))
    ));
}

fn alternates(item: &Item) -> Vec<&str> {
    use content_address::Location;
    item.alternates
        .iter()
        .filter_map(|address| match &address.location {
            Some(Location::Reference(text) | Location::Selection(text)) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}
