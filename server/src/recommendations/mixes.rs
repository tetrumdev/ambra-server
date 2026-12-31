//! What each mix is made of, before any catalog is asked: songs the listener returns to, and
//! artists to look up for new ones.
use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::{
    database::{Artist, Database, song_title},
    ranking::{rank, rotation, text_rotation},
    taste::Taste,
};

const ARTIST_MIXES: usize = 4;
const GENRE_MIXES: usize = 4;
/// Some will not be found in any catalog.
const NEW_ARTISTS: usize = 10;
const DISCOVERY_ARTISTS: usize = 24;
const OWN_SONGS: usize = 6;
const FAMILIAR_ARTISTS: usize = 5;
const SONGS_PER_ARTIST: usize = 2;
/// Genre overlap (cosine) at which an artist already played belongs in another artist's mix.
const RELATED: f64 = 0.3;
/// Two genre mixes sharing more of their artists than this would be the same mix twice.
const SAME_GENRE: f64 = 0.6;
/// Of the artists looked up for one page of a playlist's suggestions, how many are in it already.
const SUGGESTED_OWN: usize = 4;
const SUGGESTED_NEW: usize = 8;

pub struct Plan {
    pub id: String,
    pub title: String,
    /// The artist the mix is named after.
    pub artist: Option<Artist>,
    pub familiar: Vec<Value>,
    pub new_artists: Vec<Artist>,
}

fn descending(values: &mut [(i64, f64)]) {
    values.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
}

/// An artist's most played songs, one version of each. `turn` varies them by day and by mix.
fn songs(taste: &Taste, artist: i64, turn: u64, count: usize) -> Vec<Value> {
    let mut songs = taste
        .songs
        .iter()
        .filter(|song| song.artists.contains(&artist))
        .map(|song| {
            let id = song.track["globalId"].as_str().unwrap_or("");
            (song.weight * (0.5 + text_rotation(id, turn)), &song.track)
        })
        .collect::<Vec<_>>();
    songs.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut titles = BTreeSet::new();
    songs
        .into_iter()
        .filter(|(_, track)| titles.insert(song_title(track["name"].as_str().unwrap_or(""))))
        .take(count)
        .map(|(_, track)| track.clone())
        .collect()
}

/// The first `count` artists no other mix has: each new artist is met once a day.
fn unused(ranked: Vec<Artist>, used: &mut BTreeSet<i64>, count: usize) -> Vec<Artist> {
    ranked
        .into_iter()
        .filter(|artist| used.insert(artist.id))
        .take(count)
        .collect()
}

/// Artists to suggest songs of for a playlist with this taste, a `page` at a time: ones like its
/// own, with some of its own among them. The same all `day`, so pages never repeat an artist.
pub fn suggested(db: &Database, taste: &Taste, day: u64, page: usize) -> rusqlite::Result<Vec<Artist>> {
    let mut own = taste
        .artists
        .iter()
        .map(|(&id, &weight)| (id, weight * (0.5 + rotation(id as u64, day))))
        .collect::<Vec<_>>();
    descending(&mut own);
    let mut own = own.into_iter().skip(page * SUGGESTED_OWN).take(SUGGESTED_OWN);
    // The playlist's own artists rank too, far down; they have their places already.
    let mut new = rank(db, taste, &taste.genres, None, day, (page + 1) * SUGGESTED_NEW + taste.artists.len().min(40))?
        .into_iter()
        .filter(|artist| !taste.artists.contains_key(&artist.id))
        .skip(page * SUGGESTED_NEW)
        .take(SUGGESTED_NEW);
    db.forget_profiles();
    let mut artists = Vec::new();
    for _ in 0..SUGGESTED_OWN {
        artists.extend(new.by_ref().take(SUGGESTED_NEW / SUGGESTED_OWN));
        if let Some((id, _)) = own.next() {
            artists.push(db.artist(id)?);
        }
    }
    Ok(artists)
}

