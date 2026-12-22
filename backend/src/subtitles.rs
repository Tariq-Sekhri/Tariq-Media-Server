//! Embedded, local and online subtitles, and their timing.
use super::*;

#[derive(Clone)]
pub(crate) struct EmbeddedSubtitleStream {
    pub(crate) index: u32,
    pub(crate) language: String,
    pub(crate) label: String,
    /// Bitmap (PGS) track: needs text conversion, or burn-in as a fallback.
    pub(crate) image: bool,
    /// Image track that background OCR converts to text.
    pub(crate) ocr: bool,
}

/// Probes the file's subtitle streams and returns the English tracks worth
/// listing, labelled and ordered (see `subtitle_ocr::classify_subtitle_streams`).
pub(crate) async fn embedded_subtitle_streams(state: &AppState, input: &Path) -> Vec<EmbeddedSubtitleStream> {
    let output = match hidden_async_command(&state.ffprobe_path)
        .args([
            "-v",
            "error",
            "-select_streams",
            "s",
            "-show_entries",
            "stream=index,codec_name:stream_disposition=default,forced,hearing_impaired,comment:stream_tags",
            "-of",
            "json",
        ])
        .arg(input)
        .output()
        .await
    {
        Ok(output) if output.status.success() => output,
        Ok(output) => {
            tracing::warn!(status = ?output.status.code(), "Could not inspect embedded subtitles");
            return Vec::new();
        }
        Err(error) => {
            tracing::warn!(%error, "Could not start embedded subtitle inspection");
            return Vec::new();
        }
    };
    let payload: Value = match serde_json::from_slice(&output.stdout) {
        Ok(payload) => payload,
        Err(error) => {
            tracing::warn!(%error, "Embedded subtitle inspection returned invalid data");
            return Vec::new();
        }
    };
    let probed = parse_probed_subtitle_streams(&payload);
    let tracks = subtitle_ocr::classify_subtitle_streams(&probed)
        .into_iter()
        .map(|track| EmbeddedSubtitleStream {
            ocr: subtitle_ocr::wants_ocr(&track),
            index: track.index,
            language: track.language,
            label: track.label,
            image: track.image,
        })
        .collect::<Vec<_>>();
    tracing::info!(
        input = %input.display(),
        embedded_streams = probed.len(),
        codecs = ?probed.iter().map(|stream| stream.codec.as_str()).collect::<Vec<_>>(),
        listed_tracks = tracks.len(),
        "Embedded caption streams inspected"
    );
    tracks
}

pub(crate) fn parse_probed_subtitle_streams(payload: &Value) -> Vec<subtitle_ocr::ProbedSubtitleStream> {
    payload
        .get("streams")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|stream| {
            let tags = stream.get("tags").and_then(Value::as_object);
            // MKV statistics tags may carry a language suffix ("NUMBER_OF_FRAMES-eng").
            let tag = |name: &str| {
                let suffixed = format!("{name}-");
                tags.and_then(|tags| {
                    tags.iter()
                        .find(|(key, _)| key.eq_ignore_ascii_case(name) || key.to_ascii_uppercase().starts_with(&suffixed.to_ascii_uppercase()))
                        .and_then(|(_, value)| value.as_str())
                })
            };
            let flag = |name: &str| {
                stream
                    .get("disposition")
                    .and_then(|disposition| disposition.get(name))
                    .and_then(Value::as_i64)
                    .is_some_and(|value| value != 0)
            };
            Some(subtitle_ocr::ProbedSubtitleStream {
                index: stream.get("index")?.as_u64()?.try_into().ok()?,
                codec: stream.get("codec_name")?.as_str()?.to_ascii_lowercase(),
                language: tag("language").unwrap_or("und").to_owned(),
                title: tag("title").unwrap_or("").trim().to_owned(),
                default: flag("default"),
                forced: flag("forced"),
                hearing_impaired: flag("hearing_impaired"),
                comment: flag("comment"),
                frames: tag("NUMBER_OF_FRAMES").and_then(|value| value.trim().parse().ok()),
            })
        })
        .collect()
}

