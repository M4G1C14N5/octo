//! The external search. Last.fm is a wiremock server answering by the `method` query
//! parameter; the metadata service is a hand-written fake.

use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use octo_core::settings::{AppSettings, LastFmSettings, SubsonicSettings};
use tokio::sync::watch;
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::*;
use crate::services::common::test_fakes::FakeMetadata;

/// A Last.fm whose track.search answers `hits` rows ("Song 1".. by "Artist") and whose
/// artist.gettoptracks answers none.
async fn last_fm(hits: usize) -> (Arc<LastFmService>, MockServer) {
    let server = MockServer::builder().start().await;
    Mock::given(any())
        .respond_with(move |request: &Request| {
            let url = request.url.to_string();
            let tracks: Vec<String> = (1..=hits)
                .map(|i| format!(r#"{{"name":"Song {i}","artist":"Artist"}}"#))
                .collect();
            let body = if url.contains("method=track.search") {
                format!(
                    r#"{{"results":{{"trackmatches":{{"track":[{}]}}}}}}"#,
                    tracks.join(",")
                )
            } else {
                r#"{"toptracks":{"track":[]}}"#.to_string()
            };
            ResponseTemplate::new(200).set_body_string(body)
        })
        .mount(&server)
        .await;
    let settings = Arc::new(SettingsStore::for_tests(AppSettings {
        last_fm: LastFmSettings {
            api_key: "key".into(),
            ..Default::default()
        },
        ..Default::default()
    }));
    let service = Arc::new(LastFmService::with_base_url(
        settings,
        &format!("{}/", server.uri()),
    ));
    (service, server)
}

/// `OneHitLastFm`: every call answers one track.search row, Artist - Song.
async fn one_hit_last_fm() -> (Arc<LastFmService>, MockServer) {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(
            ResponseTemplate::new(200).set_body_string(
                r#"{"results":{"trackmatches":{"track":[{"name":"Song","artist":"Artist"}]}}}"#,
            ),
        )
        .mount(&server)
        .await;
    let settings = Arc::new(SettingsStore::for_tests(AppSettings {
        last_fm: LastFmSettings {
            api_key: "key".into(),
            ..Default::default()
        },
        ..Default::default()
    }));
    (
        Arc::new(LastFmService::with_base_url(
            settings,
            &format!("{}/", server.uri()),
        )),
        server,
    )
}

fn waiting(wait_for_search_durations: bool) -> Option<Arc<SettingsStore>> {
    Some(Arc::new(SettingsStore::for_tests(AppSettings {
        subsonic: SubsonicSettings {
            wait_for_search_durations,
            ..Default::default()
        },
        ..Default::default()
    })))
}

fn waiting_ms(search_duration_wait_ms: i32) -> Option<Arc<SettingsStore>> {
    Some(Arc::new(SettingsStore::for_tests(AppSettings {
        subsonic: SubsonicSettings {
            search_duration_wait_ms,
            ..Default::default()
        },
        ..Default::default()
    })))
}

/// How many track.search calls Last.fm has had.
async fn track_searches(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|r| r.url.to_string().contains("method=track.search"))
        .count()
}

fn one_song_metadata() -> Arc<FakeMetadata> {
    let metadata = Arc::new(FakeMetadata::default());
    metadata.hits.lock().insert(
        ("Artist".into(), "Song".into()),
        Song {
            artist: "Artist".into(),
            title: "Song".into(),
            ..Default::default()
        },
    );
    metadata
}

/// A gate the durations pass waits on, and the background flag it was called with.
struct DurationsGate {
    open: watch::Sender<bool>,
    started: watch::Receiver<Option<bool>>,
}

fn gate_durations(metadata: &FakeMetadata) -> DurationsGate {
    let (open, opened) = watch::channel(false);
    let (started_tx, started) = watch::channel(None);
    let started_tx = Arc::new(started_tx);
    *metadata.durations.lock() = Some(Arc::new(move |background| {
        started_tx.send_replace(Some(background));
        let mut opened = opened.clone();
        async move {
            let _ = opened.wait_for(|open| *open).await;
        }
        .boxed()
    }));
    DurationsGate { open, started }
}

#[tokio::test]
async fn pads_with_top_tracks_only_when_track_search_is_thin() {
    for (search_hits, expected_top_track_calls) in [(50, 0), (5, 1)] {
        let (last_fm, server) = last_fm(search_hits).await;
        let search = ExternalSearchService::new(Arc::new(FakeMetadata::default()), Some(last_fm), None);

        search.get("artist").await;

        let top_track_calls = server
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .filter(|r| r.url.to_string().contains("method=artist.gettoptracks"))
            .count();
        assert_eq!(top_track_calls, expected_top_track_calls, "{search_hits} hits");
    }
}

#[tokio::test]
async fn search_waits_for_you_tube_durations_only_when_configured() {
    for wait_for_durations in [true, false] {
        let metadata = one_song_metadata();
        let mut gate = gate_durations(&metadata);
        let (last_fm, _server) = one_hit_last_fm().await;
        let search = Arc::new(ExternalSearchService::new(
            metadata.clone(),
            Some(last_fm),
            waiting(wait_for_durations),
        ));

        let running = search.clone();
        let mut result = tokio::spawn(async move { running.get("song").await });
        let background = tokio::time::timeout(Duration::from_secs(5), gate.started.wait_for(Option::is_some))
            .await
            .expect("the durations pass started")
            .expect("open")
            .expect("a flag");

        // The durations pass is still running, so only a search that does not wait can be done.
        assert_eq!(background, !wait_for_durations);
        if wait_for_durations {
            assert!(!result.is_finished());
        } else {
            let songs = tokio::time::timeout(Duration::from_secs(5), &mut result)
                .await
                .expect("in time")
                .expect("joined");
            assert_eq!(songs.len(), 1);
        }
        gate.open.send_replace(true);
        if wait_for_durations {
            let songs = tokio::time::timeout(Duration::from_secs(5), result)
                .await
                .expect("in time")
                .expect("joined");
            assert_eq!(songs.len(), 1);
        }
    }
}

#[tokio::test]
async fn background_durations_run_before_the_video_prewarm() {
    let metadata = one_song_metadata();
    let mut gate = gate_durations(&metadata);
    let (prewarmed_tx, mut prewarmed) = watch::channel(false);
    let prewarmed_tx = Arc::new(prewarmed_tx);
    *metadata.prewarmed.lock() = Some(Arc::new(move || {
        prewarmed_tx.send_replace(true);
    }));
    let (last_fm, _server) = one_hit_last_fm().await;
    let search = ExternalSearchService::new(metadata.clone(), Some(last_fm), waiting(false));

    tokio::time::timeout(Duration::from_secs(5), search.get("song"))
        .await
        .expect("in time");
    tokio::time::timeout(Duration::from_secs(5), gate.started.wait_for(Option::is_some))
        .await
        .expect("the durations pass started")
        .expect("open");
    assert!(!*prewarmed.borrow());

    gate.open.send_replace(true);
    tokio::time::timeout(Duration::from_secs(5), prewarmed.wait_for(|done| *done))
        .await
        .expect("prewarmed")
        .expect("open");
}

/// track.search answers in fuzzy-relevance order; the rows are built most listened first, the
/// live take of a song is folded into the song, and the row in another script comes last.
#[tokio::test]
async fn search_rows_are_built_most_listened_first() {
    let rows = [
        ("Skyfall", "Adele", 1_430_000),
        ("Rolling in the Deep", "Adele", 2_680_000),
        ("Rolling in the Deep (Live)", "Adele", 9_000),
        ("Привет", "Адель", 5_000_000),
        ("Someone Like You", "Adele", 2_200_000),
    ];
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(move |request: &Request| {
            let tracks: Vec<String> = rows
                .iter()
                .map(|(name, artist, listeners)| {
                    format!(r#"{{"name":"{name}","artist":"{artist}","listeners":"{listeners}"}}"#)
                })
                .collect();
            let body = if request.url.to_string().contains("method=track.search") {
                format!(
                    r#"{{"results":{{"trackmatches":{{"track":[{}]}}}}}}"#,
                    tracks.join(",")
                )
            } else {
                r#"{"toptracks":{"track":[]}}"#.to_string()
            };
            ResponseTemplate::new(200).set_body_string(body)
        })
        .mount(&server)
        .await;
    let settings = Arc::new(SettingsStore::for_tests(AppSettings {
        last_fm: LastFmSettings {
            api_key: "key".into(),
            ..Default::default()
        },
        ..Default::default()
    }));
    let last_fm = Arc::new(LastFmService::with_base_url(
        settings,
        &format!("{}/", server.uri()),
    ));
    let metadata = Arc::new(FakeMetadata::default());
    for (title, artist, _) in rows {
        metadata.hits.lock().insert(
            (artist.into(), title.into()),
            Song {
                artist: artist.into(),
                title: title.into(),
                ..Default::default()
            },
        );
    }
    let search = ExternalSearchService::new(metadata, Some(last_fm), waiting(false));

    let songs = search.get("adele").await;

    let titles: Vec<&str> = songs.iter().map(|song| song.title.as_str()).collect();
    assert_eq!(
        titles,
        ["Rolling in the Deep", "Someone Like You", "Skyfall", "Привет"]
    );
}
// ---- empty inputs and limits -------------------------------------------------------------

/// A search waits for the lengths at most its budget, then answers with what it has.
#[tokio::test]
async fn a_search_answers_when_its_wait_for_lengths_runs_out() {
    let metadata = one_song_metadata();
    let mut gate = gate_durations(&metadata);
    let (last_fm, _server) = one_hit_last_fm().await;
    let search = ExternalSearchService::new(metadata.clone(), Some(last_fm), waiting_ms(200));

    let started = std::time::Instant::now();
    let songs = tokio::time::timeout(Duration::from_secs(5), search.get("song"))
        .await
        .expect("answered while the lengths are still being looked up");

    assert_eq!(songs.len(), 1);
    assert!(started.elapsed() >= Duration::from_millis(200));
    assert_eq!(*gate.started.borrow_and_update(), Some(false));
    gate.open.send_replace(true);
}

/// A wait of 0 is the background mode: the search does not wait at all.
#[tokio::test]
async fn a_wait_of_zero_never_waits() {
    let metadata = one_song_metadata();
    let mut gate = gate_durations(&metadata);
    let (last_fm, _server) = one_hit_last_fm().await;
    let search = ExternalSearchService::new(metadata.clone(), Some(last_fm), waiting_ms(0));

    let songs = tokio::time::timeout(Duration::from_secs(5), search.get("song"))
        .await
        .expect("answered");
    assert_eq!(songs.len(), 1);
    let background = tokio::time::timeout(Duration::from_secs(5), gate.started.wait_for(Option::is_some))
        .await
        .expect("the durations pass started")
        .expect("open")
        .expect("a flag");
    assert!(background);
    gate.open.send_replace(true);
}

/// The same words again, in any case and spacing, answer from the last build: Last.fm is not
/// asked again, the rows take the lengths found since, and the kept list itself is unchanged.
#[tokio::test]
async fn a_repeated_query_answers_from_the_last_build_with_lengths_found_since() {
    let metadata = one_song_metadata();
    let (last_fm, server) = one_hit_last_fm().await;
    let search = ExternalSearchService::new(metadata.clone(), Some(last_fm), waiting(false));

    let first = search.get("song").await;
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].duration, None);
    metadata.lengths_now.lock().insert("Song".into(), 245);

    let again = search.get("  SONG ").await;

    assert_eq!(track_searches(&server).await, 1);
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].duration, Some(245));
    assert_eq!(first[0].duration, None);
    assert_eq!(search.get("song").await[0].duration, Some(245));
    // Another query is built.
    search.get("song two").await;
    assert_eq!(track_searches(&server).await, 2);
}

