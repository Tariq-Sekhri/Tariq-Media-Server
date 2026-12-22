//! Reads release names and files episodes and movies into folders.
use super::*;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct EpisodeName {
    pub(crate) title: String,
    pub(crate) season: u16,
    pub(crate) episode: u16,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ReleaseSeason {
    pub(crate) title: String,
    pub(crate) season: u16,
}

/// Get the show and season from either an episode release (`S03E05`) or a
/// season pack (`S03.COMPLETE`).  Torrent display names normally arrive before
/// their file list, so this deliberately does not require an episode number.
pub(crate) fn release_season_from_name(value: &str) -> Option<ReleaseSeason> {
    let stem = Path::new(value).file_stem()?.to_string_lossy();
    let bytes = stem.as_bytes();
    for index in 0..bytes.len() {
        if !matches!(bytes[index], b's' | b'S')
            || (index > 0 && bytes[index - 1].is_ascii_alphanumeric())
        {
            continue;
        }
        let mut cursor = index + 1;
        let season_start = cursor;
        while cursor < bytes.len() && bytes[cursor].is_ascii_digit() && cursor - season_start < 2 {
            cursor += 1;
        }
        if cursor == season_start {
            continue;
        }
        let season = stem[season_start..cursor].parse::<u16>().ok()?;
        let title = clean_release_title(&stem[..index]);
        if !title.is_empty() {
            return Some(ReleaseSeason { title, season });
        }
    }
    // Some torrent indexes spell a season out (`Show Name Season 1`) rather
    // than using the release-standard `Show.Name.S01`. Recognize that form
    // before qBittorrent has exposed episode filenames, so each pack is
    // seeded beneath the same show directory from the outset.
    let lower = stem.to_ascii_lowercase();
    let marker = " season ";
    let index = lower.rfind(marker)?;
    let season_start = index + marker.len();
    let digits = lower[season_start..]
        .chars()
        .take_while(|character| character.is_ascii_digit())
        .collect::<String>();
    if digits.is_empty() || digits.len() > 2 {
        return None;
    }
    let season = digits.parse::<u16>().ok()?;
    let title = clean_release_title(&stem[..index]);
    (!title.is_empty()).then_some(ReleaseSeason { title, season })
}

/// Recognize the release-name convention used by almost all TV torrents, for
/// example `House.of.the.Dragon.S03E05.1080p...`.
pub(crate) fn episode_name_from_release(value: &str) -> Option<EpisodeName> {
    let stem = Path::new(value).file_stem()?.to_string_lossy();
    let bytes = stem.as_bytes();
    for index in 0..bytes.len() {
        if !matches!(bytes[index], b's' | b'S')
            || (index > 0 && bytes[index - 1].is_ascii_alphanumeric())
        {
            continue;
        }
        let mut cursor = index + 1;
        let season_start = cursor;
        while cursor < bytes.len() && bytes[cursor].is_ascii_digit() && cursor - season_start < 2 {
            cursor += 1;
        }
        if cursor == season_start || cursor >= bytes.len() || !matches!(bytes[cursor], b'e' | b'E')
        {
            continue;
        }
        let season = stem[season_start..cursor].parse::<u16>().ok()?;
        cursor += 1;
        let episode_start = cursor;
        while cursor < bytes.len() && bytes[cursor].is_ascii_digit() && cursor - episode_start < 3 {
            cursor += 1;
        }
        if cursor == episode_start {
            continue;
        }
        let episode = stem[episode_start..cursor].parse::<u16>().ok()?;
        let title = clean_release_title(&stem[..index]);
        if !title.is_empty() {
            return Some(EpisodeName {
                title,
                season,
                episode,
            });
        }
    }
    anime_episode_from_release(value)
}

/// Fansub batches commonly use `[Group] Title - 01 [quality].mkv`.
/// Require the spaced separator and a short number so movie years and
/// resolution/codec suffixes cannot become episodes.
pub(crate) fn anime_episode_from_release(value: &str) -> Option<EpisodeName> {
    let filename = value.rsplit(['/', '\\']).next()?;
    let stem = Path::new(filename).file_stem()?.to_str()?;
    let (mut title, suffix) = stem.rsplit_once(" - ")?;
    let digits: String = suffix.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() || digits.len() > 3 {
        return None;
    }
    let remainder = suffix[digits.len()..].trim();
    if !remainder.is_empty() && !remainder.starts_with('[') && !remainder.starts_with('(') {
        return None;
    }
    while title.starts_with('[') {
        title = title.split_once(']')?.1.trim_start();
    }
    let title = clean_release_title(title);
    let episode = digits.parse::<u16>().ok()?;
    if title.is_empty() || episode == 0 {
        return None;
    }
    Some(EpisodeName {
        title,
        season: release_season_from_name(value).map_or(1, |release| release.season),
        episode,
    })
}

pub(crate) fn clean_release_title(value: &str) -> String {
    let mut value = value.trim();
    while let Some(rest) = value.strip_prefix('[') {
        let Some((_, rest)) = rest.split_once(']') else { break };
        value = rest.trim_start();
    }
    clean_media_component(value.trim_end_matches([' ', '(', '[']))
}

pub(crate) fn season_directory_number(value: &str) -> Option<u16> {
    let name = value.to_ascii_lowercase();
    let number = name.strip_prefix("season ").or_else(|| name.strip_prefix('s'))?;
    (!number.is_empty() && number.len() <= 2 && number.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| number.parse::<u16>().ok()).flatten()
}

pub(crate) fn episode_name_for_source(source: &Path, release_name: &str) -> Option<EpisodeName> {
    let filename = source.file_name()?.to_string_lossy();
    let mut episode = episode_name_from_release(&filename)
        .or_else(|| episode_name_from_release(release_name))?;
    // Multi-season anime packs can restart their file numbering at S01.
    // The nearest explicit season directory owns the season in that case.
    let directory_season = source.parent().into_iter().flat_map(Path::ancestors).find_map(|parent| {
        season_directory_number(&parent.file_name()?.to_string_lossy())
    });
    if let Some(season) = directory_season {
        episode.season = season;
    } else if anime_episode_from_release(&filename).is_some()
        && let Some(release) = release_season_from_name(release_name)
    {
        episode.season = release.season;
    }
    Some(episode)
}

pub(crate) fn supporting_media_destination(
    source_root: &Path,
    source: &Path,
    show_root: &Path,
    season_dirs: &BTreeSet<PathBuf>,
) -> Option<PathBuf> {
    let relative = source.strip_prefix(source_root).ok()?;
    let has_season_root = relative.components().next()
        .and_then(|component| season_directory_number(&component.as_os_str().to_string_lossy()))
        .is_some();
    let base = if source_root == show_root || has_season_root || season_dirs.len() != 1 {
        show_root
    } else {
        season_dirs.first()?.as_path()
    };
    Some(base.join(relative))
}

pub(crate) fn clean_media_component(value: &str) -> String {
    let mut cleaned = String::with_capacity(value.len());
    let mut spacing = false;
    for character in value.trim().chars() {
        if matches!(character, '.' | '_' | '-' | ' ' | '\t') {
            spacing = !cleaned.is_empty();
        } else if !matches!(
            character,
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'
        ) && !character.is_control()
        {
            if spacing {
                cleaned.push(' ');
                spacing = false;
            }
            cleaned.push(character);
        }
    }
    cleaned.trim().chars().take(120).collect()
}

pub(crate) fn is_video_file(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "mkv" | "mp4" | "m4v" | "avi" | "mov" | "wmv" | "webm"
            )
        })
}

