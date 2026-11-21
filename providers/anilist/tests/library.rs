use serde_json::json;
use trakkin_provider_anilist::AniListAdapter;
use trakkin_provider_sdk::{
    control::{ProviderControl, model::*},
    library::{
        ContentAddress, FieldValue, LibraryProvider, Observation, Status, Write, content_address,
        field, value, write_result,
    },
};
use wiremock::{
    Mock, MockBuilder, MockServer, ResponseTemplate,
    matchers::{body_partial_json, header, method},
};

fn graphql(operation: &str) -> MockBuilder {
    Mock::given(method("POST"))
        .and(header("authorization", "Bearer fixture"))
        .and(body_partial_json(json!({"operationName": operation})))
}

fn variables(expected: serde_json::Value) -> impl wiremock::Match {
    move |request: &wiremock::Request| {
        request
            .body_json::<serde_json::Value>()
            .is_ok_and(|body| body["variables"] == expected)
    }
}

#[tokio::test]
async fn exposes_tracked_progress_and_resolves_untracked_targets() {
    let server = MockServer::start().await;
    for (operation, data) in [
        (
            "LibraryPage",
            json!({"MediaListCollection":{"hasNextChunk":false,"lists":[{"entries":[{
                "id":10,"userId":20,"mediaId":30,"progress":5,"status":"CURRENT",
                "media":{"id":30,"idMal":52,"type":"ANIME","format":"TV","seasonYear":2024,"status":"FINISHED","episodes":12,"title":{"userPreferred":"Tracked"}}
            },{
                "id":11,"userId":20,"mediaId":32,"progress":2,"status":"REPEATING","repeat":0,
                "media":{"id":32,"type":"ANIME","status":"FINISHED","episodes":12,"title":{"userPreferred":"Repeating"}}
            }]}]}}),
        ),
        (
            "ResolveMedia",
            json!({"Media":{"id":31,"type":"ANIME","title":{"userPreferred":"Untracked"}}}),
        ),
    ] {
        graphql(operation)
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":data})))
            .expect(1)
            .mount(&server)
            .await;
    }
    let adapter = open(&server).await;
    let source = Key::new("anilist", "anime:20");
    let profile = adapter.describe(source.clone()).await.unwrap();
    let capabilities = &profile.capability_profiles[0];
    assert!(capabilities.fields.iter().any(|field| {
        field.writable
            && field
                .list
                .as_ref()
                .is_some_and(|list| list.label == "Weekend" && list.removable)
    }));
    let page = adapter.list_items(source.clone(), None, 50).await.unwrap();
    assert!(page.complete);
    assert!(
        page.items
            .iter()
            .all(|item| item.capability_profile == capabilities.id)
    );
    let metadata = &page.items[0].metadata;
    assert_eq!(
        metadata["type"].values[0].value,
        Some(ScalarValue::Text("ANIME".into()))
    );
    assert_eq!(
        metadata["format"].values[0].value,
        Some(ScalarValue::Text("TV".into()))
    );
    assert_eq!(
        metadata["year"].values[0].value,
        Some(ScalarValue::Integer(2024))
    );
    assert!(
        profile
            .lookup_namespaces
            .iter()
            .any(|name| name == "net.myanimelist")
    );
    assert_eq!(profile.identity_namespaces, ["co.anilist"]);
    assert_eq!(
        page.items[0].alternates,
        [
            ContentAddress::reference("net.myanimelist://anime/52"),
            ContentAddress::counter("net.myanimelist://anime/52", "episode", "episode"),
        ]
    );
    assert_eq!(page.items[0].extents[0].count, 12);
    assert!(page.items[0].extents[0].complete);
    let state = page.items[0].state.as_ref().unwrap();
    assert!(state.tracked);
    assert!(state.fields.iter().any(|field| {
        field.changed_at.is_none()
            && field
                .value
                .as_ref()
                .is_some_and(|value| value.kind == Some(value::Kind::Count(5)))
    }));
    assert!(page.items[0].addresses.contains(&ContentAddress::counter(
        "co.anilist://media/30",
        "episode",
        "episode"
    )));
    let repeating = &page.items[1];
    assert!(
        repeating
            .addresses
            .contains(&ContentAddress::reference("co.anilist://media/32"))
    );
    assert!(repeating.addresses.iter().any(|address| matches!(
        address.location,
        Some(content_address::Location::Counter(_))
    )));
    let fields = &repeating.state.as_ref().unwrap().fields;
    assert!(fields.contains(&Observation::new(
        field::Kind::Progress("episode".into()),
        value::Kind::Count(2)
    )));
    assert!(fields.contains(&Observation::new(
        field::Kind::Status(()),
        value::Kind::Status(Status::Repeating as i32)
    )));
    let matched = adapter
        .lookup(source, vec!["co.anilist://media/31".into()])
        .await
        .unwrap();
    let target = &matched.matches[0].items[0];
    assert_eq!(target.capability_profile, capabilities.id);
    assert!(!target.state.as_ref().unwrap().tracked);
}