/// A build with no rows (Last.fm found nothing, or it failed) is not kept.
#[tokio::test]
async fn a_build_with_no_rows_is_built_again() {
    let (last_fm, server) = last_fm(0).await;
    let search = ExternalSearchService::new(Arc::new(FakeMetadata::default()), Some(last_fm), waiting(false));

    assert!(search.get("nothing").await.is_empty());
    assert!(search.get("nothing").await.is_empty());

    assert_eq!(track_searches(&server).await, 2);
}

#[tokio::test]
async fn album_searches_are_kept_by_query_and_limit() {
    let metadata = Arc::new(FakeMetadata::default());
    metadata.album_hits.lock().push(Album {
        title: "Album".into(),
        ..Default::default()
    });
    let search = ExternalSearchService::new(metadata.clone(), None, None);

    assert_eq!(search.get_albums("Album", 5).await.len(), 1);
    assert_eq!(search.get_albums(" album", 5).await.len(), 1);
    assert_eq!(*metadata.album_searches.lock(), 1);
    search.get_albums("album", 10).await;
    assert_eq!(*metadata.album_searches.lock(), 2);

    let empty = Arc::new(FakeMetadata::default());
    let search = ExternalSearchService::new(empty.clone(), None, None);
    search.get_albums("none", 5).await;
    search.get_albums("none", 5).await;
    assert_eq!(*empty.album_searches.lock(), 2);
}