#[derive(Debug)]
pub(crate) struct OrganizeError {
    pub(crate) message: String,
    pub(crate) retryable: bool,
}

pub(crate) struct OrganizeResult {
    pub(crate) moved: usize,
    pub(crate) moves: Vec<(PathBuf, PathBuf)>,
}

impl OrganizeError {
    pub(crate) fn permanent(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: false,
        }
    }

    pub(crate) fn media_move(error: std::io::Error) -> Self {
        Self {
            retryable: error.kind() == std::io::ErrorKind::PermissionDenied
                || error.raw_os_error() == Some(32),
            message: error.to_string(),
        }
    }
}

pub(crate) async fn organize_completed_episode(
    state: &AppState,
    torrent: &QbittorrentTorrent,
    canonical_destination: Option<&Path>,
) -> Result<OrganizeResult, OrganizeError> {
    let source_root = torrent_content_path(torrent);
    let save_path = PathBuf::from(&torrent.save_path);
    organize_movie_tv_media(
        state,
        &source_root,
        &save_path,
        &torrent.name,
        canonical_destination,
    )
    .await
}

pub(crate) async fn organize_movie_tv_media(
    state: &AppState,
    source_root: &Path,
    save_path: &Path,
    release_name: &str,
    canonical_destination: Option<&Path>,
) -> Result<OrganizeResult, OrganizeError> {
    if !source_root.starts_with(&save_path) || !source_root.starts_with(&state.library_root) {
        return Err(OrganizeError::permanent(
            "media was placed outside the selected library",
        ));
    }
    let organization_started_at = Instant::now();
    let sources = if source_root.is_file() {
        vec![source_root.to_path_buf()]
    } else {
        WalkDir::new(source_root)
            .follow_links(false)
            .into_iter()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_file() && is_video_file(entry.path()))
            .map(|entry| entry.into_path())
            .collect()
    };
    let source_count = sources.len();
    let mut moved = 0;
    let mut moves = Vec::new();
    let mut season_dirs = BTreeSet::new();
    for source in sources {
        let Some(episode) = episode_name_for_source(
            source.strip_prefix(save_path).unwrap_or(&source), release_name)
        else {
            continue;
        };
        let extension = source
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("mkv");
        // A magnet can be seeded into `Show/Season 01` before qBittorrent has
        // exposed its files. Treat that as the canonical *show* location, not
        // as the parent for every later season in a multi-season pack.
        let destination_dir = canonical_destination
            .filter(|destination| destination.starts_with(&state.library_root))
            .and_then(|destination| {
                let show_dir = destination.parent()?;
                let is_season_dir = destination.file_name().is_some_and(|name| {
                    name.to_string_lossy()
                        .strip_prefix("Season ")
                        .and_then(|value| value.parse::<u16>().ok())
                        .is_some()
                });
                // The canonical path has the stable title from the magnet. Do
                // not rebuild it from a file name that may omit the release year.
                is_season_dir.then(|| show_dir.join(format!("Season {:02}", episode.season)))
            })
            .unwrap_or_else(|| {
                save_path
                    .join(&episode.title)
                    .join(format!("Season {:02}", episode.season))
            });
        tokio::fs::create_dir_all(&destination_dir)
            .await
            .map_err(|error| OrganizeError::permanent(error.to_string()))?;
        let destination = destination_dir.join(format!(
            "{} - S{:02}E{:02}.{}",
            episode.title, episode.season, episode.episode, extension
        ));
        season_dirs.insert(destination_dir.clone());
        if source == destination {
            continue;
        }
        if destination.exists() {
            return Err(OrganizeError::permanent(format!(
                "{} already exists",
                destination.display()
            )));
        }
        tokio::fs::rename(&source, &destination)
            .await
            .map_err(OrganizeError::media_move)?;
        moves.push((source.clone(), destination.clone()));
        cleanup_empty_media_directories(&source, save_path).await;
        tracing::info!(source = %source.display(), destination = %destination.display(), "TV episode organized into its show and season folder");
        moved += 1;
    }
    // Keep extras, subtitles and artwork with the show instead of leaving a
    // second release folder that the catalog can mistake for a movie.
    let show_roots = season_dirs.iter().filter_map(|season| season.parent().map(Path::to_path_buf))
        .collect::<BTreeSet<_>>();
    if show_roots.len() == 1 && source_root.is_dir() && source_root != save_path {
        let show_root = show_roots.first().unwrap();
        let supporting_files = WalkDir::new(source_root).follow_links(false).into_iter()
            .filter_map(Result::ok).filter(|entry| entry.file_type().is_file())
            .map(|entry| entry.into_path()).collect::<Vec<_>>();
        for source in supporting_files {
            let Some(destination) = supporting_media_destination(source_root, &source, show_root, &season_dirs) else { continue };
            if source == destination { continue; }
            let destination = unique_destination_path(&destination);
            if let Some(parent) = destination.parent() {
                tokio::fs::create_dir_all(parent).await
                    .map_err(|error| OrganizeError::permanent(error.to_string()))?;
            }
            tokio::fs::rename(&source, &destination).await.map_err(OrganizeError::media_move)?;
            moves.push((source.clone(), destination));
            cleanup_empty_media_directories(&source, save_path).await;
            moved += 1;
        }
    }
    if moved == 0 {
        return Err(OrganizeError::permanent(
            "no TV episode filename was recognized; leaving the completed download in its selected folder",
        ));
    }
    let organization_elapsed = organization_started_at.elapsed();
    tracing::info!(
        source_root = %source_root.display(),
        source_count,
        episodes_moved = moved,
        organization_duration_ms = organization_elapsed.as_millis() as u64,
        "Movies & TV organization completed"
    );
    Ok(OrganizeResult { moved, moves })
}

/// Folder uploads are staged using their relative path before their episodes are
/// moved into the canonical show/season layout. Remove only empty staging
/// folders afterwards, stopping at the selected library's root.
pub(crate) async fn cleanup_empty_media_directories(source: &Path, library_root: &Path) {
    let mut current = source.parent();
    while let Some(directory) = current {
        if directory == library_root || !directory.starts_with(library_root) {
            break;
        }
        if tokio::fs::remove_dir(directory).await.is_err() {
            break;
        }
        current = directory.parent();
    }
}
