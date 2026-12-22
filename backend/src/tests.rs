#[test]
fn playback_counts_as_active_only_within_the_heartbeat_window() {
    let now = 10_000;
    let reports = [now, now - 30, now - PLAYBACK_ACTIVE_WINDOW_SECONDS, now - 61, now - 3_600];
    assert_eq!(recent_playback_count(reports.into_iter(), now), 3);
    assert_eq!(recent_playback_count(std::iter::empty(), now), 0);
}

fn visibility_fixture() -> (StoredUser, StoredUser, BTreeMap<String, LibraryConfig>) {
    let viewer: StoredUser = serde_json::from_value(serde_json::json!({
        "id": 7, "name": "Viewer", "created_at": 0, "password_hash": null, "is_admin": false
    }))
    .unwrap();
    let admin: StoredUser = serde_json::from_value(serde_json::json!({
        "id": 1, "name": "Admin", "created_at": 0, "password_hash": null, "is_admin": true
    }))
    .unwrap();
    let mut shared = default_library_config("mixed".to_owned());
    shared.members.push(LibraryMember {
        name: "viewer".to_owned(),
        can_view: true,
        can_delete: false,
        can_move: false,
        can_create_folders: false,
        can_upload: false,
        can_download: false,
        can_rename: false,
    });
    let mut revoked = default_library_config("mixed".to_owned());
    revoked.members.push(LibraryMember {
        name: "Viewer".to_owned(),
        can_view: false,
        can_delete: false,
        can_move: false,
        can_create_folders: false,
        can_upload: false,
        can_download: false,
        can_rename: false,
    });
    let libraries = BTreeMap::from([
        ("Shared".to_owned(), shared),
        ("Private".to_owned(), default_library_config("mixed".to_owned())),
        ("Revoked".to_owned(), revoked),
    ]);
    (viewer, admin, libraries)
}

#[test]
fn file_requests_map_to_the_library_access_they_need() {
    assert_eq!(file_rule("/media/Movies/a%20b.mp4", None), FileRule::LibraryPath("Movies/a b.mp4".into()));
    assert_eq!(file_rule("/media", None), FileRule::LibraryPath(String::new()));
    for escape in ["/media/Movies/..%2F..%2Fx", "/media/C:x", "/media/%2Fetc", "/media/Movies%5C..%5C..%5Cx"] {
        assert_eq!(file_rule(escape, None), FileRule::Deny, "{escape}");
    }
    assert_eq!(file_rule("/mediax/a", None), FileRule::Open);
    assert_eq!(
        file_rule("/api/grid-thumb", Some("path=Kids%2Fshow.mkv&w=3")),
        FileRule::LibraryPath("Kids/show.mkv".into())
    );
    assert_eq!(
        file_rule("/api/transcode", Some("video_path=Private+Lib/x.mkv")),
        FileRule::LibraryPath("Private Lib/x.mkv".into())
    );
    assert_eq!(file_rule("/api/transcode", Some("session=abc")), FileRule::SignedIn);
    assert_eq!(file_rule("/api/subtitles", Some("video_path=..%2Fx")), FileRule::Deny);
    assert_eq!(file_rule("/api/title-metadata", Some("title=x")), FileRule::SignedIn);
    assert_eq!(file_rule("/transcodes/abc123/master.m3u8", None), FileRule::Transcode("abc123".into()));
    assert_eq!(file_rule("/transcodes/..%2Fx/a", None), FileRule::Deny);
    assert_eq!(file_rule("/folder-covers/cover.jpg", None), FileRule::FolderCover("cover.jpg".into()));
    assert_eq!(file_rule("/trash-files/x", None), FileRule::Admin);
    assert_eq!(file_rule("/browser-media/k.mp4", None), FileRule::SignedIn);
    assert_eq!(file_rule("/api/library", None), FileRule::Open);
}

