//! Builds the home mixes in the background: looks planned artists up in the connected catalogs.
//! What goes in each mix is decided in recommendations. Playlists' suggestions are looked up here too.
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
    time::SystemTime,
};

use serde_json::Value;
#[cfg(test)]
use serde_json::json;

use super::*;
use crate::recommendations::{
    database::{Artist, Database, normalize, song_title},
    mixes::{Plan, plan, suggested},
    ranking::text_rotation,
    taste::{DAY_MS, Taste},
};

/// Songs a mix needs to be worth a card.
const MIN_TRACKS: usize = 8;
const OWN_NEW_SONGS: usize = 4;
const NEW_SONGS_PER_ARTIST: usize = 2;
/// Catalogs list an artist's best known songs first; new ones are picked from these.
const TOP_SONGS: usize = 5;
const LOOKUP_BUDGET: usize = 160;
const RESOLUTION_CONCURRENCY: usize = 3;
const SEARCH_LIMIT: u32 = 8;
const MATCH_CACHE_LIMIT: usize = 512;
const RATE_LIMIT_BACKOFF_SECONDS: u64 = 300;
const MATCH_TTL: Duration = Duration::from_secs(24 * 3600);
const NEGATIVE_TTL: Duration = Duration::from_secs(6 * 3600);
/// Mixes last the day; ones missing artists because a service failed are tried again sooner.
const RESULT_TTL: Duration = Duration::from_secs(24 * 3600);
const PARTIAL_TTL: Duration = Duration::from_secs(3600);
const ERROR_TTL: Duration = Duration::from_secs(60);
const MAX_STALE: Duration = Duration::from_secs(7 * 24 * 3600);
const JOB_TIMEOUT: Duration = Duration::from_secs(180);
/// How long opening a mix waits for one still being made; clients give up at 55 seconds.
const OPEN_WAIT: Duration = Duration::from_secs(45);
/// A playlist's suggestions go out with what was found by then.
const SUGGEST_WAIT: Duration = Duration::from_secs(30);
/// Pages of suggestions a playlist has in a day, each a dozen artists.
const SUGGEST_PAGES: usize = 25;
/// The playlist the apps keep liked songs in.
const LIKED_PLAYLIST: &str = "liked";

#[derive(Clone, Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub(super) struct Mix {
    id: String,
    title: String,
    detail: String,
    album_image_urls: Vec<String>,
    /// Sent when the mix is opened, not with the list.
    #[serde(skip)]
    tracks: Vec<Value>,
}

#[derive(Clone, Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub(super) struct DiscoverResponse {
    mixes: Vec<Mix>,
    status: &'static str,
    refresh_after_ms: Option<u64>,
}

