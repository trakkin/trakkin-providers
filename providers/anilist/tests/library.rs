use serde_json::json;
use trakkin_provider_anilist::AniListAdapter;
use trakkin_provider_sdk::{
    control::{ProviderControl, model::*},
    library::{
        ContentAddress, LibraryProvider, Observation, Status, content_address, field, value,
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