/// Embedded tracks for the caption menu. Converted image tracks are served as
/// text; unconverted ones show progress and jump to the front of the queue.
/// Burn-in is only offered when conversion is unavailable or failed.
pub(crate) async fn embedded_subtitle_tracks(state: &AppState, video_path: &str, video: &Path) -> Vec<SubtitleTrack> {
    let streams = embedded_subtitle_streams(state, video).await;
    let key = subtitle_text_key(video_path, video).await;
    let mut needs_conversion = false;
    let mut tracks = Vec::with_capacity(streams.len());
    for track in streams {
        let url = format!(
            "/api/embedded-subtitle?video_path={}&stream_index={}",
            urlencoding::encode(video_path),
            track.index
        );
        let (mode, stream_index, progress) = if !track.image {
            (None, None, None)
        } else if track.ocr && key.as_ref().is_some_and(|key| subtitle_text_path(state, key, track.index).is_file()) {
            (None, None, None)
        } else if track.ocr
            && key.is_some()
            && tesseract_path().is_some()
            && !state.subtitle_ocr.has_failed(key.as_deref().unwrap_or_default()).await
        {
            needs_conversion = true;
            let progress = state.subtitle_ocr.progress_for(video_path).await;
            (Some("preparing".to_owned()), Some(track.index), Some(progress))
        } else {
            (Some("burn_in".to_owned()), Some(track.index), None)
        };
        tracks.push(SubtitleTrack { label: track.label, language: track.language, url, mode, stream_index, progress });
    }
    if needs_conversion {
        state.subtitle_ocr.prioritize(video_path).await;
    }
    tracks
}

pub(crate) async fn subtitles(
    State(state): State<AppState>,
    Query(query): Query<VideoPathQuery>,
) -> Result<Json<Vec<SubtitleTrack>>, StatusCode> {
    let lookup_started_at = Instant::now();
    let video = safe_library_path(&state.library_root, &query.video_path)?;
    let parent = video.parent().ok_or(StatusCode::BAD_REQUEST)?;
    let stem = video
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_lowercase();
    let mut tracks = Vec::new();
    let mut entries = tokio::fs::read_dir(parent)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    {
        let path = entry.path();
        if path
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("srt"))
        {
            let name = path
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("");
            let lower = name.to_lowercase();
            if lower.contains("english")
                || lower.contains(".en.")
                || lower.contains(".eng.")
                || lower == format!("{stem}.srt")
            {
                let relative = path
                    .strip_prefix(&state.library_root)
                    .map_err(|_| StatusCode::BAD_REQUEST)?
                    .to_string_lossy()
                    .replace('\\', "/");
                tracks.push(SubtitleTrack {
                    label: format!("English (File: {name})"),
                    language: "en".to_owned(),
                    url: format!("/api/subtitle?path={}", urlencoding::encode(&relative)),
                    mode: None,
                    stream_index: None,
                    progress: None,
                });
            }
        }
    }
    tracks.sort_by(|left, right| left.label.cmp(&right.label));
    // Embedded tracks arrive already ordered (full, SDH, forced); keep that.
    tracks.extend(embedded_subtitle_tracks(&state, &query.video_path, &video).await);
    tracks.sort_by_key(|track| !matches!(track.language.as_str(), "en" | "eng"));
    let local_track_count = tracks.len();

    let remote_lookup = video
        .file_name()
        .and_then(|name| episode_name_from_release(&name.to_string_lossy()))
        .map(|episode| (episode.title, None, Some((episode.season, episode.episode))))
        .or_else(|| inferred_movie_title(parent).map(|(title, year)| (title, year, None)));
    if let Some((title, year, episode)) = remote_lookup {
        let catalog_type = if episode.is_some() { "series" } else { "movie" };
        match find_media_imdb_id(&state.http, &title, year.as_deref(), catalog_type).await {
            Some(imdb_id) => {
                tracing::info!(
                    video_path = %query.video_path,
                    %imdb_id,
                    title,
                    season = ?episode.map(|value| value.0),
                    episode = ?episode.map(|value| value.1),
                    wyzie_configured = state.wyzie_api_key.is_some(),
                    subdl_configured = state.subdl_api_key.is_some(),
                    "Remote caption lookup matched IMDb metadata"
                );
                let endpoint = match episode {
                    Some((season, episode)) => format!(
                        "https://opensubtitles-v3.strem.io/subtitles/series/{imdb_id}:{season}:{episode}.json"
                    ),
                    None => {
                        format!("https://opensubtitles-v3.strem.io/subtitles/movie/{imdb_id}.json")
                    }
                };
                match state.http.get(endpoint).send().await {
                    Ok(response) => match response.error_for_status() {
                        Ok(response) => match response.json::<Value>().await {
                            Ok(payload) => {
                                // The public Stremio OpenSubtitles feed occasionally returns an
                                // English file from another Hunter × Hunter episode.  Its minimal
                                // result payload does not include a release or episode number, so
                                // verify the subtitle's on-screen episode title before we offer it.
                                // This is deliberately restricted to this series: other shows do
                                // not consistently put their title card in the caption text.
                                let hunter_episode_title = if imdb_id == "tt2098220" {
                                    match episode {
                                        Some((season, number)) => {
                                            hunter_x_hunter_episode_title(
                                                &state.http,
                                                season,
                                                number,
                                            )
                                            .await
                                        }
                                        None => None,
                                    }
                                } else {
                                    None
                                };
                                let candidates: Vec<_> = payload
                                    .get("subtitles")
                                    .and_then(Value::as_array)
                                    .into_iter()
                                    .flatten()
                                    .filter_map(|value| {
                                        serde_json::from_value::<StremioSubtitle>(value.clone())
                                            .ok()
                                    })
                                    .filter(|track| track.lang == "eng")
                                    .take(3)
                                    .collect();
                                tracing::info!(%imdb_id, candidates = candidates.len(), "OpenSubtitles caption search completed");
                                for candidate in candidates {
                                    if let Some(expected_title) = hunter_episode_title.as_deref() {
                                        match hunter_x_hunter_caption_matches_episode(
                                            &state.http,
                                            &candidate.url,
                                            expected_title,
                                        )
                                        .await
                                        {
                                            Some(true) => {}
                                            Some(false) => {
                                                tracing::warn!(
                                                    %imdb_id,
                                                    subtitle_id = %candidate.id,
                                                    expected_title,
                                                    "Ignoring OpenSubtitles caption from a different Hunter x Hunter episode"
                                                );
                                                continue;
                                            }
                                            // A transient provider failure should not make the
                                            // remaining remote options disappear.
                                            None => {}
                                        }
                                    }
                                    tracks.push(SubtitleTrack {
                                        label: format!("English (OpenSubtitles #{})", candidate.id),
                                        language: "en".to_owned(),
                                        url: format!(
                                            "/api/remote-subtitle?url={}",
                                            urlencoding::encode(&candidate.url)
                                        ),
                                        mode: None,
                                        stream_index: None,
                                        progress: None,
                                    });
                                }
                            }
                            Err(error) => {
                                tracing::warn!(%error, %imdb_id, "OpenSubtitles returned unreadable data")
                            }
                        },
                        Err(error) => {
                            tracing::warn!(%error, %imdb_id, "OpenSubtitles request was rejected")
                        }
                    },
                    Err(error) => tracing::warn!(%error, %imdb_id, "OpenSubtitles request failed"),
                }
                let (wyzie_tracks, subdl_tracks) = tokio::join!(
                    search_wyzie_subtitles(
                        &state.http,
                        state.wyzie_api_key.as_deref(),
                        &imdb_id,
                        episode
                    ),
                    search_subdl_subtitles(
                        &state.http,
                        state.subdl_api_key.as_deref(),
                        &imdb_id,
                        episode
                    ),
                );
                tracing::info!(
                    %imdb_id,
                    opensubtitles_tracks = tracks.len().saturating_sub(local_track_count),
                    wyzie_tracks = wyzie_tracks.len(),
                    subdl_tracks = subdl_tracks.len(),
                    "Remote caption providers completed"
                );
                tracks.extend(wyzie_tracks);
                tracks.extend(subdl_tracks);
            }
            None => {
                tracing::debug!(title, year = ?year, "Remote subtitle lookup skipped: no IMDb match")
            }
        }
    } else {
        tracing::debug!(video_path = %query.video_path, "Remote subtitle lookup skipped: title could not be inferred");
    }
    let lookup_elapsed = lookup_started_at.elapsed();
    tracing::info!(
        video_path = %query.video_path,
        local_tracks = local_track_count,
        remote_tracks = tracks.len().saturating_sub(local_track_count),
        total_tracks = tracks.len(),
        lookup_duration_ms = lookup_elapsed.as_millis() as u64,
        "Subtitle lookup completed"
    );
    Ok(Json(tracks))
}