impl DiscoverResponse {
    fn empty(status: &'static str) -> Self {
        Self {
            mixes: Vec::new(),
            status,
            refresh_after_ms: None,
        }
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// What a set of mixes was made for. Listening isn't part of it: a play must not reshuffle
/// a mix that is being listened to.
#[derive(Clone, PartialEq)]
struct Key {
    day: u64,
    epoch: u64,
    providers: Vec<ProviderId>,
}

struct CachedResult {
    key: Key,
    when: Instant,
    ttl: Duration,
    response: DiscoverResponse,
}

#[derive(Clone)]
struct MatchedTracks {
    when: Instant,
    tracks: Vec<TrackMetadata>,
}

#[derive(Default)]
struct Backoff {
    failures: u32,
    until: Option<Instant>,
}

#[derive(Default)]
struct Cache {
    result: Option<CachedResult>,
    running: bool,
    matches: HashMap<(i64, ProviderId), MatchedTracks>,
    backoff: HashMap<ProviderId, Backoff>,
}

#[derive(Default)]
pub(super) struct Discover {
    cache: Mutex<Cache>,
    epoch: AtomicU64,
    // Database opens lazily on a blocking worker. Never put a synchronous SQLite lock
    // on the async playback executor. A failed open is retried after ERROR_TTL.
    database: Arc<std::sync::Mutex<Option<Database>>>,
}

impl Discover {
    pub(super) async fn invalidate(&self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
        let mut cache = self.cache.lock().await;
        cache.result = None;
        cache.matches.clear();
        cache.backoff.clear();
        // A running job still owns its slot; its epoch prevents committing old sessions.
    }
}

pub(super) async fn list(State(state): State<AppState>) -> Response {
    ([(CACHE_CONTROL, "no-store")], Json(request(&state).await)).into_response()
}

pub(super) async fn tracks(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<Value>>, ApiError> {
    let started = Instant::now();
    loop {
        let response = request(&state).await;
        if let Some(mix) = response.mixes.into_iter().find(|mix| mix.id == id) {
            return Ok(Json(mix.tracks));
        }
        // A page restored after a restart asks before the mixes are made.
        if response.status != "loading" || started.elapsed() > OPEN_WAIT {
            return Err(ApiError::not_found(
                "This mix is no longer available.".into(),
            ));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

struct Inputs {
    history: Value,
    liked: Vec<Value>,
    local: Vec<Value>,
    /// Songs that aren't new: played, saved, or in a playlist.
    known: BTreeSet<String>,
}

async fn inputs(state: &AppState) -> Result<Inputs, String> {
    let (history, saved) = state.user_state.recommendation_inputs().await?;
    let history = history.unwrap_or_else(|| "{}".into());
    let saved = saved.unwrap_or_else(|| "{}".into());
    let path = state
        .user_state
        .directory()
        .join("local-music/library.json");
    let local_bytes = match tokio::fs::read(path).await {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => b"{}".to_vec(),
        Err(e) => return Err(e.to_string()),
    };
    let mut known = state
        .library
        .read()
        .await
        .entries
        .iter()
        .map(|entry| {
            format!("id:{}", entry.id())
        })
        .collect::<BTreeSet<_>>();
    tokio::task::spawn_blocking(move || {
        let local = serde_json::from_slice::<BTreeMap<String, Value>>(&local_bytes)
            .map_err(|e| e.to_string())?;
        let history: Value = serde_json::from_str(&history).map_err(|e| e.to_string())?;
        let saved: Value = serde_json::from_str(&saved).map_err(|e| e.to_string())?;
        for track in history["entries"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|e| &e["track"])
            .chain(saved["tracks"].as_array().into_iter().flatten())
        {
            known.extend(track_keys(track));
        }
        Ok(Inputs {
            history,
            liked: liked(&saved),
            local: local.into_values().collect(),
            known,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

fn liked(playlists: &Value) -> Vec<Value> {
    let ids = playlists["playlists"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|playlist| playlist["id"] == LIKED_PLAYLIST)
        .flat_map(|playlist| playlist["trackIds"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .collect::<BTreeSet<_>>();
    playlists["tracks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|track| track_id(track).is_some_and(|id| ids.contains(id)))
        .cloned()
        .collect()
}

async fn request(state: &AppState) -> DiscoverResponse {
    let key = Key {
        day: now() / DAY_MS,
        epoch: state.discover.epoch.load(Ordering::SeqCst),
        providers: state.plugins.with("search"),
    };
    let mut cache = state.discover.cache.lock().await;
    if let Some(result) = &cache.result
        && result.key == key
        && result.when.elapsed() < result.ttl
    {
        return result.response.clone();
    }
    // Yesterday's mixes stay up while today's are made.
    let mut response = cache.result.as_ref().map_or_else(
        || DiscoverResponse::empty("loading"),
        |result| result.response.clone(),
    );
    response.status = "loading";
    response.refresh_after_ms = Some(2000);
    if !cache.running {
        cache.running = true;
        let state = state.clone();
        tokio::spawn(async move {
            let outcome = tokio::time::timeout(JOB_TIMEOUT, async {
                match inputs(&state).await {
                    Ok(input) => generate(&state, &key, input).await,
                    Err(error) => {
                        eprintln!("Discover could not read synchronized state: {error}");
                        Ok((DiscoverResponse::empty("stateUnavailable"), ERROR_TTL))
                    }
                }
            })
            .await;
            let (mut response, ttl) = match outcome {
                Ok(Ok(result)) => result,
                Ok(Err(error)) => {
                    eprintln!("Discover metadata failed: {error}");
                    (DiscoverResponse::empty("databaseUnavailable"), ERROR_TTL)
                }
                Err(_) => (DiscoverResponse::empty("providerUnavailable"), ERROR_TTL),
            };
            let mut cache = state.discover.cache.lock().await;
            if state.discover.epoch.load(Ordering::SeqCst) == key.epoch {
                if response.mixes.is_empty()
                    && let Some(previous) = cache.result.take()
                {
                    response.mixes = previous.response.mixes;
                }
                cache.result = Some(CachedResult {
                    key,
                    when: Instant::now(),
                    ttl,
                    response,
                });
            }
            cache.running = false;
        });
    }
    response
}

fn track_id(track: &Value) -> Option<&str> {
    track["globalId"].as_str().or_else(|| track["id"].as_str())
}

/// Runs `work` on the bundled database, on a blocking worker.
async fn with_database<T: Send + 'static>(
    state: &AppState,
    work: impl FnOnce(&Database) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let database = state.discover.database.clone();
    tokio::task::spawn_blocking(move || {
        let mut guard = database.lock().map_err(|e| e.to_string())?;
        if guard.is_none() {
            *guard = Some(Database::bundled()?);
        }
        work(guard
            .as_ref()
            .ok_or("Recommendation database unavailable")?)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The services, the one this taste's songs mostly come from first.
fn by_use(mut providers: Vec<ProviderId>, taste: &Taste) -> Vec<ProviderId> {
    let mut listened = HashMap::<&str, f64>::new();
    for song in &taste.songs {
        *listened.entry(song.track["provider"].as_str().unwrap_or("")).or_default() += song.weight;
    }
    providers.sort_by_key(|provider| Reverse(listened.get(provider.as_str()).copied().unwrap_or(0.0) as u64));
    providers
}

/// Looks artists up for songs that aren't `known` yet: in imported music, then in each service.
struct Finder<'a> {
    state: &'a AppState,
    providers: &'a [ProviderId],
    local: &'a [Value],
    known: &'a BTreeSet<String>,
    day: u64,
    epoch: u64,
    budget: AtomicUsize,
    failures: AtomicUsize,
}

impl Finder<'_> {
    async fn songs(&self, artist: &Artist) -> Vec<Value> {
        let is_new = |track: &Value| {
            !track_keys(track)
                .iter()
                .any(|identity| self.known.contains(identity))
        };
        let mut tracks = self
            .local
            .iter()
            .filter(|track| {
                artist.unambiguous_name
                    && artist
                        .names
                        .contains(&normalize(track["artist"].as_str().unwrap_or("")))
                    && crate::user_state::track(track)
                    && is_new(track)
            })
            .cloned()
            .collect::<Vec<_>>();
        for &provider in self.providers {
            if !tracks.is_empty() {
                break;
            }
            // A page can list one song several times over, in its versions.
            let mut titles = BTreeSet::new();
            match resolve(self.state, artist, provider, &self.budget, self.epoch).await {
                Ok(found) => tracks.extend(
                    found
                        .into_iter()
                        .filter_map(|track| serde_json::to_value(track).ok())
                        .filter(is_new)
                        .filter(|track| titles.insert(song_title(track["title"].as_str().unwrap_or(""))))
                        .take(TOP_SONGS),
                ),
                Err(()) => {
                    self.failures.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        daily_order(&mut tracks, self.day);
        tracks
    }
}

#[derive(Deserialize)]
pub(super) struct SuggestRequest {
    /// The playlist's songs, or enough of them to tell its taste.
    songs: Vec<Value>,
    #[serde(default)]
    page: usize,
}

#[derive(Serialize)]
pub(super) struct Suggestions {
    songs: Vec<Value>,
    /// Whether the next page can have any.
    more: bool,
}

/// New songs that suit a playlist, a page at a time; apps keep some ahead of what they show.
pub(super) async fn suggest(
    State(state): State<AppState>,
    Json(SuggestRequest { songs, page }): Json<SuggestRequest>,
) -> Result<Json<Suggestions>, ApiError> {
    let unavailable = |error: String| {
        eprintln!("Playlist suggestions failed: {error}");
        ApiError::service_unavailable("Suggestions are temporarily unavailable.")
    };
    let nothing = Json(Suggestions { songs: Vec::new(), more: false });
    if page >= SUGGEST_PAGES {
        return Ok(nothing);
    }
    let (day, epoch) = (now() / DAY_MS, state.discover.epoch.load(Ordering::SeqCst));
    let Inputs { local, mut known, .. } = inputs(&state).await.map_err(unavailable)?;
    known.extend(songs.iter().flat_map(track_keys));
    let (artists, taste) = with_database(&state, move |db| {
        let taste = Taste::of_songs(db, &songs).map_err(|e| e.to_string())?;
        Ok((suggested(db, &taste, day, page).map_err(|e| e.to_string())?, taste))
    })
    .await
    .map_err(unavailable)?;
    if artists.is_empty() {
        return Ok(nothing);
    }
    let finder = Finder {
        state: &state,
        providers: &by_use(state.plugins.with("search"), &taste),
        local: &local,
        known: &known,
        day,
        epoch,
        budget: AtomicUsize::new(0),
        failures: AtomicUsize::new(0),
    };
    let finder = &finder;
    let found = stream::iter(artists)
        .map(|artist| async move { finder.songs(&artist).await })
        .buffered(RESOLUTION_CONCURRENCY)
        .take_until(tokio::time::sleep(SUGGEST_WAIT))
        .collect::<Vec<_>>()
        .await;
    // One song of each artist before a second of any.
    let mut seen = BTreeSet::new();
    let songs = (0..NEW_SONGS_PER_ARTIST)
        .flat_map(|turn| found.iter().filter_map(move |songs| songs.get(turn)))
        .filter(|track| {
            let identities = track_keys(track);
            let new = !identities.iter().any(|identity| seen.contains(identity));
            seen.extend(identities);
            new
        })
        .cloned()
        .collect::<Vec<_>>();
    if songs.is_empty() && finder.failures.load(Ordering::Relaxed) > 0 {
        return Err(ApiError::service_unavailable("Music services are temporarily unavailable."));
    }
    Ok(Json(Suggestions { songs, more: page + 1 < SUGGEST_PAGES }))
}

async fn generate(
    state: &AppState,
    key: &Key,
    input: Inputs,
) -> Result<(DiscoverResponse, Duration), String> {
    let Inputs {
        history,
        liked,
        local,
        known,
    } = input;
    let day = key.day;
    let (plans, taste) = with_database(state, move |db| {
        let taste = Taste::build(db, &history, &liked, now()).map_err(|e| e.to_string())?;
        let plans = if taste.genres.is_empty() {
            Vec::new()
        } else {
            plan(db, &taste, day).map_err(|e| e.to_string())?
        };
        Ok((plans, taste))
    })
    .await?;
    if plans.is_empty() {
        return Ok((DiscoverResponse::empty("insufficientHistory"), ERROR_TTL));
    }
    if key.providers.is_empty() && local.is_empty() {
        return Ok((DiscoverResponse::empty("noProviders"), ERROR_TTL));
    }
    let finder = Finder {
        state,
        // New songs come from the service the listener uses most.
        providers: &by_use(key.providers.clone(), &taste),
        local: &local,
        known: &known,
        day,
        epoch: key.epoch,
        budget: AtomicUsize::new(0),
        failures: AtomicUsize::new(0),
    };
    let finder = &finder;
    let artists = plans
        .iter()
        .flat_map(|plan| plan.artist.iter().chain(&plan.new_artists))
        .map(|artist| (artist.id, artist.clone()))
        .collect::<BTreeMap<_, _>>();
    let found = stream::iter(artists.into_values())
        .map(|artist| async move { (artist.id, finder.songs(&artist).await) })
        .buffer_unordered(RESOLUTION_CONCURRENCY)
        .collect::<HashMap<_, _>>()
        .await;
    let mut response = DiscoverResponse::empty("ready");
    response.mixes = plans
        .iter()
        .filter_map(|plan| assemble(plan, &found, key))
        .collect();
    let failed = finder.failures.load(Ordering::Relaxed) > 0;
    if response.mixes.is_empty() {
        response.status = if failed {
            "providerUnavailable"
        } else {
            "noMatches"
        };
    }
    let ttl = match (response.mixes.is_empty(), failed) {
        (true, true) => ERROR_TTL,
        (false, false) => RESULT_TTL,
        _ => PARTIAL_TTL,
    };
    Ok((response, ttl))
}

/// The same shuffle all day, whatever order songs were found in.
fn daily_order(tracks: &mut [Value], day: u64) {
    tracks.sort_by(|a, b| {
        let rotation = |track| text_rotation(track_id(track).unwrap_or(""), day);
        rotation(a)
            .total_cmp(&rotation(b))
            .then(track_id(a).cmp(&track_id(b)))
    });
}

fn assemble(plan: &Plan, found: &HashMap<i64, Vec<Value>>, key: &Key) -> Option<Mix> {
    let songs = |artist: &Artist, count| found.get(&artist.id).into_iter().flatten().take(count);
    let mut seen = BTreeSet::new();
    let mut tracks = plan
        .familiar
        .iter()
        .filter(|track| {
            let provider = track["provider"].as_str().unwrap_or("");
            provider == "local" || key.providers.iter().any(|p| p.as_str() == provider)
        })
        .chain(
            plan.artist
                .iter()
                .flat_map(|artist| songs(artist, OWN_NEW_SONGS)),
        )
        .chain(
            plan.new_artists
                .iter()
                .flat_map(|artist| songs(artist, NEW_SONGS_PER_ARTIST)),
        )
        .filter(|track| {
            let identities = track_keys(track);
            let new = !identities.iter().any(|identity| seen.contains(identity));
            seen.extend(identities);
            new
        })
        .cloned()
        .collect::<Vec<_>>();
    if tracks.len() < MIN_TRACKS {
        return None;
    }
    daily_order(&mut tracks, key.day);
    // The mix's own artist is in its title; its albums lead the cover.
    let own = plan.artist.as_ref().map(|artist| normalize(&artist.name));
    let (mut names, mut own_covers, mut covers) = (Vec::<&str>::new(), Vec::new(), Vec::new());
    for track in &tracks {
        let artist = track["artists"][0]["name"]
            .as_str()
            .or_else(|| track["artist"].as_str())
            .unwrap_or("");
        let is_own = own.as_ref() == Some(&normalize(artist));
        if !is_own && !names.contains(&artist) {
            names.push(artist);
        }
        // The server's own small copy; a file's embedded picture is already served from here.
        let picture = track["album"]["coverUrl"]
            .as_str()
            .or_else(|| track["nativeCover"].as_str())
            .filter(|url| url.starts_with("https://"));
        let cover = match (picture, track["provider"].as_str()) {
            (Some(url), Some(provider)) => Some(format!(
                "/api/artwork/thumbnail?provider={provider}&url={}",
                urlencoding::encode(url)
            )),
            _ => track["cover"]
                .as_str()
                .and_then(|url| Some(url[url.find("/api/")?..].to_owned())),
        };
        if is_own { &mut own_covers } else { &mut covers }.extend(cover);
    }
    let mut seen = BTreeSet::new();
    let covers = own_covers
        .into_iter()
        .chain(covers)
        .filter(|cover| seen.insert(cover.clone()))
        .take(4)
        .collect();
    names.truncate(3);
    Some(Mix {
        id: plan.id.clone(),
        title: plan.title.clone(),
        detail: names.join(", "),
        album_image_urls: covers,
        tracks,
    })
}

/// Keep all identities, so a recording with an ISRC also deduplicates a catalog
/// copy missing that ISRC. Names are used only for recording exclusion, never artist matching.
fn track_keys(track: &Value) -> Vec<String> {
    let mut keys = Vec::new();
    if let Some(id) = track_id(track) {
        keys.push(format!("id:{id}"));
    }
    if let Some(isrc) = track["isrc"].as_str().filter(|s| !s.is_empty()) {
        keys.push(format!("isrc:{}", isrc.to_uppercase()));
    }
    let title = song_title(
        track["title"]
            .as_str()
            .or_else(|| track["name"].as_str())
            .unwrap_or(""),
    );
    let artist = normalize(
        track["primaryArtist"]["name"]
            .as_str()
            .or_else(|| track["artist"].as_str())
            .unwrap_or(""),
    );
    if !title.is_empty() && !artist.is_empty() {
        keys.push(format!("song:{title}:{artist}"));
    }
    keys
}

/// Validate stable artist IDs when available. Otherwise require an unambiguous exact
/// canonical/alias name, with exactly one catalog identity across the entire search page.
fn matching_tracks(
    artist: &Artist,
    provider: ProviderId,
    tracks: Vec<TrackMetadata>,
) -> Vec<TrackMetadata> {
    let known = artist.provider_ids.get(provider.as_str());
    let possible = tracks
        .into_iter()
        .filter(|track| {
            track.provider == provider
                && track.duration_seconds > 0
                && !track.playback.url.is_empty()
                && !track.primary_artist.provider_id.is_empty()
                && if let Some(ids) = known {
                    ids.contains(&track.primary_artist.provider_id)
                } else {
                    artist.unambiguous_name
                        && artist
                            .names
                            .contains(&normalize(&track.primary_artist.name))
                }
        })
        .collect::<Vec<_>>();
    if known.is_none()
        && possible
            .iter()
            .map(|t| &t.primary_artist.provider_id)
            .collect::<BTreeSet<_>>()
            .len()
            > 1
    {
        return Vec::new();
    }
    possible
}

async fn resolve(
    state: &AppState,
    artist: &Artist,
    provider: ProviderId,
    budget: &AtomicUsize,
    epoch: u64,
) -> Result<Vec<TrackMetadata>, ()> {
    resolve_with(&state.discover, artist, provider, budget, epoch, || async {
        search_tracks(
            State(state.clone()),
            Query(SearchTracksRequest {
                provider,
                query: artist.name.clone(),
                limit: Some(SEARCH_LIMIT),
                offset: 0,
            }),
        )
        .await
        .map(|Json(page)| page)
    })
    .await
}

async fn resolve_with<F, Fut>(
    discover: &Discover,
    artist: &Artist,
    provider: ProviderId,
    budget: &AtomicUsize,
    epoch: u64,
    search: F,
) -> Result<Vec<TrackMetadata>, ()>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<SearchPage, ApiError>>,
{
    let key = (artist.id, provider);
    let stale = {
        let cache = discover.cache.lock().await;
        let matched = cache.matches.get(&key).cloned();
        if let Some(matched) = &matched {
            let ttl = if matched.tracks.is_empty() {
                NEGATIVE_TTL
            } else {
                MATCH_TTL
            };
            if matched.when.elapsed() < ttl {
                return Ok(matched.tracks.clone());
            }
        }
        if cache
            .backoff
            .get(&provider)
            .and_then(|b| b.until)
            .is_some_and(|until| until > Instant::now())
        {
            return matched
                .filter(|m| m.when.elapsed() < MAX_STALE && !m.tracks.is_empty())
                .map(|m| m.tracks)
                .ok_or(());
        }
        matched
    };
    if budget.fetch_add(1, Ordering::Relaxed) >= LOOKUP_BUDGET {
        return Ok(Vec::new());
    }
    if artist.name.chars().count() > 160 {
        return Ok(Vec::new());
    }
    let result = tokio::time::timeout(Duration::from_secs(8), search())
        .await
        .unwrap_or_else(|_| Err(ApiError::service_unavailable("Catalog lookup timed out")));
    let mut cache = discover.cache.lock().await;
    if discover.epoch.load(Ordering::SeqCst) != epoch {
        return Err(());
    }
    match result {
        Ok(page) => {
            let tracks = matching_tracks(artist, provider, page.tracks);
            cache.backoff.remove(&provider);
            if cache.matches.len() >= MATCH_CACHE_LIMIT
                && let Some(oldest) = cache
                    .matches
                    .iter()
                    .min_by_key(|(_, m)| m.when)
                    .map(|(key, _)| *key)
            {
                cache.matches.remove(&oldest);
            }
            cache.matches.insert(
                key,
                MatchedTracks {
                    when: Instant::now(),
                    tracks: tracks.clone(),
                },
            );
            Ok(tracks)
        }
        Err(error) => {
            let rate_limited = error.message.contains("429")
                || error.message.to_lowercase().contains("rate limit");
            let backoff = cache.backoff.entry(provider).or_default();
            backoff.failures = backoff.failures.saturating_add(1);
            let seconds = 30u64
                .saturating_mul(1u64 << backoff.failures.min(6))
                .min(1800)
                .max(if rate_limited {
                    RATE_LIMIT_BACKOFF_SECONDS
                } else {
                    0
                });
            backoff.until = Some(Instant::now() + Duration::from_secs(seconds));
            stale
                .filter(|m| m.when.elapsed() < MAX_STALE && !m.tracks.is_empty())
                .map(|m| m.tracks)
                .ok_or(())
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
