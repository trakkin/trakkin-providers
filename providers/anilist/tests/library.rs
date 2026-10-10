use serde_json::json;
use trakkin_provider_anilist::AniListAdapter;
use trakkin_provider_sdk::{
    control::{ProviderControl, model::*},
    library::{
        ContentAddress, FieldValue, LibraryProvider, Observation, Operation, Write,
        content_address, field, value, write_result::Outcome,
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
                "media":{"id":30,"type":"ANIME","status":"FINISHED","episodes":12,"title":{"userPreferred":"Tracked"}}
            },{
                "id":11,"userId":20,"mediaId":32,"progress":2,"status":"REPEATING",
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
    let page = adapter.list_items(source.clone(), None, 50).await.unwrap();
    assert!(page.complete);
    assert!(
        page.items
            .iter()
            .all(|item| item.capability_profile == capabilities.id)
    );
    assert_eq!(profile.identity_namespaces, ["co.anilist"]);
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
        field::Kind::Completed(()),
        value::Kind::Flag(true)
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
async fn progress_moves_a_planned_title_to_watching() {
    let server = MockServer::start().await;
    let adapter = open(&server).await;
    let progress = |count| {
        FieldValue::new(
            field::Kind::Progress("episode".into()),
            value::Kind::Count(count),
        )
    };
    let completed = FieldValue::new(field::Kind::Completed(()), value::Kind::Flag(true));
    for (id, status, fields, saved) in [
        (
            1,
            "PLANNING",
            vec![progress(3)],
            json!({"id":11,"progress":3,"status":"CURRENT"}),
        ),
        (
            2,
            "REPEATING",
            vec![progress(3)],
            json!({"id":12,"progress":3,"status":"REPEATING"}),
        ),
        (
            3,
            "CURRENT",
            vec![progress(12), completed],
            json!({"id":13,"progress":12,"status":"COMPLETED"}),
        ),
    ] {
        let mut entry = json!({"id":10 + id,"userId":20,"mediaId":id,"progress":0,"status":status});
        graphql("ResolveMedia")
            .and(variables(json!({"id": id})))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"data":{"Media":{
                    "id":id,"type":"ANIME","status":"FINISHED","episodes":12,"mediaListEntry":entry
                }}})),
            )
            .expect(1)
            .mount(&server)
            .await;
        entry["progress"] = saved["progress"].clone();
        entry["status"] = saved["status"].clone();
        graphql("SaveState")
            .and(variables(saved))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"data":{"SaveMediaListEntry":entry}})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let write = Write {
            item: id.to_string(),
            operation: Operation::Update as i32,
            fields,
            ..Default::default()
        };
        let result = adapter
            .write(Key::new("anilist", "anime:20"), vec![write])
            .await
            .unwrap();
        assert!(matches!(
            result.results[0].outcome,
            Some(Outcome::Applied(_))
        ));
    }
}

async fn open(server: &MockServer) -> AniListAdapter {
    graphql("ViewerIdentity")
        .and(variables(json!({})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"data":{"Viewer":{"id":20,"name":"Owner"}}})),
        )
        .expect(1)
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