pub(crate) async fn hunter_x_hunter_episode_title(
    http: &reqwest::Client,
    season: u16,
    episode: u16,
) -> Option<String> {
    let payload: Value = http
        .get("https://v3-cinemeta.strem.io/meta/series/tt2098220.json")
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .await
        .ok()?;
    payload
        .pointer("/meta/videos")?
        .as_array()?
        .iter()
        .find(|video| {
            video.get("season").and_then(Value::as_u64) == Some(season as u64)
                && video.get("number").and_then(Value::as_u64) == Some(episode as u64)
        })?
        .get("name")?
        .as_str()
        .map(str::to_owned)
}

pub(crate) async fn hunter_x_hunter_caption_matches_episode(
    http: &reqwest::Client,
    url: &str,
    expected_title: &str,
) -> Option<bool> {
    if !is_allowed_remote_subtitle_url(url) {
        return Some(false);
    }
    let source = http
        .get(url)
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .text()
        .await
        .ok()?;
    Some(hunter_x_hunter_title_matches_caption(
        &source,
        expected_title,
    ))
}

pub(crate) fn hunter_x_hunter_title_matches_caption(caption: &str, expected_title: &str) -> bool {
    let caption = caption.to_ascii_lowercase();
    let meaningful_words = expected_title
        .split(|character: char| !character.is_ascii_alphanumeric())
        .map(str::trim)
        .filter(|word| word.len() >= 4)
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>();
    !meaningful_words.is_empty() && meaningful_words.iter().all(|word| caption.contains(word))
}