#[test]
fn kept_results_expire_after_their_time_and_the_oldest_go_past_the_limit() {
    let kept: RecentResults<i32> = RecentResults::new(Duration::from_secs(600), 2);
    let start = Instant::now();
    kept.put(recent_key(" A "), Arc::new(vec![1]), start);
    assert_eq!(
        kept.get("a", start + Duration::from_secs(599)).as_deref(),
        Some(&vec![1])
    );
    assert!(kept.get("a", start + Duration::from_secs(600)).is_none());
    // Gone once expired.
    assert!(kept.get("a", start).is_none());

    kept.put("a".into(), Arc::new(vec![1]), start);
    kept.put("b".into(), Arc::new(vec![2]), start);
    kept.put("a".into(), Arc::new(vec![10]), start);
    kept.put("c".into(), Arc::new(vec![3]), start);
    // "b" was the oldest once "a" was kept again.
    assert!(kept.get("b", start).is_none());
    assert_eq!(kept.get("a", start).as_deref(), Some(&vec![10]));
    assert_eq!(kept.get("c", start).as_deref(), Some(&vec![3]));
    assert_eq!(RECENT_RESULTS_TTL, Duration::from_secs(600));
    assert_eq!(RECENT_RESULTS_MAX, 256);
}

/// A blank query is no discovery, nor is no Last.fm key with a catalog that finds nothing; a
/// blank album query or limit is none.
#[tokio::test]
async fn nothing_to_search_with_is_no_results() {
    let metadata = one_song_metadata();
    let search = ExternalSearchService::new(metadata.clone(), None, None);
    assert!(search.get("song").await.is_empty());
    let (last_fm, _server) = one_hit_last_fm().await;
    let search = ExternalSearchService::new(metadata, Some(last_fm), None);
    assert!(search.get("   ").await.is_empty());
    assert!(search.get_albums("", 5).await.is_empty());
    assert!(search.get_albums("song", 0).await.is_empty());
}

