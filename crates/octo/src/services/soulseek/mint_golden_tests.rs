//! Every mint keeps the id it always made: the catalog's length rides beside the mint length and
//! never enters the id. The literals below are the ids `make_short_id` gives these seeds.

use octo_core::models::radio::last_fm_radio_state::LastFmRadioTrack;
use octo_core::soulseek::catalog_length::CatalogSource;
use octo_core::soulseek::{RoutingKind, SoulseekRouting};

use crate::services::last_fm::last_fm_radio_state_store::route_track;
use crate::services::library::for_you_lists::{CatalogTrackSong, catalog_song};
use crate::services::soulseek::ExternalIdRegistry;

fn song(artist: &str, title: &str, duration: Option<i32>, video: Option<&str>) -> SoulseekRouting {
    SoulseekRouting {
        kind: RoutingKind::Song,
        artist: Some(artist.into()),
        title: Some(title.into()),
        duration,
        you_tube_id: video.map(str::to_string),
        ..Default::default()
    }
}

#[test]
fn the_seed_rule_is_unchanged() {
    let cases = [
        (
            song("Daft Punk", "Emotion", Some(417), None),
            "19DUsOXGY6lw1REIhOxvY7",
        ),
        (song("Justice", "Genesis", None, None), "iifOmpwrG86v9odLD8pbY0"),
        (song("Adele", "Hello", Some(295), None), "p4Yoma2ntAiZ6MYjh4prq3"),
        (
            song("Kavinsky", "Nightcall", Some(258), Some("vid-named")),
            "CtsPiQtidEWdrEveNDX6z6",
        ),
        (
            song("Mr. Oizo", "Positif", Some(200), None),
            "XfVfNeuxSx0qe4jQMijVO7",
        ),
    ];
    for (routing, golden) in cases {
        assert_eq!(ExternalIdRegistry::make_short_id(&routing), golden, "{routing:?}");
        // The new fields never reach the seed.
        let with_facts = SoulseekRouting {
            catalog_seconds: Some(1),
            catalog_seconds_from: Some(CatalogSource::Deezer),
            stream_seconds: Some(2),
            not_provable: true,
            ..routing
        };
        assert_eq!(ExternalIdRegistry::make_short_id(&with_facts), golden);
    }
}

#[test]
fn the_for_you_and_radio_mints_keep_their_ids_and_name_the_catalog_length() {
    let registry = ExternalIdRegistry::in_memory();
    let made = catalog_song(
        &registry,
        &CatalogTrackSong {
            title: "Hello",
            artist: "Adele",
            artist_id: None,
            album: None,
            album_id: None,
            cover_url: None,
            duration: Some(295),
        },
    );
    assert_eq!(made.id, "p4Yoma2ntAiZ6MYjh4prq3");
    let r = registry.lookup(&made.id).expect("registered").snapshot();
    assert_eq!((r.catalog_seconds, r.duration), (Some(295), Some(295)));

    let mut track = LastFmRadioTrack {
        artist: "Kavinsky".into(),
        title: "Nightcall".into(),
        duration: Some(258),
        you_tube_id: Some("vid-named".into()),
        you_tube_seconds: Some(259),
        catalog_seconds: Some(257),
        catalog_from: Some(CatalogSource::LastFm),
        ..Default::default()
    };
    route_track(&registry, &mut track);
    let id = track.resolved_id.clone().expect("routed");
    assert_eq!(id, "CtsPiQtidEWdrEveNDX6z6");
    let r = registry.lookup(&id).expect("registered").snapshot();
    assert_eq!((r.catalog_seconds, r.stream_seconds), (Some(257), Some(259)));
}

#[tokio::test]
async fn a_scrobble_re_mints_the_same_id() {
    let registry = std::sync::Arc::new(ExternalIdRegistry::in_memory());
    let id = registry.register(song("Daft Punk", "Emotion", Some(417), None));
    registry.remember_catalog(&id, Some(416), CatalogSource::Deezer);
    // The scrobble path rebuilds the song from its id and mints it again from its mint length.
    let route = registry.lookup(&id).expect("registered").snapshot();
    let again = registry.register(song(
        route.artist.as_deref().unwrap_or(""),
        route.title.as_deref().unwrap_or(""),
        route.duration,
        None,
    ));
    assert_eq!(again, id);
    assert_eq!(id, "19DUsOXGY6lw1REIhOxvY7");
}

#[tokio::test]
async fn itunes_song_hit_mints_exact_legacy_id_with_apple_catalog_length() {
    use std::sync::Arc;

    use octo_core::metadata::apple_as_deezer::{AppleRead, itunes_song_hits};
    use serde_json::json;

    let payload = json!({
        "resultCount": 1,
        "results": [{
            "wrapperType": "track",
            "kind": "song",
            "trackId": 697195787,
            "artistId": 5468295,
            "collectionId": 697194953,
            "artistName": "Daft Punk",
            "trackName": "Around the World",
            "collectionName": "Homework",
            "trackTimeMillis": 429000,
            "releaseDate": "1997-01-20T08:00:00Z",
            "trackExplicitness": "notExplicit",
            "artworkUrl100": "https://is1-ssl.mzstatic.com/image/thumb/Music/cover.jpg/100x100bb.jpg",
            "primaryGenreName": "Electronic"
        }]
    });
    let AppleRead::Read(hits) = itunes_song_hits(&payload) else {
        panic!("iTunes fixture must parse");
    };
    let hit = &hits[0];

    let registry = Arc::new(ExternalIdRegistry::in_memory());
    // Legacy placeholder mint: duration_seconds = None.
    let legacy_id = registry.register(song(&hit.artist, &hit.title, None, None));

    // iTunes placeholder mint: duration_seconds stays None; trackTimeMillis goes only into
    // catalog_seconds under CatalogSource::Apple so existing Liked Songs & hearts keep exact IDs.
    let itunes_id = registry.register(SoulseekRouting {
        kind: RoutingKind::Song,
        artist: Some(hit.artist.clone()),
        title: Some(hit.title.clone()),
        duration: None,
        ..Default::default()
    });
    assert_eq!(itunes_id, legacy_id);

    registry.remember_catalog(&itunes_id, hit.duration_seconds, CatalogSource::Apple);
    let snapshot = registry.lookup(&itunes_id).expect("registered").snapshot();
    assert_eq!(snapshot.duration, None, "mint duration must stay None");
    assert_eq!(snapshot.catalog_seconds, Some(429));
    assert_eq!(snapshot.catalog_seconds_from, Some(CatalogSource::Apple));
    assert_eq!(
        ExternalIdRegistry::catalog_of(&snapshot),
        Some(429),
        "shown catalog length reflects Apple duration"
    );
}
