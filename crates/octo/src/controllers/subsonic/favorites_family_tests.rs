//! A family member's saved outside hearts are favorites everywhere an app looks for them: Liked
//! Songs lists their saved songs with their library hearts, and a `type=starred` album list
//! holds their saved albums, as getStarred2 does. Navidrome never holds either (a saved heart
//! is a link, not a file), so without this an app that reads Liked Songs or the starred album
//! list shows only the hearts that happen to be in the library.

use axum::body::Body;
use axum::extract::{Request, State};
use chrono::{TimeZone, Utc};
use http_body_util::BodyExt;
use octo_core::family::abilities::{Abilities, Preset};
use serde_json::Value;
use wiremock::matchers::path;
use wiremock::{Mock, MockServer};

use super::*;
use crate::app::AppState;
use crate::controllers::subsonic::playlists::{get_playlist, get_playlists};
use crate::controllers::subsonic::test_app::{NAVIDROME_OK, navidrome_json, query_of, settings};
use crate::services::family::FamilyCaller;
use crate::services::family::test_support::member;

const LIBRARY_HEART: &str = r#"{"subsonic-response":{"status":"ok","version":"1.16.1","type":"navidrome","starred2":{"song":[{"id":"lib-1","title":"Love Me JeJe","artist":"Tems","album":"Born in the Wild","duration":180,"isDir":false,"starred":"2026-12-01T10:00:00Z"}]}}}"#;
const NO_PLAYLISTS: &str = r#"{"subsonic-response":{"status":"ok","version":"1.16.1","type":"navidrome","playlists":{"playlist":[]}}}"#;
const LIBRARY_ALBUMS: &str = r#"{"subsonic-response":{"status":"ok","version":"1.16.1","type":"navidrome","albumList2":{"album":[{"id":"nav-1","name":"Library One","artist":"A","starred":"2026-12-02T10:00:00Z"},{"id":"nav-2","name":"Library Two","artist":"B","starred":"2026-11-02T10:00:00Z"}]}}}"#;
const LIBRARY_ALBUMS_XML: &str = r#"<subsonic-response xmlns="http://subsonic.org/restapi" status="ok" version="1.16.1" type="navidrome"><albumList2><album id="nav-1" name="Library One" artist="A" starred="2026-12-02T10:00:00Z"></album><album id="nav-2" name="Library Two" artist="B" starred="2026-11-02T10:00:00Z"></album></albumList2></subsonic-response>"#;

struct Rig {
    state: AppState,
    navidrome: MockServer,
    _members: tempfile::TempDir,
}

