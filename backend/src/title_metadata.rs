//! Movie and series metadata.
use super::*;

pub(crate) async fn title_metadata(
    State(state): State<AppState>,
    Query(query): Query<MetadataQuery>,
) -> Result<Json<Value>, StatusCode> {
    let cache_path = title_metadata_cache_path(&state, &query);
    if let Some(cached) = read_title_metadata_cache(&cache_path).await {
        tracing::debug!(title = %query.title, kind = %query.kind, "Title metadata cache hit");
        return Ok(Json(cached));
    }
    tracing::debug!(title = %query.title, kind = %query.kind, "Title metadata cache miss");
    let catalog = format!(
        "https://v3-cinemeta.strem.io/catalog/{}/top/search={}.json",
        if query.kind == "series" {
            "series"
        } else {
            "movie"
        },
        urlencoding::encode(&query.title)
    );
    let search: Value = state
        .http
        .get(catalog)
        .send()
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?
        .error_for_status()
        .map_err(|_| StatusCode::BAD_GATEWAY)?
        .json()
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    let normalized_title = normalize_catalog_title(&query.title);
    let media_type = if query.kind == "series" {
        "series"
    } else {
        "movie"
    };
    let mut tmdb_detail = None;
    if let Some(tmdb_id) = query.tmdb_id
        && let Some(items) = search.get("metas").and_then(Value::as_array)
    {
        for item in items.iter().take(8) {
            let Some(candidate_id) = item.get("id").and_then(Value::as_str) else {
                continue;
            };
            let candidate_name =
                normalize_catalog_title(item.get("name").and_then(Value::as_str).unwrap_or(""));
            if candidate_name != normalized_title {
                continue;
            }
            let url = format!("https://v3-cinemeta.strem.io/meta/{media_type}/{candidate_id}.json");
            let Ok(response) = state.http.get(url).send().await else {
                continue;
            };
            let Ok(payload) = response.error_for_status() else {
                continue;
            };
            let Ok(payload) = payload.json::<Value>().await else {
                continue;
            };
            if payload
                .get("meta")
                .and_then(|meta| meta.get("moviedb_id"))
                .and_then(Value::as_u64)
                == Some(tmdb_id)
            {
                tmdb_detail = Some(payload);
                break;
            }
        }
    }
    let id = search
        .get("metas")
        .and_then(Value::as_array)
        .and_then(|items| {
            items
                .iter()
                .enumerate()
                .filter(|(_, item)| {
                    let name = normalize_catalog_title(
                        item.get("name").and_then(Value::as_str).unwrap_or(""),
                    );
                    catalog_title_match_score(&normalized_title, &name, None, "") > 0
                })
                .max_by_key(|(index, item)| {
                    let name = normalize_catalog_title(
                        item.get("name").and_then(Value::as_str).unwrap_or(""),
                    );
                    let release = item
                        .get("releaseInfo")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let mut score = catalog_title_match_score(
                        &normalized_title,
                        &name,
                        query.year.as_deref(),
                        release,
                    );
                    if query.kind == "series"
                        && (query.seasons.unwrap_or(0) > 0 || query.episodes.unwrap_or(0) > 1)
                    {
                        score += 20;
                    }
                    score * 1000 - *index as i32
                })
                .map(|(_, item)| item)
        })
        .and_then(|item| item.get("id"))
        .and_then(Value::as_str)
        .ok_or(StatusCode::NOT_FOUND)?;
    let detail: Value = if let Some(detail) = tmdb_detail {
        detail
    } else {
        let detail_url = format!("https://v3-cinemeta.strem.io/meta/{media_type}/{id}.json");
        state
            .http
            .get(detail_url)
            .send()
            .await
            .map_err(|_| StatusCode::BAD_GATEWAY)?
            .error_for_status()
            .map_err(|_| StatusCode::BAD_GATEWAY)?
            .json()
            .await
            .map_err(|_| StatusCode::BAD_GATEWAY)?
    };
    let mut metadata = detail.get("meta").cloned().ok_or(StatusCode::NOT_FOUND)?;
    let has_trailer = metadata
        .get("trailers")
        .and_then(Value::as_array)
        .is_some_and(|trailers| {
            trailers.iter().any(|trailer| {
                trailer
                    .get("source")
                    .and_then(Value::as_str)
                    .is_some_and(|source| !source.is_empty())
            })
        });
    if !has_trailer {
        if let Some(source) = find_youtube_trailer(&state.http, &query.title).await {
            metadata["trailers"] = serde_json::json!([{ "source": source, "type": "Trailer" }]);
        }
    }
    if let Err(error) = write_title_metadata_cache(&cache_path, &metadata).await {
        tracing::warn!(title = %query.title, error = %error, "Could not persist title metadata cache");
    }
    Ok(Json(metadata))
}

pub(crate) const TITLE_METADATA_CACHE_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);

pub(crate) fn title_metadata_cache_path(state: &AppState, query: &MetadataQuery) -> PathBuf {
    let mut digest = Sha256::new();
    // Invalidate unrelated search results accepted by the old matcher.
    digest.update(b"tms-title-metadata-v5");
    digest.update(query.kind.as_bytes());
    digest.update([0]);
    digest.update(query.title.trim().to_ascii_lowercase().as_bytes());
    digest.update([0]);
    digest.update(query.year.as_deref().unwrap_or("").as_bytes());
    digest.update([0]);
    digest.update(
        query
            .tmdb_id
            .map(|id| id.to_string())
            .unwrap_or_default()
            .as_bytes(),
    );
    state
        .title_metadata_dir
        .join(format!("{:x}.json", digest.finalize()))
}

pub(crate) async fn read_title_metadata_cache(path: &Path) -> Option<Value> {
    let fresh = tokio::fs::metadata(path)
        .await
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age < TITLE_METADATA_CACHE_TTL);
    if !fresh {
        return None;
    }
    tokio::fs::read(path)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
}

pub(crate) async fn write_title_metadata_cache(path: &Path, metadata: &Value) -> Result<(), std::io::Error> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let bytes = serde_json::to_vec(metadata).map_err(std::io::Error::other)?;
    tokio::fs::write(path, bytes).await
}

pub(crate) async fn find_youtube_trailer(http: &reqwest::Client, title: &str) -> Option<String> {
    let search = format!(
        "https://www.youtube.com/results?search_query={}",
        urlencoding::encode(&format!("{title} official trailer"))
    );
    let page = http
        .get(search)
        .header("User-Agent", "Mozilla/5.0")
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .text()
        .await
        .ok()?;
    page.match_indices("watch?v=").find_map(|(index, _)| {
        let candidate: String = page[index + "watch?v=".len()..]
            .chars()
            .take_while(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '_' | '-')
            })
            .take(11)
            .collect();
        (candidate.len() == 11).then_some(candidate)
    })
}
