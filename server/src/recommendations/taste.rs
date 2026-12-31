use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::database::Database;

pub const DAY_MS: u64 = 86_400_000;
const RECENCY_DAYS: f64 = 45.0;
const OLD_PLAY_WEIGHT: f64 = 0.35;
const MAX_PROFILE_GENRES: usize = 16;
/// A like says as much as this many full plays today, on top of what was heard.
const LIKED_PLAYS: f64 = 20.0;
/// Stands in for the length of a liked song that has none.
const USUAL_SECONDS: f64 = 200.0;

/// A song that was returned to, and how much of the listener's time it holds.
pub struct Song {
    pub track: Value,
    pub artists: Vec<i64>,
    pub weight: f64,
}

/// What the listener mainly plays, from listening history and the songs they like. Other playlists
/// say nothing about what is actually heard, so they shape only their own suggestions (`of_songs`).
#[derive(Default)]
pub struct Taste {
    pub genres: BTreeMap<i64, f64>,
    /// Recency-weighted seconds listened, for artists with a song that was returned to.
    pub artists: BTreeMap<i64, f64>,
    /// Every artist ever played, so one tried once is never offered as new.
    pub heard: BTreeSet<i64>,
    pub songs: Vec<Song>,
    /// Listening per writing system of artist names, normalized so the largest is 1.
    pub scripts: BTreeMap<&'static str, f64>,
}

/// Writing system of a name's first letter: a cheap language/scene signal the CC0 data lacks.
pub fn script(name: &str) -> Option<&'static str> {
    let c = name.chars().find(|c| c.is_alphabetic())? as u32;
    Some(match c {
        0..0x250 | 0x1e00..0x1f00 => "latin",
        0x370..0x400 | 0x1f00..0x2000 => "greek",
        0x400..0x530 => "cyrillic",
        0x530..0x590 => "armenian",
        0x590..0x600 => "hebrew",
        0x600..0x800 => "arabic",
        0x900..0xe00 => "indic",
        0xe00..0xe80 => "thai",
        0x10a0..0x1100 => "georgian",
        0x1100..0x1200 | 0x3130..0x3190 | 0xac00..0xd7b0 => "hangul",
        0x3040..0x3100 | 0x3400..0xa000 => "cjk",
        _ => "other",
    })
}

fn artists(track: &Value) -> Vec<(&str, &str, Option<&str>)> {
    let mut artists = track["artists"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|artist| {
            Some((
                artist["name"].as_str()?,
                artist["providerId"].as_str().unwrap_or(""),
                artist["musicBrainzId"].as_str(),
            ))
        })
        .collect::<Vec<_>>();
    if artists.is_empty()
        && let Some(name) = track["artist"].as_str()
    {
        artists.push((name, "", track["musicBrainzArtistId"].as_str()));
    }
    artists
}