fn catalog_metadata() -> Arc<FakeMetadata> {
    let metadata = one_song_metadata();
    metadata.hits.lock().insert(
        ("Deezer Artist".into(), "Deezer Song".into()),
        Song {
            artist: "Deezer Artist".into(),
            title: "Deezer Song".into(),
            ..Default::default()
        },
    );
    *metadata.catalog_tracks.lock() = Some(vec![
        ("Deezer Artist".into(), "Deezer Song".into()),
        ("deezer artist".into(), "DEEZER SONG".into()),
    ]);
    metadata
}

/// When Deezer's catalog search answers, it takes priority over Last.fm (zero Last.fm calls).
#[tokio::test]
async fn catalog_search_is_preferred_over_last_fm_even_when_last_fm_key_is_set() {
    let metadata = catalog_metadata();
    let (last_fm, server) = one_hit_last_fm().await;
    let search = ExternalSearchService::new(metadata, Some(last_fm), waiting(false));

    let titles: Vec<String> = search
        .get("song")
        .await
        .iter()
        .map(|song| song.title.clone())
        .collect();

    assert_eq!(titles, ["Deezer Song"]);
    assert_eq!(track_searches(&server).await, 0);
}

/// Without a Last.fm key the rows are the catalog's own track search, deduped.
#[tokio::test]
async fn no_last_fm_key_searches_the_catalog() {
    let search = ExternalSearchService::new(catalog_metadata(), None, None);

    let titles: Vec<String> = search
        .get("song")
        .await
        .iter()
        .map(|song| song.title.clone())
        .collect();

    assert_eq!(titles, ["Deezer Song"]);
}

/// A Last.fm that refuses the key (invalid, suspended, no Pro) answers 403 with error 10.
async fn refusing_last_fm() -> (Arc<LastFmService>, MockServer) {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(403).set_body_string(
            r#"{"error":10,"message":"Invalid API key - You must be granted a valid key by last.fm"}"#,
        ))
        .mount(&server)
        .await;
    let settings = Arc::new(SettingsStore::for_tests(AppSettings {
        last_fm: LastFmSettings {
            api_key: "key".into(),
            ..Default::default()
        },
        ..Default::default()
    }));
    (
        Arc::new(LastFmService::with_base_url(
            settings,
            &format!("{}/", server.uri()),
        )),
        server,
    )
}

/// A refused Last.fm key on the fallback path is remembered and never asked again.
#[tokio::test]
async fn a_refused_key_is_not_asked_again_when_catalogs_are_empty() {
    let (last_fm, server) = refusing_last_fm().await;
    let search = ExternalSearchService::new(
        Arc::new(FakeMetadata::default()),
        Some(Arc::clone(&last_fm)),
        waiting(false),
    );

    assert!(search.get("song").await.is_empty());
    assert!(last_fm.key().refused());
    assert!(!last_fm.key_usable_for("track.search"));

    assert!(search.get("other song").await.is_empty());
    assert_eq!(track_searches(&server).await, 1);
}

