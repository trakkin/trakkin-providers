use serde_json::json;
use trakkin_provider_plex::PlexAdapter;
use trakkin_provider_sdk::control::{ProviderControl, model::*};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, method, path},
};

const TOKEN: &str = "plex-test-server-token";

fn configuration(key: &str, text: &str) -> ConfigurationValue {
    ConfigurationValue {
        key: key.to_owned(),
        value: ScalarValue::Text(text.to_owned()),
    }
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

#[tokio::test]
async fn token_opens_the_server_and_discovers_sources() {
    let server = MockServer::start().await;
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

    let adapter = PlexAdapter::new("test-process");
    adapter
        .open_connection(ConnectionConfiguration {
            settings: vec![configuration("server_url", &server.uri())],
            credentials: Credentials::for_testing(vec![SecretValue {
                key: "token".to_owned(),
                value: TOKEN.as_bytes().to_vec(),
            }]),
        })
        .await
        .unwrap();

    let discovered = adapter.discover_sources().await.unwrap();
    assert_eq!(discovered.sources.len(), 1);
    assert_eq!(discovered.sources[0].display_name, "Movies");
    server.verify().await;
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
