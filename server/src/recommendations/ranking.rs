use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

use super::{
    database::{Artist, Database},
    taste::{Taste, script},
};

const HIERARCHY_WEIGHT: f64 = 0.2;
const COMBINATION_BONUS: f64 = 0.18;
const ROTATION_WEIGHT: f64 = 0.25;
const DIVERSITY_PENALTY: f64 = 0.6;
const HEARD_ARTIST_WEIGHT: f64 = 0.15;
/// Artists no catalog ID is known for are mostly obscure, and harder to look up for certain.
const UNLISTED_ARTIST_WEIGHT: f64 = 0.4;
/// Wikidata numbers its entries as they are added, and the better known artists came first: the
/// one sign of popularity in the bundled data. An artist this far in keeps half, a recent one 1%.
const KNOWN_ARTIST_NUMBER: f64 = 1_000_000.0;
const UNFAMILIAR_SCRIPT_WEIGHT: f64 = 0.1;
const GENRE_ARTIST_BUDGET: usize = 4096;

/// Fixed integer mixing, independent of hash-map seeds, process, client or platform.
pub fn rotation(identity: u64, day: u64) -> f64 {
    let mut x = identity.wrapping_add(day.wrapping_mul(0x9e3779b97f4a7c15));
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    ((x ^ (x >> 31)) >> 11) as f64 / ((1u64 << 53) as f64)
}

/// `rotation` for things named by text, such as track IDs.
pub fn text_rotation(text: &str, day: u64) -> f64 {
    let digest = Sha256::digest(text.as_bytes());
    rotation(u64::from_le_bytes(digest[..8].try_into().unwrap()), day)
}

/// The best `limit` artists for weighted `genres`, new ones ahead of ones already heard.
/// With `focus`, only artists of that genre.
pub fn rank(
    db: &Database,
    taste: &Taste,
    genres: &BTreeMap<i64, f64>,
    focus: Option<i64>,
    day: u64,
    limit: usize,
) -> rusqlite::Result<Vec<Artist>> {
    let mut genre_weights = BTreeMap::<i64, f64>::new();
    for (&genre, &weight) in genres {
        *genre_weights.entry(genre).or_default() += weight;
        for related in db.related_genres(genre)? {
            *genre_weights.entry(related).or_default() += weight * HIERARCHY_WEIGHT;
        }
    }
    let mut scores = BTreeMap::<i64, (f64, usize, i64, f64)>::new();
    for (genre, weight) in genre_weights {
        let (_, count) = db.genre_info(genre)?;
        let specificity = (1.0 + db.artist_count / count.max(1.0)).ln();
        let contribution = weight * specificity;
        // Broad genres use a daily rotating contiguous indexed slice; niche genres are exhaustive.
        let offset = if count as usize > GENRE_ARTIST_BUDGET {
            (rotation(genre as u64, day) * (count as usize - GENRE_ARTIST_BUDGET + 1) as f64)
                as usize
        } else {
            0
        };
        for artist in db.genre_artists(genre, GENRE_ARTIST_BUDGET, offset)? {
            let score = scores
                .entry(artist)
                .or_insert((0.0, 0, genre, contribution));
            score.0 += contribution;
            score.1 += 1;
            if contribution > score.3 {
                score.2 = genre;
                score.3 = contribution;
            }
        }
    }
    if let Some(focus) = focus {
        let members = db.genre_members(focus)?;
        scores.retain(|id, _| members.contains(id));
    }
    let mut candidates = scores
        .into_iter()
        .map(|(id, (weight, genres, genre, _))| {
            let (name, genre_count, listed, number) = db.artist_profile(id)?;
            // Cosine-style length normalization: many broad tags must not outscore a close match.
            let weight = weight / genre_count.max(1.0).sqrt();
            // Artists named in scripts the listener never plays are likely from unrelated scenes.
            let familiarity = match script(&name) {
                Some(script) if !taste.scripts.is_empty() => {
                    let share = taste.scripts.get(script).copied().unwrap_or(0.0);
                    UNFAMILIAR_SCRIPT_WEIGHT + (1.0 - UNFAMILIAR_SCRIPT_WEIGHT) * share.sqrt()
                }
                _ => 1.0,
            };
            let discovery = if taste.heard.contains(&id) {
                HEARD_ARTIST_WEIGHT
            } else {
                1.0
            };
            let score = weight
                * (1.0 + COMBINATION_BONUS * (genres - 1).min(4) as f64)
                * discovery
                * familiarity
                * if listed { 1.0 } else { UNLISTED_ARTIST_WEIGHT }
                / (1.0 + number / KNOWN_ARTIST_NUMBER)
                * (1.0 + ROTATION_WEIGHT * rotation(id as u64, day));
            Ok((id, score, genre))
        })
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut result = Vec::new();
    let mut selected_genres = BTreeMap::<i64, usize>::new();
    while !candidates.is_empty() && result.len() < limit {
        let adjusted = |candidate: &(i64, f64, i64)| {
            candidate.1
                / (1.0
                    + DIVERSITY_PENALTY * *selected_genres.get(&candidate.2).unwrap_or(&0) as f64)
        };
        let index = candidates
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| adjusted(a).total_cmp(&adjusted(b)).then(b.0.cmp(&a.0)))
            .unwrap()
            .0;
        let (id, _, genre) = candidates.swap_remove(index);
        let artist = db.artist(id)?;
        // No catalog could tell this artist from its namesakes.
        if !artist.unambiguous_name && artist.provider_ids.is_empty() {
            continue;
        }
        *selected_genres.entry(genre).or_default() += 1;
        result.push(artist);
    }
    Ok(result)
}