/// Album ownership is let go once the song build has looked its rows up, while the build
/// still waits for lengths; with the songs kept from before, at once.
#[tokio::test]
async fn row_lookups_are_done_before_the_wait_for_lengths_and_at_once_from_the_kept_build() {
    let metadata = one_song_metadata();
    let gate = gate_durations(&metadata);
    let (last_fm, _server) = one_hit_last_fm().await;
    let search = Arc::new(ExternalSearchService::new(
        metadata,
        Some(last_fm),
        waiting_ms(5000),
    ));

    let looked_up = search.rows_looked_up("song");
    let running = search.clone();
    let build = tokio::spawn(async move { running.get("song").await });
    tokio::time::timeout(Duration::from_secs(3), looked_up)
        .await
        .expect("let go while the lengths are still awaited");
    assert!(!build.is_finished());
    gate.open.send_replace(true);
    build.await.expect("built");

    let again = search.rows_looked_up("song");
    search.get("song").await;
    tokio::time::timeout(Duration::from_millis(200), again)
        .await
        .expect("at once from the kept build");
}

// ---- the catalog's rows are ordered by how well they match the query ---------------------

/// What a person types to find one song: its title, then its artist.
const AFTER_THE_STORM: &str = "after the storm kali uchis";

/// The artists of the rows the catalog answers, once ordered for [`AFTER_THE_STORM`]: the song by
/// the artist typed first, then the rows that tie keep the catalog's order.
const AFTER_THE_STORM_ARTISTS: [&str; 4] = ["Kali Uchis", "Mumford & Sons", "Bethel Music", "Aaron Smith"];

/// A catalog whose track search lists the "After the Storm" songs the better-known first, with a
/// row for each so the build keeps them all.
fn after_the_storm_catalog() -> Arc<FakeMetadata> {
    let rows = [
        ("Mumford & Sons", "After the Storm"),
        ("Bethel Music", "After the Storm"),
        (
            "Kali Uchis",
            "After The Storm (feat. Tyler, The Creator & Bootsy Collins)",
        ),
        ("Aaron Smith", "After the Storm"),
    ];
    let metadata = Arc::new(FakeMetadata::default());
    for (artist, title) in rows {
        metadata.hits.lock().insert(
            (artist.into(), title.into()),
            Song {
                artist: artist.into(),
                title: title.into(),
                ..Default::default()
            },
        );
    }
    *metadata.catalog_tracks.lock() = Some(
        rows.iter()
            .map(|(artist, title)| (artist.to_string(), title.to_string()))
            .collect(),
    );
    metadata
}

fn artists_of(songs: &[Song]) -> Vec<&str> {
    songs.iter().map(|song| song.artist.as_str()).collect()
}

/// Without a Last.fm key the catalog's rows are the answer: the song by the artist typed goes
/// first, not the better-known songs that only share its title.
#[tokio::test]
async fn without_a_last_fm_key_the_catalog_rows_put_the_named_artists_song_first() {
    let search = ExternalSearchService::new(after_the_storm_catalog(), None, None);

    let songs = search.get(AFTER_THE_STORM).await;

    assert_eq!(artists_of(&songs), AFTER_THE_STORM_ARTISTS);
}

// ---- iTunes Search API primary + /lookup padding + Deezer fallback -----------------------

struct ItunesTestHarness {
    apple: MockServer,
    deezer: MockServer,
    last_fm_server: MockServer,
    _shim: MockServer,
    registry: Arc<crate::services::soulseek::ExternalIdRegistry>,
    hints: Arc<crate::services::cover_art::ArtworkHints>,
    search: ExternalSearchService,
}

impl ItunesTestHarness {
    async fn new() -> Self {
        use crate::services::apple::{AppleCatalog, ApplePace, PaceConfig};
        use crate::services::cover_art::{ArtworkHints, CoverArtAggregator};
        use crate::services::metadata::{DeezerMetadataService, DeezerRateLimitHandler, DeezerRateLimiter};
        use crate::services::soulseek::{ExternalIdRegistry, SoulseekMetadataService};
        use crate::services::you_tube::YouTubeResolver;

        let apple_server = MockServer::start().await;
        let deezer_server = MockServer::start().await;
        let last_fm_server = MockServer::start().await;
        let shim_server = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"tracks":[]}"#))
            .mount(&shim_server)
            .await;