pub(crate) fn inferred_movie_title(parent: &Path) -> Option<(String, Option<String>)> {
    let folder = parent.file_name()?.to_str()?;
    let mut words = Vec::new();
    let mut year = None;
    let latest_plausible_year = current_year().saturating_add(1);
    for word in folder
        .split(|character: char| character.is_whitespace() || character == '.' || character == '_')
    {
        let clean = word.trim_matches(|character: char| !character.is_ascii_alphanumeric());
        if clean.len() == 4
            && let Ok(candidate_year) = clean.parse::<u16>()
            && (1900..=latest_plausible_year).contains(&candidate_year)
        {
            year = Some(clean.to_owned());
            break;
        }
        if matches!(
            clean.to_ascii_lowercase().as_str(),
            "1080p" | "720p" | "2160p" | "bluray" | "webdl" | "web-dl"
        ) {
            break;
        }
        if !clean.is_empty() {
            words.push(clean);
        }
    }
    (!words.is_empty()).then(|| (words.join(" "), year))
}

pub(crate) fn current_year() -> u16 {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    // A tropical year is accurate enough here because the result only bounds metadata matching.
    1970 + (elapsed.as_secs() / 31_556_952) as u16
}

pub(crate) async fn find_media_imdb_id(
    http: &reqwest::Client,
    title: &str,
    year: Option<&str>,
    media_type: &str,
) -> Option<String> {
    let endpoint = format!(
        "https://v3-cinemeta.strem.io/catalog/{media_type}/top/search={}.json",
        urlencoding::encode(title),
    );
    let payload: Value = http
        .get(endpoint)
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .await
        .ok()?;
    let normalized = normalize_catalog_title(title);
    payload
        .get("metas")?
        .as_array()?
        .iter()
        .enumerate()
        .max_by_key(|(index, item)| {
            let name =
                normalize_catalog_title(item.get("name").and_then(Value::as_str).unwrap_or(""));
            let release = item
                .get("releaseInfo")
                .and_then(Value::as_str)
                .unwrap_or("");
            catalog_title_match_score(&normalized, &name, year, release) * 1000 - *index as i32
        })
        .and_then(|(_, item)| item.get("id"))
        .and_then(Value::as_str)
        .filter(|id| id.starts_with("tt"))
        .map(str::to_owned)
}

/// Catalog titles and release filenames use different punctuation conventions
/// (`Spider-Man: Across the Spider-Verse` versus
/// `Spider-Man.Across.The.Spider-Verse`). Compare their words, not their raw
/// punctuation, so an exact modern title is not outranked by an older prefix.
/// Release names spell out `&` (`Dungeons.and.Dragons`), so treat it as "and".
pub(crate) fn normalize_catalog_title(title: &str) -> String {
    title
        .replace('&', " and ")
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| word.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join(" ")
}

/// A release year in a local filename is strong disambiguating evidence when
/// multiple catalogue entries have the same normalized title. Prefer the
/// matching remake and demote candidates that explicitly carry a different
/// year; keep catalogue ordering only when a candidate has no release year.
pub(crate) fn catalog_title_match_score(
    requested: &str,
    candidate: &str,
    requested_year: Option<&str>,
    candidate_release: &str,
) -> i32 {
    if requested.is_empty() || candidate.is_empty() {
        return 0;
    }
    let year_score = match requested_year {
        Some(year) if candidate_release.contains(year) => 40,
        Some(_) if !candidate_release.trim().is_empty() => -20,
        _ => 0,
    };
    if candidate == requested {
        100 + year_score
    } else if candidate.starts_with(&format!("{requested} "))
        || requested.starts_with(&format!("{candidate} "))
    {
        50 + year_score
    } else {
        0
    }
}

