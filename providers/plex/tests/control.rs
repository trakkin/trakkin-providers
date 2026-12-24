use serde_json::json;
use tokio::process::Command;
use trakkin_provider_plex::PlexAdapter;
use trakkin_provider_sdk::control::{Failure, ProviderControl, model::*};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, method, path, query_param},
};

const ACCOUNT_TOKEN: &str = "plex-test-account-token";
const TOKEN: &str = "plex-test-server-token";

fn configuration(key: &str, text: &str) -> ConfigurationValue {
    ConfigurationValue {
        key: key.to_owned(),
        value: ScalarValue::Text(text.to_owned()),
    }
}

#[tokio::test]
async fn packaged_provider_accepts_a_session_before_sign_in() {
    let metadata: toml::Table = toml::from_str(include_str!("../provider.toml")).unwrap();
    trakkin_provider_sdk::testing::check(
        &mut Command::new(env!("CARGO_BIN_EXE_trakkin-provider-plex")),
        metadata["id"].as_str().unwrap(),
        metadata["version"].as_str().unwrap(),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn token_rotation_does_not_create_an_independent_server_scope() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"MediaContainer":{"machineIdentifier":"server-1","friendlyName":"Home"}}),
        ))
        .mount(&server)
        .await;
    let mut keys = vec![];
    for token in [TOKEN, "replacement"] {
        let adapter = PlexAdapter::new("fixture");
        let opened = adapter
            .open_connection(ConnectionConfiguration {
                settings: vec![configuration("server_url", &server.uri())],
                credentials: Credentials::for_testing(vec![SecretValue {
                    key: "token".into(),
                    value: token.as_bytes().to_vec(),
                }]),
            })
            .await
            .unwrap();
        keys.push(opened.accounts[0].key.clone());
    }
    assert_eq!(keys[0], keys[1]);
}

#[tokio::test]
async fn opening_the_server_distinguishes_rejected_credentials_from_denied_access() {
    for (status, kind, code) in [
        (
            401,
            FailureKind::Authentication,
            "connection_authentication_failed",
        ),
        (
            403,
            FailureKind::Permission,
            "connection_authorization_failed",
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/"))
            .and(header("x-plex-token", TOKEN))
            .respond_with(ResponseTemplate::new(status).set_body_json(json!({"message": TOKEN})))
            .expect(1)
            .mount(&server)
            .await;

        let adapter = PlexAdapter::new("test-process");
        let failure = adapter
            .open_connection(ConnectionConfiguration {
                settings: vec![configuration("server_url", &server.uri())],
                credentials: Credentials::for_testing(vec![SecretValue {
                    key: "token".to_owned(),
                    value: TOKEN.as_bytes().to_vec(),
                }]),
            })
            .await
            .unwrap_err();

        assert_eq!(failure.kind, kind, "HTTP {status}");
        assert_eq!(failure.code, code, "HTTP {status}");
        assert!(!failure.message.contains(TOKEN), "HTTP {status}");
        server.verify().await;
    }
}

async fn account_access_failure(resource: serde_json::Value) -> Failure {
    let cloud = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/user"))
        .and(header("x-plex-token", ACCOUNT_TOKEN))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":7,"username":"Member"})))
        .expect(1)
        .mount(&cloud)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/resources"))
        .and(header("x-plex-token", ACCOUNT_TOKEN))
        .respond_with(ResponseTemplate::new(200).set_body_json([resource]))
        .expect(1)
        .mount(&cloud)
        .await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/identity"))
        .and(|request: &wiremock::Request| !request.headers.contains_key("x-plex-token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "MediaContainer": { "machineIdentifier": "server-1" }
        })))
        .expect(1)
        .mount(&server)
        .await;

    let adapter = PlexAdapter::with_cloud_base_url("test-process", cloud.uri());
    let failure = adapter
        .open_connection(ConnectionConfiguration {
            settings: vec![configuration("server_url", &server.uri())],
            credentials: Credentials::for_testing(vec![SecretValue {
                key: "account_token".to_owned(),
                value: ACCOUNT_TOKEN.as_bytes().to_vec(),
            }]),
        })
        .await
        .unwrap_err();

    cloud.verify().await;
    server.verify().await;
    failure
}