        let settings = Arc::new(SettingsStore::for_tests(AppSettings {
            last_fm: LastFmSettings {
                api_key: String::new(),
                ..Default::default()
            },
            subsonic: SubsonicSettings {
                wait_for_search_durations: false,
                ..Default::default()
            },
            ..Default::default()
        }));

        let limiter = Arc::new(DeezerRateLimiter::new());
        let http = Arc::new(DeezerRateLimitHandler::new(limiter));
        let deezer = Arc::new(DeezerMetadataService::with_base_url(
            http,
            Arc::clone(&settings),
            &deezer_server.uri(),
        ));
        let registry = Arc::new(ExternalIdRegistry::in_memory());
        let hints = Arc::new(ArtworkHints::new());
        let metadata = Arc::new(SoulseekMetadataService::new(
            Arc::new(YouTubeResolver::with_base_url(Some(&shim_server.uri()))),
            Arc::clone(&registry),
            deezer,
            Arc::new(CoverArtAggregator::new(Vec::new())),
            None,
        ));
        let pace = Arc::new(ApplePace::new(PaceConfig::unpaced()));
        let apple = Arc::new(AppleCatalog::with_bases(
            pace,
            &apple_server.uri(),
            &apple_server.uri(),
            None,
        ));
        metadata.use_apple(apple, Arc::clone(&hints));

        let last_fm = Arc::new(LastFmService::with_base_url(
            Arc::clone(&settings),
            &format!("{}/", last_fm_server.uri()),
        ));
        let search = ExternalSearchService::new(metadata, Some(last_fm), Some(settings));

        Self {
            apple: apple_server,
            deezer: deezer_server,
            last_fm_server,
            _shim: shim_server,
            registry,
            hints,
            search,
        }
    }
}

fn itunes_song_json(
    track_id: u64,
    artist_id: u64,
    artist: &str,
    title: &str,
    album: &str,
    ms: u64,
    explicitness: &str,
) -> serde_json::Value {
    serde_json::json!({
        "wrapperType": "track",
        "kind": "song",
        "trackId": track_id,
        "artistId": artist_id,
        "collectionId": track_id + 10_000,
        "artistName": artist,
        "trackName": title,
        "collectionName": album,
        "trackTimeMillis": ms,
        "releaseDate": "2001-03-12T08:00:00Z",
        "trackExplicitness": explicitness,
        "artworkUrl100": format!("https://is1-ssl.mzstatic.com/image/thumb/Music/{track_id}.jpg/100x100bb.jpg"),
        "primaryGenreName": "Electronic"
    })
}

