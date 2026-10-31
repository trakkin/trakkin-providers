use serde_json::{Value as Json, json};
use trakkin_provider_myanimelist::MyAnimeListAdapter;
use trakkin_provider_sdk::{
    common::CalendarDate,
    control::{ProviderControl, model::*},
    library::{
        self, ContentAddress, FieldValue, LibraryProvider, Observation, Status, field, item_result,
        moment, value,
    },
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, method, path, query_param, query_param_contains},
};

async fn open(server: &MockServer) -> MyAnimeListAdapter {
    Mock::given(method("GET"))
        .and(path("/v2/users/@me"))
        .and(header("authorization", "Bearer test"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":1,"name":"Owner"})))
        .expect(1)
        .mount(server)
        .await;
    let adapter = MyAnimeListAdapter::with_endpoint(&server.uri()).unwrap();
    adapter
        .open_connection(ConnectionConfiguration {
            settings: Vec::new(),
            credentials: Credentials::for_testing(vec![SecretValue {
                key: "access_token".into(),
                value: b"test".to_vec(),
            }]),
        })
        .await
        .unwrap();
    adapter
}

fn source(kind: &str) -> Key {
    Key::new("myanimelist", format!("{kind}:1"))
}

fn progress(axis: &str, count: u32) -> FieldValue {
    FieldValue::new(
        field::Kind::Progress(axis.into()),
        value::Kind::Count(count),
    )
}

fn status(status: Status) -> FieldValue {
    FieldValue::new(field::Kind::Status(()), value::Kind::Status(status as i32))
}

fn rating(score: &str) -> FieldValue {
    FieldValue::new(field::Kind::Rating(()), value::Kind::Rating(score.into()))
}

fn completions(total: u32) -> FieldValue {
    FieldValue::new(field::Kind::Completions(()), value::Kind::Count(total))
}

fn clear_rating() -> FieldValue {
    FieldValue::clear(field::Kind::Rating(()))
}

async fn media(server: &MockServer, kind: &str, id: u32, body: Json) {
    Mock::given(method("GET"))
        .and(path(format!("/v2/{kind}/{id}")))
        .and(header("authorization", "Bearer test"))
        .and(query_param_contains("fields", "my_list_status{"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

#[tokio::test]
async fn anime_pages_are_bound_to_the_source_and_map_native_progress_and_dates() {
    let server = MockServer::start().await;
    let adapter = open(&server).await;
    let source = source("anime");
    let profile = adapter.describe(source.clone()).await.unwrap();
    assert_eq!(profile.lookup_namespaces, ["net.myanimelist"]);
    assert_eq!(profile.identity_namespaces, ["net.myanimelist"]);
    let [capabilities] = profile.capability_profiles.as_slice() else {
        panic!("expected one list profile")
    };
    let fields = &capabilities.fields;
    let scale = fields.iter().find_map(|f| f.scale.as_ref()).unwrap();
    assert!(scale.valid() && scale.minimum_exclusive);
    assert_eq!(scale.maximum, "10");
    assert!(fields.iter().any(|f| {
        f.list
            .as_ref()
            .is_some_and(|list| list.semantic.as_deref() == Some("planned"))
    }));
    let tracked = json!({
        "node": {
            "id": 23, "title": "Series", "status": "finished_airing",
            "num_episodes": 12
        },
        "list_status": {
            "status": "watching", "score": 7, "num_watched_episodes": 3, "comments": "Pick up here",
            "is_rewatching": false, "num_times_rewatched": 0,
            "start_date": "2024-02-29", "finish_date": "2025-04"
        }
    });
    let repeating = json!({
        "node": {"id": 24, "title": "Repeat"},
        "list_status": {
            "status": "completed", "score": 0, "is_rewatching": true,
            "num_episodes_watched": 1, "num_times_rewatched": 2
        }
    });
    for (offset, page) in [
        (
            "0",
            json!({"data": [tracked], "paging": {"next": "https://other.example/?offset=50"}}),
        ),
        ("1", json!({"data": [repeating], "paging": {}})),
    ] {
        Mock::given(method("GET"))
            .and(path("/v2/users/@me/animelist"))
            .and(header("authorization", "Bearer test"))
            .and(query_param("offset", offset))
            .and(query_param("limit", "1"))
            .and(query_param("nsfw", "true"))
            .and(query_param_contains("fields", "list_status{"))
            .and(query_param_contains("fields", "num_times_rewatched"))
            .respond_with(ResponseTemplate::new(200).set_body_json(page))
            .expect(1)
            .mount(&server)
            .await;
    }
    let page = adapter.list_items(source.clone(), None, 1).await.unwrap();
    assert!(!page.complete);
    let item = &page.items[0];
    assert_eq!(item.title, "Series");
    assert_eq!(
        item.addresses,
        [
            ContentAddress::reference("net.myanimelist://anime/23"),
            ContentAddress::counter("net.myanimelist://anime/23", "episode", "episode")
        ]
    );
    assert_eq!(item.extents[0].count, 12);
    assert!(item.extents[0].complete);
    assert_eq!(item.capability_profile, capabilities.id);
    let state = item.state.as_ref().unwrap();
    assert!(state.tracked && state.revision.is_some());
    assert!(
        state
            .fields
            .contains(&Observation::membership("tracked", true))
    );
    assert!(
        state
            .fields
            .contains(&Observation::membership("planned", false))
    );
    for field in [
        FieldValue::new(
            field::Kind::Note(()),
            value::Kind::Text("Pick up here".into()),
        ),
        progress("episode", 3),
        status(Status::Active),
        rating("7"),
        FieldValue::new(
            field::Kind::Started(()),
            value::Kind::Moment(library::Moment {
                kind: Some(moment::Kind::Date(CalendarDate::new(2024, 2, 29).unwrap())),
            }),
        ),
    ] {
        assert!(state.fields.iter().any(|value| value.confirms(&field)));
    }
    assert!(
        adapter
            .list_items(Key::new("myanimelist", "manga:1"), page.cursor.clone(), 1)
            .await
            .is_err()
    );
    assert!(
        adapter
            .list_items(source.clone(), page.cursor.clone(), 2)
            .await
            .is_err()
    );
    let page = adapter.list_items(source, page.cursor, 1).await.unwrap();
    assert!(page.complete && page.cursor.is_none());
    let repeat = &page.items[0];
    assert!(repeat.addresses.iter().any(|address| matches!(&address.location, Some(trakkin_provider_sdk::library::content_address::Location::Counter(counter)) if counter.field == "episode")));
    let fields = &repeat.state.as_ref().unwrap().fields;
    for field in [
        progress("episode", 1),
        status(Status::Repeating),
        clear_rating(),
        completions(3),
    ] {
        assert!(fields.iter().any(|value| value.confirms(&field)));
    }
}

#[tokio::test]
async fn manga_reads_and_lookups_keep_namespaces_and_results_distinct() {
    let server = MockServer::start().await;
    let adapter = open(&server).await;
    let entry = json!({
        "node": {
            "id": 23, "title": "Ongoing", "status": "currently_publishing",
            "num_chapters": 100, "num_volumes": 0
        },
        "list_status": {
            "status": "reading", "num_chapters_read": 11, "num_volumes_read": 2, "is_rereading": false
        }
    });
    Mock::given(method("GET"))
        .and(path("/v2/users/@me/mangalist"))
        .and(query_param_contains("fields", "num_times_reread"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"data": [entry], "paging": {}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let page = adapter.list_items(source("manga"), None, 50).await.unwrap();
    let item = &page.items[0];
    let profile = adapter.describe(source("manga")).await.unwrap();
    assert_eq!(item.capability_profile, profile.capability_profiles[0].id);
    let reference = "net.myanimelist://manga/23";
    for (name, count) in [("chapter", 11), ("volume", 2)] {
        assert!(
            item.addresses
                .contains(&ContentAddress::counter(reference, name, name))
        );
        assert!(
            item.extents
                .iter()
                .any(|e| e.axis == name && e.count == count && !e.complete)
        );
        assert!(
            item.state
                .as_ref()
                .unwrap()
                .fields
                .iter()
                .any(|v| v.confirms(&progress(name, count)))
        );
    }
    let untracked = json!({
        "id": 24, "title": "Not tracked", "status": "finished", "num_chapters": 30, "num_volumes": 3
    });
    media(&server, "manga", 24, untracked).await;
    media(&server, "manga", 25, json!({"id":26,"title":"Wrong ID"})).await;
    let matches = adapter
        .lookup(
            source("manga"),
            vec![
                "net.myanimelist://anime/24".into(),
                "net.myanimelist://manga/24".into(),
            ],
        )
        .await
        .unwrap()
        .matches;
    assert!(matches[0].failure.is_some());
    let target = &matches[1].items[0];
    assert_eq!(target.capability_profile, item.capability_profile);
    assert!(!target.state.as_ref().unwrap().tracked);
    assert_eq!(target.extents.len(), 2);
    assert!(target.extents.iter().all(|e| e.complete));
    let results = adapter
        .get_items(
            source("manga"),
            ["24", "25", "99", "024"]
                .into_iter()
                .map(String::from)
                .collect(),
        )
        .await
        .unwrap()
        .items;
    assert!(matches!(
        results[0].outcome,
        Some(item_result::Outcome::Found(_))
    ));
    assert!(matches!(
        results[1].outcome,
        Some(item_result::Outcome::Unavailable(_))
    ));
    assert!(matches!(
        results[2].outcome,
        Some(item_result::Outcome::Absent(()))
    ));
    assert!(matches!(
        results[3].outcome,
        Some(item_result::Outcome::Unavailable(_))
    ));
    assert!(
        adapter
            .describe(Key::new("myanimelist", "anime:2"))
            .await
            .is_err()
    );
}