impl Rig {
    async fn new() -> Rig {
        let navidrome = MockServer::start().await;
        Mock::given(path("/rest/getStarred2"))
            .respond_with(navidrome_json(LIBRARY_HEART))
            .mount(&navidrome)
            .await;
        Mock::given(path("/rest/getPlaylists"))
            .respond_with(navidrome_json(NO_PLAYLISTS))
            .mount(&navidrome)
            .await;
        Mock::given(wiremock::matchers::path_regex(r"^/rest/getAlbumList2(\.view)?$"))
            .and(wiremock::matchers::query_param("f", "xml"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_raw(LIBRARY_ALBUMS_XML.as_bytes().to_vec(), "application/xml"),
            )
            .with_priority(1)
            .mount(&navidrome)
            .await;
        Mock::given(wiremock::matchers::path_regex(r"^/rest/getAlbumList2(\.view)?$"))
            .respond_with(navidrome_json(LIBRARY_ALBUMS))
            .with_priority(2)
            .mount(&navidrome)
            .await;
        // Anything else a listing asks (ping, the action playlists) is answered plainly.
        Mock::given(wiremock::matchers::any())
            .respond_with(navidrome_json(NAVIDROME_OK))
            .with_priority(10)
            .mount(&navidrome)
            .await;
        let members = tempfile::tempdir().expect("a temp dir");
        let mut app = settings(&navidrome.uri());
        app.family.enabled = true;
        app.family.members_path = members.path().to_string_lossy().into_owned();
        let state = AppState::for_tests(app);
        state.family_store.set_owner("winters");
        state
            .family_store
            .upsert_member(member("alex", Preset::Listener, 3));
        let at = |month, day| {
            Utc.with_ymd_and_hms(2026, month, day, 12, 0, 0)
                .single()
                .expect("a time")
        };
        for (id, title, saved) in [
            ("ext-deezer-song-old", "Saved Before", at(11, 16)),
            ("ext-deezer-song-new", "Saved After", at(12, 3)),
        ] {
            state.family_saved.add(
                "alex",
                SavedSong {
                    id: id.into(),
                    title: title.into(),
                    artist: "Outside Artist".into(),
                    album: "Outside Album".into(),
                    cover_art: String::new(),
                    duration: 200,
                    explicit: 0,
                    saved,
                },
            );
        }
        for (id, name, saved) in [
            ("ext-deezer-album-old", "Donda (Deluxe)", at(11, 20)),
            ("ext-deezer-album-new", "XSCAPE", at(12, 4)),
        ] {
            state.family_saved.add_album(
                "alex",
                SavedAlbum {
                    id: id.into(),
                    name: name.into(),
                    artist: "Outside Artist".into(),
                    cover_art: String::new(),
                    song_count: 12,
                    year: Some(2021),
                    saved,
                },
            );
        }
        Rig {
            state,
            navidrome,
            _members: members,
        }
    }

    fn family_off(&self) {
        let mut settings = self.state.settings.current().as_ref().clone();
        settings.family.enabled = false;
        self.state.settings.set(settings);
    }

    fn request(&self, endpoint: &str, query: &str, caller: Option<FamilyCaller>) -> Request {
        let user = caller.as_ref().map_or("winters", |c| c.user.as_str()).to_string();
        let mut request = Request::builder()
            .uri(format!(
                "/rest/{endpoint}.view?{query}&u={user}&t=tok&s=salt&v=1.16.1&c=test"
            ))
            .body(Body::empty())
            .expect("a request");
        if let Some(caller) = caller {
            request.extensions_mut().insert(caller);
        }
        request
    }

    async fn text(response: axum::response::Response) -> String {
        let body = response.into_body().collect().await.expect("read").to_bytes();
        String::from_utf8(body.to_vec()).expect("text")
    }

    async fn album_list(&self, query: &str, caller: Option<FamilyCaller>) -> String {
        let request = self.request("getAlbumList2", query, caller);
        Rig::text(get_album_list(State(self.state.clone()), request).await).await
    }

    async fn album_ids(&self, query: &str, caller: Option<FamilyCaller>) -> Vec<String> {
        let answer: Value =
            serde_json::from_str(&self.album_list(&format!("{query}&f=json"), caller).await).expect("JSON");
        answer["subsonic-response"]["albumList2"]["album"]
            .as_array()
            .expect("albums")
            .iter()
            .map(|album| album["id"].as_str().expect("an id").to_string())
            .collect()
    }

    /// The offset and size of the last album list Navidrome was asked for.
    async fn asked(&self) -> (String, String) {
        let requests = self.navidrome.received_requests().await.expect("recorded");
        let last = requests
            .iter()
            .rev()
            .find(|request| request.url.path().trim_end_matches(".view") == "/rest/getAlbumList2")
            .expect("Navidrome was asked");
        let query = query_of(last);
        (
            query.get("offset").cloned().unwrap_or_default(),
            query.get("size").cloned().unwrap_or_default(),
        )
    }

    async fn liked_entries(&self, caller: Option<FamilyCaller>) -> Value {
        let user = caller.as_ref().map_or("winters", |c| c.user.as_str()).to_string();
        let id = self.state.generated_playlists.liked_id(&user);
        let request = self.request("getPlaylist", &format!("id={id}&f=json"), caller);
        let answer: Value =
            serde_json::from_str(&Rig::text(get_playlist(State(self.state.clone()), request).await).await)
                .expect("JSON");
        answer["subsonic-response"]["playlist"].clone()
    }

    async fn liked_row(&self, caller: Option<FamilyCaller>) -> Option<Value> {
        let request = self.request("getPlaylists", "f=json", caller);
        let answer: Value =
            serde_json::from_str(&Rig::text(get_playlists(State(self.state.clone()), request).await).await)
                .expect("JSON");
        answer["subsonic-response"]["playlists"]["playlist"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["octoList"] == "liked").cloned())
    }
}

fn alex() -> FamilyCaller {
    FamilyCaller::member("alex", Preset::Listener, Abilities::preset(Preset::Listener))
}

fn entry_ids(playlist: &Value) -> Vec<String> {
    playlist["entry"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| entry["id"].as_str().expect("an id").to_string())
        .collect()
}

// ---- Liked Songs ---------------------------------------------------------------------------

#[tokio::test]
async fn liked_songs_lists_a_members_saved_outside_songs_with_their_library_hearts() {
    let rig = Rig::new().await;
    let playlist = rig.liked_entries(Some(alex())).await;
    assert_eq!(
        entry_ids(&playlist),
        ["ext-deezer-song-new", "lib-1", "ext-deezer-song-old"],
        "newest heart first, saved and library together: {playlist}"
    );
    assert_eq!(playlist["songCount"], 3);
    let saved = &playlist["entry"][0];
    assert_eq!(saved["title"], "Saved After");
    assert_eq!(saved["starred"], "2026-12-03T12:00:00.000Z");
}

#[tokio::test]
async fn the_liked_songs_row_counts_the_saved_songs_too() {
    let rig = Rig::new().await;
    let row = rig.liked_row(Some(alex())).await.expect("Liked Songs is listed");
    assert_eq!(row["songCount"], 3, "{row}");
}