pub(crate) async fn search_wyzie_subtitles(
    http: &reqwest::Client,
    api_key: Option<&str>,
    imdb_id: &str,
    episode: Option<(u16, u16)>,
) -> Vec<SubtitleTrack> {
    let Some(api_key) = api_key else {
        tracing::debug!(%imdb_id, season = ?episode.map(|value| value.0), episode = ?episode.map(|value| value.1), "Wyzie caption search skipped: API key is not configured");
        return Vec::new();
    };
    let Ok(mut endpoint) = reqwest::Url::parse("https://sub.wyzie.io/search") else {
        return Vec::new();
    };
    {
        let mut query = endpoint.query_pairs_mut();
        query
            .append_pair("id", imdb_id)
            .append_pair("language", "en")
            .append_pair("format", "srt")
            // TVSubtitles is available on Wyzie's free tier. Keep this explicit
            // so TMS never depends on a paid source or account upgrade.
            .append_pair("source", "tvsubtitles")
            .append_pair("key", api_key);
        if let Some((season, episode)) = episode {
            query
                .append_pair("season", &season.to_string())
                .append_pair("episode", &episode.to_string());
        }
    }
    let response = match http.get(endpoint).send().await {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(%error, %imdb_id, "Wyzie subtitle search failed");
            return Vec::new();
        }
    };
    let response = match response.error_for_status() {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(%error, %imdb_id, "Wyzie subtitle search was rejected");
            return Vec::new();
        }
    };
    let candidates = match response.json::<Vec<WyzieSubtitle>>().await {
        Ok(candidates) => candidates,
        Err(error) => {
            tracing::warn!(%error, %imdb_id, "Wyzie returned unreadable subtitle data");
            return Vec::new();
        }
    };
    candidates
        .into_iter()
        .filter(|candidate| candidate.language.eq_ignore_ascii_case("en"))
        .filter(|candidate| candidate.source.eq_ignore_ascii_case("tvsubtitles"))
        .filter(|candidate| is_allowed_remote_subtitle_url(&candidate.url))
        .take(3)
        .map(|candidate| SubtitleTrack {
            label: format!("English ({} via Wyzie)", candidate.source),
            language: "en".to_owned(),
            url: format!(
                "/api/remote-subtitle?url={}",
                urlencoding::encode(&candidate.url)
            ),
            mode: None,
            stream_index: None,
            progress: None,
        })
        .collect()
}

pub(crate) async fn search_subdl_subtitles(
    http: &reqwest::Client,
    api_key: Option<&str>,
    imdb_id: &str,
    episode: Option<(u16, u16)>,
) -> Vec<SubtitleTrack> {
    let Some(api_key) = api_key else {
        tracing::debug!(%imdb_id, season = ?episode.map(|value| value.0), episode = ?episode.map(|value| value.1), "SubDL caption search skipped: API key is not configured");
        return Vec::new();
    };
    let Ok(mut endpoint) = reqwest::Url::parse("https://api.subdl.com/api/v1/subtitles") else {
        return Vec::new();
    };
    {
        let mut query = endpoint.query_pairs_mut();
        query
            .append_pair("api_key", api_key)
            .append_pair("imdb_id", imdb_id)
            .append_pair("type", if episode.is_some() { "tv" } else { "movie" })
            .append_pair("languages", "EN")
            .append_pair("unpack", "1")
            .append_pair("subs_per_page", "3");
        if let Some((season, episode)) = episode {
            query
                .append_pair("season_number", &season.to_string())
                .append_pair("episode_number", &episode.to_string());
        }
    }
    let response = match http.get(endpoint).send().await {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(%error, %imdb_id, "SubDL subtitle search failed");
            return Vec::new();
        }
    };
    let response = match response.error_for_status() {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(%error, %imdb_id, "SubDL subtitle search was rejected");
            return Vec::new();
        }
    };
    let result = match response.json::<SubdlSearchResult>().await {
        Ok(result) => result,
        Err(error) => {
            tracing::warn!(%error, %imdb_id, "SubDL returned unreadable subtitle data");
            return Vec::new();
        }
    };
    result
        .subtitles
        .into_iter()
        .flat_map(|subtitle| {
            subtitle
                .unpack_files
                .into_iter()
                .map(move |file| (subtitle.release_name.clone(), file))
        })
        .filter(|(_, file)| file.language.eq_ignore_ascii_case("EN"))
        .filter(|(_, file)| file.format.eq_ignore_ascii_case("srt"))
        .filter_map(|(release_name, file)| {
            let url = if file.url.starts_with("https://") {
                file.url
            } else {
                format!("https://dl.subdl.com/{}", file.url.trim_start_matches('/'))
            };
            is_allowed_remote_subtitle_url(&url).then_some((release_name, file.name, url))
        })
        .take(3)
        .map(|(release_name, name, url)| SubtitleTrack {
            label: format!(
                "English (SubDL: {})",
                if release_name.trim().is_empty() {
                    name
                } else {
                    release_name
                }
            ),
            language: "en".to_owned(),
            url: format!("/api/remote-subtitle?url={}", urlencoding::encode(&url)),
            mode: None,
            stream_index: None,
            progress: None,
        })
        .collect()
}

pub(crate) async fn subtitle_file(
    State(state): State<AppState>,
    Query(query): Query<SubtitlePathQuery>,
) -> Result<Response, StatusCode> {
    let path = safe_library_path(&state.library_root, &query.path)?;
    if !path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("srt"))
    {
        return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    let source = tokio::fs::read_to_string(path)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;
    Ok(subtitle_response(&source, "no-cache"))
}