#[tokio::test]
async fn manga_advertises_chapters_and_volumes_and_writes_only_the_requested_counter() {
    let server = MockServer::start().await;
    for (operation, params, data, count) in [
        (
            "ResolveMedia",
            json!({"id":30}),
            json!({"Media":{
                "id":30,"type":"MANGA","status":"FINISHED","chapters":25,"volumes":5,
                "mediaListEntry":{"id":10,"userId":20,"mediaId":30,"status":"CURRENT","progress":10,"progressVolumes":1}
            }}),
            2,
        ),
        (
            "SaveState",
            json!({"id":10,"progressVolumes":2,"status":"CURRENT"}),
            json!({"SaveMediaListEntry":{
                "id":10,"userId":20,"mediaId":30,"status":"CURRENT","progress":10,"progressVolumes":2
            }}),
            1,
        ),
    ] {
        graphql(operation)
            .and(variables(params))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":data})))
            .expect(count)
            .mount(&server)
            .await;
    }
    let adapter = open(&server).await;
    let sources = adapter.discover_sources().await.unwrap();
    let manga = sources
        .sources
        .iter()
        .find(|source| source.kind.name == "manga")
        .unwrap()
        .key
        .clone();
    let profile = adapter.describe(manga.clone()).await.unwrap();
    let axes: Vec<_> = profile.capability_profiles[0]
        .fields
        .iter()
        .filter_map(|profile| match &profile.field.as_ref()?.kind {
            Some(field::Kind::Progress(axis)) if profile.writable => Some(axis.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(axes, ["chapter", "volume"]);

    let write = |axis: &str| Write {
        operation: trakkin_provider_sdk::library::Operation::Update as i32,
        item: "30".into(),
        fields: vec![FieldValue::new(
            field::Kind::Progress(axis.into()),
            value::Kind::Count(2),
        )],
        ..Default::default()
    };
    let rejected = adapter
        .write(manga.clone(), vec![write("episode")])
        .await
        .unwrap();
    assert!(matches!(
        rejected.results[0].outcome,
        Some(write_result::Outcome::Rejected(_))
    ));
    let applied = adapter.write(manga, vec![write("volume")]).await.unwrap();
    let Some(write_result::Outcome::Applied(item)) = &applied.results[0].outcome else {
        panic!("volume write was not applied: {applied:?}");
    };
    assert_eq!(item.capability_profile, profile.capability_profiles[0].id);
    assert_eq!(
        item.metadata["type"].values[0].value,
        Some(ScalarValue::Text("MANGA".into()))
    );
    let fields = &item.state.as_ref().unwrap().fields;
    assert!(fields.contains(&Observation::new(
        field::Kind::Progress("chapter".into()),
        value::Kind::Count(10)
    )));
    assert!(
        fields
            .iter()
            .any(|v| v.confirms(&write("volume").fields[0]))
    );
}

#[tokio::test]
async fn native_mutations_respect_remaining_rpc_time_and_quota() {
    use std::{sync::Arc, time::Duration};

    use trakkin_provider_sdk::{
        LaunchToken,
        library::{Client, Service, library_service_server::LibraryServiceServer},
    };
    for (delay, budget, throttled, mutations, response_delay) in [
        (50, 3000, false, 1, 0),
        (250, 2100, false, 0, 0),
        (1000, 300, false, 0, 0),
        (50, 3000, true, 0, 0),
        (50, 2400, false, 1, 3000),
    ] {
        let server = MockServer::start().await;
        let entry = |progress| {
            json!({
                "id": 10, "userId": 20, "mediaId": 30, "status": "CURRENT", "progress": progress
            })
        };
        let mut response = ResponseTemplate::new(200)
            .set_delay(Duration::from_millis(delay))
            .set_body_json(json!({"data":{"Media":{
                "id":30, "type":"ANIME", "episodes":12, "mediaListEntry":entry(1)
            }}}));
        if throttled {
            response = response
                .insert_header("x-ratelimit-remaining", "0")
                .insert_header("retry-after", "9");
        }
        graphql("ResolveMedia")
            .and(variables(json!({"id":30})))
            .respond_with(response)
            .expect(1)
            .mount(&server)
            .await;
        graphql("SaveState")
            .and(variables(json!({"id":10,"progress":2,"status":"CURRENT"})))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(response_delay))
                    .set_body_json(json!({"data":{"SaveMediaListEntry":entry(2)}})),
            )
            .expect(mutations)
            .mount(&server)
            .await;
        let adapter = open(&server).await;
        let source = adapter
            .discover_sources()
            .await
            .unwrap()
            .sources
            .into_iter()
            .find(|source| source.kind.name == "anime")
            .unwrap()
            .key;
        let service = LibraryServiceServer::new(Service::new(Arc::new(adapter)));
        let mut client = Client::new(
            service,
            LaunchToken::new("fixture").unwrap(),
            Duration::from_millis(budget),
        );
        let request = Write {
            operation: trakkin_provider_sdk::library::Operation::Update as i32,
            operation_id: "quota".into(),
            item: "30".into(),
            fields: vec![FieldValue::new(
                field::Kind::Progress("episode".into()),
                value::Kind::Count(2),
            )],
            ..Default::default()
        };
        let started = std::time::Instant::now();
        let result = client.write(source, "probe", vec![request]).await;
        eprintln!(
            "native delay={delay} budget={budget} quota={throttled} elapsed={:?} calls={}",
            started.elapsed(),
            server.received_requests().await.unwrap().len()
        );
        let reply = result.unwrap();
        if response_delay > budget {
            assert!(matches!(
                reply.results[0].outcome,
                Some(write_result::Outcome::Uncertain(_))
            ));
        } else if mutations == 1 {
            assert!(matches!(
                reply.results[0].outcome,
                Some(write_result::Outcome::Applied(_))
            ));
        } else {
            assert!(
                matches!(
                    reply.results[0].outcome,
                    Some(write_result::Outcome::Rejected(_))
                ),
                "{reply:?}"
            );
        }
    }
}

#[tokio::test]
async fn history_binds_the_effective_page_size_even_when_the_first_page_is_filtered() {
    let server = MockServer::start().await;
    let adapter = open(&server).await;
    let source = Key::new("anilist", "anime:20");
    for (limit, changed) in [(10, 50), (50, 10)] {
        for (page, kind) in [(1, "MANGA"), (2, "ANIME")] {
            graphql("LibraryEvents")
                .and(body_partial_json(json!({"variables":{"page":page, "limit":limit}})))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":{"Page":{
                    "pageInfo":{"hasNextPage":page == 1},
                    "activities":[{"id":page,"userId":20,"createdAt":123,"status":"completed","media":{"id":30,"type":kind}}]
                }}})))
                .expect(1).mount(&server).await;
        }
        let first = adapter
            .list_events(source.clone(), None, limit, None, None)
            .await
            .unwrap();
        assert!(first.events.is_empty());
        let cursor = first.cursor.unwrap();
        assert!(
            adapter
                .list_events(source.clone(), Some(cursor.clone()), changed, None, None)
                .await
                .is_err()
        );
        let resumed = if limit == 50 { 100 } else { limit };
        let second = adapter
            .list_events(source.clone(), Some(cursor), resumed, None, None)
            .await
            .unwrap();
        assert_eq!(second.events[0].id.as_deref(), Some("2"));
        assert!(second.cursor.is_none());
    }
}