#[tokio::test]
async fn reports_server_missing_from_the_signed_in_account() {
    let failure = account_access_failure(json!({
        "name": "Another Plex", "clientIdentifier": "server-2", "accessToken": TOKEN,
        "provides": "server", "connections": []
    }))
    .await;
    assert_eq!(failure.kind, FailureKind::Permission);
    assert_eq!(failure.code, "connection_server_not_found");
    assert_eq!(
        failure.message,
        "The signed-in Plex account does not include this server."
    );
}

#[tokio::test]
async fn reports_server_resource_without_an_access_token() {
    let failure = account_access_failure(json!({
        "name": "Home Plex", "clientIdentifier": "server-1",
        "provides": "server", "connections": []
    }))
    .await;

    assert_eq!(failure.kind, FailureKind::Permission);
    assert_eq!(failure.code, "connection_server_access_denied");
    assert_eq!(
        failure.message,
        "The signed-in Plex account does not have access to this server."
    );
}

#[tokio::test]
async fn reports_malformed_server_information_when_opening_the_server() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/"))
        .and(header("x-plex-token", TOKEN))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "unexpected": true
        })))
        .expect(1)
        .mount(&server)
        .await;

    let adapter = PlexAdapter::new("test-process");
    let failure = adapter
        .open_connection(ConnectionConfiguration {
            settings: vec![configuration("server_url", &server.uri())],
            credentials: Credentials::for_testing(vec![SecretValue {
                key: "token".to_owned(),
                value: TOKEN.as_bytes().to_vec(),
            }]),
        })
        .await
        .unwrap_err();

    assert_eq!(failure.kind, FailureKind::InvalidData);
    assert_eq!(failure.code, "connection_invalid_response");
    assert_eq!(
        failure.message,
        "The Plex server returned an invalid response."
    );
    server.verify().await;
}

#[tokio::test]
async fn reports_transport_failure_when_opening_the_server() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let server_url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);

    let adapter = PlexAdapter::new("test-process");
    let failure = adapter
        .open_connection(ConnectionConfiguration {
            settings: vec![configuration("server_url", &server_url)],
            credentials: Credentials::for_testing(vec![SecretValue {
                key: "token".to_owned(),
                value: TOKEN.as_bytes().to_vec(),
            }]),
        })
        .await
        .unwrap_err();

    assert_eq!(failure.kind, FailureKind::Unavailable);
    assert_eq!(failure.code, "connection_unavailable");
    assert_eq!(failure.message, "The Plex server could not be reached.");
}

async fn start_pin(cloud: &MockServer) -> (PlexAdapter, ContinueAuthenticationRequest) {
    Mock::given(method("POST"))
        .and(path("/api/v2/pins"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id":42,"code":"ABCD"})))
        .mount(cloud)
        .await;
    let adapter = PlexAdapter::with_cloud_base_url("test-process", cloud.uri());
    let started = adapter
        .start_authentication(StartAuthenticationRequest {
            credentials: Credentials::for_testing(vec![]),
            method: "plex/pin".into(),
            values: Vec::new(),
        })
        .await
        .unwrap();
    (
        adapter,
        ContinueAuthenticationRequest {
            credentials: Credentials::for_testing(vec![]),
            authentication_id: started.authentication_id,
            values: Vec::new(),
        },
    )
}

#[tokio::test]
async fn a_cancelled_pin_cannot_publish_an_inflight_token() {
    use std::{
        pin::pin,
        task::{Context, Waker},
    };

    let cloud = MockServer::start().await;
    let (adapter, request) = start_pin(&cloud).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/pins/42"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"id":42,"code":"ABCD","authToken":ACCOUNT_TOKEN})),
        )
        .expect(1)
        .mount(&cloud)
        .await;
    let mut poll = pin!(adapter.continue_authentication(request.clone()));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(poll.as_mut().poll(&mut cx).is_pending());
    let duplicate = adapter
        .continue_authentication(request.clone())
        .await
        .unwrap_err();
    assert_eq!(duplicate.kind, FailureKind::Conflict);
    adapter
        .cancel_authentication(CancelAuthenticationRequest {
            authentication_id: request.authentication_id,
            credentials: Credentials::for_testing(vec![]),
        })
        .await
        .unwrap();
    assert_eq!(poll.await.unwrap().state, AuthenticationState::Cancelled);
}

#[tokio::test]
async fn a_pin_reply_must_match_the_requested_challenge() {
    let cloud = MockServer::start().await;
    let (adapter, request) = start_pin(&cloud).await;
    Mock::given(method("GET"))
        .and(path("/api/v2/pins/42"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"id":13,"code":"OTHER","authToken":ACCOUNT_TOKEN})),
        )
        .mount(&cloud)
        .await;
    let failure = adapter.continue_authentication(request).await.unwrap_err();
    assert_eq!(failure.kind, FailureKind::InvalidData);
}