pub(crate) async fn embedded_subtitle_file(
    State(state): State<AppState>,
    Query(query): Query<EmbeddedSubtitleQuery>,
) -> Result<Response, StatusCode> {
    let video = safe_library_path(&state.library_root, &query.video_path)?;
    if !video.is_file() {
        return Err(StatusCode::NOT_FOUND);
    }
    let Some(stream) = embedded_subtitle_streams(&state, &video)
        .await
        .into_iter()
        .find(|stream| stream.index == query.stream_index)
    else {
        return Err(StatusCode::NOT_FOUND);
    };
    if stream.image {
        // Image tracks are only served once converted to text.
        let key = subtitle_text_key(&query.video_path, &video).await.ok_or(StatusCode::NOT_FOUND)?;
        let vtt = tokio::fs::read_to_string(subtitle_text_path(&state, &key, stream.index))
            .await
            .map_err(|_| StatusCode::CONFLICT)?;
        return Ok(vtt_response(vtt, "no-cache"));
    }
    let output = hidden_async_command(&state.ffmpeg_path)
        .args(["-v", "error", "-i"])
        .arg(&video)
        .args(["-map", &format!("0:{}", query.stream_index), "-f", "webvtt", "pipe:1"])
        .output()
        .await
        .map_err(|error| {
            tracing::error!(%error, video_path = %query.video_path, stream_index = query.stream_index, "Could not extract embedded subtitles");
            StatusCode::SERVICE_UNAVAILABLE
        })?;
    if !output.status.success() {
        tracing::warn!(
            video_path = %query.video_path,
            stream_index = query.stream_index,
            status = ?output.status.code(),
            stderr = %String::from_utf8_lossy(&output.stderr),
            "Embedded subtitle extraction failed"
        );
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let source = String::from_utf8(output.stdout).map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    Ok(subtitle_response(&source, "public, max-age=86400"))
}

pub(crate) async fn remote_subtitle_file(
    State(state): State<AppState>,
    Query(query): Query<RemoteSubtitleQuery>,
) -> Result<Response, StatusCode> {
    if !is_allowed_remote_subtitle_url(&query.url) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let url = reqwest::Url::parse(&query.url).map_err(|_| StatusCode::BAD_REQUEST)?;
    let source = state
        .http
        .get(url)
        .send()
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?
        .error_for_status()
        .map_err(|_| StatusCode::BAD_GATEWAY)?
        .text()
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    let Some(video_path) = query.video_path.as_deref().filter(|path| !path.is_empty()) else {
        return Ok(subtitle_response(&source, "public, max-age=86400"));
    };
    let video = safe_library_path(&state.library_root, video_path)?;
    let vtt = normalize_subtitle_source(&source);
    let reference = subtitle_reference_times(&state, video_path, &video).await?;
    let vtt = match fit_subtitle_timing(&vtt_cue_starts(&vtt), &reference) {
        Some((scale, offset)) => {
            tracing::info!(video_path, scale, offset, reference_cues = reference.len(), "Retimed remote subtitles to the local file");
            retime_vtt(&vtt, scale, offset)
        }
        None => vtt,
    };
    Ok(vtt_response(vtt, "private, no-cache"))
}

/// Display times of the file's own subtitles, sampled from a few windows.
/// Downloaded subtitles are often timed for another release (a different
/// frame rate or intro), so these act as the reference to fit them to.
pub(crate) async fn subtitle_reference_times(
    state: &AppState,
    video_path: &str,
    input: &Path,
) -> Result<Vec<f64>, StatusCode> {
    let metadata = tokio::fs::metadata(input).await.map_err(|_| StatusCode::NOT_FOUND)?;
    let cache_path = state.subtitle_text_dir.join("timing-v1").join(format!(
        "{}.json",
        media_cache_key(video_path, &metadata)
    ));
    if let Some(times) = persistence::read_uncached_json(&cache_path).await {
        return Ok(times);
    }

    let times = match tokio::time::timeout(
        Duration::from_secs(15),
        probe_subtitle_reference_times(state, input),
    )
    .await
    {
        Ok(Ok(times)) => times,
        Ok(Err(error)) => {
            tracing::warn!(video_path, %error, "Could not sample local subtitle timing");
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        Err(_) => {
            tracing::warn!(video_path, "Timed out sampling local subtitle timing");
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    };
    if let Err(status) = write_persisted_json(&cache_path, &times).await {
        tracing::warn!(video_path, %status, "Could not cache local subtitle timing");
    }
    Ok(times)
}

pub(crate) async fn probe_subtitle_reference_times(state: &AppState, input: &Path) -> Result<Vec<f64>, std::io::Error> {
    let duration = hidden_async_command(&state.ffprobe_path)
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "default=nw=1:nk=1"])
        .arg(input)
        .kill_on_drop(true)
        .output()
        .await?;
    if !duration.status.success() {
        return Err(std::io::Error::other("Could not read media duration"));
    }
    let duration = String::from_utf8_lossy(&duration.stdout)
        .trim()
        .parse::<f64>()
        .map_err(|_| std::io::Error::other("Media duration was invalid"))?;
    if duration < 600.0 {
        return Ok(Vec::new());
    }
    // ffprobe still reads the interleaved video packets in each window.
    // Short windows at widely separated points are enough to measure drift.
    let window = 75.0_f64.min(duration / 6.0);
    let intervals = [0.12, 0.45, 0.78]
        .iter()
        .map(|fraction| format!("{:.0}%+{:.0}", duration * fraction, window))
        .collect::<Vec<_>>()
        .join(",");
    // Use the subtitle track with the most captions: sparse tracks (forced
    // or signs only) give little to fit against and are slow to sample,
    // because the probe reads on until their next packet.
    let streams = hidden_async_command(&state.ffprobe_path)
        .args(["-v", "error", "-select_streams", "s", "-show_entries", "stream=index,codec_name:stream_disposition=comment:stream_tags", "-of", "json"])
        .arg(input)
        .kill_on_drop(true)
        .output()
        .await?;
    if !streams.status.success() {
        return Err(std::io::Error::other("Could not inspect subtitle streams"));
    }
    let streams: Value = serde_json::from_slice(&streams.stdout)
        .map_err(|_| std::io::Error::other("Subtitle stream metadata was invalid"))?;
    let Some((index, image_based)) = streams.get("streams")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|stream| {
            let codec = stream.get("codec_name")?.as_str()?;
            if !matches!(codec, "subrip" | "webvtt" | "ass" | "ssa" | "mov_text" | "hdmv_pgs_subtitle") {
                return None;
            }
            // Commentary tracks caption a different soundtrack.
            let commentary = stream.pointer("/disposition/comment").and_then(Value::as_u64) == Some(1)
                || stream
                    .pointer("/tags/title")
                    .and_then(Value::as_str)
                    .is_some_and(|title| title.to_ascii_lowercase().contains("comment"));
            if commentary {
                return None;
            }
            let captions = stream
                .get("tags")
                .and_then(Value::as_object)
                .and_then(|tags| {
                    tags.iter()
                        .find(|(key, _)| key.to_ascii_uppercase().starts_with("NUMBER_OF_FRAMES"))
                        .and_then(|(_, value)| value.as_str()?.parse::<u64>().ok())
                })
                .unwrap_or(0);
            Some((captions, stream.get("index")?.as_u64()?, codec == "hdmv_pgs_subtitle"))
        })
        .max_by_key(|(captions, _, _)| *captions)
        .map(|(_, index, image_based)| (index, image_based))
    else {
        return Ok(Vec::new());
    };
    let output = hidden_async_command(&state.ffprobe_path)
        .args(["-v", "error", "-select_streams", &index.to_string(), "-read_intervals", &intervals])
        .args(["-show_entries", "packet=pts_time,size", "-of", "csv=p=0"])
        .arg(input)
        .kill_on_drop(true)
        .output()
        .await?;
    if !output.status.success() {
        return Err(std::io::Error::other("Could not read subtitle timing packets"));
    }
    // PGS also sends small packets that clear the screen; only the larger
    // ones start a caption.
    let minimum_size = if image_based { 200 } else { 0 };
    let mut times = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let (time, size) = line.trim().split_once(',')?;
            let size = size.trim().parse::<u64>().ok()?;
            (size > minimum_size).then(|| time.trim().parse::<f64>().ok()).flatten().filter(|time| time.is_finite())
        })
        .collect::<Vec<_>>();
    times.sort_by(f64::total_cmp);
    times.dedup_by(|a, b| (*a - *b).abs() < 0.05);
    Ok(times)
}