#[tokio::test]
async fn history_accepts_reordered_and_overlapping_pages_but_rejects_a_stalled_feed() {
    let server = MockServer::start().await;
    for (page, ids) in [(1, [5, 3, 3]), (2, [3, 4, 2]), (3, [4, 2, 3])] {
        let activities = ids.map(|id| json!({
            "id": id, "userId":20, "createdAt":123, "status":"completed", "media":{"id":30,"type":"ANIME"}
        }));
        graphql("LibraryEvents")
            .and(body_partial_json(json!({"variables":{"page":page}})))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"data":{"Page":{
                    "pageInfo":{"hasNextPage":true}, "activities":activities
                }}})),
            )
            .expect(1)
            .mount(&server)
            .await;
    }
    let adapter = open(&server).await;
    let source = Key::new("anilist", "anime:20");
    let mut cursor = None;
    for expected in [["5", "3"], ["4", "2"]] {
        let page = adapter
            .list_events(source.clone(), cursor, 3, None, None)
            .await
            .unwrap();
        assert_eq!(
            page.events
                .iter()
                .map(|e| e.id.as_deref().unwrap())
                .collect::<Vec<_>>(),
            expected
        );
        cursor = page.cursor;
    }
    let error = adapter
        .list_events(source, cursor, 3, None, None)
        .await
        .unwrap_err();
    assert_eq!(
        error.kind,
        trakkin_provider_sdk::common::FailureKind::InvalidData
    );
}