pub fn plan(db: &Database, taste: &Taste, day: u64) -> rusqlite::Result<Vec<Plan>> {
    let mut main = taste
        .artists
        .iter()
        .map(|(&id, &weight)| (id, weight))
        .collect::<Vec<_>>();
    descending(&mut main);
    let mut genres = BTreeMap::<i64, BTreeSet<i64>>::new();
    for &(id, _) in &main {
        genres.insert(id, db.artist_genres(id)?.into_iter().collect());
    }

    // Mixes with artists in common would otherwise pick the same songs and the same new artists.
    let turn = |mix: i64| day.wrapping_mul(1_000_003).wrapping_add(mix as u64);

    let mut used = BTreeSet::new();
    // Enough to choose from when every other mix took its share.
    let choice = |count: usize| count + (ARTIST_MIXES + GENRE_MIXES) * NEW_ARTISTS;
    let mut artist_mixes = Vec::new();
    for &(id, _) in main
        .iter()
        .filter(|(id, _)| !genres[id].is_empty())
        .take(ARTIST_MIXES)
    {
        let own = &genres[&id];
        let turn = turn(id);
        let mut related = main
            .iter()
            .filter(|(other, _)| *other != id)
            .filter_map(|&(other, weight)| {
                let theirs = &genres[&other];
                let overlap = own.intersection(theirs).count() as f64
                    / ((own.len() * theirs.len()) as f64).sqrt();
                (overlap >= RELATED).then(|| (other, overlap * weight.sqrt()))
            })
            .collect::<Vec<_>>();
        descending(&mut related);
        let mut familiar = songs(taste, id, turn, OWN_SONGS);
        for (other, _) in related.into_iter().take(FAMILIAR_ARTISTS) {
            familiar.extend(songs(taste, other, turn, SONGS_PER_ARTIST));
        }
        // The rest of the listener's taste still picks among the many artists of these genres.
        let mut seeds = taste.genres.clone();
        seeds.extend(own.iter().map(|&genre| (genre, 1.0)));
        let artist = db.artist(id)?;
        used.insert(id);
        artist_mixes.push(Plan {
            id: format!("artist-{id}"),
            title: format!("{} Mix", artist.name),
            new_artists: unused(
                rank(db, taste, &seeds, None, turn, choice(NEW_ARTISTS))?,
                &mut used,
                NEW_ARTISTS,
            ),
            artist: Some(artist),
            familiar,
        });
    }

    let mut ranked = Vec::new();
    for (&genre, &weight) in &taste.genres {
        let (_, count) = db.genre_info(genre)?;
        ranked.push((
            genre,
            weight * (1.0 + db.artist_count / count.max(1.0)).ln(),
        ));
    }
    descending(&mut ranked);
    let mut chosen = Vec::<BTreeSet<i64>>::new();
    let mut genre_mixes = Vec::new();
    for (genre, _) in ranked {
        let members = main
            .iter()
            .map(|(id, _)| *id)
            .filter(|id| genres[id].contains(&genre))
            .collect::<Vec<_>>();
        let set = members.iter().copied().collect::<BTreeSet<_>>();
        if members.len() < 2
            || chosen.iter().any(|other| {
                set.intersection(other).count() as f64
                    > SAME_GENRE * set.len().min(other.len()) as f64
            })
        {
            continue;
        }
        chosen.push(set);
        let turn = turn(genre);
        let familiar = members
            .into_iter()
            .take(FAMILIAR_ARTISTS + 2)
            .flat_map(|id| songs(taste, id, turn, SONGS_PER_ARTIST))
            .collect();
        // The rest of the listener's taste still picks among the genre's many artists.
        let mut seeds = taste.genres.clone();
        seeds.insert(genre, 1.0);
        let (name, _) = db.genre_info(genre)?;
        let mut letters = name.chars();
        let name = letters.next().map_or(String::new(), |first| {
            first.to_uppercase().chain(letters).collect()
        });
        genre_mixes.push(Plan {
            id: format!("genre-{genre}"),
            title: format!("{name} Mix"),
            artist: None,
            familiar,
            new_artists: unused(
                rank(db, taste, &seeds, Some(genre), turn, choice(NEW_ARTISTS))?,
                &mut used,
                NEW_ARTISTS,
            ),
        });
        if genre_mixes.len() == GENRE_MIXES {
            break;
        }
    }

    let mut plans = vec![Plan {
        id: "discovery".into(),
        title: "Discovery Mix".into(),
        artist: None,
        familiar: Vec::new(),
        new_artists: unused(
            rank(db, taste, &taste.genres, None, day, choice(DISCOVERY_ARTISTS))?,
            &mut used,
            DISCOVERY_ARTISTS,
        ),
    }];
    db.forget_profiles();
    let (mut artists, mut genres) = (artist_mixes.into_iter(), genre_mixes.into_iter());
    loop {
        let next = [artists.next(), genres.next()];
        if next.iter().all(Option::is_none) {
            return Ok(plans);
        }
        plans.extend(next.into_iter().flatten());
    }
}