#[tokio::test]
async fn pin_authentication_opens_the_server_and_discovers_sources() {
    let cloud = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/user"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"id":7,"username":"Member"})),
        )
        .expect(2)
        .mount(&cloud)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/pins"))
        .and(query_param("strong", "true"))
        .and(header(
            "x-plex-client-identifier",
            "trakkin-authentication-process",
        ))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "id": 42,
            "code": "ABCD",
            "expiresIn": 300
        })))
        .expect(1)
        .mount(&cloud)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/pins/42"))
        .and(header(
            "x-plex-client-identifier",
            "trakkin-authentication-process",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 42,
            "code": "ABCD",
            "authToken": ACCOUNT_TOKEN,
            "expiresIn": 300
        })))
        .expect(1)
        .mount(&cloud)
        .await;

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/identity"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": {
                "machineIdentifier": "server-1"
            }
        })))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/resources"))
        .and(query_param("includeHttps", "1"))
        .and(query_param("includeRelay", "1"))
        .and(query_param("includeIPv6", "1"))
        .and(header("x-plex-token", ACCOUNT_TOKEN))
        .and(header(
            "x-plex-client-identifier",
            "trakkin-authentication-process",
        ))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "name": "Home Plex",
                "clientIdentifier": "server-1",
                "accessToken": TOKEN,
                "provides": "server",
                "connections": []
            }])),
        )
        .expect(2)
        .mount(&cloud)
        .await;
    Mock::given(method("GET"))
        .and(path("/"))
        .and(header("x-plex-token", TOKEN))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": {
                "machineIdentifier": "server-1",
                "friendlyName": "Home Plex"
            }
        })))
        .expect(1)
        .mount(&server)
        .await;
    mount_movie_section(&server).await;

    let authentication_adapter =
        PlexAdapter::with_cloud_base_url("authentication-process", cloud.uri());
    let started = authentication_adapter
        .start_authentication(StartAuthenticationRequest {
            credentials: Credentials::for_testing(vec![]),
            method: "plex/pin".to_owned(),
            values: Vec::new(),
        })
        .await
        .unwrap();
    let AuthenticationState::InputRequired {
        prompt,
        retry_after,
    } = started.state
    else {
        panic!("Plex PIN authentication did not start");
    };
    assert_eq!(prompt.user_code, "ABCD");
    assert_eq!(retry_after, Some(std::time::Duration::from_secs(2)));

    let credentials = Credentials::for_testing(vec![]);
    let completed = authentication_adapter
        .continue_authentication(ContinueAuthenticationRequest {
            credentials: credentials.clone(),
            authentication_id: started.authentication_id,
            values: Vec::new(),
        })
        .await
        .unwrap();
    let AuthenticationState::Completed { .. } = completed.state else {
        panic!("Plex PIN authentication did not complete");
    };
    let saved = credentials.current();
    assert_eq!(saved.revision, 1);
    assert!(
        saved
            .values
            .iter()
            .any(|value| value.key == "account_token" && value.value == ACCOUNT_TOKEN.as_bytes())
    );
    assert!(
        saved
            .values
            .iter()
            .any(|value| value.key == "client_identifier")
    );

    let discovery_adapter = PlexAdapter::with_cloud_base_url("discovery-process", cloud.uri());
    let config = ConnectionConfiguration {
        settings: vec![configuration("server_url", &server.uri())],
        credentials: credentials.clone(),
    };
    let inspected = PlexAdapter::with_cloud_base_url("inspection-process", cloud.uri());
    let mut invalid = config.clone();
    invalid.settings.push(ConfigurationValue {
        key: "user_id".into(),
        value: ScalarValue::Integer(42),
    });
    let problems = inspected.validate_connection(invalid).await.unwrap();
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].code, "plex_user_not_allowed");
    let fields = inspected.describe_connection().await.unwrap();
    let user = fields.iter().find(|field| field.key == "user_id").unwrap();
    assert_eq!(user.options.len(), 1);
    assert_eq!(user.default_value, Some(ScalarValue::Integer(7)));

    discovery_adapter.open_connection(config).await.unwrap();
    assert_eq!(credentials.current(), saved);

    let discovered = discovery_adapter.discover_sources().await.unwrap();
    assert_eq!(discovered.sources.len(), 1);
    assert_eq!(discovered.sources[0].display_name, "Movies");
    cloud.verify().await;
    server.verify().await;
}

