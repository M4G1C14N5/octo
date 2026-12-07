//! The archive of evicted ids: what goes in is read back, across a reopen, within its bound.

use octo_core::soulseek::RoutingKind;

use super::*;

fn song(title: &str) -> SoulseekRouting {
    SoulseekRouting {
        kind: RoutingKind::Song,
        artist: Some("Don Toliver".into()),
        title: Some(title.into()),
        album: Some("Hardstone Psycho".into()),
        duration: Some(180),
        ..Default::default()
    }
}

fn temp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("a temp dir");
    let path = dir.path().join("external-ids-evicted.jsonl");
    (dir, path)
}

#[test]
fn an_archived_routing_is_read_back_and_survives_a_reopen() {
    let (_dir, path) = temp();
    let archive = IdArchive::open(path.clone(), 10);
    archive
        .put(&[("a".into(), song("Bandit")), ("b".into(), song("Tiramisu"))])
        .expect("written");
    assert_eq!(archive.get("a").and_then(|r| r.title).as_deref(), Some("Bandit"));
    assert_eq!(
        archive.get("b").and_then(|r| r.title).as_deref(),
        Some("Tiramisu")
    );
    assert!(archive.get("c").is_none());

    let reopened = IdArchive::open(path, 10);
    assert_eq!(reopened.count(), 2);
    assert_eq!(
        reopened.get("b").and_then(|r| r.album).as_deref(),
        Some("Hardstone Psycho")
    );
}

#[test]
fn an_id_archived_again_reads_its_newest_routing() {
    let (_dir, path) = temp();
    let archive = IdArchive::open(path.clone(), 10);
    archive.put(&[("a".into(), song("Old"))]).expect("written");
    archive.put(&[("a".into(), song("New"))]).expect("written");
    assert_eq!(archive.count(), 1);
    assert_eq!(archive.get("a").and_then(|r| r.title).as_deref(), Some("New"));
    let reopened = IdArchive::open(path, 10);
    assert_eq!(reopened.get("a").and_then(|r| r.title).as_deref(), Some("New"));
}

#[test]
fn past_the_bound_the_oldest_archived_go_first() {
    let (_dir, path) = temp();
    let archive = IdArchive::open(path.clone(), 3);
    for n in 0..5 {
        archive
            .put(&[(format!("id{n}"), song(&format!("Song {n}")))])
            .expect("written");
    }
    assert_eq!(archive.count(), 3);
    assert!(archive.get("id0").is_none());
    assert!(archive.get("id1").is_none());
    assert!(archive.get("id4").is_some());
    let reopened = IdArchive::open(path, 3);
    assert_eq!(reopened.count(), 3);
    assert!(reopened.get("id1").is_none());
    assert!(reopened.get("id2").is_some());
}

#[test]
fn a_line_cut_short_by_a_crash_is_dropped_and_the_next_line_starts_clean() {
    let (_dir, path) = temp();
    {
        let archive = IdArchive::open(path.clone(), 10);
        archive.put(&[("a".into(), song("Whole"))]).expect("written");
    }
    let mut file = OpenOptions::new().append(true).open(&path).expect("opens");
    file.write_all(br#"{"Id":"b","Routing":{"Ti"#).expect("writes");
    drop(file);

    let reopened = IdArchive::open(path.clone(), 10);
    assert_eq!(reopened.count(), 1);
    reopened.put(&[("c".into(), song("After"))]).expect("written");
    assert_eq!(reopened.get("a").and_then(|r| r.title).as_deref(), Some("Whole"));
    assert_eq!(reopened.get("c").and_then(|r| r.title).as_deref(), Some("After"));
    let again = IdArchive::open(path, 10);
    assert_eq!(again.count(), 2);
    assert!(again.get("b").is_none());
}

#[test]
fn the_file_is_compacted_to_the_indexed_lines() {
    let (_dir, path) = temp();
    let archive = IdArchive::open(path.clone(), 10);
    // The same few ids again and again: the file grows, the index does not.
    for round in 0..IdArchive::COMPACT_MIN_LINES {
        let id = format!("id{}", round % 5);
        archive
            .put(&[(id, song(&format!("Round {round}")))])
            .expect("written");
    }
    let lines = std::fs::read_to_string(&path).expect("reads").lines().count();
    assert!(lines < 20, "compacted: {lines} lines");
    let last = IdArchive::COMPACT_MIN_LINES - 1;
    let id = format!("id{}", last % 5);
    let title = format!("Round {last}");
    assert_eq!(
        archive.get(&id).and_then(|r| r.title).as_deref(),
        Some(title.as_str())
    );
    let reopened = IdArchive::open(path, 10);
    assert_eq!(reopened.count(), 5);
    assert_eq!(
        reopened.get(&id).and_then(|r| r.title).as_deref(),
        Some(title.as_str())
    );
}

#[test]
fn an_unreadable_archive_is_an_empty_one() {
    let (dir, _path) = temp();
    // A directory where the file should be.
    let archive = IdArchive::open(dir.path().to_path_buf(), 10);
    assert_eq!(archive.count(), 0);
    assert!(archive.get("a").is_none());
}