#[tokio::test]
async fn planning_reflects_status_and_read_only_list_changes_never_create_or_update_entries() {
    let server = MockServer::start().await;
    let adapter = open(&server).await;
    let source = Key::new("anilist", "anime:20");
    let profile = adapter.describe(source.clone()).await.unwrap();
    for capabilities in &profile.capability_profiles {
        assert!(capabilities.fields.iter().any(|field| {
            !field.writable
                && field.list.as_ref().is_some_and(|list| {
                    list.semantic.as_deref() == Some("planned") && !list.removable
                })
        }));
    }
    graphql("SaveState")
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;
    for (id, status, planned) in [
        (30, Some("PLANNING"), Some(true)),
        (31, Some("COMPLETED"), Some(false)),
        (32, None, None),
    ] {
        let entry = status.map(|status| json!({"id":id,"userId":20,"mediaId":id,"status":status}));
        graphql("ResolveMedia")
            .and(variables(json!({"id":id})))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"data":{"Media":{
                    "id":id,"type":"ANIME","mediaListEntry":entry
                }}})),
            )
            .mount(&server)
            .await;
        let matched = adapter
            .lookup(source.clone(), vec![format!("co.anilist://media/{id}")])
            .await
            .unwrap();
        let state = matched.matches[0].items[0].state.as_ref().unwrap();
        let (list, member) = match planned {
            Some(member) => {
                assert!(
                    state
                        .fields
                        .contains(&Observation::membership("planned", member))
                );
                ("planned", !member)
            }
            None => {
                assert_eq!(state.fields, [Observation::membership("tracked", false)]);
                ("tracked", false)
            }
        };
        let result = adapter
            .write(
                source.clone(),
                vec![Write {
                    item: id.to_string(),
                    fields: vec![FieldValue::new(
                        field::Kind::Membership(list.into()),
                        value::Kind::Flag(member),
                    )],
                    operation: if state.tracked {
                        trakkin_provider_sdk::library::Operation::Update
                    } else {
                        trakkin_provider_sdk::library::Operation::Create
                    } as i32,
                    ..Default::default()
                }],
            )
            .await
            .unwrap();
        assert!(matches!(
            result.results[0].outcome,
            Some(write_result::Outcome::Rejected(_))
        ));
    }
}

#[tokio::test]
async fn membership_changes_preserve_other_lists_and_notes_require_known_privacy() {
    let server = MockServer::start().await;
    for (id, private, lists) in [
        (30, true, json!({"Weekend":true, "Keep":true})),
        (31, false, json!({"Weekend":true, "Keep":true})),
        (32, true, json!(null)),
    ] {
        graphql("ResolveMedia")
            .and(variables(json!({"id":id})))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"data":{"Media":{
                    "id":id,"type":"ANIME","mediaListEntry":{"id":10,"userId":20,"mediaId":id,
                    "private":private,"customLists":lists,"notes":"old"}
                }}})),
            )
            .expect(1)
            .mount(&server)
            .await;
    }
    let text = "  next\nchapter  ";
    graphql("SaveState")
        .and(variables(
            json!({"id":10,"customLists":["Keep"],"notes":text,"private":true}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"data":{"SaveMediaListEntry":{
                "id":10,"userId":20,"mediaId":30,"private":true,
                "customLists":{"Weekend":false,"Keep":true},"notes":text
            }}}),
        ))
        .expect(1)
        .mount(&server)
        .await;
    let adapter = open(&server).await;
    let key = Key::new("anilist", "anime:20");
    let remove = FieldValue::new(
        field::Kind::Membership("custom:Weekend".into()),
        value::Kind::Flag(false),
    );
    let note = FieldValue::new(field::Kind::Note(()), value::Kind::Text(text.into()));
    for (id, fields) in [
        (30, vec![remove.clone(), note.clone()]),
        (31, vec![note]),
        (32, vec![remove]),
    ] {
        let result = adapter
            .write(
                key.clone(),
                vec![Write {
                    operation: trakkin_provider_sdk::library::Operation::Update as i32,
                    item: id.to_string(),
                    fields,
                    ..Default::default()
                }],
            )
            .await
            .unwrap();
        match &result.results[0].outcome {
            Some(write_result::Outcome::Applied(_)) if id == 30 => {}
            Some(write_result::Outcome::Rejected(_)) if id != 30 => {}
            other => panic!("unexpected write result for {id}: {other:?}"),
        }
    }
}