#[tokio::test]
async fn library_icons_and_item_artwork_are_read_from_the_server() {
    let server = MockServer::start().await;
    let respond = |body| ResponseTemplate::new(200).set_body_json(body);
    let picture =
        |content: &'static [u8]| ResponseTemplate::new(200).set_body_raw(content, "image/jpeg");
    for (location, response) in [
        (
            "/",
            respond(json!({"MediaContainer": {"machineIdentifier": "server-1"}})),
        ),
        (
            "/library/sections/all",
            respond(json!({"MediaContainer": {"Directory": [
                {"key": "1", "title": "Shows", "type": "show", "composite": "/library/sections/1/composite/9"},
                {"key": "2", "title": "Empty", "type": "show"}
            ]}})),
        ),
        (
            "/library/metadata/7",
            respond(json!({"MediaContainer": {"Metadata": [
                {"ratingKey": "7", "type": "episode", "title": "Pilot", "thumb": "/library/metadata/7/thumb/9"}
            ]}})),
        ),
        ("/library/metadata/7/thumb/9", picture(b"still")),
    ] {
        Mock::given(method("GET"))
            .and(path(location))
            .respond_with(response)
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/library/sections/1/composite/9"))
        .and(query_param("width", "256"))
        .and(query_param("height", "256"))
        .respond_with(picture(b"composite"))
        .mount(&server)
        .await;
    let adapter = PlexAdapter::new("fixture");
    let opened = adapter
        .open_connection(ConnectionConfiguration {
            settings: vec![configuration("server_url", &server.uri())],
            credentials: Credentials::for_testing(vec![SecretValue {
                key: "token".into(),
                value: TOKEN.as_bytes().to_vec(),
            }]),
        })
        .await
        .unwrap();
    assert_eq!(opened.icon, None);
    let sources = adapter.discover_sources().await.unwrap().sources;
    assert_eq!(sources[1].icon, None);
    let source = sources[0].key.clone();
    let item = |key: &str| ImageReference::ItemArtwork {
        source: source.clone(),
        item: "7".into(),
        key: key.into(),
    };
    let read = |image| {
        adapter.read_image(ReadImageRequest {
            image,
            maximum_bytes: 1024,
        })
    };
    let icon = read(ImageReference::SourceIcon {
        source: source.clone(),
        key: sources[0].icon.clone().unwrap(),
    })
    .await
    .unwrap();
    assert_eq!(icon.content, b"composite");
    let still = read(item("thumb")).await.unwrap();
    assert_eq!(still.content, b"still");
    assert_eq!(still.content_type, "image/jpeg");
    assert_eq!(
        read(item("art")).await.unwrap_err().code,
        "image_read_failed"
    );
    assert_eq!(
        read(item("poster")).await.unwrap_err().code,
        "invalid_image_key"
    );
}

async fn mount_movie_section(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/library/sections/all"))
        .and(header("x-plex-token", TOKEN))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": {
                "Directory": [{
                    "key": "1",
                    "uuid": "movies-1",
                    "title": "Movies",
                    "agent": "tv.plex.agents.movie",
                    "type": "movie",
                    "updatedAt": 200
                }]
            }
        })))
        .expect(1)
        .mount(server)
        .await;
}
