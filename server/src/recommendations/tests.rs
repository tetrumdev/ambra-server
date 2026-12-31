use super::{
    database::{Database, normalize},
    mixes::{plan, suggested},
    ranking::{rank, rotation},
    taste::{DAY_MS, Taste},
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub fn fixture() -> Database {
    Database::fixture("
        INSERT INTO artists VALUES
          (1,1,'Favorite',''),
          (2,2,'New niche',''),
          (3,3,'New broad',''),
          (4,4,'Other favorite',''),
          (5,5,'New jazz',''),
          (6,6,'Ambiguous','first'),
          (7,7,'Ambiguous','second'),
          (8,8,'Child genre',''),
          (9,9,'Multi genre',''),
          (10,10,'Broad ten',''),(11,11,'Broad eleven',''),(12,12,'Broad twelve',''),
          (13,13,'Broad thirteen',''),(14,14,'Broad fourteen',''),(15,15,'Broad fifteen','');
        INSERT INTO artist_mbids VALUES
          (X'00000000000000000000000000000001',1),
          (X'00000000000000000000000000000002',2),
          (X'00000000000000000000000000000003',3),
          (X'00000000000000000000000000000004',4),
          (X'00000000000000000000000000000005',5),
          (X'00000000000000000000000000000006',6),
          (X'00000000000000000000000000000007',7),
          (X'00000000000000000000000000000008',8),
          (X'00000000000000000000000000000009',9),
          (X'00000000000000000000000000000010',1),
          (X'00000000000000000000000000000011',1),(X'00000000000000000000000000000011',2);
        INSERT INTO artist_aliases VALUES
          ('favorite',1),('alias favorite',1),('new niche',2),('new broad',3),('other favorite',4),('new jazz',5),
          ('ambiguous',6),('ambiguous',7),('child genre',8),('multi genre',9),('conflicted alias',1);
        INSERT INTO artist_aliases SELECT lower(name),id FROM artists WHERE id>=10;
        INSERT INTO ambiguous_artist_names VALUES('conflicted alias');
        INSERT INTO genres VALUES (1,'QG1','Shoegaze','shoegaze',3),(2,'QG2','Rock','rock',8),
          (3,'QG3','Jazz','jazz',3),(4,'QG4','Dream pop','dream pop',1);
        INSERT INTO genre_aliases VALUES ('shoegaze',1),('shoe gaze',1),('rock',2),('jazz',3),('dream pop',4);
        INSERT INTO artist_genres VALUES (1,1),(1,2),(2,1),(3,2),(4,3),(5,3),(8,4),(9,1),(9,3);
        INSERT INTO artist_genres SELECT id,2 FROM artists WHERE id>=10;
        INSERT INTO genre_parents VALUES (4,1);
        INSERT INTO artist_provider_ids VALUES (1,'tidal','artist-1'),(6,'spotify','artist-6');
    ")
}

fn entry(name: &str, plays: u64, ago: u64) -> Value {
    json!({"track":{"globalId":format!("tidal:{name}"),"provider":"tidal","artist":name,"artists":[],"genres":[],"durationSeconds":180},
        "playCount":plays,"lastPlayedAt":(1000-ago)*DAY_MS})
}

#[test]
fn bundled_database_has_real_coverage_and_read_only_connections() {
    let db = Database::bundled().unwrap();
    assert!(db.artist_count > 50_000.0);
    let slowdive = db
        .identify(
            "Slowdive",
            Some("a16371b9-7d36-497a-a9d4-42b0a0440c5e"),
            "",
            "",
        )
        .unwrap()
        .unwrap();
    assert!(!db.artist_genres(slowdive).unwrap().is_empty());
    assert!(db.genre("shoegaze").unwrap().is_some());
}

#[test]
fn identity_uses_ids_aliases_and_refuses_ambiguous_names() {
    let db = fixture();
    assert_eq!(
        db.identify(
            "wrong name",
            Some("00000000-0000-0000-0000-000000000001"),
            "",
            ""
        )
        .unwrap(),
        Some(1)
    );
    assert_eq!(
        db.identify("Favorite", Some("unknown-mbid"), "", "")
            .unwrap(),
        None
    );
    assert_eq!(
        db.identify("", Some("00000000-0000-0000-0000-000000000010"), "", "")
            .unwrap(),
        Some(1)
    );
    assert_eq!(
        db.identify("", Some("00000000-0000-0000-0000-000000000011"), "", "")
            .unwrap(),
        None
    );
    assert_eq!(db.identify("Conflicted Alias", None, "", "").unwrap(), None);
    assert_eq!(
        db.identify("Alias Favorite", None, "", "").unwrap(),
        Some(1)
    );
    assert_eq!(db.identify("Ambiguous", None, "", "").unwrap(), None);
    assert_eq!(
        db.identify("Ambiguous", None, "spotify", "artist-6")
            .unwrap(),
        Some(6)
    );
    assert_eq!(
        db.identify("Favorite", None, "tidal", "wrong-id").unwrap(),
        None
    );
    assert_eq!(db.genre("SHOE-GAZE").unwrap(), Some(1));
    assert_eq!(normalize("  Beyoncé & Friends "), "beyoncé friends");
    assert_eq!(db.artist_genres(1).unwrap(), vec![1, 2]);
}

#[test]
fn missing_and_wrong_schema_fail_without_creating_database() {
    let path = std::env::temp_dir().join(format!(
        "ambra-no-database-{}",
        crate::server_config::random_hex(8)
    ));
    assert!(Database::open(&path).is_err());
    assert!(!path.exists());
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection.execute_batch("PRAGMA user_version=99;").unwrap();
    drop(connection);
    assert!(Database::open(&path).is_err());
    std::fs::remove_file(path).unwrap();
}

fn build(db: &Database, entries: Value) -> Taste {
    Taste::build(db, &json!({"entries":entries}), &[], 1000 * DAY_MS).unwrap()
}
fn ranked(db: &Database, taste: &Taste, day: u64) -> Vec<i64> {
    rank(db, taste, &taste.genres, None, day, 24)
        .unwrap()
        .iter()
        .map(|artist| artist.id)
        .collect()
}

#[test]
fn taste_follows_time_listened_and_ignores_songs_played_once() {
    let db = fixture();
    // Same plays, but one artist's songs are four times as long.
    let mut long = entry("Favorite", 5, 0);
    long["track"]["durationSeconds"] = json!(720);
    let taste = build(&db, json!([long, entry("Other favorite", 5, 0)]));
    assert!((taste.artists[&1] / taste.artists[&4] - 4.0).abs() < 1e-9);
    assert!((taste.genres.values().sum::<f64>() - 1.0).abs() < 1e-9);

    let taste = build(
        &db,
        json!([entry("Favorite", 2, 0), entry("Other favorite", 1, 0)]),
    );
    assert!(!taste.artists.contains_key(&4));
    assert!(!taste.genres.contains_key(&3)); // jazz, only from the song played once
    assert_eq!(taste.heard, BTreeSet::from([1, 4])); // but no longer new
    assert_eq!(taste.songs.len(), 1);

    let recent = build(
        &db,
        json!([entry("Favorite", 5, 0), entry("Other favorite", 5, 365)]),
    );
    assert!(recent.artists[&1] > recent.artists[&4]);
    // Each play counts by its own age, not the latest one's.
    let mut returned = entry("Favorite", 2, 0);
    returned["playedAt"] = json!([600 * DAY_MS, 1000 * DAY_MS]);
    let mut steady = entry("Other favorite", 2, 0);
    steady["playedAt"] = json!([1000 * DAY_MS, 1000 * DAY_MS]);
    let taste = build(&db, json!([returned, steady]));
    assert!(taste.artists[&4] > taste.artists[&1]);
}

#[test]
fn relationship_ranking_specificity_discovery_and_hierarchy() {
    let db = fixture();
    let results = ranked(&db, &build(&db, json!([entry("Favorite", 20, 0)])), 1000);
    let position = |id| results.iter().position(|r| *r == id).unwrap_or(usize::MAX);
    assert!(position(2) < position(3)); // niche beats broad genre
    assert!(position(2) < position(1)); // discovery beats heavily played artist
    assert!(results.contains(&8)); // explicit child-genre edge
    assert!(!results.contains(&5)); // unrelated jazz artist
    assert_eq!(results.iter().collect::<BTreeSet<_>>().len(), results.len());
}

#[test]
fn combinations_diversity_rotation_and_empty_history() {
    let db = fixture();
    let taste = build(
        &db,
        json!([entry("Favorite", 4, 0), entry("Other favorite", 4, 0)]),
    );
    let one = ranked(&db, &taste, 1000);
    assert_eq!(one, ranked(&db, &taste, 1000));
    assert!(one[..3].contains(&9)); // both tastes at once
    assert_eq!(rotation(42, 1000), rotation(42, 1000));
    assert_ne!(rotation(42, 1000), rotation(42, 1001));
    assert!(ranked(&db, &build(&db, json!([])), 1000).is_empty());
}

#[test]
fn mixes_come_from_main_artists_and_shared_genres() {
    let db = fixture();
    let taste = build(
        &db,
        json!([
            entry("Favorite", 20, 0),
            entry("New broad", 10, 0),
            entry("Other favorite", 1, 0)
        ]),
    );
    let plans = plan(&db, &taste, 1000).unwrap();
    let titles = plans.iter().map(|p| p.title.as_str()).collect::<Vec<_>>();
    // Rock is the one genre two played artists share; the artist played once gets nothing.
    assert_eq!(
        titles,
        ["Discovery Mix", "Favorite Mix", "Rock Mix", "New broad Mix"]
    );
    assert!(plans[0].familiar.is_empty());
    let favorite = &plans[1];
    assert_eq!(favorite.familiar.len(), 2); // its own song and the related artist's
    assert!(favorite.new_artists.iter().all(|artist| artist.id != 1));
    // A genre mix looks only within its genre.
    let rock = rank(&db, &taste, &taste.genres, Some(2), 1000, 20).unwrap();
    let rock = rock.iter().map(|artist| artist.id).collect::<Vec<_>>();
    assert!(!rock.contains(&2) && rock.iter().any(|id| *id >= 10));
}

#[test]
fn unmatched_artists_can_use_existing_track_genres_without_inventing_links() {
    let db = fixture();
    let mut unknown = entry("Unknown", 4, 0);
    unknown["track"]["genres"] = json!(["shoe gaze", "unknown genre"]);
    let taste = build(&db, json!([unknown]));
    assert_eq!(taste.genres.len(), 1);
    assert!(taste.genres.contains_key(&1));
    assert!(taste.artists.is_empty());
}

#[test]
fn a_play_left_before_its_half_is_a_skip() {
    let song = |name: &str, times: &[u64]| {
        json!({"track":{"globalId":format!("tidal:{name}"),"provider":"tidal","artist":name,"artists":[],"genres":[],"durationSeconds":200},
            "playCount":times.len(),"lastPlayedAt":times.last(),"playedAt":times})
    };
    // Ten seconds of New jazz before each time Favorite plays through.
    let history = json!({"entries":[
        song("New jazz", &[DAY_MS, DAY_MS + 300_000, DAY_MS + 600_000]),
        song("Favorite", &[DAY_MS + 10_000, DAY_MS + 310_000, DAY_MS + 610_000]),
    ]});
    let taste = Taste::build(&fixture(), &history, &[], 2 * DAY_MS).unwrap();
    assert_eq!(taste.artists.keys().copied().collect::<Vec<_>>(), [1]);
    assert!(taste.heard.contains(&5), "tried, so never offered as new");
}

#[test]
fn a_new_artist_is_in_one_mix_only() {
    let db = fixture();
    let history = json!({"entries":[entry("Favorite",9,1), entry("Other favorite",8,1), entry("New broad",7,1)]});
    let taste = Taste::build(&db, &history, &[], 1000 * DAY_MS).unwrap();
    let mut met = BTreeSet::new();
    for plan in plan(&db, &taste, 1).unwrap() {
        for artist in plan.new_artists {
            assert!(met.insert(artist.id), "{} is in two mixes", artist.name);
        }
    }
    assert!(!met.is_empty());
}

#[test]
fn a_like_outweighs_a_few_plays_and_needs_none() {
    let db = fixture();
    let history = json!({"entries":[entry("Favorite", 10, 0), entry("Other favorite", 1, 0)]});
    let track = |name: &str| entry(name, 1, 0)["track"].clone();
    let taste = Taste::build(&db, &history, &[track("Other favorite"), track("New broad")], 1000 * DAY_MS).unwrap();
    // Played once, and never played: liking either is enough, and beats ten plays.
    assert!(taste.artists[&4] > taste.artists[&1]);
    assert!(taste.artists[&3] > taste.artists[&1]);
    assert_eq!(taste.songs.len(), 3, "a liked song that was played is still one song");
}

#[test]
fn a_playlists_suggestions_follow_its_songs_and_never_repeat_an_artist() {
    let db = fixture();
    let songs = [entry("Favorite", 1, 0)["track"].clone(), entry("New broad", 1, 0)["track"].clone()];
    let taste = Taste::of_songs(&db, &songs).unwrap();
    let ids = |page| suggested(&db, &taste, 1000, page).unwrap().iter().map(|artist| artist.id).collect::<Vec<_>>();
    let first = ids(0);
    assert_eq!(first, ids(0), "the same all day");
    assert!(first.contains(&1) && first.contains(&3), "its own artists are among them");
    assert!(first.iter().any(|id| *id != 1 && *id != 3), "and new ones");
    assert!(!first.contains(&5), "nothing from a genre it hasn't");
    assert!(ids(1).iter().all(|id| !first.contains(id)));
    assert!(suggested(&db, &Taste::of_songs(&db, &[]).unwrap(), 1000, 0).unwrap().is_empty());
}
