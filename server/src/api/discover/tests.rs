use super::*;
use crate::models::{ArtistMetadata, PlaybackKind, PlaybackMetadata};

fn artist() -> Artist {
    Artist {
        id: 1,
        name: "Artist".into(),
        names: vec!["artist".into()],
        provider_ids: BTreeMap::new(),
        unambiguous_name: true,
    }
}
fn track(id: &str, name: &str, artist_id: &str) -> TrackMetadata {
    TrackMetadata {
        id: format!("tidal:{id}"),
        provider: crate::TIDAL,
        provider_track_id: id.into(),
        title: "Song".into(),
        version: None,
        primary_artist: ArtistMetadata {
            provider_id: artist_id.into(),
            name: name.into(),
            image_url: None,
        },
        artists: vec![],
        album: None,
        duration_seconds: 180,
        track_number: None,
        disc_number: None,
        explicit: false,
        isrc: None,
        copyright: None,
        quality: None,
        maximum_sampling_rate_khz: None,
        maximum_bit_depth: None,
        playback: PlaybackMetadata {
            kind: PlaybackKind::Dash,
            url: format!("/api/providers/tidal/tracks/{id}/manifest.mpd"),
        },
    }
}

#[test]
fn catalog_matching_requires_exact_identity_and_rejects_name_collisions() {
    assert_eq!(
        matching_tracks(
            &artist(),
            crate::TIDAL,
            vec![track("1", "Artist", "a"), track("2", "Different", "b")]
        )
        .len(),
        1
    );
    assert!(
        matching_tracks(
            &artist(),
            crate::TIDAL,
            vec![track("1", "Artist", "a"), track("2", "Artist", "b")]
        )
        .is_empty()
    );
    let mut known = artist();
    known.provider_ids.insert("tidal".into(), vec!["a".into()]);
    assert_eq!(
        matching_tracks(
            &known,
            crate::TIDAL,
            vec![track("1", "Renamed", "a"), track("2", "Artist", "b")]
        )
        .len(),
        1
    );
    known.unambiguous_name = false;
    assert_eq!(
        matching_tracks(
            &known,
            crate::TIDAL,
            vec![track("1", "Artist", "a")]
        )
        .len(),
        1
    );
    assert!(
        matching_tracks(
            &Artist {
                unambiguous_name: false,
                ..artist()
            },
            crate::TIDAL,
            vec![track("1", "Artist", "a")]
        )
        .is_empty()
    );
}

#[test]
fn unavailable_metadata_and_wrong_provider_are_filtered() {
    let mut unavailable = track("1", "Artist", "a");
    unavailable.playback.url.clear();
    assert!(matching_tracks(&artist(), crate::TIDAL, vec![unavailable]).is_empty());
    let mut unavailable = track("2", "Artist", "a");
    unavailable.duration_seconds = 0;
    assert!(matching_tracks(&artist(), crate::TIDAL, vec![unavailable]).is_empty());
    assert!(
        matching_tracks(
            &artist(),
            crate::SPOTIFY,
            vec![track("1", "Artist", "a")]
        )
        .is_empty()
    );
}

#[test]
fn recording_deduplication_crosses_provider_boundaries() {
    let a = json!({"id":"tidal:1","isrc":"GB123","title":"Song","primaryArtist":{"name":"Artist"}});
    let b = json!({"globalId":"spotify:2","isrc":"gb123","name":"Song","artist":"Artist"});
    assert!(
        track_keys(&a)
            .iter()
            .any(|key| track_keys(&b).contains(key))
    );
    let remaster = json!({"globalId":"qobuz:5","name":"Song (2011 Remaster)","artist":"Artist"});
    assert!(
        track_keys(&a)
            .iter()
            .any(|key| track_keys(&remaster).contains(key))
    );
    let c = json!({"globalId":"local:3","name":"Song","artist":"Artist"});
    let d = json!({"id":"tidal:4","title":"Song","primaryArtist":{"name":"Artist"}});
    assert!(
        track_keys(&c)
            .iter()
            .any(|key| track_keys(&d).contains(key))
    );
    assert!(
        track_keys(&a)
            .iter()
            .any(|key| track_keys(&c).contains(key))
    );
}

