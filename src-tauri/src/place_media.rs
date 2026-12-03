//! Free, attributed place media shared by the native map and agent tools.
//! Strict name + coordinate matching; never invent ratings, reviews or photos.
use serde_json::{json, Value};
use std::{collections::{BTreeMap, HashSet}, sync::OnceLock, time::{Duration, Instant}};

const WIKIDATA: &str = "https://www.wikidata.org/w/api.php";
const COMMONS: &str = "https://commons.wikimedia.org/w/api.php";
const WIKIPEDIA: &str = "https://en.wikipedia.org/w/api.php";
const RATE_LIMIT_MARKER: &str = "Wikimedia rate limit active";
// Coordinates from a model are approximate. Search a local neighbourhood,
// but never attach a landmark merely because it is the nearest thing.
const MAX_NAMED_LANDMARK_DISTANCE_METERS: f64 = 1_000.0;
const MAX_AREA_MATCH_DISTANCE_METERS: f64 = 1_000.0;
#[derive(Default)]
struct RequestGate {
    last: Option<Instant>,
    blocked_until: Option<Instant>,
}
static REQUEST_GATE: OnceLock<tokio::sync::Mutex<RequestGate>> = OnceLock::new();
static LOOKUP_CACHE: OnceLock<tokio::sync::Mutex<BTreeMap<String, (Instant, Value)>>> = OnceLock::new();
fn request_gate() -> &'static tokio::sync::Mutex<RequestGate> {
    REQUEST_GATE.get_or_init(|| tokio::sync::Mutex::new(RequestGate::default()))
}

fn cooldown_seconds(raw: Option<&str>) -> u64 {
    raw.and_then(|raw| {
        raw.parse::<u64>().ok().or_else(|| {
            // Retry-After may be an HTTP-date rather than integer seconds.
            chrono::DateTime::parse_from_rfc2822(raw).ok().map(|until|
                until.signed_duration_since(chrono::Utc::now()).num_seconds().max(0) as u64)
        })
    }).unwrap_or(60).clamp(10, 600)
}

fn rate_limit_retry_seconds_at(gate: &RequestGate, now: Instant) -> u64 {
    gate.blocked_until
        .map(|until| until.saturating_duration_since(now).as_secs().saturating_add(1))
        .filter(|seconds| *seconds > 0)
        .unwrap_or(60)
}

async fn rate_limit_retry_seconds() -> u64 {
    let gate = request_gate().lock().await;
    rate_limit_retry_seconds_at(&gate, Instant::now())
}

fn rate_limited_response_at(message: &str, gate: &RequestGate, now: Instant) -> Value {
    json!({
        "status": "rate_limited", "message": message,
        "retryAfterSeconds": rate_limit_retry_seconds_at(gate, now),
    })
}

async fn rate_limited_response(message: &str) -> Value {
    let gate = request_gate().lock().await;
    rate_limited_response_at(message, &gate, Instant::now())
}

fn normalized(value: &str) -> String {
    value.to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>().split_whitespace().filter(|s| *s != "the")
        .collect::<Vec<_>>().join(" ")
}

fn valid_coord(lat: f64, lon: f64) -> bool {
    lat.is_finite() && lon.is_finite() && lat.abs() <= 90.0 && lon.abs() <= 180.0
}

fn distance_meters(lat: f64, lon: f64, other_lat: f64, other_lon: f64) -> f64 {
    let dlat = (other_lat - lat).to_radians();
    let dlon = (other_lon - lon).to_radians();
    let a = (dlat / 2.0).sin().powi(2) +
        lat.to_radians().cos() * other_lat.to_radians().cos() * (dlon / 2.0).sin().powi(2);
    12_742_000.0 * a.sqrt().min(1.0).asin()
}

fn entity_claim_str<'a>(entity: &'a Value, claim: &str) -> Option<&'a str> {
    entity.pointer(&format!("/claims/{claim}/0/mainsnak/datavalue/value"))?.as_str()
}

fn clean_credit(value: &str) -> String {
    let mut clean = String::new();
    let mut inside_tag = false;
    for c in value.chars() {
        if c == '<' { inside_tag = true; continue; }
        if c == '>' { inside_tag = false; continue; }
        if !inside_tag { clean.push(c); }
    }
    clean.replace("&amp;", "&").replace("&quot;", "\"").replace("&#39;", "'")
        .split_whitespace().collect::<Vec<_>>().join(" ").chars().take(120).collect()
}

async fn api(client: &reqwest::Client, base: &str, params: &[(&str, &str)]) -> Result<Value, String> {
    api_with_gate(client, base, params, request_gate()).await
}