/// Finds the frame-rate scale and offset that best map `cues` onto
/// `reference`, or `None` when the cues already line up or nothing fits.
pub(crate) fn fit_subtitle_timing(cues: &[f64], reference: &[f64]) -> Option<(f64, f64)> {
    const MAX_SHIFT: f64 = 90.0;
    const TOLERANCE: f64 = 0.3;
    if cues.len() < 20 || reference.len() < 20 {
        return None;
    }
    let mut cues = cues.to_vec();
    cues.sort_by(f64::total_cmp);
    let ntsc = 24000.0 / 1001.0;
    let scales = [1.0, 1001.0 / 1000.0, 1000.0 / 1001.0, 25.0 / ntsc, ntsc / 25.0, 25.0 / 24.0, 24.0 / 25.0];
    let hits = |scale: f64, offset: f64| -> (usize, f64) {
        let mut count = 0;
        let mut residual_sum = 0.0;
        for &time in reference {
            let source = (time - offset) / scale;
            let index = cues.partition_point(|&cue| cue < source);
            let nearest = [index.checked_sub(1), Some(index)]
                .into_iter()
                .flatten()
                .filter_map(|i| cues.get(i))
                .map(|&cue| time - (cue * scale + offset))
                .min_by(|a, b| a.abs().total_cmp(&b.abs()));
            if let Some(residual) = nearest.filter(|residual| residual.abs() <= TOLERANCE) {
                count += 1;
                residual_sum += residual;
            }
        }
        (count, residual_sum)
    };
    let mut best: Option<(usize, f64, f64)> = None;
    for scale in scales {
        // Vote for offsets in 0.1 s bins from every nearby cue pair.
        let bins = (MAX_SHIFT * 20.0) as usize + 1;
        let mut votes = vec![0_u32; bins];
        for &time in reference {
            let low = cues.partition_point(|&cue| cue * scale < time - MAX_SHIFT);
            for &cue in cues[low..].iter().take_while(|&&cue| cue * scale <= time + MAX_SHIFT) {
                let bin = ((time - cue * scale + MAX_SHIFT) * 10.0).round() as usize;
                if bin < bins {
                    votes[bin] += 1;
                }
            }
        }
        // Several offsets can have the same peak, particularly when the
        // subtitle cadence repeats. Compare their actual cue matches and
        // prefer the smallest shift when two fits align equally many cues.
        for (bin, _) in votes.iter().enumerate().filter(|&(_, &votes)| votes > 0) {
            let offset = bin as f64 / 10.0 - MAX_SHIFT;
            let (count, residual_sum) = hits(scale, offset);
            let refined = offset + residual_sum / count.max(1) as f64;
            if best.is_none_or(|(best_count, _, best_offset)| {
                count > best_count || (count == best_count && refined.abs() < best_offset.abs())
            }) {
                best = Some((count, scale, refined));
            }
        }
    }
    let (count, scale, offset) = best?;
    let (unchanged, _) = hits(1.0, 0.0);
    let enough = count * 10 >= reference.len() * 4;
    let better = count > unchanged + unchanged / 10 + 2;
    (enough && better).then_some((scale, offset))
}