#[tokio::test]
async fn disconnect_invalidates_success_negative_and_error_caches() {
    let discover = Discover::default();
    {
        let mut cache = discover.cache.lock().await;
        cache.result = Some(CachedResult {
            key: Key {
                day: 1,
                epoch: 0,
                providers: vec![],
            },
            when: Instant::now(),
            ttl: RESULT_TTL,
            response: DiscoverResponse::empty("ready"),
        });
        cache.matches.insert(
            (1, crate::TIDAL),
            MatchedTracks {
                when: Instant::now(),
                tracks: vec![track("1", "Artist", "a")],
            },
        );
        cache.matches.insert(
            (2, crate::TIDAL),
            MatchedTracks {
                when: Instant::now(),
                tracks: vec![],
            },
        );
        cache.backoff.insert(
            crate::TIDAL,
            Backoff {
                failures: 1,
                until: Some(Instant::now() + ERROR_TTL),
            },
        );
    }
    discover.invalidate().await;
    let cache = discover.cache.lock().await;
    assert!(cache.result.is_none());
    assert!(cache.matches.is_empty());
    assert!(cache.backoff.is_empty());
    assert_eq!(discover.epoch.load(Ordering::SeqCst), 1);
}

fn candidate(id: i64) -> Artist {
    Artist { id, ..artist() }
}