/// Primary iTunes search with blank LASTFM_API_KEY: returns ranked, version-folded,
/// clean+explicit-folded hits with zero Deezer HTTP calls and zero Last.fm HTTP calls,
/// pre-seeding TrackMeta cache, ArtworkHints, and deterministic legacy IDs.
#[tokio::test]
async fn itunes_primary_search_seeds_cache_and_hints_with_zero_deezer_and_last_fm_calls() {
    use octo_core::soulseek::{RoutingKind, SoulseekRouting};
    use wiremock::matchers::path;

    let h = ItunesTestHarness::new().await;
    let mut results = vec![
        itunes_song_json(1001, 5468295, "Daft Punk", "Around the World", "Homework", 429_000, "cleaned"),
        itunes_song_json(1002, 5468295, "Daft Punk", "Around the World", "Homework", 429_000, "explicit"),
        itunes_song_json(
            1003,
            5468295,
            "Daft Punk",
            "Around the World (Live)",
            "Alive 1997",
            310_000,
            "notExplicit",
        ),
        itunes_song_json(1004, 999999, "Дафт Панк", "Вокруг света", "Альбом", 210_000, "notExplicit"),
    ];
    for i in 1..=20 {
        results.push(itunes_song_json(
            2000 + i,
            5468295,
            "Daft Punk",
            &format!("Track {i}"),
            "Discovery",
            200_000 + i * 1_000,
            "notExplicit",
        ));
    }

    Mock::given(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resultCount": results.len(),
            "results": results
        })))
        .mount(&h.apple)
        .await;

    let songs = h.search.get("daft punk").await;
    assert_eq!(songs.len(), 22, "20 tracks + Around the World (folded) + Cyrillic row last");
    assert_eq!(songs[0].artist, "Daft Punk");
    assert_eq!(songs[0].title, "Around the World");
    assert_eq!(songs[0].album, "Homework");
    assert_eq!(songs[0].duration, Some(429));
    assert_eq!(songs[0].year, Some(2001));
    assert_eq!(songs[0].explicit_content_lyrics, Some(1), "explicit wins over cleaned");
    assert_eq!(songs.last().unwrap().artist, "Дафт Панк", "non-Latin row demoted last");
    assert!(
        !songs.iter().any(|s| s.title.contains("(Live)")),
        "live variant folded into studio row"
    );

    // Zero ID drift: matches legacy make_short_id(duration=None) while carrying Apple catalog length.
    let legacy_id = crate::services::soulseek::ExternalIdRegistry::make_short_id(&SoulseekRouting {
        kind: RoutingKind::Song,
        artist: Some("Daft Punk".into()),
        title: Some("Around the World".into()),
        duration: None,
        ..Default::default()
    });
    assert_eq!(songs[0].id, legacy_id);
    let routing = h.registry.lookup(&songs[0].id).expect("registered").snapshot();
    assert_eq!(routing.duration, None);
    assert_eq!(routing.catalog_seconds, Some(429));
    assert_eq!(routing.catalog_seconds_from, Some(CatalogSource::Apple));

    // ArtworkHints seeded for both song and album with 1000x1000bb.jpg URL.
    let hinted_song = h.hints.for_routing(&SoulseekRouting {
        kind: RoutingKind::Song,
        artist: Some("Daft Punk".into()),
        title: Some("Around the World".into()),
        ..Default::default()
    });
    assert_eq!(
        hinted_song.as_deref(),
        Some("https://is1-ssl.mzstatic.com/image/thumb/Music/1002.jpg/1000x1000bb.jpg")
    );
    let hinted_album = h.hints.for_routing(&SoulseekRouting {
        kind: RoutingKind::Album,
        artist: Some("Daft Punk".into()),
        album: Some("Homework".into()),
        ..Default::default()
    });
    assert!(hinted_album.is_some());

    // Zero HTTP requests to Deezer or Last.fm!
    assert_eq!(
        h.deezer.received_requests().await.unwrap_or_default().len(),
        0,
        "enrich_search_rows must hit pre-seeded cache with 0 Deezer HTTP calls"
    );
    assert_eq!(
        h.last_fm_server.received_requests().await.unwrap_or_default().len(),
        0,
        "Last.fm must receive 0 requests when API key is blank"
    );
    // Above THIN_SEARCH_THRESHOLD (20): no /lookup request issued.
    let apple_reqs = h.apple.received_requests().await.unwrap_or_default();
    assert_eq!(apple_reqs.len(), 1);
    assert_eq!(apple_reqs[0].url.path(), "/search");
}

/// Thin iTunes search (< 20 hits) pads via /lookup?id={artistId}&entity=song, ignoring the leading
/// wrapperType=artist row and deduplicating against initial hits.
#[tokio::test]
async fn itunes_thin_search_pads_via_lookup_and_deduplicates() {
    use wiremock::matchers::{path, query_param};

    let h = ItunesTestHarness::new().await;
    Mock::given(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resultCount": 2,
            "results": [
                itunes_song_json(101, 5468295, "Daft Punk", "One More Time", "Discovery", 320_000, "notExplicit"),
                itunes_song_json(102, 5468295, "Daft Punk", "Aerodynamic", "Discovery", 207_000, "notExplicit"),
            ]
        })))
        .mount(&h.apple)
        .await;
    Mock::given(path("/lookup"))
        .and(query_param("id", "5468295"))
        .and(query_param("entity", "song"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resultCount": 4,
            "results": [
                { "wrapperType": "artist", "artistType": "Artist", "artistName": "Daft Punk", "artistId": 5468295 },
                itunes_song_json(101, 5468295, "Daft Punk", "One More Time", "Discovery", 320_000, "notExplicit"),
                itunes_song_json(103, 5468295, "Daft Punk", "Digital Love", "Discovery", 298_000, "notExplicit"),
                itunes_song_json(104, 5468295, "Daft Punk", "Harder, Better, Faster, Stronger", "Discovery", 224_000, "notExplicit"),
            ]
        })))
        .mount(&h.apple)
        .await;

    let songs = h.search.get("daft punk").await;
    let titles: Vec<&str> = songs.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(
        titles,
        [
            "One More Time",
            "Aerodynamic",
            "Digital Love",
            "Harder, Better, Faster, Stronger"
        ]
    );
    assert_eq!(h.deezer.received_requests().await.unwrap_or_default().len(), 0);
    assert_eq!(
        h.last_fm_server.received_requests().await.unwrap_or_default().len(),
        0
    );
}