#[tokio::test]
async fn clearing_a_private_note_needs_explicit_confirmation() {
    let server = MockServer::start().await;
    let adapter = open(&server).await;
    for id in [30, 31] {
        let mut entry = json!({"id":id,"userId":20,"mediaId":id,"private":true,"notes":"old"});
        graphql("ResolveMedia")
            .and(variables(json!({"id":id})))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"data":{"Media":{
                    "id":id,"type":"ANIME","mediaListEntry":entry
                }}})),
            )
            .expect(1)
            .mount(&server)
            .await;
        if id == 30 {
            entry["notes"] = json!(null);
        } else {
            entry.as_object_mut().unwrap().remove("notes");
        }
        graphql("SaveState")
            .and(variables(json!({"id":id,"notes":"","private":true})))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"data":{"SaveMediaListEntry":entry}})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let result = adapter
            .write(
                Key::new("anilist", "anime:20"),
                vec![Write {
                    operation: trakkin_provider_sdk::library::Operation::Update as i32,
                    item: id.to_string(),
                    fields: vec![FieldValue::clear(field::Kind::Note(()))],
                    ..Default::default()
                }],
            )
            .await
            .unwrap();
        match &result.results[0].outcome {
            Some(write_result::Outcome::Applied(_)) if id == 30 => {}
            Some(write_result::Outcome::Uncertain(_)) if id == 31 => {}
            other => panic!("unexpected clear result for {id}: {other:?}"),
        }
    }
}

async fn open(server: &MockServer) -> AniListAdapter {
    graphql("ViewerIdentity")
        .and(variables(json!({})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"data":{"Viewer":{"id":20,"name":"Owner","mediaListOptions":{"animeList":{"customLists":["Weekend","Keep"]}}}}})),
        )
        .expect(1..=2)
        .mount(server)
        .await;
    let adapter = AniListAdapter::with_endpoint(server.uri());
    adapter
        .open_connection(ConnectionConfiguration {
            settings: vec![],
            credentials: Credentials::for_testing(vec![SecretValue {
                key: "access_token".into(),
                value: b"fixture".to_vec(),
            }]),
        })
        .await
        .unwrap();
    adapter
}

#[tokio::test]
async fn removal_targets_the_verified_list_entry_and_checks_membership() {
    let server = MockServer::start().await;
    let adapter = open(&server).await;
    let source = Key::new("anilist", "anime:20");
    graphql("ResolveMedia").respond_with(ResponseTemplate::new(200).set_body_json(json!({
        "data":{"Media":{"id":30,"type":"ANIME","mediaListEntry":{"id":19,"userId":20,"mediaId":30,"private":false,"status":"CURRENT"}}}
    }))).up_to_n_times(2).expect(2).mount(&server).await;
    graphql("RemoveEntry")
        .and(variables(json!({"id":19})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"data":{"DeleteMediaListEntry":{"deleted":true}}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    graphql("ResolveMedia")
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data":{"Media":{"id":30,"type":"ANIME","mediaListEntry":null}}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let mut write = Write {
        item: "30".into(),
        operation: trakkin_provider_sdk::library::Operation::Remove as i32,
        expected_revision: Some("stale".into()),
        ..Default::default()
    };
    let mut result = adapter
        .write(source.clone(), vec![write.clone()])
        .await
        .unwrap();
    let Some(write_result::Outcome::Conflicted(current)) = result.results.remove(0).outcome else {
        panic!("Expected conflict")
    };
    write.expected_revision = current.state.unwrap().revision;
    let mut result = adapter.write(source, vec![write]).await.unwrap();
    let Some(write_result::Outcome::Applied(removed)) = result.results.remove(0).outcome else {
        panic!("Expected removal")
    };
    assert!(!removed.state.unwrap().tracked);
}