async fn api_with_gate(client: &reqwest::Client, base: &str, params: &[(&str, &str)], request_gate: &tokio::sync::Mutex<RequestGate>) -> Result<Value, String> {
    // Wikimedia's free endpoints are shared public resources. Pace across
    // map lookups and agent requests rather than retrying a 429 aggressively.
    let mut gate = request_gate.lock().await;
    if gate.blocked_until.is_some_and(|until| until > Instant::now()) {
        return Err(RATE_LIMIT_MARKER.to_string());
    }
    if let Some(started) = gate.last {
        let gap = Duration::from_millis(1100).saturating_sub(started.elapsed());
        if !gap.is_zero() { tokio::time::sleep(gap).await; }
    }
    // Serialize the response too, so an in-flight throttle stops queued requests.
    gate.last = Some(Instant::now());
    let response = client.get(base).query(params).send().await.map_err(|e| e.to_string())?;
    if response.status().as_u16() == 429 || response.status().as_u16() == 503 {
        let seconds = cooldown_seconds(response.headers().get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok()));
        gate.blocked_until = Some(Instant::now() + Duration::from_secs(seconds));
        return Err(RATE_LIMIT_MARKER.to_string());
    }
    if !response.status().is_success() {
        return Err(format!("Wikimedia request failed: {}", response.status()));
    }
    let retry_after = cooldown_seconds(response.headers().get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok()));
    let payload = response.json::<Value>().await.map_err(|e| e.to_string())?;
    if let Some(error) = payload.get("error") {
        let code = error.get("code").and_then(Value::as_str).unwrap_or("unknown");
        if matches!(code, "ratelimited" | "maxlag" | "cirrussearch-too-busy-error") {
            gate.blocked_until = Some(Instant::now() + Duration::from_secs(retry_after));
            return Err(RATE_LIMIT_MARKER.to_string());
        }
        return Err(format!("Wikimedia API error ({code}): {}",
            error.get("info").and_then(Value::as_str).unwrap_or("Request failed")));
    }
    Ok(payload)
}

fn photo_rank(title: &str) -> i32 {
    let lower = normalized(title);
    if ["plan", "blueprint", "diagram", "drawing", "engraving", "map", "postcard", "archive", "sketch", "elevation", "layout", "historical"]
        .iter().any(|word| lower.split_whitespace().any(|token| token == *word)) { -2 }
    else if ["photo", "view", "panorama", "garden", "terrace", "fountain", "castle", "park"]
        .iter().any(|word| lower.split_whitespace().any(|token| token == *word)) { 1 }
    else { 0 }
}

fn commons_photo_queries(files: &[String], category: Option<&str>) -> Vec<Vec<(String, String)>> {
    let mut queries: Vec<Vec<(String, String)>> = Vec::new();
    if !files.is_empty() {
        queries.push(vec![("titles".into(), files.iter().take(8).cloned().collect::<Vec<_>>().join("|"))]);
    }
    if let Some(cat) = category {
        // Search the verified category and its subcategories, never ambiguous place keywords.
        let quoted = serde_json::to_string(cat.strip_prefix("Category:").unwrap_or(cat)).unwrap();
        queries.push(vec![("generator".into(), "search".into()),
            ("gsrsearch".into(), format!("deepcat:{quoted} intitle:{quoted} filetype:bitmap -intitle:replica -intitle:model")),
            ("gsrnamespace".into(), "6".into()), ("gsrlimit".into(), "16".into())]);
    }
    queries
}

async fn commons_photos(client: &reqwest::Client, files: &[String], category: Option<&str>) -> (Vec<Value>, Option<String>) {
    let mut all = Vec::<(i32, Value)>::new();
    let mut failure = None;
    for (query_index, specific) in commons_photo_queries(files, category).into_iter().enumerate() {
        let mut params = vec![("action".to_string(), "query".to_string()),
            ("prop".into(), "imageinfo".into()),
            ("iiprop".into(), "url|extmetadata|mime".into()),
            ("iiurlwidth".into(), "800".into()), ("format".into(), "json".into())];
        params.extend(specific);
        let refs = params.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect::<Vec<_>>();
        let payload = match api(client, COMMONS, &refs).await {
            Ok(payload) => payload,
            Err(error) => {
                let rate_limited = error == RATE_LIMIT_MARKER;
                failure = Some(error);
                if rate_limited { break; }
                continue;
            }
        };
        let Some(pages) = payload.pointer("/query/pages").and_then(Value::as_object) else { continue; };
        for page in pages.values() {
            let Some(info) = page.pointer("/imageinfo/0") else { continue; };
            let mime = info.get("mime").and_then(Value::as_str).unwrap_or("");
            if !matches!(mime, "image/jpeg" | "image/png" | "image/webp" | "") { continue; }
            let (Some(image), Some(url), Some(license)) = (
                info.get("thumburl").and_then(Value::as_str),
                info.get("descriptionurl").and_then(Value::as_str),
                info.pointer("/extmetadata/LicenseShortName/value").and_then(Value::as_str),
            ) else { continue; };
            if !image.starts_with("https://") || !url.starts_with("https://") { continue; }
            let artist = info.pointer("/extmetadata/Artist/value").and_then(Value::as_str)
                .map(clean_credit).filter(|value| !value.is_empty());
            let credit = format!("{} · {}", artist.map(|s| format!("Photo: {s}"))
                .unwrap_or_else(|| "Wikimedia Commons".into()), clean_credit(license));
            // The entity's representative image outranks a category's incidental subjects.
            let rank = photo_rank(page.get("title").and_then(Value::as_str).unwrap_or(""))
                + if query_index == 0 && !files.is_empty() { 10 } else { 0 };
            all.push((rank, json!({ "imageUrl": image, "photoPageUrl": url, "photoCredit": credit })));
        }
        if all.len() >= 8 { break; }
    }
    all.sort_by(|a, b| b.0.cmp(&a.0));
    let mut seen = std::collections::HashSet::new();
    let photos = all.into_iter().filter_map(|(_, photo)| {
        let url = photo.get("photoPageUrl")?.as_str()?;
        seen.insert(url.to_string()).then_some(photo)
    }).take(8).collect();
    (photos, failure)
}

