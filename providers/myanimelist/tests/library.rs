use std::time::Duration;

use serde_json::{Value as Json, json};
use trakkin_provider_myanimelist::MyAnimeListAdapter;
use trakkin_provider_sdk::{
    common::CalendarDate,
    control::{ProviderControl, model::*},
    library::{
        self, Artwork, ContentAddress, FieldValue, LibraryProvider, Observation, Status, Write,
        field, item_result, moment, value, write_result::Outcome,
    },
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_string, header, method, path, query_param, query_param_contains},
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

async fn rated_series(server: &MockServer, score: u32) {
    media(
        server,
        "anime",
        7,
        json!({
            "id":7,"title":"Series","my_list_status":{"status":"watching","score":score}
        }),
    )
    .await;
}

async fn write(adapter: &MyAnimeListAdapter, kind: &str, write: Write) -> Outcome {
    adapter
        .write(source(kind), vec![write])
        .await
        .unwrap()
        .results
        .pop()
        .unwrap()
        .outcome
        .unwrap()
}

#[tokio::test]
async fn anime_pages_are_bound_to_the_source_and_map_native_progress_and_dates() {
    let server = MockServer::start().await;
    let adapter = open(&server).await;
    let source = source("anime");
    let profile = adapter.describe(source.clone()).await.unwrap();
    assert_eq!(profile.lookup_namespaces, ["net.myanimelist"]);
    assert_eq!(profile.identity_namespaces, ["net.myanimelist"]);
    assert!(!profile.list_events && !profile.write_events);
    assert_eq!(profile.maximum_writes, 1);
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
            && !f.writable
    }));
    let tracked = json!({
        "node": {
            "id": 23, "title": "Series", "media_type": "tv", "status": "finished_airing",
            "num_episodes": 12, "start_date": "2020-04", "genres": [{"name": "Drama"}],
            "main_picture": {"large": "https://cdn.myanimelist.net/images/anime/2.jpg"}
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
    assert_eq!(
        item.artwork,
        Some(Artwork {
            portrait: Some("https://cdn.myanimelist.net/images/anime/2.jpg".into()),
            ..Default::default()
        })
    );
    assert_eq!(item.capability_profile, capabilities.id);
    assert_eq!(
        item.metadata["type"].values[0].value,
        Some(ScalarValue::Text("anime".into()))
    );
    assert_eq!(
        item.metadata["format"].values[0].value,
        Some(ScalarValue::Text("tv".into()))
    );
    assert_eq!(
        item.metadata["year"].values[0].value,
        Some(ScalarValue::Integer(2020))
    );
    assert!(item.metadata.contains_key("genres"));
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
    assert_eq!(
        item.metadata["type"].values[0].value,
        Some(ScalarValue::Text("manga".into()))
    );
    assert!(!item.metadata.contains_key("format"));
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

#[tokio::test]
async fn creating_anime_requires_permission_and_a_current_revision() {
    let server = MockServer::start().await;
    let adapter = open(&server).await;
    media(
        &server,
        "anime",
        42,
        json!({"id":42,"title":"New","num_episodes":12,"status":"finished_airing"}),
    )
    .await;
    Mock::given(method("PUT"))
        .and(path("/v2/anime/42/my_list_status"))
        .and(header("authorization", "Bearer test"))
        .and(header("content-type", "application/x-www-form-urlencoded"))
        .and(body_string(
            "num_watched_episodes=3&score=8&status=watching",
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"status":"watching","score":8,"num_episodes_watched":3})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let mut request = Write {
        operation: trakkin_provider_sdk::library::Operation::Update as i32,
        item: "42".into(),
        expected_revision: Some("absent".into()),
        fields: vec![progress("episode", 3), rating("8")],
        ..Default::default()
    };
    assert!(matches!(
        write(&adapter, "anime", request.clone()).await,
        Outcome::Rejected(_)
    ));
    request.operation = trakkin_provider_sdk::library::Operation::Create as i32;
    let stale = Write {
        operation: trakkin_provider_sdk::library::Operation::Update as i32,
        expected_revision: Some("old".into()),
        ..request.clone()
    };
    assert!(matches!(
        write(&adapter, "anime", stale).await,
        Outcome::Conflicted(_)
    ));
    for invalid in [
        FieldValue::new(
            field::Kind::Membership("tracked".into()),
            value::Kind::Flag(false),
        ),
        FieldValue::new(
            field::Kind::Membership("planned".into()),
            value::Kind::Flag(true),
        ),
        progress("episode", 13),
        progress("volume", 1),
        rating("0"),
        rating("1.5"),
        rating("11"),
        completions(0),
        completions(1),
    ] {
        let invalid = Write {
            operation: trakkin_provider_sdk::library::Operation::Update as i32,
            fields: vec![invalid],
            ..request.clone()
        };
        assert!(matches!(
            write(&adapter, "anime", invalid).await,
            Outcome::Rejected(_)
        ));
    }
    let Outcome::Applied(item) = write(&adapter, "anime", request).await else {
        panic!()
    };
    let state = item.state.unwrap();
    assert!(
        state.tracked
            && state
                .fields
                .iter()
                .any(|v| v.confirms(&progress("episode", 3)))
    );
    assert_ne!(state.revision.as_deref(), Some("absent"));
}

#[tokio::test]
async fn manga_sends_only_changed_fields_and_converts_total_completions() {
    let server = MockServer::start().await;
    let adapter = open(&server).await;
    let before = json!({
        "status": "completed", "num_chapters_read": 7, "num_volumes_read": 1,
        "is_rereading": true, "num_times_reread": 0, "score": 9
    });
    let after = json!({
        "status": "completed", "num_chapters_read": 7, "num_volumes_read": 2,
        "is_rereading": false, "num_times_reread": 1, "score": 0
    });
    media(
        &server,
        "manga",
        4,
        json!({"id": 4, "title": "Series", "my_list_status": before}),
    )
    .await;
    Mock::given(method("PUT"))
        .and(path("/v2/manga/4/my_list_status"))
        .and(body_string(
            "num_volumes_read=2&score=0&num_times_reread=1&status=completed&is_rereading=false",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(after))
        .expect(1)
        .mount(&server)
        .await;
    let mut request = Write {
        operation: trakkin_provider_sdk::library::Operation::Update as i32,
        item: "4".into(),
        fields: vec![progress("chapter", 7)],
        ..Default::default()
    };
    let Outcome::Unchanged(unchanged) = write(&adapter, "manga", request.clone()).await else {
        panic!()
    };
    request.expected_revision = unchanged.state.unwrap().revision;
    request.fields.extend([
        progress("volume", 2),
        clear_rating(),
        completions(2),
        status(Status::Completed),
    ]);
    let Outcome::Applied(item) = write(&adapter, "manga", request).await else {
        panic!()
    };
    assert_eq!(item.addresses.len(), 3);
    assert_eq!(item.capability_profile, unchanged.capability_profile);
    assert!(
        item.state
            .unwrap()
            .fields
            .iter()
            .any(|v| v.confirms(&completions(2)))
    );
}

#[tokio::test]
async fn equivalent_ratings_are_noops_and_changed_ratings_use_native_integers() {
    let server = MockServer::start().await;
    let adapter = open(&server).await;
    rated_series(&server, 8).await;
    Mock::given(method("PUT"))
        .and(path("/v2/anime/7/my_list_status"))
        .and(body_string("score=9"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"status":"watching","score":9})),
        )
        .expect(1)
        .mount(&server)
        .await;
    for score in ["8.0", "9.00"] {
        let request = Write {
            operation: trakkin_provider_sdk::library::Operation::Update as i32,
            item: "7".into(),
            fields: vec![rating(score)],
            ..Default::default()
        };
        let outcome = write(&adapter, "anime", request).await;
        if score == "8.0" {
            assert!(matches!(outcome, Outcome::Unchanged(_)), "{outcome:?}");
        } else {
            assert!(matches!(outcome, Outcome::Applied(_)), "{outcome:?}");
        }
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 4);
}

#[tokio::test]
async fn refreshing_during_a_write_rechecks_the_original_revision_before_retrying() {
    for (observed, should_retry) in [(3, true), (5, false)] {
        let server = MockServer::start().await;
        Mock::given(path("/v2/users/@me"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":1,"name":"Owner"})))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(path("/v1/oauth2/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token":"renewed", "refresh_token":"next"
            })))
            .expect(1)
            .mount(&server)
            .await;
        for (token, count) in [("original", 3), ("renewed", observed)] {
            let current = json!({
                "id":7, "title":"Series",
                "my_list_status":{"status":"watching", "num_episodes_watched":count}
            });
            Mock::given(method("GET"))
                .and(path("/v2/anime/7"))
                .and(header("authorization", format!("Bearer {token}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(current))
                .expect(1)
                .mount(&server)
                .await;
        }
        Mock::given(method("PUT"))
            .and(header("authorization", "Bearer original"))
            .respond_with(ResponseTemplate::new(401))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(header("authorization", "Bearer renewed"))
            .and(body_string("num_watched_episodes=4"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "status":"watching", "num_episodes_watched":4
            })))
            .expect(u64::from(should_retry))
            .mount(&server)
            .await;
        let adapter = MyAnimeListAdapter::with_endpoint(&server.uri()).unwrap();
        let secrets = [("access_token", "original"), ("refresh_token", "refresh")]
            .into_iter()
            .map(|(key, token)| SecretValue {
                key: key.into(),
                value: token.as_bytes().to_vec(),
            })
            .collect();
        let credentials = Credentials::for_testing(secrets);
        adapter
            .open_connection(ConnectionConfiguration {
                settings: vec![],
                credentials: credentials.clone(),
            })
            .await
            .unwrap();
        let request = Write {
            operation: trakkin_provider_sdk::library::Operation::Update as i32,
            item: "7".into(),
            fields: vec![progress("episode", 4)],
            ..Default::default()
        };
        let outcome = write(&adapter, "anime", request).await;
        if should_retry {
            assert!(matches!(outcome, Outcome::Applied(_)), "{outcome:?}");
        } else {
            let Outcome::Conflicted(item) = outcome else {
                panic!("{outcome:?}")
            };
            assert!(
                item.state
                    .unwrap()
                    .fields
                    .iter()
                    .any(|v| v.confirms(&progress("episode", observed)))
            );
        }
        let saved = credentials.current();
        assert_eq!(saved.revision, 1);
        assert_eq!(
            saved.values,
            vec![
                SecretValue {
                    key: "access_token".into(),
                    value: b"renewed".to_vec()
                },
                SecretValue {
                    key: "refresh_token".into(),
                    value: b"next".to_vec()
                }
            ]
        );
        adapter.discover_sources().await.unwrap();
        assert_eq!(credentials.current(), saved);
    }
}

#[tokio::test]
async fn insufficient_rpc_budget_rejects_the_write_before_dispatch() {
    use std::sync::Arc;

    use trakkin_provider_sdk::{
        LaunchToken, library::library_service_server::LibraryServiceServer,
    };

    let server = MockServer::start().await;
    let adapter = open(&server).await;
    rated_series(&server, 6).await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;
    let service = LibraryServiceServer::new(library::Service::new(Arc::new(adapter)));
    let mut client = library::Client::new(
        service,
        LaunchToken::new("fixture").unwrap(),
        Duration::from_secs(1),
    );
    let request = Write {
        operation: trakkin_provider_sdk::library::Operation::Update as i32,
        item: "7".into(),
        fields: vec![rating("7")],
        operation_id: "budget".into(),
        ..Default::default()
    };
    let response = client
        .write(source("anime"), "probe", vec![request])
        .await
        .unwrap();
    let Some(Outcome::Rejected(failure)) = &response.results[0].outcome else {
        panic!("{response:?}")
    };
    assert_eq!(failure.code, "deadline");
}

#[tokio::test]
async fn unconfirmed_writes_are_uncertain_and_quota_holds_block_further_requests() {
    let server = MockServer::start().await;
    let adapter = open(&server).await;
    rated_series(&server, 6).await;
    let request = Write {
        operation: trakkin_provider_sdk::library::Operation::Update as i32,
        item: "7".into(),
        fields: vec![rating("7")],
        ..Default::default()
    };
    for response in [
        ResponseTemplate::new(503),
        ResponseTemplate::new(200).set_body_json(json!({"status":"watching","score":6})),
        ResponseTemplate::new(429).insert_header("retry-after", "55"),
    ] {
        Mock::given(method("PUT"))
            .and(path("/v2/anime/7/my_list_status"))
            .and(body_string("score=7"))
            .respond_with(response)
            .expect(1)
            .up_to_n_times(1)
            .mount(&server)
            .await;
    }
    for _ in 0..2 {
        assert!(matches!(
            write(&adapter, "anime", request.clone()).await,
            Outcome::Uncertain(_)
        ));
    }
    assert!(matches!(
        write(&adapter, "anime", request).await,
        Outcome::Rejected(_)
    ));
    let failure = adapter
        .list_items(source("anime"), None, 1)
        .await
        .unwrap_err();
    assert_eq!(failure.kind, FailureKind::RateLimited);
    assert!(failure.retry.delay().unwrap() > Duration::from_secs(50));
    assert_eq!(server.received_requests().await.unwrap().len(), 7);
}

#[tokio::test]
async fn scans_reject_duplicate_or_stalled_pages_instead_of_completing() {
    let server = MockServer::start().await;
    let adapter = open(&server).await;
    let entry = json!({"node":{"id":3,"title":"Series"},"list_status":{"status":"on_hold"}});
    for data in [
        json!([]),
        json!([entry, entry]),
        json!([entry]),
        json!([entry]),
    ] {
        let page = json!({
            "data": data,
            "paging": {"next": "https://api.myanimelist.net/v2/users/@me/animelist?offset=1"}
        });
        Mock::given(method("GET"))
            .and(path("/v2/users/@me/animelist"))
            .respond_with(ResponseTemplate::new(200).set_body_json(page))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
    }
    for _ in 0..2 {
        assert_eq!(
            adapter
                .list_items(source("anime"), None, 2)
                .await
                .unwrap_err()
                .kind,
            FailureKind::InvalidData
        );
    }
    let page = adapter.list_items(source("anime"), None, 2).await.unwrap();
    assert_eq!(
        adapter
            .list_items(source("anime"), page.cursor, 2)
            .await
            .unwrap_err()
            .kind,
        FailureKind::InvalidData
    );
}

#[tokio::test]
async fn removal_requires_matching_revision_and_untracked_readback() {
    let server = MockServer::start().await;
    let adapter = open(&server).await;
    Mock::given(method("GET"))
        .and(path("/v2/anime/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"id":7,"title":"Series","my_list_status":{"status":"watching","score":8}}),
        ))
        .up_to_n_times(2)
        .expect(2)
        .mount(&server)
        .await;
    media(&server, "anime", 7, json!({"id":7,"title":"Series"})).await;
    Mock::given(method("DELETE"))
        .and(path("/v2/anime/7/my_list_status"))
        .and(header("authorization", "Bearer test"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let mut request = Write {
        item: "7".into(),
        operation: library::Operation::Remove as i32,
        expected_revision: Some("stale".into()),
        ..Default::default()
    };
    let Outcome::Conflicted(current) = write(&adapter, "anime", request.clone()).await else {
        panic!("Expected the current revision")
    };
    request.expected_revision = current.state.unwrap().revision;
    let Outcome::Applied(removed) = write(&adapter, "anime", request).await else {
        panic!("Expected removal")
    };
    assert!(!removed.state.unwrap().tracked);
}