#[tokio::test]
async fn liked_songs_is_the_library_hearts_alone_for_anyone_but_a_member() {
    let rig = Rig::new().await;
    // The owner, with no family caller found: Navidrome's hearts only.
    let playlist = rig.liked_entries(None).await;
    assert_eq!(entry_ids(&playlist), ["lib-1"]);
    let owner = FamilyCaller::unmanaged("winters", true);
    let playlist = rig.liked_entries(Some(owner)).await;
    assert_eq!(entry_ids(&playlist), ["lib-1"]);
}

#[tokio::test]
async fn liked_songs_leaves_saved_songs_out_while_family_is_off() {
    let rig = Rig::new().await;
    rig.family_off();
    let playlist = rig.liked_entries(Some(alex())).await;
    assert_eq!(entry_ids(&playlist), ["lib-1"]);
}

// ---- Starred album lists -------------------------------------------------------------------

#[tokio::test]
async fn a_starred_album_list_puts_a_members_saved_albums_first() {
    let rig = Rig::new().await;
    let ids = rig.album_ids("type=starred&size=10", Some(alex())).await;
    assert_eq!(
        ids,
        ["ext-deezer-album-new", "ext-deezer-album-old", "nav-1", "nav-2"]
    );
    // Navidrome is asked for what is left of the page after the saved albums.
    assert_eq!(rig.asked().await, ("0".into(), "8".into()));
    let answer: Value =
        serde_json::from_str(&rig.album_list("type=starred&f=json", Some(alex())).await).expect("JSON");
    let saved = &answer["subsonic-response"]["albumList2"]["album"][0];
    assert_eq!(saved["name"], "XSCAPE");
    assert_eq!(saved["starred"], "2026-12-04T12:00:00.000Z");
}

#[tokio::test]
async fn a_starred_album_list_pages_the_saved_albums_and_the_library_together() {
    let rig = Rig::new().await;
    // A page the saved albums fill: Navidrome still answers (and checks the sign-in), its rows
    // left out.
    assert_eq!(
        rig.album_ids("type=starred&size=1&offset=1", Some(alex())).await,
        ["ext-deezer-album-old"]
    );
    assert_eq!(rig.asked().await, ("0".into(), "1".into()));
    // A page across the two.
    assert_eq!(
        rig.album_ids("type=starred&size=2&offset=1", Some(alex())).await,
        ["ext-deezer-album-old", "nav-1"]
    );
    assert_eq!(rig.asked().await, ("0".into(), "1".into()));
    // A page past the saved albums is Navidrome's, offset by how many were saved.
    assert_eq!(
        rig.album_ids("type=starred&size=5&offset=3", Some(alex())).await,
        ["nav-1", "nav-2"]
    );
    assert_eq!(rig.asked().await, ("1".into(), "5".into()));
}

#[tokio::test]
async fn a_starred_album_list_in_xml_holds_the_saved_albums() {
    let rig = Rig::new().await;
    let xml = rig.album_list("type=starred&size=10&f=xml", Some(alex())).await;
    let root = XElement::parse(&xml).expect("XML");
    let holder = root
        .elements()
        .find(|e| e.name == "albumList2")
        .expect("albumList2");
    let ids: Vec<&str> = holder.elements().filter_map(|e| e.attribute("id")).collect();
    assert_eq!(
        ids,
        ["ext-deezer-album-new", "ext-deezer-album-old", "nav-1", "nav-2"],
        "{xml}"
    );
}

#[tokio::test]
async fn other_album_lists_and_other_callers_are_navidromes() {
    let rig = Rig::new().await;
    assert_eq!(
        rig.album_ids("type=newest&size=7&offset=2", Some(alex())).await,
        ["nav-1", "nav-2"]
    );
    assert_eq!(rig.asked().await, ("2".into(), "7".into()));
    assert_eq!(
        rig.album_ids(
            "type=starred&size=7",
            Some(FamilyCaller::unmanaged("winters", true))
        )
        .await,
        ["nav-1", "nav-2"]
    );
    assert_eq!(rig.asked().await, ("".into(), "7".into()));
    rig.family_off();
    assert_eq!(
        rig.album_ids("type=starred&size=7", Some(alex())).await,
        ["nav-1", "nav-2"]
    );
}

#[test]
fn a_starred_album_page_splits_between_the_saved_albums_and_the_library() {
    let page = |saved, offset, size| {
        let p = StarredAlbumPage::new(saved, offset, size);
        (p.saved_from, p.saved_to, p.library_offset, p.library_size)
    };
    assert_eq!(page(2, 0, 10), (0, 2, 0, 8));
    assert_eq!(page(2, 1, 1), (1, 2, 0, 0));
    assert_eq!(page(2, 1, 2), (1, 2, 0, 1));
    assert_eq!(page(2, 2, 5), (2, 2, 0, 5));
    assert_eq!(page(2, 7, 5), (2, 2, 5, 5));
    assert_eq!(page(0, 4, 3), (0, 0, 4, 3));
    assert_eq!(page(3, usize::MAX, 3), (3, 3, usize::MAX - 3, 3));
}