fn photo_status(error: Option<&str>) -> (&'static str, Option<String>) {
    match error {
        Some(RATE_LIMIT_MARKER) => ("rate_limited", Some("Wikimedia is rate limiting photo retrieval. Keep any returned photos and retry after its cooldown.".into())),
        Some(error) => ("partial", Some(format!("Photo retrieval was incomplete: {error}"))),
        None => ("ok", None),
    }
}

fn place_enrichment_status(photo_error: Option<&str>, summary_error: Option<&str>)
    -> (&'static str, Option<String>)
{
    if summary_error == Some(RATE_LIMIT_MARKER) {
        photo_status(Some(RATE_LIMIT_MARKER))
    } else {
        photo_status(photo_error)
    }
}

async fn wikipedia_summary(client: &reqwest::Client, title: &str) -> Result<Option<String>, String> {
    let payload = api(client, WIKIPEDIA, &[("action", "query"), ("prop", "extracts"),
        ("exintro", "1"), ("explaintext", "1"), ("redirects", "1"),
        ("titles", title), ("format", "json")]).await?;
    let extract = payload.pointer("/query/pages").and_then(Value::as_object)
        .and_then(|pages| pages.values().next())
        .and_then(|page| page.get("extract")).and_then(Value::as_str)
        .unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ");
    if extract.len() < 45 { return Ok(None); }
    let mut summary = String::new();
    for part in extract.split_inclusive(['.', '!', '?']).take(3) {
        if summary.len() + part.len() > 480 { break; }
        summary.push_str(part);
    }
    Ok((!summary.trim().is_empty()).then_some(summary.trim().to_string()))
}

fn valid_qid(id: &str) -> bool {
    id.strip_prefix('Q').is_some_and(|digits|
        (1..=12).contains(&digits.len()) && !digits.starts_with('0') &&
        digits.bytes().all(|c| c.is_ascii_digit()))
}

// Place cards may contain colloquial names, whereas Wikimedia pages use the
// official landmark name. The geographical check below is still mandatory.
fn compound_name_matches(label: &str, candidate: &str) -> bool {
    fn terms(value: &str) -> Option<Vec<String>> {
        let normalized = normalized(value);
        if !value.contains('&') && !normalized.split_whitespace().any(|word| word == "and") {
            return None;
        }
        let mut words = normalized.split_whitespace()
            .filter(|word| *word != "and").map(str::to_string).collect::<Vec<_>>();
        if words.len() < 3 { return None; }
        words.sort_unstable();
        Some(words)
    }
    match (terms(label), terms(candidate)) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

fn name_matches(label: &str, candidate: &str, nearby: bool) -> bool {
    let expected = normalized(label);
    if expected.is_empty() { return false; }
    let bare_title = candidate.split('(').next().unwrap_or(candidate)
        .split(',').next().unwrap_or(candidate);
    [candidate, bare_title].into_iter().map(normalized).any(|actual| {
        actual == expected || actual.starts_with(&(expected.clone() + " and ")) ||
            compound_name_matches(label, candidate) ||
            (nearby && ["reservoir", "lake", "pond", "woods", "meadow", "mall"]
                .contains(&expected.as_str()) && actual.ends_with(&(" ".to_string() + &expected)))
    })
}

fn named_candidate_ids(search: &Value, label: &str) -> Vec<String> {
    search.get("search").and_then(Value::as_array).into_iter().flatten()
        .filter_map(|candidate| {
            let id = candidate.get("id")?.as_str()?;
            let name = candidate.get("label")?.as_str()?;
            let alias = candidate.pointer("/match/text").and_then(Value::as_str);
            (valid_qid(id) && (name_matches(label, name, true) ||
                alias.is_some_and(|name| name_matches(label, name, false))))
                .then(|| id.to_string())
        }).take(6).collect()
}

fn nearby_candidate_ids(search: &Value, label: &str) -> Vec<String> {
    let mut candidates = search.pointer("/query/pages").and_then(Value::as_object)
        .into_iter().flat_map(|pages| pages.values())
        .filter_map(|page| {
            let title = page.get("title")?.as_str()?;
            let id = page.pointer("/pageprops/wikibase_item")?.as_str()?;
            if !valid_qid(id) || !name_matches(label, title, true) { return None; }
            Some((page.get("index").and_then(Value::as_i64).unwrap_or(i64::MAX), id.to_string()))
        }).collect::<Vec<_>>();
    candidates.sort_by_key(|(index, _)| *index);
    candidates.into_iter().map(|(_, id)| id).take(6).collect()
}

// The candidate's name is checked before fetching its Wikidata claims. Never
// associate photos or descriptions based on the nearest unrelated place.
fn closest_verified_entity(entities: &Value, ids: &[String], latitude: f64, longitude: f64)
    -> Option<(String, Value, f64, f64, bool)>
{
    let mut matched = Vec::new();
    let mut seen_ids = HashSet::new();
    for id in ids {
        if !seen_ids.insert(id) { continue; }
        let Some(entity) = entities.pointer(&format!("/entities/{id}")) else { continue; };
        let Some(coordinates) = entity.pointer("/claims/P625/0/mainsnak/datavalue/value") else { continue; };
        let (Some(lat), Some(lon)) = (coordinates.get("latitude").and_then(Value::as_f64),
            coordinates.get("longitude").and_then(Value::as_f64)) else { continue; };
        if !valid_coord(lat, lon) || coordinates.get("globe").and_then(Value::as_str)
            .is_some_and(|globe| globe != "http://www.wikidata.org/entity/Q2") { continue; }
        let distance = distance_meters(latitude, longitude, lat, lon);
        let description = entity.pointer("/descriptions/en/value").and_then(Value::as_str).unwrap_or("");
        let is_area = ["reservoir", "lake", "park", "woods", "garden", "meadow", "island"]
            .iter().any(|term| description.to_lowercase().contains(term));
        if distance <= if is_area { MAX_AREA_MATCH_DISTANCE_METERS } else { MAX_NAMED_LANDMARK_DISTANCE_METERS } {
            matched.push((distance, id.clone(), entity.clone(), lat, lon, is_area));
        }
    }
    matched.sort_by(|a, b| a.0.total_cmp(&b.0));
    // With an expanded search radius, *any* second matching landmark in
    // the neighbourhood makes identity uncertain, even if it is 300 m away.
    // The nearest similarly named place is not proof of the intended one.
    if matched.len() != 1 { return None; }
    matched.into_iter().next().map(|(_, id, entity, lat, lon, is_area)| (id, entity, lat, lon, is_area))
}

async fn resolve_candidate_ids(client: &reqwest::Client, ids: &[String],
    latitude: f64, longitude: f64) -> Result<Option<(String, Value, f64, f64, bool)>, String>
{
    if ids.is_empty() { return Ok(None); }
    let joined = ids.join("|");
    let entities = api(client, WIKIDATA, &[("action", "wbgetentities"),
        ("ids", &joined), ("props", "claims|descriptions|sitelinks"),
        ("languages", "en"), ("sitefilter", "enwiki"), ("format", "json")]).await?;
    Ok(closest_verified_entity(&entities, ids, latitude, longitude))
}

pub(crate) async fn lookup(label: &str, latitude: f64, longitude: f64) -> Result<Value, String> {
    if label.trim().len() < 3 || label.len() > 180 || !valid_coord(latitude, longitude) {
        return Err("Provide a named place and valid latitude/longitude".into());
    }
    // Share cached results and in-flight work across agent calls and native map previews.
    let cache = LOOKUP_CACHE.get_or_init(|| tokio::sync::Mutex::new(BTreeMap::new()));
    let mut cache = cache.lock().await;
    cache.retain(|_, (until, _)| *until > Instant::now());
    let key = format!("{}:{latitude:.5}:{longitude:.5}", normalized(label));
    if let Some((_, result)) = cache.get(&key) { return Ok(result.clone()); }
    let result = lookup_uncached(label, latitude, longitude).await?;
    if result.is_null() || result.get("status").and_then(Value::as_str) == Some("ok") {
        if cache.len() >= 128 {
            if let Some(oldest) = cache.iter().min_by_key(|(_, (until, _))| *until).map(|(key, _)| key.clone()) {
                cache.remove(&oldest);
            }
        }
        let ttl = if result.is_null() { 120 } else { 600 };
        cache.insert(key, (Instant::now() + Duration::from_secs(ttl), result.clone()));
    }
    Ok(result)
}

async fn lookup_uncached(label: &str, latitude: f64, longitude: f64) -> Result<Value, String> {
    let client = reqwest::Client::builder().timeout(Duration::from_secs(12))
        .user_agent("CodeDweller/0.1 (Wikimedia place media)")
        .build().map_err(|e| e.to_string())?;
    let search = match api(&client, WIKIDATA, &[("action", "wbsearchentities"), ("search", label),
        ("language", "en"), ("limit", "6"), ("format", "json")]).await {
        Ok(value) => value,
        Err(err) if err == RATE_LIMIT_MARKER =>
            return Ok(rate_limited_response("Wikimedia is rate limiting lookups. Retrying after its cooldown.").await),
        Err(err) => return Err(err),
    };
    let ids = named_candidate_ids(&search, label);
    let named = match resolve_candidate_ids(&client, &ids, latitude, longitude).await {
        Ok(value) => value,
        Err(err) if err == RATE_LIMIT_MARKER =>
            return Ok(rate_limited_response("Wikimedia is rate limiting entity lookups. Retrying after its cooldown.").await),
        Err(err) => return Err(err),
    };
    let (id, entity, verified_latitude, verified_longitude, is_area) =
        if let Some(found) = named { found } else {
        // Search by the supplied coordinates if a colloquial name failed to
        // reach the canonical Wikidata entity. Limit the result set, require
        // matching Wikipedia titles and check Wikidata coordinates again.
        let position = format!("{latitude}|{longitude}");
        let nearby = match api(&client, WIKIPEDIA, &[("action", "query"),
            ("generator", "geosearch"), ("ggscoord", &position),
            ("ggsradius", "1000"), ("ggslimit", "50"), ("prop", "pageprops"),
            ("ppprop", "wikibase_item"), ("format", "json")]).await {
            Ok(value) => value,
            Err(err) if err == RATE_LIMIT_MARKER =>
                return Ok(rate_limited_response("Wikimedia is rate limiting nearby lookups. Retrying after its cooldown.").await),
            Err(err) => return Err(err),
        };
        let nearby_ids = nearby_candidate_ids(&nearby, label);
        match resolve_candidate_ids(&client, &nearby_ids, latitude, longitude).await {
            Ok(Some(found)) => found,
            Ok(None) => return Ok(Value::Null),
            Err(err) if err == RATE_LIMIT_MARKER =>
                return Ok(rate_limited_response("Wikimedia is rate limiting nearby entity lookups. Retrying after its cooldown.").await),
            Err(err) => return Err(err),
        }
    };
    let title = entity.pointer("/sitelinks/enwiki/title").and_then(Value::as_str);
    let mut files = Vec::new();
    if let Some(images) = entity.pointer("/claims/P18").and_then(Value::as_array) {
        for image in images {
            if let Some(name) = image.pointer("/mainsnak/datavalue/value").and_then(Value::as_str) {
                if name.len() <= 250 && !name.contains('|') { files.push(format!("File:{name}")); }
            }
        }
    }
    let category = entity_claim_str(&entity, "P373");
    let ((photos, photo_error), summary_result) = tokio::join!(commons_photos(&client, &files, category),
        async { match title { Some(title) => wikipedia_summary(&client, title).await, None => Ok(None) } });
    // A throttled Wikipedia description is also an incomplete place preview:
    // the map needs the retry signal even if Commons supplied a photograph.
    let summary_error = summary_result.as_ref().err().map(String::as_str);
    let (status, message) = place_enrichment_status(photo_error.as_deref(), summary_error);
    let summary = summary_result.ok().flatten();
    let description = summary.as_deref()
        .or_else(|| entity.pointer("/descriptions/en/value").and_then(Value::as_str));
    let description_source = if summary.is_some() { "Wikipedia" } else { "Wikidata" };
    let page = title.map(|s| format!("https://en.wikipedia.org/wiki/{}", s.replace(' ', "_")));
    let lead = photos.first();
    Ok(json!({
        "status": status, "message": message,
        "retryAfterSeconds": if status == "rate_limited" {
            Some(rate_limit_retry_seconds().await)
        } else { None },
        "label": label, "wikidataUrl": format!("https://www.wikidata.org/wiki/{id}"),
        // The identity is verified by matching the name/alias, a unique
        // nearby Wikidata ID, and that entity's own earth coordinates.
        // For extended features (parks, lakes, woods, etc.) the Wikidata
        // position may be a centroid, not a meaningful entrance/marker.
        "verifiedLocation": (!is_area).then(|| json!({
            "latitude": verified_latitude,
            "longitude": verified_longitude,
            "wikidataId": id,
            "source": "Wikidata",
        })),
        "wikipediaTitle": title, "wikipediaUrl": page,
        "description": description, "descriptionSource": description_source,
        "imageUrl": lead.and_then(|p| p.get("imageUrl")),
        "photoPageUrl": lead.and_then(|p| p.get("photoPageUrl")),
        "photoCredit": lead.and_then(|p| p.get("photoCredit")),
        "photos": photos,
    }))
}

#[tauri::command]
pub async fn place_media_lookup(label: String, latitude: f64, longitude: f64)
    -> crate::commands::CommandResult<Value> {
    lookup(&label, latitude, longitude).await
        .map_err(crate::commands::CommandError::ToolFailed)
}

pub(crate) async fn execute_tool(args: &BTreeMap<String, Value>) -> Result<Value, String> {
    let label = args.get("label").and_then(Value::as_str)
        .ok_or_else(|| "label is required".to_string())?;
    let lat = args.get("latitude").and_then(Value::as_f64)
        .ok_or_else(|| "latitude is required".to_string())?;
    let lon = args.get("longitude").and_then(Value::as_f64)
        .ok_or_else(|| "longitude is required".to_string())?;
    lookup(label, lat, lon).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn name_and_geo_checks_are_strict() {
        assert_eq!(normalized("The Belvedere Castle"), normalized("Belvedere Castle"));
        assert!(distance_meters(40.780, -73.970, 40.781, -73.970) < 120.0);
        assert!(!valid_coord(f64::NAN, -73.9));
        assert!(photo_rank("Old architectural drawing.jpg") < photo_rank("Terrace photo.jpg"));
    }
    #[test]
    fn nearby_search_resolves_colloquial_landmarks_without_admitting_neighbours() {
        assert!(name_matches("Fountain (Central Park)", "Fountain (Central Park)", false));
        assert!(!name_matches("Fountain (Central Park)", "Fountain (London)", false));
        let named = json!({"search": [
            {"id": "Q49702919", "label": "The Reservoir"},
            {"id": "Q1190219", "label": "Jacqueline Kennedy Onassis Reservoir"},
            {"id": "Q0", "label": "The Reservoir"}
        ]});
        assert_eq!(named_candidate_ids(&named, "The Reservoir"),
            vec!["Q49702919", "Q1190219"]);

        // A real Wikipedia geosearch response lists places by distance, with
        // Wikidata IDs in pageprops. Only matching named places are candidates.
        let nearby = json!({"query": {"pages": {
            "1": {"index": 0, "title": "Central Park", "pageprops": {"wikibase_item": "Q160409"}},
            "2": {"index": 12, "title": "Jacqueline Kennedy Onassis Reservoir",
                "pageprops": {"wikibase_item": "Q1190219"}},
            "3": {"index": 13, "title": "Reservoir Cafe", "pageprops": {"wikibase_item": "Q1234"}},
            "4": {"index": 18, "title": "Great Lawn and Turtle Pond",
                "pageprops": {"wikibase_item": "Q903865"}}
        }}});
        assert_eq!(nearby_candidate_ids(&nearby, "The Reservoir"), vec!["Q1190219"]);
        assert_eq!(nearby_candidate_ids(&nearby, "Great Lawn"), vec!["Q903865"]);
        assert!(nearby_candidate_ids(&nearby, "The Observatory").is_empty());
        assert!(compound_name_matches("Bethesda Fountain & Terrace", "Bethesda Terrace and Fountain"));
        assert!(name_matches("Bethesda Fountain & Terrace", "Bethesda Terrace and Fountain", true));
        assert!(!compound_name_matches("Bethesda Fountain & Terrace", "Bethesda Terrace and Gardens"));
        let bethesda = json!({"query": {"pages": {
            "3753325": {"index": 1, "title": "Bethesda Terrace and Fountain",
                "pageprops": {"wikibase_item": "Q532029"}},
            "2345": {"index": 0, "title": "Cherry Hill Fountain",
                "pageprops": {"wikibase_item": "Q5092377"}}
        }}});
        assert_eq!(nearby_candidate_ids(&bethesda, "Bethesda Fountain & Terrace"), vec!["Q532029"]);
    }
    #[test]
    fn nearby_candidates_must_verify_wikidata_coordinates_before_enrichment() {
        let candidates = vec!["Q1190219".to_string(), "Q9999".to_string()];
        let entities = json!({"entities": {
            "Q1190219": {"descriptions": {"en": {"value": "reservoir in Central Park"}},
                "claims": {"P625": [{"mainsnak": {"datavalue": {"value": {
                    "latitude": 40.785, "longitude": -73.96,
                    "globe": "http://www.wikidata.org/entity/Q2"
                }}}}]}},
            "Q9999": {"descriptions": {"en": {"value": "reservoir in another city"}},
                "claims": {"P625": [{"mainsnak": {"datavalue": {"value": {
                    "latitude": 41.5, "longitude": -74.0
                }}}}]}}
        }});
        assert_eq!(closest_verified_entity(&entities, &candidates, 40.784, -73.960)
            .map(|(id, _, _, _, _)| id), Some("Q1190219".to_string()));
        assert!(closest_verified_entity(&entities, &candidates, 37.0, -120.0).is_none());

        let ambiguous = json!({"entities": {
            "Q1": {"descriptions": {"en": {"value": "reservoir"}},
                "claims": {"P625": [{"mainsnak": {"datavalue": {"value": {
                    "latitude": 40.785, "longitude": -73.9600
                }}}}]}},
            "Q2": {"descriptions": {"en": {"value": "reservoir"}},
                "claims": {"P625": [{"mainsnak": {"datavalue": {"value": {
                    "latitude": 40.785, "longitude": -73.9601
                }}}}]}}
        }});
        assert!(closest_verified_entity(&ambiguous, &["Q1".into(), "Q2".into()],
            40.785, -73.96).is_none());
    }
    #[test]
    fn corrected_point_landmark_requires_unique_named_identity_within_one_kilometer() {
        // The saved Central Park map put Strawberry Fields ~300 m southwest
        // of its real site. Q1156980 is the real Wikidata entity, also linked
        // to OSM node 4815674630; no name-specific correction is hardcoded.
        let entities = json!({"entities": {
            "Q1156980": {"descriptions": {"en": {"value": "memorial to John Lennon"}},
                "claims": {"P625": [{"mainsnak": {"datavalue": {"value": {
                    "latitude": 40.77556, "longitude": -73.97472,
                    "globe": "http://www.wikidata.org/entity/Q2"
                }}}}]}}
        }});
        let id = vec!["Q1156980".to_string()];
        let found = closest_verified_entity(&entities, &id, 40.7733, -73.9772).unwrap();
        assert_eq!(found.0, "Q1156980");
        assert!((found.2 - 40.77556).abs() < 1e-6);
        assert!((found.3 + 73.97472).abs() < 1e-6);
        assert!(!found.4, "memorial is a point landmark, not an area centroid");
        assert!(closest_verified_entity(&entities, &id, 40.75, -73.97).is_none());

        let ambiguous = json!({"entities": {
            "Q1": entities["entities"]["Q1156980"],
            "Q2": {"descriptions": {"en": {"value": "memorial to John Lennon"}},
                "claims": {"P625": [{"mainsnak": {"datavalue": {"value": {
                    "latitude": 40.772, "longitude": -73.978
                }}}}]}}
        }});
        assert!(closest_verified_entity(&ambiguous, &["Q1".into(), "Q2".into()],
            40.7733, -73.9772).is_none(),
            "two viable names at different positions are not a verified identity");
    }
    #[test]
    fn large_features_can_supply_media_but_must_not_shift_to_centroid() {
        let entities = json!({"entities": {
            "Q3": {"descriptions": {"en": {"value": "large urban park in Manhattan"}},
                "claims": {"P625": [{"mainsnak": {"datavalue": {"value": {
                    "latitude": 40.781, "longitude": -73.966
                }}}}]}}
        }});
        let found = closest_verified_entity(&entities, &["Q3".into()], 40.778, -73.969).unwrap();
        assert!(found.4, "park centroid cannot be used as a route stop location");
    }
    #[tokio::test]
    #[ignore = "Uses live Wikimedia APIs; run explicitly to verify nearby fallback"]
    async fn live_reservoir_alias_lookup_resolves_correct_landmark() {
        let result = lookup("The Reservoir", 40.785, -73.96).await.unwrap();
        assert_eq!(result["wikidataUrl"], "https://www.wikidata.org/wiki/Q1190219", "{result}");
        let photos = result["photos"].as_array().unwrap_or_else(|| panic!("{result}"));
        println!("Reservoir: {} photos; status {}", photos.len(), result["status"]);
        assert!(!photos.is_empty(), "No verified reservoir photos returned: {result}");
    }
    #[tokio::test]
    #[ignore = "Uses live Wikimedia APIs; run explicitly to verify Bethesda lookup"]
    async fn live_bethesda_alias_lookup_resolves_correct_landmark() {
        let result = lookup("Bethesda Fountain & Terrace", 40.77395, -73.97085).await.unwrap();
        assert_eq!(result["wikidataUrl"], "https://www.wikidata.org/wiki/Q532029", "{result}");
        println!("Bethesda: {} photos, status {}", result["photos"].as_array().map_or(0, Vec::len), result["status"]);
    }
    #[tokio::test]
    #[ignore = "Uses live Wikimedia APIs; run explicitly to verify position and media"]
    async fn live_strawberry_fields_corrects_model_position_and_retrieves_media() {
        let result = lookup("Strawberry Fields", 40.7733, -73.9772).await.unwrap();
        assert_eq!(result["wikidataUrl"], "https://www.wikidata.org/wiki/Q1156980", "{result}");
        assert_eq!(result["verifiedLocation"]["wikidataId"], "Q1156980", "{result}");
        assert!(result["verifiedLocation"]["latitude"].as_f64().unwrap() > 40.775, "{result}");
        assert!(result["photos"].as_array().is_some_and(|photos| !photos.is_empty()), "{result}");
        assert!(result["description"].as_str().is_some_and(|s| !s.is_empty()), "{result}");
    }
    #[test]
    fn rate_limit_cooldown_is_bounded() {
        assert_eq!(cooldown_seconds(Some("2")), 10);
        assert_eq!(cooldown_seconds(Some("6000")), 600);
        assert_eq!(cooldown_seconds(None), 60);
        let future = (chrono::Utc::now() + chrono::Duration::seconds(120)).to_rfc2822();
        assert!((115..=120).contains(&cooldown_seconds(Some(&future))),
            "HTTP-date Retry-After should be respected");
    }
    #[test]
    fn native_rate_limited_result_includes_remaining_provider_cooldown() {
        let now = Instant::now();
        let gate = RequestGate { last: None, blocked_until: Some(now + Duration::from_millis(94_500)) };
        let response = rate_limited_response_at("Provider busy", &gate, now);
        assert_eq!(response["status"], "rate_limited");
        assert_eq!(response["message"], "Provider busy");
        assert_eq!(response["retryAfterSeconds"], 95);
        assert_eq!(rate_limited_response_at("Provider busy", &gate, now + Duration::from_secs(30))["retryAfterSeconds"], 65);
    }
    #[test]
    fn commons_search_includes_subcategories_of_only_the_verified_place() {
        let queries = commons_photo_queries(&["File:Lead.jpg".into()], Some("Category:Harlem Meer"));
        let search = queries[1].iter().cloned().collect::<BTreeMap<_, _>>();
        assert_eq!(search["generator"], "search");
        assert_eq!(search["gsrsearch"], "deepcat:\"Harlem Meer\" intitle:\"Harlem Meer\" filetype:bitmap -intitle:replica -intitle:model");
        assert_eq!(search["gsrnamespace"], "6");
        assert_eq!(search["gsrlimit"], "16");
        assert_eq!(queries[0], vec![("titles".into(), "File:Lead.jpg".into())]);
        assert!(commons_photo_queries(&[], None).is_empty());
        let escaped = commons_photo_queries(&[], Some("A \"quoted\" category"));
        assert!(escaped[0].iter().any(|(key, value)| key == "gsrsearch" && value == r#"deepcat:"A \"quoted\" category" intitle:"A \"quoted\" category" filetype:bitmap -intitle:replica -intitle:model"#));
    }
    #[test]
    fn photo_fetch_failure_is_distinct_from_an_empty_success() {
        assert_eq!(photo_status(None), ("ok", None));
        let (status, message) = photo_status(Some("request timed out"));
        assert_eq!(status, "partial");
        assert!(message.unwrap().contains("request timed out"));
        let (status, message) = photo_status(Some(RATE_LIMIT_MARKER));
        assert_eq!(status, "rate_limited");
        assert!(message.unwrap().contains("cooldown"));
        assert_eq!(place_enrichment_status(None, Some(RATE_LIMIT_MARKER)).0, "rate_limited",
            "a throttled Wikipedia summary still needs retry even after photos succeeded");
    }
    #[tokio::test]
    async fn api_reports_errors_inside_successful_http_responses() {
        use std::io::{Read, Write};
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for (http_status, code, expected) in [
            ("200 OK", "badvalue", "badvalue"),
            ("200 OK", "ratelimited", RATE_LIMIT_MARKER),
            ("200 OK", "cirrussearch-too-busy-error", RATE_LIMIT_MARKER),
            ("429 Too Many Requests", "ratelimited", RATE_LIMIT_MARKER),
        ] {
            let gate = tokio::sync::Mutex::new(RequestGate::default());
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                let mut request = Vec::new();
                loop {
                    let mut chunk = [0; 4096];
                    let count = stream.read(&mut chunk).unwrap();
                    assert!(count > 0, "HTTP fixture closed before request headers completed");
                    request.extend_from_slice(&chunk[..count]);
                    assert!(request.len() <= 16 * 1024, "HTTP fixture request headers too large");
                    if request.windows(4).any(|window| window == b"\r\n\r\n") { break; }
                }
                let body = format!(r#"{{"error":{{"code":"{code}","info":"Request rejected"}}}}"#);
                write!(stream, "HTTP/1.1 {http_status}\r\nContent-Type: application/json\r\nRetry-After: 30\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                stream.flush().unwrap();
            });
            let started = Instant::now();
            let result = api_with_gate(&client, &endpoint, &[], &gate).await;
            let completed = Instant::now();
            server.join().unwrap();
            assert!(result.unwrap_err().contains(expected), "unexpected fixture result for {code}");
            if expected == RATE_LIMIT_MARKER {
                // The fixture has closed its listener: a queued request must stop before connecting.
                assert_eq!(api_with_gate(&client, &endpoint, &[], &gate).await.unwrap_err(), RATE_LIMIT_MARKER);
                let gate = gate.lock().await;
                let deadline = gate.blocked_until.expect("throttled response must set the shared cooldown");
                assert!(deadline >= started + Duration::from_secs(30));
                assert!(deadline <= completed + Duration::from_secs(30));
            }
        }
    }
    #[tokio::test]
    #[ignore = "Uses public Wikimedia APIs; run explicitly when network access is available"]
    async fn live_landmark_media_returns_credited_galleries() {
        for (label, latitude, longitude) in [
            ("Harlem Meer", 40.79643, -73.95170),
            ("Gapstow Bridge", 40.76782, -73.97314),
            ("Bethesda Terrace", 40.77396, -73.97085),
            ("Belvedere Castle", 40.77941, -73.96905),
        ] {
            let result = lookup(label, latitude, longitude).await.unwrap();
            let photos = result["photos"].as_array().unwrap_or_else(|| panic!("{label}: {result}"));
            println!("{label}: {} photos, status {}", photos.len(), result["status"]);
            assert!((4..=8).contains(&photos.len()), "{label}: {result}");
            for photo in photos {
                assert!(photo["imageUrl"].as_str().unwrap().starts_with("https://"));
                assert!(photo["photoPageUrl"].as_str().unwrap().starts_with("https://commons.wikimedia.org/wiki/File:"));
                assert!(!photo["photoCredit"].as_str().unwrap().is_empty());
            }
            assert_eq!(lookup(label, latitude, longitude).await.unwrap(), result);
        }
    }
    #[test]
    fn agent_media_tool_is_discoverable_but_does_not_expand_every_turns_tool_set() {
        assert!(crate::tools::available_web_search_tool_names().contains(&"place_media_lookup"));
        assert!(!crate::tools::default_chat_tool_names().contains(&"place_media_lookup".to_string()));
        let definitions = crate::tools::registry();
        let schema = definitions.iter().find(|tool| tool.name == "place_media_lookup").unwrap();
        for required in ["label", "latitude", "longitude"] {
            assert!(schema.input_schema.required.contains(&required.to_string()));
        }
    }
    #[test]
    fn media_tool_uses_existing_network_permission_not_unknown_execution() {
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            std::env::temp_dir().join("code-dweller-place-media-test-data"),
            "place-media-test".to_string(),
            std::env::temp_dir().join("code-dweller-place-media-test-workspace"),
        );
        let classification = crate::protected_boundary::classify_action(
            "place_media_lookup",
            &BTreeMap::from([("label".into(), json!("Harlem Meer"))]),
            &paths,
        );
        assert_eq!(classification.action_class, crate::permission_registry::NETWORK_ACCESS);
        assert!(!classification.protected_boundary);
        assert!(classification.is_read);
    }
}