#[test]
fn library_subtree_reads_every_season_of_one_title_only() {
    let root = std::env::temp_dir().join(format!("tms-subtree-{}", uuid::Uuid::new_v4()));
    for folder in ["TV/Show/Season 01", "TV/Show/Season 02", "TV/Show 2"] {
        std::fs::create_dir_all(root.join(folder)).unwrap();
    }
    for file in ["TV/Show/Season 01/Show S01E01.mkv", "TV/Show/Season 02/Show S02E01.mkv", "TV/Show 2/Other S01E01.mkv"] {
        std::fs::write(root.join(file), b"x").unwrap();
    }
    let mut libraries = BTreeMap::new();
    libraries.insert(
        "TV".to_owned(),
        serde_json::from_value::<LibraryConfig>(serde_json::json!({ "content_type": "movies_tv" })).unwrap(),
    );
    let mut entries = scan_library_subtree(&root, "TV/Show", &libraries).unwrap();
    annotate_catalog_entries(&mut entries, &libraries);
    entries.retain(|entry| entry.path.starts_with("TV/Show/"));
    let mut files = entries
        .iter()
        .filter(|entry| entry.kind == "file")
        .map(|entry| (entry.path.as_str(), entry.catalog_kind))
        .collect::<Vec<_>>();
    files.sort();
    assert_eq!(
        files,
        [
            ("TV/Show/Season 01/Show S01E01.mkv", Some("episode")),
            ("TV/Show/Season 02/Show S02E01.mkv", Some("episode")),
        ]
    );
    assert_eq!(scan_library_subtree(&root, "TV/Missing", &libraries).err(), Some(StatusCode::NOT_FOUND));
    assert_eq!(scan_library_subtree(&root, "../x", &libraries).err(), Some(StatusCode::BAD_REQUEST));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn media_cookie_is_read_from_the_cookie_header() {
    let mut headers = HeaderMap::new();
    headers.insert("cookie", HeaderValue::from_static("a=1; tms_session=tok-1; b=2"));
    assert_eq!(session_cookie(&headers), Some("tok-1"));
    headers.insert("cookie", HeaderValue::from_static("tms_sessionx=bad; tms_session="));
    assert_eq!(session_cookie(&headers), None);
}

#[test]
fn library_paths_are_visible_only_to_viewing_members() {
    let (viewer, admin, libraries) = visibility_fixture();
    assert!(can_view_library_path(&viewer, &libraries, "Shared/Show/episode.mkv"));
    assert!(can_view_library_path(&viewer, &libraries, "/Shared"));
    assert!(!can_view_library_path(&viewer, &libraries, "Private/Show/episode.mkv"));
    assert!(!can_view_library_path(&viewer, &libraries, "Revoked/file.mp4"));
    assert!(!can_view_library_path(&viewer, &libraries, "Unknown/file.mp4"));
    assert!(!can_view_library_path(&viewer, &libraries, "root-file.mp4"));
    assert!(!can_view_library_path(&viewer, &libraries, ""));
    assert!(can_view_library_path(&admin, &libraries, "Private/Show/episode.mkv"));
}

#[test]
fn remote_subtitles_timed_for_another_frame_rate_are_fitted_to_the_local_file() {
    // Cues timed for a 24 fps release, shown over the 23.976 fps file.
    let cues = (0..1500).map(|i| 30.0 + i as f64 * 4.7 + (i % 7) as f64 * 0.31).collect::<Vec<_>>();
    let reference = cues
        .iter()
        .filter(|&&cue| (800.0..1100.0).contains(&cue) || (3000.0..3300.0).contains(&cue) || (5500.0..5800.0).contains(&cue))
        .map(|cue| cue * 1001.0 / 1000.0 + 0.5)
        .collect::<Vec<_>>();
    let (scale, offset) = fit_subtitle_timing(&cues, &reference).expect("fit");
    assert!((scale - 1001.0 / 1000.0).abs() < 1e-9);
    assert!((offset - 0.5).abs() < 0.05, "offset {offset}");
    assert_eq!(fit_subtitle_timing(&reference, &reference), None);

    let vtt = "WEBVTT

1
00:10:00.000 --> 00:10:02.500 line:90%
Hello
";
    assert_eq!(
        retime_vtt(vtt, 1001.0 / 1000.0, 0.5),
        "WEBVTT

1
00:10:01.100 --> 00:10:03.603 line:90%
Hello"
    );
    assert_eq!(vtt_cue_starts(vtt), [600.0]);
}

#[test]
fn saved_caption_choices_follow_library_visibility_with_scoped_lowercase_keys() {
    let (viewer, admin, libraries) = visibility_fixture();
    let keys = [
        "series:shared/example show",
        "folder:shared/example movie",
        "Shared/legacy.mp4",
        "series:private/hidden show",
        "folder:revoked/hidden movie",
        "series:unknown/example show",
        "series:",
    ];
    let mut user_state = UserState::default();
    user_state.caption_selections = keys.into_iter().map(|key| (
        key.to_owned(),
        CaptionSelection {
            source: "local_pgs".to_owned(),
            track_label: Some("English Full".to_owned()),
        },
    )).collect();
    let mut admin_state = user_state.clone();
    retain_visible_user_state(&admin, &libraries, &mut admin_state);
    assert_eq!(admin_state.caption_selections.len(), keys.len());

    retain_visible_user_state(&viewer, &libraries, &mut user_state);
    assert_eq!(user_state.caption_selections.keys().map(String::as_str).collect::<Vec<_>>(), [
        "Shared/legacy.mp4", "folder:shared/example movie", "series:shared/example show",
    ]);
    let choice = &user_state.caption_selections["series:shared/example show"];
    assert_eq!(choice.source, "local_pgs");
    assert_eq!(choice.track_label.as_deref(), Some("English Full"));
}

#[test]
fn saved_user_state_hides_libraries_the_user_cannot_view() {
    let (viewer, _, libraries) = visibility_fixture();
    let mut user_state = UserState::default();
    user_state.favorites = BTreeSet::from(["Shared/a.mp4".to_owned(), "Private/b.mp4".to_owned()]);
    user_state.last_accessed = BTreeMap::from([("Private/b.mp4".to_owned(), 1), ("Shared/a.mp4".to_owned(), 2)]);
    user_state.tags = BTreeMap::from([("Revoked/c.mp4".to_owned(), BTreeSet::from(["x".to_owned()]))]);
    user_state.playlists.insert(
        "p".to_owned(),
        Playlist {
            id: "p".to_owned(),
            name: "Mix".to_owned(),
            paths: BTreeSet::from(["Shared/a.mp4".to_owned(), "Private/b.mp4".to_owned()]),
            created_at: 0,
            updated_at: 0,
        },
    );
    retain_visible_user_state(&viewer, &libraries, &mut user_state);
    assert_eq!(user_state.favorites, BTreeSet::from(["Shared/a.mp4".to_owned()]));
    assert_eq!(user_state.last_accessed.keys().collect::<Vec<_>>(), ["Shared/a.mp4"]);
    assert!(user_state.tags.is_empty());
    assert_eq!(user_state.playlists["p"].paths, BTreeSet::from(["Shared/a.mp4".to_owned()]));
}

#[test]
fn anime_batch_episodes_are_series_and_can_be_organized() {
    let episode = episode_name_from_release("[EMBER] The Fable - 01.mkv").unwrap();
    assert_eq!(episode.title, "The Fable");
    assert_eq!((episode.season, episode.episode), (1, 1));
    assert!(is_episode_path("Movies/The Fable S01/[EMBER] The Fable - 25 [1080p].mkv"));
    assert!(episode_name_from_release("The Fable - 2019.mkv").is_none());
    assert!(!is_episode_path("Movies/The Fable - 1080p.mkv"));
    assert!(episode_name_from_release("Movie - 01 Trailer.mkv").is_none());
}

#[test]
fn anime_organization_respects_season_directories_and_cleans_release_groups() {
    let episode = episode_name_for_source(
        Path::new("Batch/Season 02/[Fansub] Example Show - S01E03.mkv"),
        "[Fansub] Example Show S01-S02",
    ).unwrap();
    assert_eq!(episode, EpisodeName { title: "Example Show".to_owned(), season: 2, episode: 3 });
    let absolute = episode_name_for_source(
        Path::new("Batch/Season 02/[Fansub] Example Show - 03.mkv"),
        "[Fansub] Example Show S01-S02",
    ).unwrap();
    assert_eq!((absolute.season, absolute.episode), (2, 3));
    let release = release_season_from_name("[Fansub] Example Show S02 1080p").unwrap();
    assert_eq!(release.title, "Example Show");
    assert_eq!(release.season, 2);
    assert_eq!(clean_release_title("[Fansub] Example Show (2005)"), "Example Show (2005)");
    assert!(episode_name_for_source(Path::new("Season 02/Extras/NCOP01.mkv"), "Example Show S01-S02").is_none());
}

#[test]
fn anime_series_preview_prefers_episodes_over_bonus_clips() {
    let root = std::env::temp_dir().join(format!("tms-anime-preview-{}", uuid::Uuid::new_v4()));
    let folder = root.join("Example Show");
    std::fs::create_dir_all(folder.join("Season 01/Extras")).unwrap();
    for number in 1..=20 {
        std::fs::write(folder.join(format!("Season 01/Extras/NCOP{number:02}.mkv")), b"bonus").unwrap();
    }
    std::fs::write(folder.join("Season 01/Example Show S01E01.mkv"), b"episode").unwrap();
    let preview = folder_preview_info(&root, &folder);
    assert_eq!(preview.item_count, 21);
    assert_eq!(preview.kind, Some("video"));
    assert!(preview.path.as_deref().is_some_and(is_episode_path));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn anime_supporting_files_keep_season_and_extra_structure() {
    let source = Path::new("Library/Batch");
    let show = Path::new("Library/Example Show");
    let seasons = BTreeSet::from([show.join("Season 01"), show.join("Season 02")]);
    assert_eq!(supporting_media_destination(source, &source.join("Season 02/Extras/NCOP01.mkv"), show, &seasons), Some(show.join("Season 02/Extras/NCOP01.mkv")));
    assert_eq!(supporting_media_destination(source, &source.join("readme.txt"), show, &seasons), Some(show.join("readme.txt")));
    let one_season = BTreeSet::from([show.join("Season 02")]);
    assert_eq!(supporting_media_destination(source, &source.join("Extras/NCOP01.mkv"), show, &one_season), Some(show.join("Season 02/Extras/NCOP01.mkv")));
    assert_eq!(supporting_media_destination(show, &show.join("Season 02/Extras/NCOP01.mkv"), show, &seasons), Some(show.join("Season 02/Extras/NCOP01.mkv")));
}

use crate::qbit::{is_qbit_zero_progress_failure, is_recoverable_qbittorrent_connection_failure, qbittorrent_bound_interface, stale_vpn_interface_replacement, valid_magnet_link};
use super::*;

#[tokio::test]
async fn hls_startup_waits_for_runway_but_accepts_finished_short_clips() {
    let directory = std::env::temp_dir().join(format!("tms-hls-runway-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).unwrap();
    let playlist = directory.join("stream.m3u8");
    let contents = "#EXTM3U\n#EXTINF:2.0,\nsegment_00000.ts\n";
    std::fs::write(directory.join("segment_00000.ts"), b"segment").unwrap();
    std::fs::write(&playlist, contents).unwrap();
    assert_eq!(playlist_playable_segment_count(&playlist, HLS_STARTUP_SEGMENTS).await, None);
    std::fs::write(&playlist, format!("{contents}#EXT-X-ENDLIST\n")).unwrap();
    assert_eq!(playlist_playable_segment_count(&playlist, HLS_STARTUP_SEGMENTS).await, Some(1));
    std::fs::remove_file(directory.join("segment_00000.ts")).unwrap();
    assert_eq!(playlist_playable_segment_count(&playlist, HLS_STARTUP_SEGMENTS).await, None);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn running_work_magnets_keep_controls_without_live_status() {
    assert_eq!(magnet_work_actions(false, false), vec!["resume", "cancel"]);
    assert_eq!(magnet_work_actions(true, true), vec!["resume", "cancel"]);
    assert_eq!(magnet_work_actions(true, false), vec!["pause", "cancel"]);
}

#[test]
fn running_work_background_states_and_failed_completion() {
    assert_eq!(background_work_status(false, true, true, true, true), "paused");
    assert_eq!(background_work_status(true, false, true, false, false), "running");
    assert_eq!(background_work_status(false, false, false, false, false), "scanning library");
    assert_eq!(background_work_status(false, false, true, false, false), "waiting for computer idle");
    assert_eq!(background_work_status(false, false, true, false, true), "waiting for worker");
    assert_eq!(preview_completion(0, 0), 1.0);
    assert_eq!(preview_completion(10, 2), 0.8);
    assert_eq!(preview_completion(10, 0), 1.0);
}

#[test]
fn browser_audio_completion_requires_finished_output_and_matches_source_version() {
    let root = std::env::temp_dir().join(format!("tms-audio-progress-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let input = root.join("source.mp4");
    std::fs::write(&input, b"source").unwrap();
    let key = browser_media_cache_key("Library/source.mp4", &input.metadata().unwrap());
    let (output, partial, marker) = browser_media_paths(&root, &key);
    std::fs::write(&partial, b"partial").unwrap();
    assert!(!browser_media_is_complete(&root, &key));
    std::fs::write(&output, b"finished").unwrap();
    assert!(!browser_media_is_complete(&root, &key));
    std::fs::write(&marker, b"complete").unwrap();
    assert!(browser_media_is_complete(&root, &key));
    std::fs::write(&input, b"changed source").unwrap();
    let changed_key = browser_media_cache_key("Library/source.mp4", &input.metadata().unwrap());
    assert_ne!(key, changed_key);
    assert!(!browser_media_is_complete(&root, &changed_key));
    std::fs::remove_dir_all(&root).unwrap();
}

#[tokio::test]
async fn timeline_preview_stderr_is_drained_and_keeps_bounded_failure_tail() {
    let (mut writer, reader) = tokio::io::duplex(128);
    let writing = tokio::spawn(async move {
        writer.write_all(&vec![b'x'; 20000]).await.unwrap();
        writer.write_all(b"final FFmpeg failure").await.unwrap();
    });
    let tail = preview_stderr_tail(reader).await;
    writing.await.unwrap();
    assert_eq!(tail.len(), 8192);
    assert!(tail.ends_with("final FFmpeg failure"));
    assert_eq!(preview_stderr_tail(&b""[..]).await, "");
}

#[test]
fn timeline_preview_color_repair_preserves_valid_metadata() {
    assert_eq!(preview_color_repair("h264", "bt709"), None);
    assert_eq!(preview_color_repair("hevc", "bt2020nc"), None);
    assert_eq!(preview_color_repair("h264", "reserved"), Some("h264_metadata=matrix_coefficients=1"));
    assert_eq!(preview_color_repair("hevc", "reserved"), Some("hevc_metadata=matrix_coefficients=1"));
    assert_eq!(preview_color_repair("av1", "reserved"), Some("av1_metadata=matrix_coefficients=1"));
}

#[test]
fn timeline_preview_short_clip_produces_a_real_frame() {
    let ffmpeg = env::var_os("TMS_FFMPEG").map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files\Jellyfin\Server\ffmpeg.exe"));
    if !ffmpeg.is_file() { return; }
    let root = env::temp_dir().join(format!("tms-preview-short-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let frame = root.join("00000000.jpg");
    let output = hidden_sync_command(&ffmpeg)
        .args(["-v", "error", "-threads", "1", "-filter_threads", "1", "-f", "lavfi", "-i", "color=c=black:s=32x32:d=1", "-vf", &timeline_preview_filter(Some(1.0)), "-q:v", "5"])
        .arg(&frame).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let image = image::open(&frame).unwrap();
    assert_eq!(image.width(), 960);
    assert!(image.height() > 0);
    let unknown_duration_frame = root.join("unknown-duration.jpg");
    let output = hidden_sync_command(&ffmpeg)
        .args(["-v", "error", "-threads", "1", "-filter_threads", "1", "-i"])
        .arg(&frame).args(["-vf", &timeline_preview_filter(None), "-q:v", "5"])
        .arg(&unknown_duration_frame).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(image::open(unknown_duration_frame).unwrap().width(), 960);
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(windows)]
#[tokio::test]
async fn running_work_reaps_exited_children_and_preserves_output() {
    let directory = std::env::temp_dir().join(format!("tms-work-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("index.m3u8"), "cached output").unwrap();
    let mut child = hidden_async_command("cmd.exe").args(["/C", "exit", "0"]).spawn().unwrap();
    child.wait().await.unwrap();
    let live_child = hidden_async_command("powershell.exe")
        .args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"])
        .kill_on_drop(true).spawn().unwrap();
    let mut active = BTreeMap::from([("finished".to_owned(), ActiveTranscode {
        preload: false, child, directory: directory.clone(), sessions: BTreeSet::new(),
        video_path: "episode.mkv".to_owned(), quality: "1080p".to_owned(),
        started_at: unix_now(), initiated_by: None,
    })]);
    active.insert("live".to_owned(), ActiveTranscode {
        preload: false, child: live_child, directory: directory.clone(), sessions: BTreeSet::new(),
        video_path: "playing.mkv".to_owned(), quality: "1080p".to_owned(),
        started_at: unix_now(), initiated_by: None,
    });
    prune_finished_transcodes(&mut active);
    assert!(!active.contains_key("finished"), "Exited processes must not block background work");
    assert!(active.contains_key("live"), "Running processes must remain registered");
    let mut live = active.remove("live").unwrap();
    live.child.kill().await.unwrap();
    assert!(directory.join("index.m3u8").exists(), "Viewers still need cached output");
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn performance_log_matcher_only_selects_performance_events() {
    assert!(is_client_performance_line("INFO event=\"client_performance\" phase=library_load"));
    assert!(!is_client_performance_line("INFO event=\"client_error\" details=client_performance"));
    assert!(!is_client_performance_line("INFO event=\"other\" message=\"event=\\\"client_performance\\\"\""));
}

#[test]
fn performance_log_reader_returns_newest_events_across_chunk_and_file_boundaries() {
    let directory = std::env::temp_dir().join(format!("tms-metrics-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).unwrap();
    let old = "tms.2026-09-22".to_owned();
    let new = "tms.2026-09-23".to_owned();
    std::fs::write(directory.join(&old), "old event=\"client_performance\" phase=library_load_complete\n").unwrap();
    std::fs::write(
        directory.join(&new),
        format!(
            "newer event=\"client_performance\" phase=library_load_complete details={}\nignored event=\"other\"\nnewest event=\"client_performance\" phase=image_load",
            "x".repeat(70_000)
        ),
    ).unwrap();
    let files = vec![old, new];
    let lines = latest_performance_lines(&directory, &files, 2);
    assert_eq!(lines.len(), 2);
    assert!(lines[0].starts_with("newest"));
    assert!(lines[1].starts_with("newer"));
    assert_eq!(latest_performance_lines(&directory, &files, 3)[2], "old event=\"client_performance\" phase=library_load_complete");
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn durable_state_replaces_valid_json_and_preserves_corruption() {
    let base =
        std::env::temp_dir().join(format!("tms-persistence-test-{}", uuid::Uuid::new_v4()));
    let path = base.join("state.json");
    let first = serde_json::json!({"position": 12});
    let second = serde_json::json!({"position": 24});
    write_persisted_json(&path, &first).await.unwrap();
    write_persisted_json(&path, &second).await.unwrap();
    assert_eq!(read_persisted_json::<Value>(&path).await.unwrap(), second);
    assert_eq!(std::fs::read_dir(&base).unwrap().count(), 1);
    std::fs::write(&path, b"{broken").unwrap();
    assert!(write_persisted_json(&path, &first).await.is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"{broken");
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn instagram_archive_roots_require_explicit_disjoint_scopes() {
    let mut metadata = ArchiveRoots::default();
    assert!(metadata.valid().is_none());
    metadata.source_root = "ArchiveSource".into();
    metadata.destination_root = "../outside".into();
    assert!(metadata.valid().is_none());
    metadata.destination_root = "ArchiveSource/Nested".into();
    assert!(metadata.valid().is_none());
    metadata.destination_root = "Media/Imported".into();
    assert!(metadata.valid().is_some());
}

#[tokio::test]
async fn instagram_source_metadata_preserves_organization_and_filters_paths() {
    let root = std::env::temp_dir().join(format!("tms-instagram-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("user-state.json");
    let old = "ArchiveSource/creator/Posts/a.jpg";
    let new = "Media/Imported/a.jpg";
    std::fs::write(&path, serde_json::to_vec(&serde_json::json!({"users":{"1":{
        "favorites":[old], "tags":{old:["custom"]}, "last_accessed":{"ArchiveSource":12}
    }}})).unwrap()).unwrap();
    std::fs::write(root.join("instagram-archive-config.json"), serde_json::to_vec(&serde_json::json!({
        "source_root":"ArchiveSource", "destination_root":"Media/Imported"
    })).unwrap()).unwrap();
    std::fs::write(root.join("instagram-archive.json"), serde_json::to_vec(&serde_json::json!({
        "aliases":{old:new, "ArchiveSource":"Media/Imported"}, "tags":{new:["@creator","fav"], "Other/private.jpg":["leak"]}
    })).unwrap()).unwrap();
    let states = read_user_states(&path).await;
    let mut user = states.users[&1].clone();
    assert!(user.favorites.contains(new));
    assert_eq!(user.last_accessed["Media/Imported"], 12);
    merge_archive_tags(&path, &mut user).await;
    assert_eq!(user.tags[new], BTreeSet::from(["custom".into(), "@creator".into(), "fav".into()]));
    assert!(!user.tags.contains_key("Other/private.jpg"));
    assert_eq!(states.users[&1].tags[new], BTreeSet::from(["custom".into()]));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn media_moves_preserve_user_metadata_and_do_not_rewrite_sibling_prefixes() {
    let mut states: UserStates = serde_json::from_value(serde_json::json!({"users": {"1": {
        "favorites": ["Movies/Show/episode.mp4", "Movies/Showcase/other.mp4"],
        "playback": {"Movies/Show/episode.mp4": {"position": 42.0, "duration": 100.0, "updated": 10}},
        "last_accessed": {"Movies/Show/episode.mp4": 10},
        "tags": {"Movies/Show/episode.mp4": ["watch"]},
        "playlists": {"queue": {"id": "queue", "name": "Queue", "created_at": 1, "paths": ["Movies/Show/episode.mp4"]}}
    }}})).unwrap();
    rewrite_all_media_paths(&mut states, "Movies/Show", "Archive/Show");
    let user = &states.users[&1];
    assert!(user.favorites.contains("Archive/Show/episode.mp4"));
    assert!(user.favorites.contains("Movies/Showcase/other.mp4"));
    assert_eq!(user.playback["Archive/Show/episode.mp4"].position, 42.0);
    assert_eq!(user.last_accessed["Archive/Show/episode.mp4"], 10);
    assert!(user.tags["Archive/Show/episode.mp4"].contains("watch"));
    assert!(!user.playback.contains_key("Movies/Show/episode.mp4"));
    assert!(
        user.playlists["queue"]
            .paths
            .contains("Archive/Show/episode.mp4")
    );
}
fn test_session(access_token: &str, expires_at: u64) -> StoredSession {
    StoredSession {
        token: "device-secret".to_owned(),
        access_token: access_token.to_owned(),
        expires_at,
        user_id: 1,
        password_version: 0,
        created_at: current_unix_timestamp(),
        last_active_at: current_unix_timestamp(),
        device_id: "browser-1".to_owned(),
        device_name: "Chrome on Windows".to_owned(),
        user_agent: "test".to_owned(),
        ip_address: String::new(),
    }
}

#[test]
fn device_credentials_remain_valid_when_legacy_access_tokens_expire() {
    let active = test_session("access-secret", current_unix_timestamp() + 60);
    assert!(session_accepts_access_token(&active, "access-secret"));
    assert!(session_accepts_access_token(&active, "device-secret"));
    let expired = test_session("access-secret", current_unix_timestamp().saturating_sub(1));
    assert!(!session_accepts_access_token(&expired, "access-secret"));
    assert!(session_accepts_access_token(&expired, "device-secret"));
    assert_eq!(auth_session_response(&expired, &StoredUser {
        id: 1,
        name: "Test".to_owned(),
        password_hash: None,
        created_at: 0,
        is_admin: false,
        admin_permissions: AdminPermissions::default(),
        password_version: 0,
        avatar: None,
        storage_quota_bytes: None,
    }).token, "device-secret");
}

#[test]
fn device_session_ids_do_not_expose_refresh_tokens() {
    let session = test_session("access-secret", current_unix_timestamp() + 60);
    let public_id = session_public_id(&session);
    assert_ne!(public_id, session.token);
    assert_eq!(public_id.len(), 32);
    assert_eq!(public_id, session_public_id(&session));
}

#[test]
fn safe_library_path_accepts_nested_relative_paths() {
    let root = Path::new(r"C:\media");
    assert_eq!(
        safe_library_path(root, "Movies/Example/video.mp4").unwrap(),
        root.join(r"Movies\Example\video.mp4")
    );
}

#[test]
fn repeated_failed_logins_lock_the_account_name() {
    let key = format!("throttle-test-{}", uuid::Uuid::new_v4());
    for _ in 0..LOGIN_FREE_ATTEMPTS - 1 {
        assert!(begin_login_attempt(&key).is_ok());
    }
    assert!(begin_login_attempt(&key).is_ok());
    assert_eq!(begin_login_attempt(&key), Err(StatusCode::TOO_MANY_REQUESTS));
    finish_login_attempt(&key);
    assert!(begin_login_attempt(&key).is_ok());
    assert_eq!(login_lockout(LOGIN_FREE_ATTEMPTS + 20), LOGIN_MAX_LOCKOUT);
}

#[test]
fn safe_relative_path_rejects_windows_traversal() {
    assert!(safe_relative_path("Movies/Show/Season 1/ep...mkv"));
    assert!(safe_relative_path("Movies/.hidden"));
    for unsafe_path in [
        "",
        "Movies//x",
        "Movies/./x",
        "Movies/../x",
        r"Movies/..\..\x",
        r"Movies\x",
        "Movies/.. /x",
        "Movies/...",
        "Movies/C:x",
        "C:",
        "/Movies",
        "Movies/x\0",
    ] {
        assert!(!safe_relative_path(unsafe_path), "{unsafe_path:?} should be rejected");
    }
    for traversal in [
        r"Movies/..\..\x", "Movies/.. /x", "Movies/...", "C:x", "/x",
        ".tms-data/users.json", ".TMS-Data./users.json", ".tms-data /x", "TMS-DA~1/users.json",
    ] {
        assert!(matches!(library_path_rule(traversal.to_owned()), FileRule::Deny));
    }
}

#[test]
fn safe_library_path_rejects_traversal_and_absolute_paths() {
    let root = Path::new(r"C:\media");
    for unsafe_path in [
        "",
        "../secret",
        "Movies/../../secret",
        r"C:\secret",
        "C:secret",
        "Movies/C:x",
        r"Movies\..\..\secret",
        "Movies/.. /secret",
        "Movies/.../secret",
        "/secret",
        r"\secret",
        "Movies/x\0",
    ] {
        assert_eq!(
            safe_library_path(root, unsafe_path),
            Err(StatusCode::BAD_REQUEST)
        );
    }
}

#[test]
fn automatic_folder_cover_prefers_an_image_before_a_video_frame_on_first_generation() {
    let base =
        std::env::temp_dir().join(format!("tms-folder-cover-test-{}", uuid::Uuid::new_v4()));
    let folder = base.join("Creator");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("clip.mp4"), b"video").unwrap();
    std::fs::write(folder.join("cover.png"), b"image").unwrap();

    let (chosen, kind) =
        automatic_folder_cover_candidate(&base, &folder, "Creator", None, false).unwrap();

    assert_eq!(kind, "image");
    assert_eq!(
        chosen.file_name().and_then(|name| name.to_str()),
        Some("cover.png")
    );
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn changing_a_folder_cover_considers_images_and_videos() {
    let base =
        std::env::temp_dir().join(format!("tms-folder-cover-test-{}", uuid::Uuid::new_v4()));
    let folder = base.join("Creator");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("clip.mp4"), b"video").unwrap();
    std::fs::write(folder.join("cover.png"), b"image").unwrap();

    let kinds = (0..128)
        .filter_map(|seed| {
            automatic_folder_cover_candidate(&base, &folder, &seed.to_string(), None, true)
                .map(|(_, kind)| kind)
        })
        .collect::<std::collections::HashSet<_>>();

    assert_eq!(kinds, std::collections::HashSet::from(["image", "video"]));
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn automatic_covers_are_disabled_for_movies_tv_folders() {
    let mut libraries = BTreeMap::new();
    libraries.insert(
        "Movies & TV".to_owned(),
        default_library_config("movies_tv".to_owned()),
    );
    libraries.insert(
        "Home Videos".to_owned(),
        default_library_config("mixed".to_owned()),
    );

    assert!(is_movies_tv_folder_path(
        "Movies & TV/Avengers Infinity War",
        &libraries
    ));
    assert!(is_movies_tv_folder_path(
        "Movies & TV/Andor/Season 01",
        &libraries
    ));
    assert!(!is_movies_tv_folder_path("Home Videos/Trips", &libraries));
    assert!(!is_movies_tv_folder_path("Missing/Folder", &libraries));
}

#[test]
fn internal_data_directory_is_not_a_library() {
    assert!(!is_library_path(".tms-data"));
    assert!(!is_library_path(".tms-data."));
    assert!(is_library_path("TMS Clips"));
    assert!(!is_library_path(".TMS-DATA"));
    assert!(is_library_path("Movies"));
}

#[test]
fn library_location_overlap_rejects_parents_children_and_duplicates() {
    assert!(paths_overlap(
        Path::new(r"D:\Media"),
        Path::new(r"d:\media")
    ));
    assert!(paths_overlap(
        Path::new(r"D:\Media\Shows"),
        Path::new(r"D:\Media")
    ));
    assert!(paths_overlap(
        Path::new(r"D:\Media"),
        Path::new(r"D:\Media\Shows")
    ));
    assert!(!paths_overlap(
        Path::new(r"D:\Media"),
        Path::new(r"D:\Media Archive")
    ));
    assert!(!paths_overlap(
        Path::new(r"D:\Media"),
        Path::new(r"E:\Media")
    ));
}

// Measured against the bundled FFmpeg build: its fps filter rounds each
// timestamp to the nearest ten-second slot.
#[test]
fn trickplay_frame_estimate_matches_observed_ffmpeg_output() {
    for (duration, frames) in [
        (5.0, 1),
        (9.9, 1),
        (10.0, 1),
        (10.5, 1),
        (15.0, 2),
        (19.9, 2),
        (20.0, 2),
        (25.0, 3),
        (30.0, 3),
        (59.9, 6),
        (60.0, 6),
        (60.1, 6),
        (65.0, 7),
    ] {
        assert_eq!(
            trickplay_expected_frames(duration),
            frames,
            "duration {duration}"
        );
    }
}

#[test]
fn generated_previews_are_recognised_without_regenerating_them() {
    let output_dir =
        std::env::temp_dir().join(format!("tms-trickplay-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&output_dir).unwrap();

    assert!(!trickplay_is_complete(&output_dir, Some(30.0)));

    for index in 0..3 {
        std::fs::write(output_dir.join(trickplay_frame_name(index)), b"jpg").unwrap();
    }
    assert!(trickplay_is_complete(&output_dir, Some(30.0)));
    // A recognised preview records a marker, so later runs never need the
    // duration again.
    assert!(trickplay_marker_is_valid(&output_dir));
    assert!(trickplay_is_complete(&output_dir, None));

    std::fs::remove_dir_all(&output_dir).unwrap();
}

#[test]
fn a_partly_generated_preview_is_still_pending() {
    let output_dir =
        std::env::temp_dir().join(format!("tms-trickplay-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&output_dir).unwrap();
    for index in 0..2 {
        std::fs::write(output_dir.join(trickplay_frame_name(index)), b"jpg").unwrap();
    }

    assert!(!trickplay_is_complete(&output_dir, Some(600.0)));
    assert!(!trickplay_marker_is_valid(&output_dir));

    std::fs::remove_dir_all(&output_dir).unwrap();
}

#[test]
fn a_marker_left_without_its_frames_does_not_count_as_generated() {
    let output_dir =
        std::env::temp_dir().join(format!("tms-trickplay-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&output_dir).unwrap();
    write_trickplay_marker(&output_dir, 4);

    assert!(!trickplay_marker_is_valid(&output_dir));
    assert!(!trickplay_is_complete(&output_dir, Some(50.0)));

    std::fs::remove_dir_all(&output_dir).unwrap();
}

#[cfg(windows)]
#[test]
fn mounted_library_can_be_browsed_through_its_logical_path() {
    let base =
        std::env::temp_dir().join(format!("tms-library-mount-test-{}", uuid::Uuid::new_v4()));
    let root = base.join("main");
    let source = base.join("external");
    let mount = root.join("External Media");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(source.join("example.mp4"), b"test").unwrap();
    create_directory_mount(&source, &mount).unwrap();

    let entries = scan_folder(&root, &mount, &BTreeMap::new());
    assert!(
        entries
            .iter()
            .any(|entry| entry.path == "External Media/example.mp4")
    );
    assert!(mount.join("example.mp4").is_file());

    remove_directory_mount(&mount).unwrap();
    assert!(!mount.exists());
    assert!(source.join("example.mp4").is_file());
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn library_sort_is_server_owned_and_keeps_folders_first() {
    let mut entries = vec![
        LibraryEntry {
            path: "Library/short.mp4".to_owned(),
            device_path: None,
            name: "short.mp4".to_owned(),
            kind: "file",
            preview_path: None,
            preview_kind: None,
            item_count: None,
            catalog_kind: None,
            catalog_title_path: None,
            size: 10,
            created_at: 100,
            duration: Some(30.0),
            thumbnail_aspect_ratio: None,
            modified_at: 100,
        },
        LibraryEntry {
            path: "Library/Season 1".to_owned(),
            device_path: None,
            name: "Season 1".to_owned(),
            kind: "folder",
            preview_path: None,
            preview_kind: None,
            item_count: None,
            catalog_kind: None,
            catalog_title_path: None,
            size: 0,
            created_at: 50,
            duration: None,
            thumbnail_aspect_ratio: None,
            modified_at: 50,
        },
        LibraryEntry {
            path: "Library/long.mp4".to_owned(),
            device_path: None,
            name: "long.mp4".to_owned(),
            kind: "file",
            preview_path: None,
            preview_kind: None,
            item_count: None,
            catalog_kind: None,
            catalog_title_path: None,
            size: 20,
            created_at: 200,
            duration: Some(300.0),
            thumbnail_aspect_ratio: None,
            modified_at: 200,
        },
    ];

    sort_library_entries(&mut entries, "length", "desc", None);

    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect::<Vec<_>>(),
        vec!["Library/Season 1", "Library/long.mp4", "Library/short.mp4"]
    );
}

#[test]
fn title_folder_preview_identifies_a_paged_series() {
    let mut libraries = BTreeMap::new();
    libraries.insert(
        "Movies & TV".to_owned(),
        LibraryConfig {
            content_type: "movies_tv".to_owned(),
            members: Vec::new(),
            title_folders: BTreeSet::new(),
            trickplay_enabled: false,
            folder_structure_static: false,
            source_path: None,
            folder_mounts: Vec::new(),
        },
    );
    let mut entries = vec![LibraryEntry {
        path: "Movies & TV/Andor".to_owned(),
        device_path: None,
        name: "Andor".to_owned(),
        kind: "folder",
        preview_path: Some("Movies & TV/Andor/Season 02/Andor S02E01.mp4".to_owned()),
        preview_kind: Some("video"),
        item_count: Some(12),
        catalog_kind: None,
        catalog_title_path: None,
        size: 0,
        created_at: 0,
        duration: None,
        thumbnail_aspect_ratio: None,
        modified_at: 0,
    }];

    annotate_catalog_entries(&mut entries, &libraries);

    assert_eq!(entries[0].catalog_kind, Some("series"));
    assert_eq!(
        entries[0].catalog_title_path.as_deref(),
        Some("Movies & TV/Andor")
    );
}

#[test]
fn transcode_cleanup_removes_all_show_variants_and_preserves_other_media() {
    let root = std::env::temp_dir().join(format!("tms-transcode-cleanup-{}", uuid::Uuid::new_v4()));
    let library = Path::new("C:/TariqsMediaServer");
    for (key, source) in [("one", "TV/Show/Season 01/Episode.mkv"), ("two", "TV/Show/Season 02/Episode.mkv"), ("other", "TV/Show Extra/Episode.mkv")] {
        let directory = root.join(key);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("source-path.txt"), source).unwrap();
        std::fs::write(directory.join("segment_00000.ts"), "segment").unwrap();
    }
    let legacy = root.join("legacy");
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::write(legacy.join("ffmpeg.log"), "Input #0, matroska, from 'C:\\old\\TariqsMediaServer\\TV\\Show\\Episode.mkv':\n").unwrap();
    let master = root.join("auto");
    std::fs::create_dir_all(&master).unwrap();
    std::fs::write(master.join("master.m3u8"), "#EXTM3U\n/api/transcode/variant?video_path=TV%2FShow%2FEpisode.mkv&height=720\n").unwrap();
    let unknown = root.join("unknown");
    std::fs::create_dir_all(&unknown).unwrap();
    assert_eq!(remove_transcode_caches(&root, library, "TV/Show").unwrap(), 4);
    assert!(root.join("other/segment_00000.ts").is_file());
    assert!(unknown.is_dir());
    assert_eq!(remove_transcode_caches(&root, library, "TV/Show").unwrap(), 0);
    assert_eq!(remove_transcode_caches(&root, library, "TV/Show Extra/Episode.mkv").unwrap(), 1);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn transcode_sources_reject_paths_outside_the_library() {
    let root = Path::new("C:/TariqsMediaServer");
    assert_eq!(logical_transcode_source("C:/elsewhere/movie.mkv", root), None);
    assert_eq!(logical_transcode_source("../movie.mkv", root), None);
    assert_eq!(logical_transcode_source("C:/old/TariqsMeidaServer/Movies/Movie.mkv", root).as_deref(), Some("Movies/Movie.mkv"));
    assert_eq!(logical_transcode_source("Movies/Movie.mkv", root).as_deref(), Some("Movies/Movie.mkv"));
}

#[test]
fn trash_storage_keeps_the_original_folder_hierarchy() {
    assert_eq!(
        trash_stored_name("delete-123", "TV/Example Show/Season 01"),
        Some("delete-123/TV/Example Show/Season 01".to_owned())
    );
    assert_eq!(trash_stored_name("delete-123", "../outside"), None);
}

#[test]
fn renamed_paths_update_the_item_and_descendants_only() {
    assert_eq!(
        rewrite_path_prefix(
            "Videos/Trips/Old name",
            "Videos/Trips/Old name",
            "Videos/Trips/New name"
        ),
        "Videos/Trips/New name"
    );
    assert_eq!(
        rewrite_path_prefix(
            "Videos/Trips/Old name/clip.mp4",
            "Videos/Trips/Old name",
            "Videos/Trips/New name"
        ),
        "Videos/Trips/New name/clip.mp4"
    );
    assert_eq!(
        rewrite_path_prefix(
            "Videos/Trips/Old names/clip.mp4",
            "Videos/Trips/Old name",
            "Videos/Trips/New name"
        ),
        "Videos/Trips/Old names/clip.mp4"
    );
}

#[test]
fn tags_are_trimmed_and_deduplicated_case_insensitively() {
    let tags = normalize_tags(vec![
        "  Favorite clip ".to_owned(),
        "#Travel".to_owned(),
        "travel".to_owned(),
        " ".to_owned(),
    ])
    .unwrap();
    assert_eq!(
        tags,
        BTreeSet::from(["Favorite clip".to_owned(), "Travel".to_owned()])
    );
    assert!(normalize_tags(vec!["x".repeat(33)]).is_none());
}

#[test]
fn magnet_links_require_a_bittorrent_info_hash() {
    assert!(valid_magnet_link(
        "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"
    ));
    assert!(valid_magnet_link(
        "MAGNET:?XT=URN:BTIH:0123456789ABCDEF0123456789ABCDEF01234567"
    ));
    assert!(!valid_magnet_link("https://example.com/file.torrent"));
    assert!(!valid_magnet_link("magnet:?dn=missing-hash"));
    assert!(!valid_magnet_link("magnet:?xt=urn:btih:not-a-real-hash"));
    assert_eq!(
        magnet_info_hash("magnet:?xt=urn:btih:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"),
        Some("0000000000000000000000000000000000000000".to_owned())
    );
}

#[test]
fn magnet_status_accepts_current_and_legacy_route_flags() {
    for value in ["1", "true", "TRUE", "yes"] {
        assert!(
            MagnetStatusQuery {
                check_route: Some(value.to_owned()),
            }
            .should_check_route()
        );
    }
    for value in ["0", "false", "no", "unexpected"] {
        assert!(
            !MagnetStatusQuery {
                check_route: Some(value.to_owned()),
            }
            .should_check_route()
        );
    }
    assert!(!MagnetStatusQuery::default().should_check_route());
}

#[test]
fn recognizes_season_packs_before_torrent_metadata_arrives() {
    assert_eq!(
        release_season_from_name(
            "Solar.Opposites.S05.COMPLETE.1080p.WEB.H264-SuccessfulCrab[TGx]"
        ),
        Some(ReleaseSeason {
            title: "Solar Opposites".to_owned(),
            season: 5,
        })
    );
    assert_eq!(
        magnet_display_name(
            "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=Solar.Opposites.S03.COMPLETE"
        ),
        Some("Solar.Opposites.S03.COMPLETE".to_owned())
    );
    assert_eq!(
        release_season_from_name("The Boondocks (2005) Season 4"),
        Some(ReleaseSeason {
            title: "The Boondocks (2005)".to_owned(),
            season: 4,
        })
    );
}

#[test]
fn qbittorrent_binding_prefers_the_display_interface_name() {
    let preferences = serde_json::json!({
        "current_interface_name": "ProtonVPN",
        "current_network_interface": "iftype53_32771"
    });
    assert_eq!(qbittorrent_bound_interface(&preferences), "ProtonVPN");

    let legacy_preferences = serde_json::json!({
        "current_interface_name": "",
        "current_network_interface": "ProtonVPN"
    });
    assert_eq!(
        qbittorrent_bound_interface(&legacy_preferences),
        "ProtonVPN"
    );
}

#[test]
fn qbittorrent_stale_vpn_adapter_id_is_rebound() {
    let interfaces = vec![
        serde_json::json!({ "name": "ProtonVPN", "value": "iftype53_32769" }),
        serde_json::json!({ "name": "Tailscale", "value": "iftype53_32768" }),
    ];
    let stale = serde_json::json!({
        "current_interface_name": "ProtonVPN",
        "current_network_interface": "iftype53_32771"
    });
    assert_eq!(
        stale_vpn_interface_replacement(&stale, &interfaces, "ProtonVPN").as_deref(),
        Some("iftype53_32769")
    );

    let current = serde_json::json!({
        "current_interface_name": "ProtonVPN",
        "current_network_interface": "iftype53_32769"
    });
    assert_eq!(stale_vpn_interface_replacement(&current, &interfaces, "ProtonVPN"), None);

    // Never silently move a binding the user pointed at another adapter.
    let other = serde_json::json!({
        "current_interface_name": "Tailscale",
        "current_network_interface": "iftype53_1"
    });
    assert_eq!(stale_vpn_interface_replacement(&other, &interfaces, "ProtonVPN"), None);

    // A missing VPN adapter is a disconnected VPN, not a stale binding.
    assert_eq!(stale_vpn_interface_replacement(&stale, &interfaces[1..], "ProtonVPN"), None);
}

#[test]
fn qbit_zero_progress_recovery_ignores_ordinary_stalls() {
    let active_zero = QbittorrentTorrent {
        hash: String::new(),
        name: String::new(),
        state: "downloading".to_owned(),
        progress: 0.0,
        dlspeed: 0,
        dl_limit: 0,
        upspeed: 0,
        eta: 0,
        completed: 0,
        size: 0,
        amount_left: 0,
        num_seeds: 0,
        num_leechs: 0,
        added_on: 0,
        save_path: String::new(),
        content_path: String::new(),
        category: String::new(),
    };
    assert!(is_qbit_zero_progress_failure(&active_zero));

    let metadata_zero = QbittorrentTorrent {
        state: "metaDL".to_owned(),
        ..active_zero.clone()
    };
    assert!(is_qbit_zero_progress_failure(&metadata_zero));

    let forced_metadata_zero = QbittorrentTorrent {
        state: "forcedMetaDL".to_owned(),
        ..active_zero.clone()
    };
    assert!(is_qbit_zero_progress_failure(&forced_metadata_zero));

    let no_peers = QbittorrentTorrent {
        state: "stalledDL".to_owned(),
        ..active_zero.clone()
    };
    assert!(!is_qbit_zero_progress_failure(&no_peers));

    let making_progress = QbittorrentTorrent {
        dlspeed: 1,
        ..active_zero
    };
    assert!(!is_qbit_zero_progress_failure(&making_progress));

    assert!(is_recoverable_qbittorrent_connection_failure(
        "Could not reach the qBittorrent Web UI."
    ));
    assert!(is_recoverable_qbittorrent_connection_failure(
        "The qBittorrent Web UI check timed out."
    ));
    assert!(!is_recoverable_qbittorrent_connection_failure(
        "qBittorrent rejected the Web UI login."
    ));
}

#[test]
fn auto_skip_offsets_are_limited_to_ten_minutes() {
    assert!(valid_playback_preferences(&PlaybackPreferences {
        auto_skip_enabled: true,
        auto_skip_by_show: BTreeMap::new(),
        auto_next_enabled: true,
        captions_enabled: false,
        intro_seconds: 90,
        ending_seconds: 120,
        buffer_gb: 5,
        image_seconds: 5,
        load_all_items: false,
        caption_preferences: CaptionPreferences::default(),
    }));
    assert!(!valid_playback_preferences(&PlaybackPreferences {
        auto_skip_enabled: true,
        auto_skip_by_show: BTreeMap::new(),
        auto_next_enabled: true,
        captions_enabled: false,
        intro_seconds: 601,
        ending_seconds: 0,
        buffer_gb: 5,
        image_seconds: 5,
        load_all_items: false,
        caption_preferences: CaptionPreferences::default(),
    }));
    assert!(!valid_playback_preferences(&PlaybackPreferences {
        auto_skip_enabled: true,
        auto_skip_by_show: BTreeMap::new(),
        auto_next_enabled: true,
        captions_enabled: false,
        intro_seconds: 0,
        ending_seconds: 0,
        buffer_gb: 3,
        image_seconds: 5,
        load_all_items: false,
        caption_preferences: CaptionPreferences::default(),
    }));
    assert!(!valid_playback_preferences(&PlaybackPreferences {
        auto_skip_enabled: true,
        auto_skip_by_show: BTreeMap::new(),
        auto_next_enabled: true,
        captions_enabled: false,
        intro_seconds: 0,
        ending_seconds: 0,
        buffer_gb: 5,
        image_seconds: 0,
        load_all_items: false,
        caption_preferences: CaptionPreferences::default(),
    }));
    assert!(valid_playback_buffer_gb(0) && valid_playback_buffer_gb(10));
    assert!(!valid_playback_buffer_gb(500));
    // Saved state from before the GB setting keeps loading, at the browser maximum.
    let legacy: PlaybackPreferences = serde_json::from_str(r#"{"buffer_size_mb":500}"#).unwrap();
    assert_eq!(legacy.buffer_gb, 0);
}

fn skip_provider(name: &str, kind: &str, start: f64, end: f64) -> SkipProviderEvidence {
    SkipProviderEvidence {
        provider: name.to_owned(),
        status: "success".to_owned(),
        latency_ms: 1,
        segments: vec![SkipSegmentEvidence {
            kind: kind.to_owned(),
            start,
            end,
            provider_confidence: None,
            submission_count: None,
            label: None,
        }],
        error: None,
        raw: None,
    }
}

#[test]
fn agreeing_skip_sources_are_safe_for_automatic_skipping() {
    let decisions = decide_skip_segments(
        &[
            skip_provider("theintrodb.org", "intro", 30.0, 89.0),
            skip_provider("introdb.app", "intro", 32.0, 91.0),
            skip_provider("local_chapters", "intro", 31.0, 90.0),
        ],
        2_700.0,
    );
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].agreement, 3);
    assert!(decisions[0].auto_skip_safe);
    assert!((decisions[0].start - 31.0).abs() < 0.2);
    assert!(decisions[0].confidence >= 0.95);
}

#[test]
fn disagreeing_skip_sources_remain_manual_buttons() {
    let decisions = decide_skip_segments(
        &[
            skip_provider("theintrodb.org", "credits", 2_400.0, 2_700.0),
            skip_provider("introdb.app", "credits", 2_100.0, 2_700.0),
        ],
        2_700.0,
    );
    assert_eq!(decisions.len(), 2);
    assert!(decisions.iter().all(|decision| !decision.auto_skip_safe));
    assert!(decisions.iter().all(|decision| decision.agreement == 1));
}

#[test]
fn chapter_labels_only_accept_explicit_skip_markers() {
    assert_eq!(chapter_segment_kind("Opening Credits"), Some("intro"));
    assert_eq!(chapter_segment_kind("Previously On"), Some("recap"));
    assert_eq!(chapter_segment_kind("End Credits"), Some("credits"));
    assert_eq!(chapter_segment_kind("Chapter 1"), None);
    assert!(valid_imdb_id("tt0903747"));
    assert!(!valid_imdb_id("0903747"));
}

#[test]
fn local_fingerprint_finds_a_shifted_noisy_audio_anchor() {
    let mut target = (0..220_u32)
        .map(|value| 0x8100_0000_u32.wrapping_add(value.wrapping_mul(7919)))
        .collect::<Vec<_>>();
    let mut peer = (0..240_u32)
        .map(|value| 0x4200_0000_u32.wrapping_add(value.wrapping_mul(6151)))
        .collect::<Vec<_>>();
    for index in 0..72 {
        let point = 0x1234_0000_u32.wrapping_add(index as u32 * 37);
        target[80 + index] = point;
        peer[100 + index] = if index % 11 == 0 {
            point ^ 0b10101
        } else {
            point
        };
    }

    let found = compare_local_fingerprints(&target, &peer).unwrap();
    assert!((found.target_start - 80.0 * CHROMAPRINT_SAMPLE_DURATION).abs() < 0.01);
    assert!((found.peer_start - 100.0 * CHROMAPRINT_SAMPLE_DURATION).abs() < 0.01);
    assert!(found.target_end - found.target_start > 8.0);
}

#[test]
fn local_fingerprint_expands_anchor_to_black_boundaries() {
    let parsed = parse_black_intervals(
        "black_start:334.167 black_end:336.628 black_duration:2.461\n\
             black_start:358.650 black_end:358.942 black_duration:0.292\n\
             black_start:404.195 black_end:410.827 black_duration:6.632",
    );
    let boundary = refine_intro_from_black_intervals(
        FingerprintRange {
            target_start: 339.2,
            target_end: 347.6,
            peer_start: 0.0,
            peer_end: 0.0,
        },
        &parsed,
        3_635.0,
    )
    .unwrap();
    assert!((boundary.0 - 334.167).abs() < 0.001);
    assert!((boundary.1 - 410.827).abs() < 0.001);
}

#[test]
fn local_fingerprint_accepts_openings_that_start_at_zero() {
    let parsed =
        parse_black_intervals("black_start:79.400 black_end:79.850 black_duration:0.450");
    let boundary = refine_intro_from_black_intervals(
        FingerprintRange {
            target_start: 0.4,
            target_end: 79.2,
            peer_start: 0.0,
            peer_end: 0.0,
        },
        &parsed,
        1_400.0,
    )
    .unwrap();
    assert!((boundary.0 - 0.0).abs() < 0.001);
    assert!((boundary.1 - 79.850).abs() < 0.001);
}

#[test]
fn local_fingerprint_falls_back_to_audio_anchor_without_black_frames() {
    let boundary = fallback_intro_from_audio_anchor(
        FingerprintRange {
            target_start: 0.2,
            target_end: 81.0,
            peer_start: 0.0,
            peer_end: 0.0,
        },
        1_400.0,
    )
    .unwrap();
    assert!((boundary.0 - 0.0).abs() < 0.001);
    assert!((boundary.1 - 81.0).abs() < 0.001);
}

#[test]
fn anizip_maps_season_episode_to_absolute_episode() {
    let mapping = serde_json::json!({
        "episodes": {
            "1": { "seasonNumber": 1, "episodeNumber": 1, "absoluteEpisodeNumber": 1 },
            "27": { "seasonNumber": 2, "episodeNumber": 1, "absoluteEpisodeNumber": 27 },
            "28": { "seasonNumber": 2, "episodeNumber": 2, "absoluteEpisodeNumber": 28 }
        }
    });
    assert_eq!(absolute_episode_from_anizip(&mapping, 1, 1), Some(1));
    assert_eq!(absolute_episode_from_anizip(&mapping, 2, 1), Some(27));
    assert_eq!(absolute_episode_from_anizip(&mapping, 2, 2), Some(28));
}

#[test]
fn upload_formats_match_the_library_type() {
    assert!(valid_upload_extension("mixed", "mp4"));
    assert!(valid_upload_extension("mixed", "flac"));
    assert!(valid_upload_extension("mixed", "png"));
    assert!(valid_upload_extension("movies_tv", "mkv"));
    assert!(!valid_upload_extension("movies_tv", "jpg"));
    assert!(!valid_upload_extension("mixed", "exe"));
    assert!(valid_upload_extension("files", "pdf"));
    assert!(valid_upload_extension("files", "exe"));
}

#[test]
fn folder_archives_keep_nested_file_paths() {
    let base =
        std::env::temp_dir().join(format!("tms-folder-download-test-{}", uuid::Uuid::new_v4()));
    let source = base.join("Archive").join("School");
    let archive = base.join("download.zip");
    std::fs::create_dir_all(source.join("Notes")).unwrap();
    std::fs::write(source.join("assignment.pdf"), b"pdf").unwrap();
    std::fs::write(source.join("Notes").join("readme.txt"), b"notes").unwrap();

    assert_eq!(create_folder_archive(&source, &archive).unwrap(), 2);
    let mut zip = zip::ZipArchive::new(std::fs::File::open(&archive).unwrap()).unwrap();
    assert!(zip.by_name("assignment.pdf").is_ok());
    assert!(zip.by_name("Notes/readme.txt").is_ok());
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn document_only_folders_keep_their_item_count_without_a_preview() {
    let base =
        std::env::temp_dir().join(format!("tms-folder-count-test-{}", uuid::Uuid::new_v4()));
    let folder = base.join("School");
    std::fs::create_dir_all(folder.join("Notes")).unwrap();
    std::fs::write(folder.join("assignment.pdf"), b"pdf").unwrap();
    std::fs::write(folder.join("Notes").join("readme.txt"), b"notes").unwrap();

    let entry = scan_folder(&base, &base, &BTreeMap::new())
        .into_iter()
        .find(|entry| entry.name == "School")
        .unwrap();
    assert_eq!(entry.item_count, Some(2));
    assert_eq!(entry.preview_path, None);
    assert_eq!(entry.preview_kind, None);
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn movies_tv_uploads_are_grouped_into_shows_and_seasons() {
    assert!(upload_should_organize_movie_tv(
        "movies_tv",
        "Episode.S01E01.mkv"
    ));
    assert!(upload_should_organize_movie_tv(
        "movies_tv",
        "Show/Season 01/Episode.S01E01.mkv"
    ));
    assert!(!upload_should_organize_movie_tv(
        "mixed",
        "Episode.S01E01.mkv"
    ));
}

#[test]
fn movie_title_inference_stops_at_year_and_release_markers() {
    assert_eq!(
        inferred_movie_title(Path::new(r"C:\media\Blade.Runner.2049.2017.1080p")),
        Some(("Blade Runner 2049".to_owned(), Some("2017".to_owned())))
    );
    assert_eq!(
        inferred_movie_title(Path::new(r"C:\media\Arrival WEB-DL 1080p")),
        Some(("Arrival".to_owned(), None))
    );
}

#[test]
fn catalog_title_normalization_matches_release_punctuation() {
    assert_eq!(
        normalize_catalog_title("Spider-Man.Across.The.Spider-Verse"),
        normalize_catalog_title("Spider-Man: Across the Spider-Verse")
    );
    assert_eq!(
        normalize_catalog_title("Dungeons.and.Dragons.Honor.Among.Thieves."),
        normalize_catalog_title("Dungeons & Dragons: Honor Among Thieves")
    );
}

#[test]
fn hunter_caption_validation_rejects_another_episodes_title_card() {
    let episode_one = "WEBVTT\n\n00:01:20.000 --> 00:01:23.000\nDeparture x And x Friends";
    let episode_ninety_one =
        "WEBVTT\n\n00:01:20.000 --> 00:01:23.000\nIkalgo x And x Lightning";
    assert!(hunter_x_hunter_title_matches_caption(
        episode_one,
        "Departure x And x Friends"
    ));
    assert!(!hunter_x_hunter_title_matches_caption(
        episode_ninety_one,
        "Departure x And x Friends"
    ));
}

#[test]
fn exact_movie_title_prefers_matching_filename_year() {
    let requested = normalize_catalog_title("Dune");
    assert!(
        catalog_title_match_score(&requested, "dune", Some("2021"), "2021")
            > catalog_title_match_score(&requested, "dune", Some("2021"), "1984")
    );
}

#[test]
fn catalog_matching_rejects_unrelated_search_results() {
    assert_eq!(
        catalog_title_match_score(
            "the apothecary diaries",
            "ahead of time the extraordinary journey of ruth gruber",
            None,
            "2009",
        ),
        0
    );
    assert_eq!(catalog_title_match_score("", "ahead of time", None, ""), 0);
    assert_eq!(catalog_title_match_score("it", "item", None, ""), 0);
    assert!(catalog_title_match_score(
        "the apothecary diaries", "the apothecary diaries", None, ""
    ) > 0);
}

#[test]
fn multi_season_series_evidence_prefers_the_matching_year_remake() {
    let requested = normalize_catalog_title("Avatar: The Last Airbender");
    assert!(
        catalog_title_match_score(
            &requested,
            "avatar the last airbender",
            Some("2005"),
            "2005-2008"
        ) > catalog_title_match_score(
            &requested,
            "avatar the last airbender",
            Some("2005"),
            "2024-"
        )
    );
}

#[test]
fn episode_release_names_are_cleaned_into_a_show_and_numbers() {
    assert_eq!(
        episode_name_from_release(
            "House.of.the.Dragon.S03E05.1080p.HEVC.x265-MeGusta[EZTVx.to].mkv"
        ),
        Some(EpisodeName {
            title: "House of the Dragon".to_owned(),
            season: 3,
            episode: 5,
        })
    );
    assert_eq!(episode_name_from_release("A movie 1080p.mkv"), None);
}

#[test]
fn locked_completed_media_is_retried() {
    assert!(OrganizeError::media_move(std::io::Error::from_raw_os_error(32)).retryable);
    assert!(
        !OrganizeError::media_move(std::io::Error::from(std::io::ErrorKind::NotFound))
            .retryable
    );
}

#[test]
fn rename_retries_only_temporary_windows_handle_errors() {
    assert!(is_transient_rename_error(
        &std::io::Error::from_raw_os_error(32)
    ));
    assert!(is_transient_rename_error(
        &std::io::Error::from_raw_os_error(33)
    ));
    assert!(!is_transient_rename_error(&std::io::Error::from(
        std::io::ErrorKind::NotFound
    )));
}

#[test]
fn transcode_bitrates_are_monotonic() {
    assert!(bitrate_for_height(1080) > bitrate_for_height(720));
    assert!(bitrate_for_height(720) > bitrate_for_height(480));
    assert!(bitrate_for_height(480) > bitrate_for_height(360));
}

#[test]
fn english_audio_wins_over_japanese_default() {
    let tracks = vec![
        AudioTrack { stream_index: 1, label: "Japanese".into(), language: "jpn".into(), is_default: true },
        AudioTrack { stream_index: 2, label: "English".into(), language: "eng".into(), is_default: false },
    ];
    assert_eq!(default_audio_stream(&tracks), Some(2));
    let (english, _) = transcode_key_and_url("episode.mkv", 1080, 0, Some(2), None, false);
    let (japanese, _) = transcode_key_and_url("episode.mkv", 1080, 0, Some(1), None, false);
    assert_ne!(english, japanese);
}

#[test]
fn continuous_transcode_cache_is_anchored_to_the_seek_position() {
    let (beginning, _) = transcode_key_and_url("Shows/Episode.mkv", 1080, 0, Some(1), None, false);
    let (seeked, _) = transcode_key_and_url("Shows/Episode.mkv", 1080, 600, Some(1), None, false);
    assert_ne!(beginning, seeked);
    let (copied, _) = transcode_key_and_url("Shows/Episode.mkv", 1080, 0, Some(1), None, true);
    assert_ne!(beginning, copied);
}

#[test]
fn copy_video_seek_probe_validates_alignment_timebases_and_dts_fallback() {
    let mkv = "\
#tb 0: 1/1000
#tb 1: 1/1000
0,      -1075,       -992,       41,    95118, 0x42c4c299
1,       -992,       -992,       21,      339, 0x1ed39d1b
";
    assert_eq!(parse_copy_video_seek_probe(mkv, 92), Some(91.008));

    let mp4_mixed_tb = "\
#tb 0: 1/12288
#tb 1: 1/48000
0,     -31744,     -30720,      512,    49915, 0x2a22d7e1
1,    -124800,    -124800,     1536,     1536, 0x5ab0e89d
";
    assert_eq!(parse_copy_video_seek_probe(mp4_mixed_tb, 60), Some(57.5));

    let video_only = "\
#tb 0: 1/1000
0,      -1075,       -992,       41,    95118, 0x42c4c299
";
    assert_eq!(parse_copy_video_seek_probe(video_only, 92), Some(91.008));

    let missing_audio_pkt = "\
#tb 0: 1/1000
#tb 1: 1/1000
0,      -1075,       -992,       41,    95118, 0x42c4c299
";
    assert_eq!(parse_copy_video_seek_probe(missing_audio_pkt, 92), None);

    let skewed_audio = "\
#tb 0: 1/1000
#tb 1: 1/1000
0,      -2000,      -2000,       41,    95118, 0x42c4c299
1,       -500,       -500,       21,      339, 0x1ed39d1b
";
    assert_eq!(parse_copy_video_seek_probe(skewed_audio, 92), None);

    let too_far_back = "\
#tb 0: 1/1000
#tb 1: 1/1000
0,     -15001,     -15001,       41,    95118, 0x42c4c299
1,     -15001,     -15001,       21,      339, 0x1ed39d1b
";
    assert_eq!(parse_copy_video_seek_probe(too_far_back, 92), None);

    let too_far_forward = "\
#tb 0: 1/1000
#tb 1: 1/1000
0,       1001,       1001,       41,    95118, 0x42c4c299
1,       1001,       1001,       21,      339, 0x1ed39d1b
";
    assert_eq!(parse_copy_video_seek_probe(too_far_forward, 92), None);

    let dts_fallback_and_garbage = "\
#tb 0: 1/1000
#tb 1: 1/1000
#other header: ignore me
not a packet line
0,       -500,        N/A,       41,    95118, 0x42c4c299
1,       -480,       -480,       21,      339, 0x1ed39d1b
";
    assert_eq!(parse_copy_video_seek_probe(dts_fallback_and_garbage, 10), Some(9.5));
}

#[test]
fn hls_startup_buffer_uses_actual_segment_durations() {
    let playlist =
        "#EXTM3U\n#EXTINF:10.427089,\nsegment_00000.ts\n#EXTINF:10.427078,\nsegment_00001.ts\n";
    assert_eq!(
        playlist_segments_with_durations(playlist),
        vec![
            ("segment_00000.ts", 10.427089),
            ("segment_00001.ts", 10.427078)
        ]
    );
}

#[test]
fn subtitle_conversion_normalizes_srt_timestamps() {
    let response = subtitle_response("1\r\n00:00:01,500 --> 00:00:02,000\r\nHello", "no-cache");
    assert_eq!(response.status(), StatusCode::OK);
    let content_type = response.headers().get("content-type").unwrap();
    assert_eq!(content_type, "text/vtt; charset=utf-8");
}

#[test]
fn admin_user_response_never_exposes_password_hash() {
    let stored = StoredUser {
        id: 1,
        name: "Tariq".to_owned(),
        password_hash: Some("$2b$12$private".to_owned()),
        created_at: 42,
        is_admin: true,
        admin_permissions: AdminPermissions::default(),
        password_version: 3,
        avatar: None,
        storage_quota_bytes: Some(DEFAULT_STORAGE_QUOTA_BYTES),
    };
    let response = AdminUser::from_user(&stored, &StorageLedger::default(), None);
    let json = serde_json::to_value(response).unwrap();

    assert_eq!(json["name"], "Tariq");
    assert_eq!(json["password_set"], true);
    assert!(json.get("password_hash").is_none());
}

#[test]
fn legacy_users_default_to_no_granular_admin_permissions() {
    let user: StoredUser = serde_json::from_value(serde_json::json!({
        "id": 2,
        "name": "Legacy member",
        "password_hash": null,
        "created_at": 1,
        "is_admin": false
    }))
    .unwrap();

    assert_eq!(user.admin_permissions, AdminPermissions::default());
    assert!(!has_admin_capability(&user, |permissions| permissions.view_logs));
}

#[test]
fn full_admin_override_and_panel_gate_are_enforced() {
    let mut user = StoredUser {
        id: 3,
        name: "Scoped admin".to_owned(),
        password_hash: None,
        created_at: 1,
        is_admin: false,
        admin_permissions: AdminPermissions {
            view_logs: true,
            ..AdminPermissions::default()
        },
        password_version: 0,
        avatar: None,
        storage_quota_bytes: Some(DEFAULT_STORAGE_QUOTA_BYTES),
    };
    assert!(!has_admin_capability(&user, |permissions| permissions.view_logs));

    user.admin_permissions.access_admin_panel = true;
    assert!(has_admin_capability(&user, |permissions| permissions.view_logs));
    assert!(!has_admin_capability(&user, |permissions| permissions.delete_users));

    user.is_admin = true;
    assert!(has_admin_capability(&user, |permissions| permissions.delete_users));
    assert_eq!(effective_admin_permissions(&user), AdminPermissions::full());
}

#[test]
fn storage_reservations_never_overcommit_a_user_quota() {
    let user = StoredUser {
        id: 7,
        name: "Quota user".to_owned(),
        password_hash: None,
        created_at: 1,
        is_admin: false,
        admin_permissions: AdminPermissions::default(),
        password_version: 0,
        avatar: None,
        storage_quota_bytes: Some(100),
    };
    let mut ledger = StorageLedger::default();
    assert!(reserve_storage(&mut ledger, &user, "first", "upload", 60));
    assert!(!reserve_storage(&mut ledger, &user, "second", "yt-dlp", 41));
    assert!(reserve_storage(&mut ledger, &user, "second", "yt-dlp", 40));
    assert_eq!(storage_usage(&ledger, user.id), (0, 100));
}

#[test]
fn permanently_deleting_a_users_download_releases_its_usage() {
    let user = StoredUser {
        id: 10,
        name: "Download owner".to_owned(),
        password_hash: None,
        created_at: 1,
        is_admin: false,
        admin_permissions: AdminPermissions::default(),
        password_version: 0,
        avatar: None,
        storage_quota_bytes: Some(100),
    };
    let mut ledger = StorageLedger {
        allocations: vec![StorageAllocation {
            id: "download-file".to_owned(),
            user_id: user.id,
            source: "yt-dlp".to_owned(),
            path: "Mixed/clip.mkv".to_owned(),
            bytes: 60,
            created_at: 1,
            trash_id: Some("trash-download".to_owned()),
            job_id: Some("job-1".to_owned()),
        }],
        reservations: Vec::new(),
    };

    assert_eq!(
        storage_quota_response(&user, &ledger).available_bytes,
        Some(40)
    );
    release_storage_from_trash(&mut ledger, "trash-download");
    assert_eq!(
        storage_quota_response(&user, &ledger).available_bytes,
        Some(100)
    );
}

#[test]
fn unlimited_storage_accepts_reservations() {
    let user = StoredUser {
        id: 8,
        name: "Unlimited user".to_owned(),
        password_hash: None,
        created_at: 1,
        is_admin: false,
        admin_permissions: AdminPermissions::default(),
        password_version: 0,
        avatar: None,
        storage_quota_bytes: None,
    };
    let mut ledger = StorageLedger::default();
    assert!(reserve_storage(
        &mut ledger,
        &user,
        "large",
        "magnet",
        u64::MAX
    ));
    assert!(storage_quota_response(&user, &ledger).unlimited);
}

#[test]
fn administrators_bypass_legacy_storage_quotas() {
    let admin = StoredUser {
        id: 9,
        name: "Admin".to_owned(),
        password_hash: None,
        created_at: 1,
        is_admin: true,
        admin_permissions: AdminPermissions::default(),
        password_version: 0,
        avatar: None,
        // Simulates an administrator created before admins became unlimited.
        storage_quota_bytes: Some(100),
    };
    let mut ledger = StorageLedger::default();
    assert!(reserve_storage(&mut ledger, &admin, "large", "yt-dlp", 101));
    let quota = storage_quota_response(&admin, &ledger);
    assert_eq!(quota.storage_quota_bytes, None);
    assert_eq!(quota.available_bytes, None);
    assert!(quota.unlimited);
}

#[test]
fn admin_quota_update_distinguishes_unlimited_from_omitted() {
    let unlimited: UpdateUserRequest =
        serde_json::from_str(r#"{"storage_quota_bytes":null}"#).unwrap();
    let omitted: UpdateUserRequest = serde_json::from_str("{}").unwrap();
    assert_eq!(unlimited.storage_quota_bytes, Some(None));
    assert_eq!(omitted.storage_quota_bytes, None);
}

#[test]
fn clean_ytdlp_download_stem_removes_index_prefix_and_video_id_suffix() {
    assert_eq!(
        clean_ytdlp_download_stem("0001 - mars [aX_PVL_Kg4c]"),
        "mars"
    );
    assert_eq!(
        clean_ytdlp_download_stem("0002 - Rain Sounds - Ten Hours [bdFco257lJY]"),
        "Rain Sounds - Ten Hours"
    );
    assert_eq!(clean_ytdlp_download_stem("title []"), "title");
}

#[test]
fn clean_ytdlp_download_stem_keeps_legitimate_brackets() {
    assert_eq!(clean_ytdlp_download_stem("Song [Live]"), "Song [Live]");
}

#[test]
fn cleaned_ytdlp_file_name_returns_none_when_already_clean() {
    assert_eq!(cleaned_ytdlp_file_name("mars.mkv"), None);
}

#[test]
fn po_token_warning_is_not_treated_as_http_403() {
    let warning = "WARNING: [youtube] aX_PVL_Kg4c: mweb client https formats require a GVS PO Token which was not provided. They will be skipped as they may yield HTTP Error 403.";
    assert!(!is_ytdlp_403_or_forbidden(warning));
    assert!(!is_ytdlp_auth_or_cookie_error(warning));
    assert_eq!(
        extract_ytdlp_youtube_ids(warning),
        vec!["aX_PVL_Kg4c".to_owned()]
    );
}

#[test]
fn real_http_403_error_still_triggers_stop() {
    let stderr = "ERROR: unable to download video data: HTTP Error 403: Forbidden";
    assert!(is_ytdlp_403_or_forbidden(stderr));
    assert!(is_ytdlp_auth_or_cookie_error(stderr));
}

#[test]
fn sanitize_prefers_real_errors_over_po_token_warnings() {
    let stderr = "WARNING: [youtube] aX_PVL_Kg4c: mweb client https formats require a GVS PO Token which was not provided. They will be skipped as they may yield HTTP Error 403.\nERROR: [youtube] aX_PVL_Kg4c: Private video";
    assert_eq!(
        sanitize_ytdlp_error(stderr),
        "ERROR: [youtube] aX_PVL_Kg4c: Private video"
    );
}

#[test]
fn sanitize_url_for_log_preserves_public_query_and_strips_secrets() {
    let public = "https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=PL123";
    assert_eq!(sanitize_url_for_log(public), public);

    assert_eq!(
        sanitize_url_for_log("https://user:secret@example.com/watch?v=abc123"),
        "https://example.com/watch?v=abc123"
    );
    assert_eq!(
        sanitize_url_for_log("https://example.com/watch?v=abc123\r\nnext\tline"),
        "https://example.com/watch?v=abc123  next line"
    );

    let long_url = format!("https://example.com/{}", "a".repeat(600));
    let sanitized = sanitize_url_for_log(&long_url);
    assert_eq!(sanitized.chars().count(), 512);
    assert!(sanitized.starts_with("https://example.com/"));
}

#[test]
fn ytdlp_runtime_args_keep_default_youtube_clients() {
    let mut command = tokio::process::Command::new("yt-dlp");
    append_ytdlp_runtime_args(&mut command);
    let args: Vec<String> = command
        .as_std()
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(args, vec!["--js-runtimes".to_owned(), "node".to_owned()]);
    assert!(
        !args
            .iter()
            .any(|arg| arg == "--extractor-args" || arg.contains("player_client"))
    );
}

#[test]
fn ytdlp_queue_request_defaults_favorite_to_false_and_parses_true() {
    let omitted: YtDlpQueueRequest = serde_json::from_str(
        r#"{"url":"https://example.com/watch?v=abc123","destination_path":"Media","mode":"video"}"#,
    )
    .unwrap();
    assert!(!omitted.favorite);

    let enabled: YtDlpQueueRequest = serde_json::from_str(
        r#"{"url":"https://example.com/watch?v=abc123","destination_path":"Media","mode":"video","favorite":true}"#,
    )
    .unwrap();
    assert!(enabled.favorite);
}

#[test]
fn apply_ytdlp_organization_applies_favorites_with_or_without_tags_and_playlists() {
    let paths = vec![
        "Media/example.mp4".to_owned(),
        "Media/second.mp4".to_owned(),
    ];
    let empty_tags = BTreeSet::new();

    let mut fav_only = UserState::default();
    apply_ytdlp_organization_to_user_state(
        &mut fav_only,
        &paths,
        &empty_tags,
        None,
        None,
        true,
        100,
    )
    .unwrap();
    assert_eq!(
        fav_only.favorites,
        BTreeSet::from([
            "Media/example.mp4".to_owned(),
            "Media/second.mp4".to_owned()
        ])
    );
    assert!(fav_only.tags.is_empty());
    assert!(fav_only.playlists.is_empty());

    let mut combined = UserState::default();
    let tags = BTreeSet::from(["chill".to_owned()]);
    apply_ytdlp_organization_to_user_state(
        &mut combined,
        &paths,
        &tags,
        None,
        Some("Favorites Mix".to_owned()),
        true,
        200,
    )
    .unwrap();
    assert_eq!(combined.favorites, fav_only.favorites);
    assert_eq!(combined.tags["Media/example.mp4"], tags);
    assert_eq!(combined.tags["Media/second.mp4"], tags);
    let playlist = combined.playlists.values().next().unwrap();
    assert_eq!(playlist.name, "Favorites Mix");
    assert_eq!(playlist.paths, fav_only.favorites);

    let mut not_favorited = UserState::default();
    apply_ytdlp_organization_to_user_state(
        &mut not_favorited,
        &paths,
        &tags,
        None,
        None,
        false,
        300,
    )
    .unwrap();
    assert!(not_favorited.favorites.is_empty());
    assert_eq!(not_favorited.tags["Media/example.mp4"], tags);
}
