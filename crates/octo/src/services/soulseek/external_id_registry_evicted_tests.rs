//! Ids the LRU lets go stay ours: they wait in memory until the next flush writes them to the
//! archive beside the registry's file, and a lookup takes them back from either. Before this, an
//! album's track ids, once 10,000 newer ids had been registered, were relayed to Navidrome as
//! library ids (error 70, "data not found") and the app skipped track after track.

use super::*;

const MAX: usize = ExternalIdRegistry::MAX_ENTRIES;

fn temp_path() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("a temp dir");
    let path = dir.path().join("external-ids.json");
    (dir, path)
}

/// An outside album's track, as `getAlbum` registers it from the catalog's tracklist.
fn album_track(n: i32, title: &str) -> SoulseekRouting {
    SoulseekRouting {
        kind: RoutingKind::Song,
        artist: Some("Don Toliver".into()),
        title: Some(title.into()),
        album: Some("Hardstone Psycho".into()),
        duration: Some(170 + n),
        track: Some(n),
        total_tracks: Some(3),
        ..Default::default()
    }
}

fn list_album(registry: &ExternalIdRegistry) -> Vec<String> {
    ["Bandit", "Tiramisu", "Kryptonite"]
        .iter()
        .zip(1..)
        .map(|(title, n)| registry.register(album_track(n, title)))
        .collect()
}

fn fill(registry: &ExternalIdRegistry, n: usize) {
    for i in 0..n {
        registry.register(SoulseekRouting {
            kind: RoutingKind::Song,
            artist: Some("Filler".into()),
            title: Some(format!("Newer {i}")),
            ..Default::default()
        });
    }
}

fn title_of(registry: &ExternalIdRegistry, id: &str) -> Option<String> {
    registry.lookup(id).and_then(|routing| routing.snapshot().title)
}

#[test]
fn an_album_listed_before_10000_newer_ids_still_resolves_before_the_next_flush() {
    let (_dir, path) = temp_path();
    let registry = ExternalIdRegistry::new(Some(&path));
    let tracks = list_album(&registry);
    fill(&registry, MAX);
    assert!(
        tracks.iter().all(|id| !registry.in_lru(id)),
        "trimmed off the LRU"
    );
    assert_eq!(title_of(&registry, &tracks[1]).as_deref(), Some("Tiramisu"));
    assert!(
        registry.in_lru(&tracks[1]),
        "taken back as the most recently used"
    );
}

#[test]
fn an_album_listed_before_10000_newer_ids_resolves_after_a_flush_and_a_restart() {
    let (_dir, path) = temp_path();
    let tracks = {
        let registry = ExternalIdRegistry::new(Some(&path));
        let tracks = list_album(&registry);
        fill(&registry, MAX);
        registry.flush();
        assert_eq!(registry.archived_count(), tracks.len());
        tracks
    };
    // The redeploy: a fresh process over the same files.
    let restarted = ExternalIdRegistry::new(Some(&path));
    assert_eq!(restarted.count(), MAX);
    for (id, title) in tracks.iter().zip(["Bandit", "Tiramisu", "Kryptonite"]) {
        let routing = restarted.lookup(id).expect("an outside id, not a library one");
        let routing = routing.snapshot();
        assert_eq!(routing.title.as_deref(), Some(title));
        assert_eq!(routing.album.as_deref(), Some("Hardstone Psycho"));
        // Filed under the id the app holds, which still hashes the same.
        assert_eq!(ExternalIdRegistry::make_short_id(&routing), *id);
    }
    // Back in the LRU, so the next flush writes it to external-ids.json again.
    assert!(restarted.in_lru(&tracks[0]));
}

#[test]
fn an_evicted_song_keeps_its_pin_and_a_fresh_mint_merges_into_it() {
    let (_dir, path) = temp_path();
    let registry = ExternalIdRegistry::new(Some(&path));
    let tracks = list_album(&registry);
    assert!(registry.pin_video(&tracks[0], "vid-bandit", true));
    fill(&registry, MAX);
    // Listed again (the app opened the album) while it waits for the archive: the routing it
    // had, pin and all, is the one the registry holds.
    let again = registry.register(album_track(1, "Bandit"));
    assert_eq!(again, tracks[0]);
    assert_eq!(
        registry
            .lookup(&again)
            .and_then(|r| r.snapshot().you_tube_id)
            .as_deref(),
        Some("vid-bandit")
    );

    fill(&registry, MAX);
    registry.flush();
    let restarted = ExternalIdRegistry::new(Some(&path));
    assert_eq!(
        restarted
            .lookup(&tracks[0])
            .and_then(|r| r.snapshot().you_tube_id)
            .as_deref(),
        Some("vid-bandit"),
        "the pinned video came back from the archive"
    );
}

#[test]
fn a_playlist_keeping_an_evicted_id_holds_the_routing_it_had() {
    let (_dir, path) = temp_path();
    let registry = ExternalIdRegistry::new(Some(&path));
    let tracks = list_album(&registry);
    let seed = registry.peek(&tracks[2]).expect("registered").snapshot();
    fill(&registry, MAX);
    registry.set_kept("hP1", 1, vec![(tracks[2].clone(), seed)]);
    assert!(registry.is_kept(&tracks[2]));
    fill(&registry, MAX);
    assert_eq!(title_of(&registry, &tracks[2]).as_deref(), Some("Kryptonite"));
}

#[test]
fn an_id_never_handed_out_still_misses() {
    let (_dir, path) = temp_path();
    let registry = ExternalIdRegistry::new(Some(&path));
    list_album(&registry);
    fill(&registry, MAX);
    registry.flush();
    // A Navidrome id passes through as before.
    assert!(registry.lookup("2xWJ0b7PhmVQ1lD8kFnB3c").is_none());
}

#[test]
fn a_registry_in_memory_only_still_drops_what_it_trims() {
    let registry = ExternalIdRegistry::in_memory();
    let tracks = list_album(&registry);
    fill(&registry, MAX);
    assert!(registry.lookup(&tracks[0]).is_none());
    assert_eq!(registry.archived_count(), 0);
}