pub(crate) fn vtt_timestamp_seconds(value: &str) -> Option<f64> {
    let mut seconds = 0.0;
    for part in value.trim().split(':') {
        seconds = seconds * 60.0 + part.parse::<f64>().ok()?;
    }
    Some(seconds)
}

pub(crate) fn format_vtt_timestamp(seconds: f64) -> String {
    let millis = (seconds.max(0.0) * 1000.0).round() as u64;
    format!("{:02}:{:02}:{:02}.{:03}", millis / 3_600_000, millis / 60_000 % 60, millis / 1000 % 60, millis % 1000)
}

pub(crate) fn vtt_cue_starts(vtt: &str) -> Vec<f64> {
    vtt.lines()
        .filter_map(|line| line.split_once(" --> "))
        .filter_map(|(start, _)| vtt_timestamp_seconds(start))
        .collect()
}

pub(crate) fn retime_vtt(vtt: &str, scale: f64, offset: f64) -> String {
    vtt.lines()
        .map(|line| {
            let Some((start, rest)) = line.split_once(" --> ") else {
                return line.to_owned();
            };
            let (end, settings) = rest.split_once(' ').map_or((rest, ""), |(end, settings)| (end, settings));
            match (vtt_timestamp_seconds(start), vtt_timestamp_seconds(end)) {
                (Some(start), Some(end)) => {
                    let separator = if settings.is_empty() { "" } else { " " };
                    format!(
                        "{} --> {}{separator}{settings}",
                        format_vtt_timestamp(start * scale + offset),
                        format_vtt_timestamp(end * scale + offset)
                    )
                }
                _ => line.to_owned(),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn is_allowed_remote_subtitle_url(value: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(value) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    url.scheme() == "https"
        && (host == "strem.io"
            || host.ends_with(".strem.io")
            || host == "sub.wyzie.io"
            || host == "dl.subdl.com")
}

pub(crate) fn subtitle_response(source: &str, cache_control: &'static str) -> Response {
    vtt_response(normalize_subtitle_source(source), cache_control)
}

pub(crate) fn vtt_response(vtt: String, cache_control: &'static str) -> Response {
    (
        [
            ("content-type", "text/vtt; charset=utf-8"),
            ("cache-control", cache_control),
        ],
        vtt,
    )
        .into_response()
}

pub(crate) fn normalize_subtitle_source(source: &str) -> String {
    let normalized = source.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let converted = normalized
        .lines()
        .map(|line| {
            if line.contains(" --> ") {
                line.replace(',', ".")
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    if converted.trim_start().starts_with("WEBVTT") {
        converted
    } else {
        format!("WEBVTT\n\n{converted}")
    }
}