/// Every play's start, oldest first. The history keeps no play's end: the next start tells it.
fn starts(history: &Value) -> Vec<u64> {
    let mut starts = history["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|entry| entry["playedAt"].as_array().into_iter().flatten())
        .filter_map(Value::as_u64)
        .collect::<Vec<_>>();
    starts.sort_unstable();
    starts
}

/// Seconds spent on a song, with older plays counting for less, and how many plays that was.
/// A play left before its half is a skip and counts for nothing. Plays from before their times
/// were kept count in full, at the floor weight.
/// shortcut: two sessions playing at once cut each other's plays short, until plays keep their session.
fn listened(entry: &Value, starts: &[u64], now: u64) -> (f64, u64) {
    let length = entry["track"]["durationSeconds"].as_f64().unwrap_or(0.0);
    let last = [entry["lastPlayedAt"].clone()];
    let times = entry["playedAt"]
        .as_array()
        .filter(|times| !times.is_empty())
        .map_or(&last[..], Vec::as_slice);
    let untimed = plays(entry).saturating_sub(times.len() as u64);
    let mut heard = (untimed as f64 * OLD_PLAY_WEIGHT * length, untimed);
    for time in times {
        let time = time.as_u64().unwrap_or(0);
        let seconds = starts
            .get(starts.partition_point(|&start| start <= time))
            .map_or(length, |&next| length.min((next - time) as f64 / 1000.0));
        if seconds * 2.0 < length {
            continue;
        }
        let days = now.saturating_sub(time) as f64 / DAY_MS as f64;
        heard.0 += seconds
            * (OLD_PLAY_WEIGHT + (1.0 - OLD_PLAY_WEIGHT) / (1.0 + days / RECENCY_DAYS));
        heard.1 += 1;
    }
    heard
}

fn plays(entry: &Value) -> u64 {
    entry["playCount"].as_u64().unwrap_or(1)
}

impl Taste {
    pub fn build(db: &Database, history: &Value, liked: &[Value], now: u64) -> rusqlite::Result<Self> {
        let starts = starts(history);
        let mut likes = liked
            .iter()
            .filter_map(|track| Some((track["globalId"].as_str()?, track)))
            .collect::<BTreeMap<_, _>>();
        let liking = |track: &Value| {
            let length = track["durationSeconds"].as_f64().filter(|length| *length > 0.0);
            LIKED_PLAYS * length.unwrap_or(USUAL_SECONDS)
        };
        let mut songs = Vec::new();
        for entry in history["entries"].as_array().into_iter().flatten() {
            let track = &entry["track"];
            let (weight, plays) = listened(entry, &starts, now);
            let liked = track["globalId"].as_str().and_then(|id| likes.remove(id)).is_some();
            songs.push((track, match (liked, plays) {
                (true, _) => weight + liking(track),
                // Played once and never again is not a taste.
                (false, ..2) => 0.0,
                (false, _) => weight,
            }));
        }
        songs.extend(likes.into_values().map(|track| (track, liking(track))));
        Self::weigh(db, songs)
    }

    /// The taste a playlist shows: each of its songs counts the same.
    pub fn of_songs(db: &Database, songs: &[Value]) -> rusqlite::Result<Self> {
        Self::weigh(db, songs.iter().map(|track| (track, 1.0)))
    }

    /// A song without weight shapes nothing, but its artists count as heard.
    fn weigh<'a>(db: &Database, songs: impl IntoIterator<Item = (&'a Value, f64)>) -> rusqlite::Result<Self> {
        let mut taste = Self::default();
        let mut fallback_genres = BTreeMap::<i64, f64>::new();
        for (track, weight) in songs {
            let credits = artists(track);
            let mut identified = Vec::new();
            for &(name, identity, mbid) in &credits {
                identified.extend(db.identify_listened(
                    name,
                    mbid,
                    track["provider"].as_str().unwrap_or(""),
                    identity,
                )?);
            }
            taste.heard.extend(&identified);
            if weight <= 0.0 {
                continue;
            }
            let share = weight / credits.len().max(1) as f64;
            for (name, ..) in credits {
                if let Some(script) = script(name) {
                    *taste.scripts.entry(script).or_default() += share;
                }
            }
            for &id in &identified {
                *taste.artists.entry(id).or_default() += share;
            }
            // Existing provider/local album genres can fill gaps. These stay in user state,
            // never in the redistributable CC0 database and never sent to a catalog.
            if identified.is_empty() {
                let mut genres = BTreeSet::new();
                for genre in track["genres"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    genres.extend(db.genre(genre)?);
                }
                for &id in &genres {
                    *fallback_genres.entry(id).or_default() += weight / genres.len() as f64;
                }
            }
            taste.songs.push(Song {
                track: track.clone(),
                artists: identified,
                weight,
            });
        }
        let top_script = taste.scripts.values().copied().fold(0.0, f64::max);
        for weight in taste.scripts.values_mut() {
            *weight /= top_script;
        }
        // Square roots keep the order of what is played most without one artist deciding every genre.
        for (&id, weight) in &taste.artists {
            let genres = db.artist_genres(id)?;
            let per_genre = (weight / genres.len().max(1) as f64).sqrt();
            for genre in genres {
                *taste.genres.entry(genre).or_default() += per_genre;
            }
        }
        for (id, weight) in fallback_genres {
            *taste.genres.entry(id).or_default() += weight.sqrt();
        }
        let mut genres = taste.genres.into_iter().collect::<Vec<_>>();
        genres.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        taste.genres = genres.into_iter().take(MAX_PROFILE_GENRES).collect();
        let total: f64 = taste.genres.values().sum();
        if total > 0.0 {
            for weight in taste.genres.values_mut() {
                *weight /= total;
            }
        }
        Ok(taste)
    }
}