/// Thin iTunes search falls back to Deezer artist top tracks when /lookup is busy.
#[tokio::test]
async fn itunes_thin_search_falls_back_to_deezer_artist_top_when_lookup_busy() {
    use wiremock::matchers::path;

    let h = ItunesTestHarness::new().await;
    Mock::given(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resultCount": 1,
            "results": [
                itunes_song_json(101, 5468295, "Daft Punk", "One More Time", "Discovery", 320_000, "notExplicit"),
            ]
        })))
        .mount(&h.apple)
        .await;
    Mock::given(path("/lookup"))
        .respond_with(ResponseTemplate::new(429))
        .mount(&h.apple)
        .await;
    Mock::given(path("/search/artist"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{ "id": 27, "name": "Daft Punk", "nb_fan": 4_000_000, "nb_album": 30 }]
        })))
        .mount(&h.deezer)
        .await;
    Mock::given(path("/artist/27/top"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [
                {
                    "id": 11,
                    "title": "One More Time",
                    "duration": 320,
                    "readable": true,
                    "artist": { "id": 27, "name": "Daft Punk" },
                    "album": { "id": 302127, "title": "Discovery" }
                },
                {
                    "id": 12,
                    "title": "Instant Crush",
                    "duration": 337,
                    "readable": true,
                    "artist": { "id": 27, "name": "Daft Punk" },
                    "album": { "id": 6575789, "title": "Random Access Memories" }
                }
            ]
        })))
        .mount(&h.deezer)
        .await;

    let songs = h.search.get("daft punk").await;
    let titles: Vec<&str> = songs.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(titles, ["One More Time", "Instant Crush"]);
}

/// When iTunes returns 429 (Busy), falls back seamlessly to Deezer without caching the degraded
/// result, so the next search once iTunes recovers returns iTunes hits.
#[tokio::test]
async fn itunes_429_busy_falls_back_to_deezer_without_caching_failure() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use wiremock::matchers::path;

    let h = ItunesTestHarness::new().await;
    let apple_calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&apple_calls);
    Mock::given(path("/search"))
        .respond_with(move |_req: &Request| {
            let n = counter.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                ResponseTemplate::new(429)
            } else {
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "resultCount": 1,
                    "results": [
                        itunes_song_json(501, 5468295, "Daft Punk", "Around the World", "Homework", 429_000, "notExplicit")
                    ]
                }))
            }
        })
        .mount(&h.apple)
        .await;
    Mock::given(path("/lookup"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resultCount": 0,
            "results": []
        })))
        .mount(&h.apple)
        .await;
    Mock::given(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{
                "id": 999,
                "title": "Deezer Fallback Song",
                "duration": 215,
                "artist": { "id": 27, "name": "Daft Punk" },
                "album": { "id": 302127, "title": "Homework" }
            }]
        })))
        .mount(&h.deezer)
        .await;
    Mock::given(path("/search/artist"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({ "data": [] })))
        .mount(&h.deezer)
        .await;

    // First search: iTunes 429 -> Deezer fallback serves seamlessly.
    let first = h.search.get("around the world").await;
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].title, "Deezer Fallback Song");

    // Second search: failure was NOT cached, so iTunes is asked again and wins.
    let second = h.search.get("around the world").await;
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].title, "Around the World");
    assert_eq!(apple_calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        h.last_fm_server.received_requests().await.unwrap_or_default().len(),
        0
    );
}

/// When iTunes returns empty (NoData), falls back seamlessly to Deezer with zero Last.fm calls.
#[tokio::test]
async fn itunes_empty_no_data_falls_back_to_deezer_with_zero_last_fm_calls() {
    use wiremock::matchers::path;

    let h = ItunesTestHarness::new().await;
    Mock::given(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resultCount": 0,
            "results": []
        })))
        .mount(&h.apple)
        .await;
    Mock::given(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{
                "id": 999,
                "title": "Rare Indie Track",
                "duration": 180,
                "artist": { "id": 12, "name": "Obscure Band" },
                "album": { "id": 34, "title": "Demo" }
            }]
        })))
        .mount(&h.deezer)
        .await;

    let songs = h.search.get("rare indie track").await;
    assert_eq!(songs.len(), 1);
    assert_eq!(songs[0].title, "Rare Indie Track");
    assert_eq!(
        h.last_fm_server.received_requests().await.unwrap_or_default().len(),
        0
    );
}