#[tokio::test]
async fn successful_and_negative_matches_cache_without_spending_lookup_budget() {
    let discover = Discover::default();
    let budget = AtomicUsize::new(0);
    let calls = AtomicUsize::new(0);
    for _ in 0..2 {
        let tracks = resolve_with(
            &discover,
            &candidate(1),
            crate::TIDAL,
            &budget,
            0,
            || async {
                calls.fetch_add(1, Ordering::Relaxed);
                Ok(SearchPage {
                    tracks: vec![track("1", "Artist", "a")],
                    next_offset: None, track_ids: Vec::new()
                })
            },
        )
        .await
        .unwrap();
        assert_eq!(tracks.len(), 1);
    }
    for _ in 0..2 {
        let tracks = resolve_with(
            &discover,
            &candidate(2),
            crate::TIDAL,
            &budget,
            0,
            || async {
                calls.fetch_add(1, Ordering::Relaxed);
                Ok(SearchPage {
                    tracks: vec![],
                    next_offset: None, track_ids: Vec::new()
                })
            },
        )
        .await
        .unwrap();
        assert!(tracks.is_empty());
    }
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    assert_eq!(budget.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn provider_outages_back_off_keep_stale_matches_and_respect_hard_budget() {
    let discover = Discover::default();
    let budget = AtomicUsize::new(0);
    discover.cache.lock().await.matches.insert(
        (1, crate::TIDAL),
        MatchedTracks {
            when: Instant::now() - MATCH_TTL - Duration::from_secs(1),
            tracks: vec![track("1", "Artist", "a")],
        },
    );
    let tracks = resolve_with(
        &discover,
        &candidate(1),
        crate::TIDAL,
        &budget,
        0,
        || async { Err(ApiError::upstream("HTTP 429")) },
    )
    .await
    .unwrap();
    assert_eq!(tracks.len(), 1);
    assert!(
        resolve_with(
            &discover,
            &candidate(2),
            crate::TIDAL,
            &budget,
            0,
            || async { panic!("backoff must prevent lookup") }
        )
        .await
        .is_err()
    );
    assert!(
        discover.cache.lock().await.backoff[&crate::TIDAL]
            .until
            .unwrap()
            > Instant::now() + Duration::from_secs(299)
    );
    budget.store(LOOKUP_BUDGET, Ordering::Relaxed);
    let empty = resolve_with(
        &discover,
        &candidate(3),
        crate::QOBUZ,
        &budget,
        0,
        || async { panic!("budget must prevent lookup") },
    )
    .await
    .unwrap();
    assert!(empty.is_empty());
}

#[tokio::test]
async fn old_sessions_cannot_commit_provider_results_after_disconnect() {
    let discover = Discover::default();
    let budget = AtomicUsize::new(0);
    let result = resolve_with(
        &discover,
        &candidate(1),
        crate::TIDAL,
        &budget,
        0,
        || async {
            discover.invalidate().await;
            Ok(SearchPage {
                tracks: vec![track("1", "Artist", "a")],
                next_offset: None, track_ids: Vec::new()
            })
        },
    )
    .await;
    assert!(result.is_err());
    assert!(discover.cache.lock().await.matches.is_empty());
}

pub(in crate::api) fn state(directory: &std::path::Path) -> AppState {
    let client = reqwest::Client::new();
    let plugins = crate::plugins::Plugins::at(directory.join("plugins"), directory.join("config/plugins"), directory.join("cache/plugins"), Vec::new()).unwrap();
    AppState {
        plugins: plugins.clone(),
        login_locks: Arc::default(),
        pending_logins: Arc::default(),
        http_client: client.clone(),
        download_http_client: downloads::http_client().unwrap(),
        library: Arc::default(),
        library_events: Default::default(),
        lyrics: Arc::default(),
        search_cache: Arc::new(RwLock::new(HashMap::new())),
        catalog_cache: Arc::new(RwLock::new(HashMap::new())),
        search_fetches: Arc::new(Mutex::new(HashMap::new())),
        media_cache: Arc::new(RwLock::new(MediaCache::default())),
        providers_ready: watch::channel(true).1,
        media_fetches: Arc::new(Mutex::new(HashMap::new())),
        artwork_quality_cache: Arc::new(RwLock::new(HashMap::new())),
        artwork_dimensions_cache: Arc::new(RwLock::new(HashMap::new())),
        artwork: Arc::new(crate::artwork_cache::ArtworkCache::with_disk(
            client,
            directory.join("artwork"),
            plugins,
        )),
        artist_metadata: Arc::new(Mutex::new(HashMap::new())),
        playlist_mutations: Arc::new(Mutex::new(HashMap::new())),
        discover: Arc::new(Discover::default()),
        user_state: Arc::new(crate::user_state::UserState::at(
            directory.join("user-state.v1.json"),
        )),
        downloads: Arc::new(super::super::downloads::Downloads::at(
            directory.join("downloads"),
            &directory.join("download-vault.key"),
        )),
        vocal_timing: Arc::new(super::super::vocal_timing::VocalTiming::at(
            directory.join("vocal-timing"),
            &directory.join("download-vault.key"),
        )),
    }
}
fn local_track(name: &str, id: &str) -> Value {
    json!({"globalId":format!("local:{id}"),"providerTrackId":format!("{id}.flac"),"provider":"local","name":format!("Song {id}"),"artist":name,"album":"Album",
        "audio":format!("/api/music/local/files/{id}.flac"),"cover":"/white.svg","playbackKind":"direct","durationSeconds":180,"artists":[{"name":name,"providerId":""}],"albumArtists":[]})
}
async fn settled(state: &AppState) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while state.discover.cache.lock().await.running {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn synchronized_history_becomes_mixes_that_stay_put_while_listening() {
    let directory = std::env::temp_dir().join(format!(
        "ambra-discover-{}",
        crate::server_config::random_hex(8)
    ));
    let state = state(&directory);
    *state.discover.database.lock().unwrap() = Some(crate::recommendations::tests::fixture());
    let play = |plays: u64, played_once: &str| {
        let mut entries = (0..7)
            .map(|i| json!({"track":local_track("Favorite", &format!("own{i}")),"lastPlayedAt":now(),"playCount":plays}))
            .collect::<Vec<_>>();
        entries.push(json!({"track":local_track("Other favorite", played_once),"lastPlayedAt":now(),"playCount":1}));
        json!({"version":1,"entries":entries}).to_string()
    };
    let write = |value: String| {
        state
            .user_state
            .update("ambra.listening-history.v1", move |_| Ok((Some(value), ())))
    };
    write(play(20, "once")).await.unwrap();
    std::fs::create_dir_all(directory.join("local-music")).unwrap();
    // "New niche" shares a genre with the favorite; "New jazz" only with the artist played once.
    let library = (0..3)
        .flat_map(|i| {
            [
                ("New niche", format!("niche{i}")),
                ("New jazz", format!("jazz{i}")),
            ]
        })
        .map(|(name, id)| (format!("local:{id}"), local_track(name, &id)))
        .collect::<BTreeMap<_, _>>();
    std::fs::write(
        directory.join("local-music/library.json"),
        serde_json::to_vec(&library).unwrap(),
    )
    .unwrap();

    assert_eq!(request(&state).await.status, "loading");
    settled(&state).await;
    let ready = request(&state).await;
    assert_eq!(ready.status, "ready");
    let [mix] = &ready.mixes[..] else {
        panic!("{:?}", ready.mixes)
    };
    assert_eq!(
        (mix.title.as_str(), mix.detail.as_str()),
        ("Favorite Mix", "New niche")
    );
    let ids = mix.tracks.iter().filter_map(track_id).collect::<Vec<_>>();
    assert_eq!(ids.len(), 8); // six of its own, two new
    assert_eq!(
        ids.iter()
            .filter(|id| id.starts_with("local:niche"))
            .count(),
        2
    );
    assert!(serde_json::to_value(mix).unwrap().get("tracks").is_none());

    // A play neither reshuffles today's mixes nor starts another job.
    write(play(21, "another")).await.unwrap();
    assert_eq!(request(&state).await.status, "ready");
    let opened = tracks(State(state.clone()), Path(mix.id.clone()))
        .await
        .unwrap();
    assert_eq!(opened.0, mix.tracks);
    assert!(
        tracks(State(state.clone()), Path("artist-99".into()))
            .await
            .is_err()
    );
    drop(state);
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn suggestions_are_new_songs_that_suit_the_playlist() {
    let directory = tempfile::tempdir().unwrap();
    let state = state(directory.path());
    *state.discover.database.lock().unwrap() = Some(crate::recommendations::tests::fixture());
    std::fs::create_dir_all(directory.path().join("local-music")).unwrap();
    let library = [("Favorite", "own"), ("Favorite", "more"), ("New niche", "niche"), ("New niche", "liked"), ("New jazz", "jazz")]
        .map(|(name, id)| (format!("local:{id}"), local_track(name, id)));
    std::fs::write(directory.path().join("local-music/library.json"), serde_json::to_vec(&BTreeMap::from(library)).unwrap()).unwrap();
    let saved = json!({"version":1,"playlists":[{"id":"liked","name":"Liked Songs","trackIds":["local:liked"]}],"tracks":[local_track("New niche", "liked")]});
    assert_eq!(liked(&saved).len(), 1);
    state.user_state.update("ambra.playlists.v1", move |_| Ok((Some(saved.to_string()), ()))).await.unwrap();

    let ask = |songs, page| suggest(State(state.clone()), Json(SuggestRequest { songs, page }));
    let Json(found) = ask(vec![local_track("Favorite", "own")], 0).await.unwrap();
    let mut ids = found.songs.iter().filter_map(track_id).collect::<Vec<_>>();
    ids.sort();
    // Not the playlist's own song, not one saved elsewhere, nothing from another genre.
    assert_eq!(ids, ["local:more", "local:niche"]);
    assert!(found.more);
    let Json(none) = ask(vec![local_track("Favorite", "own")], SUGGEST_PAGES).await.unwrap();
    assert!(none.songs.is_empty() && !none.more);
    assert!(ask(Vec::new(), 0).await.unwrap().songs.is_empty());
}
