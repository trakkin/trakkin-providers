use serde_json::json;
use trakkin_provider_plex::PlexAdapter;
use trakkin_provider_sdk::{
    control::{ProviderControl, model::*},
    library::{
        ContentAddress, Item, LibraryProvider, MAXIMUM_PAGE_SIZE, Observation, content_address,
        field, item_result, value,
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
async fn interrupted_multi_field_mutation_reports_uncertainty_without_replaying_the_first_call() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use trakkin_provider_sdk::library::{FieldValue, Write, field, write_result};
    let server = MockServer::start().await;
    let played = Arc::new(AtomicBool::new(false));
    Mock::given(method("GET"))
        .and(path("/library/metadata/3"))
        .and(header("x-plex-token", "fixture"))
        .respond_with({
            let played = played.clone();
            move |_: &wiremock::Request| {
                let movie = json!({
                    "ratingKey": "3", "librarySectionID": "1", "type": "movie", "title": "Film",
                    "viewCount": usize::from(played.load(Ordering::SeqCst))
                });
                ResponseTemplate::new(200)
                    .set_body_json(json!({"MediaContainer":{"Metadata":[movie]}}))
            }
        })
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/:/scrobble"))
        .and(query_param("key", "3"))
        .respond_with({
            let played = played.clone();
            move |_: &wiremock::Request| {
                played.store(true, Ordering::SeqCst);
                ResponseTemplate::new(200)
            }
        })
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/:/rate"))
        .and(query_param("key", "3"))
        .and(query_param("rating", "8.5"))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&server)
        .await;
    let adapter = open(&server, json!({"key":"1","title":"Films","type":"movie"})).await;
    let source = Key::new("plex", "library:1");
    let done = FieldValue::new(field::Kind::Completed(()), value::Kind::Flag(true));
    let rating = FieldValue::new(field::Kind::Rating(()), value::Kind::Rating("8.5".into()));
    let write = Write {
        operation: trakkin_provider_sdk::library::Operation::Update as i32,
        item: "3".into(),
        fields: vec![done.clone(), rating.clone()],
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
    assert!(profile.capability_profiles[0].append_history);
    assert_eq!(
        item.metadata["type"].values[0].value,
        Some(ScalarValue::Text("movie".into()))
    );
    let fields = &item.state.as_ref().unwrap().fields;
    assert!(
        fields
            .iter()
            .any(|field| field.field == done.field && field.value == done.value)
    );
    assert!(
        !fields
            .iter()
            .any(|field| field.field == rating.field && field.value == rating.value)
    );
}

#[tokio::test]
async fn large_pages_are_read_in_smaller_steps() {
    let server = MockServer::start().await;
    for (start, count) in [(0, 64), (64, 6)] {
        let items = (start..start + count)
            .map(|key| json!({"ratingKey":key.to_string(),"type":"movie","title":"Movie"}))
            .collect::<Vec<_>>();
        Mock::given(method("GET"))
            .and(path("/library/sections/1/all"))
            .and(header("x-plex-container-start", start.to_string().as_str()))
            .and(header("x-plex-container-size", "64"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"MediaContainer":{"offset":start,"totalSize":70,"Metadata":items}}),
            ))
            .expect(1)
            .mount(&server)
            .await;
    }
    let adapter = open(&server, json!({"key":"1","title":"Movies","type":"movie"})).await;
    let source = Key::new("plex", "library:1");
    let first = adapter
        .list_items(source.clone(), None, MAXIMUM_PAGE_SIZE)
        .await
        .unwrap();
    assert_eq!(first.items.len(), 64);
    let last = adapter
        .list_items(source, first.cursor, MAXIMUM_PAGE_SIZE)
        .await
        .unwrap();
    assert_eq!(last.items.len(), 6);
    assert!(last.complete);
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
    for (item, media_type, playable) in [
        (&shows.items[0], "show", false),
        (&seasons.items[0], "season", false),
        (&episodes.items[0], "episode", true),
    ] {
        let capabilities = profile
            .capability_profiles
            .iter()
            .find(|p| p.id == item.capability_profile)
            .unwrap();
        assert_eq!(capabilities.append_history, playable);
        assert_eq!(
            item.metadata["type"].values[0].value,
            Some(ScalarValue::Text(media_type.into()))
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

#[tokio::test]
async fn plex_series_uses_the_effective_tmdb_order_and_batches_show_evidence() {
    let mut inherited = show(
        "11",
        "plex://show/one",
        None,
        &["tvdb://912", "imdb://tt0012345", "tmdb://42"],
    );
    inherited["Preferences"] = json!({"Setting":[{"id":"showOrdering","value":""}]});
    let explicit = show(
        "12",
        "plex://show/two",
        Some("tmdbAiring"),
        &["tmdb://43", "tmdb://43"],
    );
    let tvdb = show(
        "13",
        "plex://show/three",
        Some("aired"),
        &["tmdb://44", "tvdb://913"],
    );
    let omitted = show("14", "plex://show/four", None, &["tmdb://45"]);
    let group = show(
        "15",
        "plex://show/five",
        Some("another-order"),
        &["tmdb://46"],
    );
    let ambiguous = show(
        "16",
        "plex://show/six",
        Some("tmdbAiring"),
        &["tmdb://47", "tmdb://48"],
    );
    let (shows, episodes) = read_addresses(
        "tv.plex.agents.series",
        vec![inherited, explicit, tvdb, omitted, group, ambiguous],
        ["11", "11", "12", "13", "14", "15", "16"]
            .into_iter()
            .enumerate()
            .map(|(i, show)| {
                episode(
                    &(i + 21).to_string(),
                    show,
                    &format!("plex://episode/{i}"),
                    if i == 0 { 1 } else { 5 },
                )
            })
            .collect(),
        Some(json!([{"id":"showOrdering","value":"tmdbAiring"}])),
    )
    .await;
    assert_eq!(
        alternates(&shows[0]),
        [
            "org.themoviedb://tv/42",
            "com.thetvdb://series/912",
            "com.imdb://title/tt0012345",
            "tv.plex://show/one",
        ]
    );
    assert_eq!(
        alternates(&shows[2]),
        [
            "org.themoviedb://tv/44",
            "com.thetvdb://series/913",
            "tv.plex://show/three"
        ]
    );
    assert_eq!(
        alternates(&shows[5]),
        [
            "org.themoviedb://tv/47",
            "org.themoviedb://tv/48",
            "tv.plex://show/six"
        ]
    );
    assert_eq!(
        public_selections(&episodes[0]),
        ["org.themoviedb://tv/42 :: episode(season=2, episode=1)"]
    );
    assert_eq!(
        public_selections(&episodes[1]),
        ["org.themoviedb://tv/42 :: episode(season=2, episode=5)"]
    );
    assert_eq!(
        public_selections(&episodes[2]),
        ["org.themoviedb://tv/43 :: episode(season=2, episode=5)"]
    );
    assert!(public_selections(&episodes[3]).is_empty());
    assert_eq!(
        public_selections(&episodes[4]),
        ["org.themoviedb://tv/45 :: episode(season=2, episode=5)"]
    );
    assert!(
        episodes[5..]
            .iter()
            .all(|item| public_selections(item).is_empty())
    );
    assert!(episodes.iter().all(|item| item.addresses.iter().any(|address| matches!(&address.location, Some(content_address::Location::Selection(selection)) if selection.starts_with("\"dev.trakkin.plex://")))));
}

#[tokio::test]
async fn series_orders_inherit_or_override_and_only_use_the_advertised_numbering_source() {
    let cases = [
        (json!(null), "aired", "tvdb"),
        (json!(""), "aired", "tvdb"),
        (json!("dvd"), "dvd", "tvdb"),
        (json!("tvdbAbsolute"), "tvdbAbsolute", "tvdb"),
        (json!("tmdbAiring"), "tmdbAiring", "tmdb"),
        (json!("aired"), "aired", "tmdb"),
        (json!({"value":"aired"}), "aired", "tvdb"),
    ];
    let count = cases.len();
    let shows = cases
        .into_iter()
        .enumerate()
        .map(|(i, (order, id, source))| {
            let mut item = show(
                &(11 + i).to_string(),
                &format!("plex://show/{i}"),
                None,
                &["tmdb://42", "tvdb://912"],
            );
            item["showOrdering"] = order;
            item["SeasonType"] = json!([{"id":id,"source":source}]);
            item
        })
        .collect::<Vec<_>>();
    let (shows, episodes) = read_addresses(
        "tv.plex.agents.series",
        shows,
        (0..count)
            .map(|i| {
                episode(
                    &(21 + i).to_string(),
                    &(11 + i).to_string(),
                    &format!("plex://episode/{i}"),
                    5,
                )
            })
            .collect(),
        Some(json!([{"id":"showOrdering","value":"aired"}])),
    )
    .await;
    for (i, show) in shows.iter().enumerate() {
        let plex = format!("tv.plex://show/{i}");
        let (tmdb, tvdb) = ("org.themoviedb://tv/42", "com.thetvdb://series/912");
        let expected = if i < 4 {
            [tvdb, tmdb, &plex]
        } else {
            [tmdb, tvdb, &plex]
        };
        assert_eq!(alternates(show), expected);
    }
    for (item, expected) in episodes.iter().zip([
        "com.thetvdb://series/912 :: episode(order=official, season=2, episode=5)",
        "com.thetvdb://series/912 :: episode(order=official, season=2, episode=5)",
        "com.thetvdb://series/912 :: episode(order=dvd, season=2, episode=5)",
        "com.thetvdb://series/912 :: episode(order=absolute, season=2, episode=5)",
        "org.themoviedb://tv/42 :: episode(season=2, episode=5)",
    ]) {
        assert_eq!(public_selections(item), [expected]);
    }
    assert!(
        episodes[5..]
            .iter()
            .all(|item| public_selections(item).is_empty())
    );
}

#[tokio::test]
async fn episode_coordinates_require_the_same_series_when_the_parent_guid_is_present() {
    let series = show(
        "11",
        "plex://show/current",
        Some("tmdbAiring"),
        &["tmdb://42"],
    );
    let mut matching = episode("21", "11", "plex://episode/one", 1);
    matching["grandparentGuid"] = json!("plex://show/current");
    let mut stale = episode("22", "11", "plex://episode/two", 2);
    stale["grandparentGuid"] = json!("plex://show/previous");
    let (_, episodes) = read_addresses(
        "tv.plex.agents.series",
        vec![series],
        vec![matching, stale],
        None,
    )
    .await;
    assert_eq!(
        public_selections(&episodes[0]),
        ["org.themoviedb://tv/42 :: episode(season=2, episode=1)"]
    );
    assert_eq!(alternates(&episodes[1]), ["tv.plex://episode/two"]);
}

#[tokio::test]
async fn contradictory_preferences_do_not_establish_identity_or_coordinates() {
    let mut series = show(
        "11",
        "plex://show/one",
        Some("tmdbAiring"),
        &["tmdb://42", "tvdb://912"],
    );
    series["Preferences"] = json!({"Setting":[{"id":"showOrdering","value":"aired"}]});
    series["SeasonType"] = json!([{"id":"aired","source":"tvdb"}]);
    let (shows, episodes) = read_addresses(
        "tv.plex.agents.series",
        vec![series],
        vec![episode("21", "11", "plex://episode/one", 5)],
        None,
    )
    .await;
    assert_eq!(
        alternates(&shows[0]),
        [
            "org.themoviedb://tv/42",
            "com.thetvdb://series/912",
            "tv.plex://show/one"
        ]
    );
    assert!(public_selections(&episodes[0]).is_empty());
}

#[tokio::test]
async fn losing_readable_order_evidence_preserves_the_item_but_changes_its_revision() {
    let shows = vec![show("11", "plex://show/one", Some(""), &["tmdb://42"])];
    let episodes = vec![episode("21", "11", "plex://episode/one", 5)];
    let (confirmed_shows, confirmed) = read_addresses(
        "tv.plex.agents.series",
        shows.clone(),
        episodes.clone(),
        Some(json!([{"id":"showOrdering","value":"tmdbAiring"}])),
    )
    .await;
    let (unknown_shows, unknown) =
        read_addresses("tv.plex.agents.series", shows, episodes, None).await;
    assert_eq!(confirmed_shows, unknown_shows);
    assert_eq!(public_selections(&confirmed[0]).len(), 1);
    assert!(public_selections(&unknown[0]).is_empty());
    assert_eq!(unknown[0].key, confirmed[0].key);
    assert_ne!(
        unknown[0].state.as_ref().unwrap().revision,
        confirmed[0].state.as_ref().unwrap().revision
    );
}

#[tokio::test]
async fn legacy_agents_use_the_guid_basis_and_only_supported_orders() {
    let (shows, episodes) = read_addresses(
        "com.plexapp.agents.themoviedb",
        vec![show(
            "11",
            "com.plexapp.agents.themoviedb://764?lang=en",
            None,
            &[],
        )],
        vec![
            episode(
                "21",
                "11",
                "com.plexapp.agents.themoviedb://764/2/5?lang=en",
                5,
            ),
            episode(
                "22",
                "11",
                "com.plexapp.agents.themoviedb://764/2/6?lang=en",
                5,
            ),
            episode(
                "23",
                "11",
                "com.plexapp.agents.themoviedb://777/2/5?lang=en",
                5,
            ),
            episode("24", "11", "plex://episode/modern", 5),
        ],
        None,
    )
    .await;
    assert_eq!(alternates(&shows[0]), ["org.themoviedb://tv/764"]);
    assert_eq!(
        public_selections(&episodes[0]),
        ["org.themoviedb://tv/764 :: episode(season=2, episode=5)"]
    );
    assert!(
        episodes[1..]
            .iter()
            .all(|item| public_selections(item).is_empty())
    );

    let mut legacy = show(
        "11",
        "com.plexapp.agents.thetvdb://121361?lang=en",
        None,
        &["tmdb://764"],
    );
    legacy["showOrdering"] = json!({"payload":"dvd"});
    let (shows, episodes) = read_addresses(
        "com.plexapp.agents.thetvdb",
        vec![legacy],
        vec![episode(
            "21",
            "11",
            "com.plexapp.agents.thetvdb://121361/2/5?lang=en",
            5,
        )],
        None,
    )
    .await;
    assert_eq!(
        alternates(&shows[0]),
        ["com.thetvdb://series/121361", "org.themoviedb://tv/764"]
    );
    assert_eq!(
        public_selections(&episodes[0]),
        ["com.thetvdb://series/121361 :: episode(order=official, season=2, episode=5)"]
    );
}

#[tokio::test]
async fn tmdb_video_coordinates_preserve_season_zero_and_unknown_completion() {
    let mut first = episode("21", "11", "plex://episode/first", 1);
    first["parentIndex"] = json!(1);
    first["viewCount"] = json!(1);
    let mut special = episode("22", "11", "plex://episode/special", 1);
    special["parentIndex"] = json!(0);
    let (_, items) = read_addresses(
        "tv.plex.agents.series",
        vec![show(
            "11",
            "plex://show/example",
            Some("tmdbAiring"),
            &["tmdb://290154"],
        )],
        vec![first, special],
        None,
    )
    .await;
    for (item, season, watched) in [(&items[0], 1, Some(true)), (&items[1], 0, None)] {
        assert_eq!(
            public_selections(item),
            [format!(
                "org.themoviedb://tv/290154 :: episode(season={season}, episode=1)"
            )]
        );
        let fields = &item.state.as_ref().unwrap().fields;
        assert!(fields.contains(&Observation::membership("library", true)));
        assert_eq!(
            fields
                .iter()
                .filter(|v| matches!(
                    v.field.as_ref().and_then(|f| f.kind.as_ref()),
                    Some(field::Kind::Completed(()))
                ))
                .find_map(|field| match field.value.as_ref()?.kind {
                    Some(value::Kind::Flag(flag)) => Some(flag),
                    _ => None,
                }),
            watched
        );
    }
}

fn show(key: &str, guid: &str, order: Option<&str>, ids: &[&str]) -> serde_json::Value {
    let mut item = json!({"ratingKey":key,"librarySectionID":1,"type":"show","title":"Fixture series","guid":guid,
        "Guid":ids.iter().map(|id| json!({"id":id})).collect::<Vec<_>>()});
    if let Some(order) = order {
        item["showOrdering"] = json!(order);
    }
    item
}

fn episode(key: &str, show: &str, guid: &str, index: u32) -> serde_json::Value {
    json!({"ratingKey":key,"librarySectionID":1,"type":"episode","title":"Fixture episode","guid":guid,
        "parentRatingKey":"10","grandparentRatingKey":show,"parentIndex":2,"index":index})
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

fn public_selections(item: &Item) -> Vec<&str> {
    item.alternates
        .iter()
        .filter_map(|address| match &address.location {
            Some(content_address::Location::Selection(selection)) => Some(selection.as_str()),
            _ => None,
        })
        .collect()
}

async fn read_addresses(
    agent: &str,
    shows: Vec<serde_json::Value>,
    episodes: Vec<serde_json::Value>,
    library_settings: Option<serde_json::Value>,
) -> (Vec<Item>, Vec<Item>) {
    let server = MockServer::start().await;
    for (kind, items) in [("2", &shows[..]), ("3", &[]), ("4", &episodes[..])] {
        Mock::given(method("GET"))
            .and(path("/library/sections/1/all"))
            .and(query_param("type", kind))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"MediaContainer":{"totalSize":items.len(),"Metadata":items}}),
            ))
            .mount(&server)
            .await;
    }
    let refresh_shows = agent == "tv.plex.agents.series";
    let mut show_keys = shows
        .iter()
        .map(|show| show["ratingKey"].as_str().unwrap())
        .collect::<Vec<_>>();
    show_keys.sort_unstable();
    let show_keys = show_keys.join(",");
    let mut metadata = Mock::given(method("GET"))
        .and(path(format!("/library/metadata/{show_keys}")))
        .and(query_param("includeGuids", "1"));
    if refresh_shows {
        metadata = metadata.and(query_param("includePreferences", "1"));
    }
    metadata
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"MediaContainer":{"Metadata":shows}})),
        )
        .expect(if refresh_shows { 3 } else { 2 })
        .mount(&server)
        .await;
    if let Some(settings) = library_settings {
        Mock::given(method("GET"))
            .and(path("/library/sections/1/prefs"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"MediaContainer":{"Setting":settings}})),
            )
            .expect(3)
            .mount(&server)
            .await;
    }
    for item in episodes
        .iter()
        .chain(shows.iter().filter(|_| refresh_shows))
    {
        Mock::given(method("GET"))
            .and(path(format!(
                "/library/metadata/{}",
                item["ratingKey"].as_str().unwrap()
            )))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"MediaContainer":{"Metadata":[item]}})),
            )
            .mount(&server)
            .await;
    }
    let adapter = open(
        &server,
        json!({"key":"1","title":"Shows","type":"show","agent":agent}),
    )
    .await;
    let source = Key::new("plex", "library:1");
    let shows = adapter.list_items(source.clone(), None, 50).await.unwrap();
    let seasons = adapter
        .list_items(source.clone(), shows.cursor, 50)
        .await
        .unwrap();
    let scanned = adapter
        .list_items(source.clone(), seasons.cursor, 50)
        .await
        .unwrap();
    let expected = scanned
        .items
        .iter()
        .chain(shows.items.iter().filter(|_| refresh_shows))
        .collect::<Vec<_>>();
    let refreshed = adapter
        .get_items(
            source,
            expected.iter().map(|item| item.key.clone()).collect(),
        )
        .await
        .unwrap();
    assert_eq!(refreshed.items.len(), expected.len());
    for (actual, expected) in refreshed.items.iter().zip(expected) {
        assert!(
            matches!(&actual.outcome, Some(item_result::Outcome::Found(item)) if item == expected)
        );
    }
    (shows.items, scanned.items)
}
