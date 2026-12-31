# Local mixes

AMBRA's Rust server makes the mixes in Home's "Made for you" row. It reads the
synchronized `ambra.listening-history.v1` state, weighs artists and genres by time
actually listened, follows explicit artist/genre relationships in bundled SQLite
metadata, and finds playable tracks through the existing music providers. Clients
only fetch and display the results. A mix opens like a service's mix, as a
read-only playlist that can be played, queued, duplicated, and downloaded.
The same engine suggests new songs at the bottom of each playlist.

There are no artist vectors, nearest-neighbor searches, precomputed neighbor
lists, collaborative filtering, user comparisons, machine learning, personalized
provider recommendation endpoints, or external recommendation services.

## Release data and licensing

The release snapshot was extracted on **2026-10-26**. Both sources permit
commercial use and redistribution under **CC0 1.0**, including paid app-store
builds. The application source license is independent of the metadata license.

* [Wikidata structured-data licensing](https://www.wikidata.org/wiki/Wikidata:Licensing):
  `P434` MusicBrainz artist IDs, `P136` explicit genre statements, English genre
  labels/aliases, `P279` subclass edges, and Spotify (`P1902`), TIDAL (`P4576`),
  and Qobuz numeric (`P11578`) artist IDs. Available English artist labels are
  retained as aliases; MusicBrainz canonical names avoid an expensive Wikidata
  label join for the complete artist set.
* [MusicBrainz data license](https://musicbrainz.org/doc/About/Data_License):
  only core `artist` and `artist_alias` tables from the
  [2026-10-24 core archive](https://data.metabrainz.org/pub/musicbrainz/data/fullexport/20261024-102842/mbdump.tar.bz2).
  Retained fields are stable artist IDs, names, aliases, and disambiguation
  comments. The extractor checks the archive's CC0 notice. It scans names and
  aliases across the core tables to detect collisions, but retains only the
  matching artist subset and collision flags needed by this subset.

MusicBrainz community tags, ratings, annotations, biographies, supplementary
exports, Last.fm data, listening events, recordings, releases, artwork, and audio
are **not** included. Provider metadata remains transient or in AMBRA's existing
private state/caches; it is never folded into the redistributable CC0 asset.

Measured release coverage:

| Item | Count |
| --- | ---: |
| Artists | 128,657 |
| Artist–MusicBrainz ID links | 134,058 |
| Artists enriched from MusicBrainz core | 128,590 |
| Genres | 3,549 |
| Artist–genre links | 183,408 |
| Normalized artist alias links | 245,079 |
| Ambiguous names blocked from name matching | 33,771 |
| Explicit genre hierarchy edges | 3,424 |
| Artist–provider ID links | 42,077 |

SQLite occupies **29,048,832 bytes** (27.70 MiB). The bundled gzip occupies
**15,933,748 bytes** (15.20 MiB). Together they occupy 44,982,580 bytes
(42.90 MiB), excluding the server's existing code. Coverage derives from real
source statements, not hand-selected artists. English genre labels and usable
artist identities are required; Wikidata's original extract contained 132,013
artist entities and 3,581 distinct genre entities before validation/filtering.

`server/assets/recommendations.sqlite.manifest.json` records exact sizes,
coverage, extraction dates, the pinned core archive, SQLite version, and SHA-256
digests. The same provenance is stored inside SQLite's `metadata` table.
`scripts/recommendations/sources.json.gz` is the sanitized CC0 build snapshot;
it is development input and is not embedded in the server.

## Reproduce or refresh the database

The generator uses Python's standard library during development/release
preparation. Python, Bun, Node.js, Wikidata, and MusicBrainz are not runtime
requirements for recommendations. Runtime SQLite is compiled into Rust through
`rusqlite`'s bundled feature.

From the repository root, rebuild completely offline:

```sh
python3 scripts/recommendations/build.py
python3 -m unittest discover -s scripts/recommendations -p 'test_*.py'
```

The checked-in snapshot produces the measured asset with Python 3.13 and SQLite
3.53.1. SQLite/zlib versions can affect binary layout/compression; provenance
records the SQLite version. The generator sorts records, fixes gzip timestamps,
checks foreign keys and integrity, and vacuums the database. Rebuilding twice in
the same toolchain produces identical bytes. A release validation also compares
an independently rebuilt full corpus with the committed asset.

To take a new snapshot, remove only the ignored extraction cache and run:

```sh
rm -rf scripts/recommendations/snapshots
python3 scripts/recommendations/build.py --fetch \
  --musicbrainz-dump https://data.metabrainz.org/pub/musicbrainz/data/fullexport/20261024-102842/mbdump.tar.bz2
```

Choose a newer dated official CC0 core archive when updating the dataset. The
argument is pinned rather than following a mutable `LATEST` URL. Extraction
checkpoints resume interrupted work; changing the core archive requires clearing
those checkpoints. Wikidata queries retrieve only the required relationships and
IDs. The MusicBrainz reader streams past area tables, reads artist and alias
tables, and stops immediately afterward. It does not download/process the rest
of the multi-gigabyte archive. Expect several hundred MB of decoded build input
and more build-time memory than the compact runtime database uses: global name
collision detection deliberately checks artists outside the retained genre set.

Review the regenerated source snapshot, manifest, coverage, and licenses before
committing all three release artifacts. No source download occurs during server
startup or application installation.

## Schema and packaging

`server/assets/recommendations-schema.sql` defines schema version 1:

* `artists`: compact integer Wikidata ID (the numeric part after `Q`), canonical
  name, and disambiguation.
* `artist_mbids`: 16-byte UUIDs linked to artists. Multiple explicit MusicBrainz
  IDs for one Wikidata artist are preserved. An ID shared by different artist
  entities is ambiguous and never resolves by ID alone.
* `artist_aliases` / `ambiguous_artist_names`: normalized names and explicit
  collision exclusions. Canonical names participate in the same lookup.
* `genres` / `genre_aliases`: Wikidata identifiers, labels, aliases, and measured
  artist frequencies.
* `artist_genres`: explicit artist–genre edges, indexed in both directions.
* `genre_parents`: explicit `P279` edges whose endpoints are both retained
  genres. Reverse edges have an index; self-edges are excluded.
* `artist_provider_ids`: stable catalog identities, indexed in both directions.
* `metadata`: licensing and build provenance.

Prepared statements and indexed lookups serve the graph. Ranking does not scan
the artist table per request. Compact UUIDs, integer Wikidata IDs, and normalized
alias tables avoid duplicated strings and unnecessary indexes.

Rust embeds the compressed asset and manifest using `include_bytes!` and
`include_str!`. Consequently standalone server binaries and
`cargo install --path server --locked` all contain exactly the same metadata.
On first useful Discover request, a blocking worker validates/decompresses the
asset into AMBRA's existing cache directory, keyed by its content digest. It
validates SHA-256 and schema version and opens SQLite **read-only** with
`query_only`, a 2 MiB page cache, and untrusted schema execution disabled. A
process-wide extraction lock prevents races between readers. Startup never waits
for extraction, ranking, or catalogs. Private listening state stays in its
existing server data directory; the recommendation database is immutable.

## Taste and mixes

Constants live beside the calculation they tune.

**Taste** (`taste.rs`) comes from listening history and liked songs:

1. A song played once and never again shapes nothing, unless it is liked. Its
   artists only stop counting as new. Other playlists and the saved library shape
   nothing either; their songs are just not offered as new ones.
2. A song's weight is the time it was heard. The history keeps when each play
   started, so a play ran until the next one started, at most the song's length. A
   play left before its half is a skip and counts for nothing, here and in rule 1.
   Each play is weighted by its own age: `0.35 + 0.65 / (1 + age_days / 45)`. Plays
   from before their times were kept count in full, at the 0.35 floor.
3. A liked song, one in the synchronized playlist with the ID `liked`, weighs as
   much as 20 full plays today on top of its listening, played or not. That does
   not fade.
4. Collaborative credits split a song's weight. An artist's weight is the sum. A
   name unique among retained artists counts even when MusicBrainz knows an
   unretained homonym; catalog resolution stays strict.
5. Each artist gives its genres `sqrt(weight / genre_count)`, so one artist cannot
   decide every genre. When no artist is identified, the track's own genre names
   stand in. The strongest 16 genres are kept and normalized.

**Mixes** (`mixes.rs`), at most nine a day:

* **Discovery Mix**: only new songs, from up to 24 artists ranked against the
  whole taste.
* **Artist mixes** for the four artists listened to longest: their most played
  songs, songs by related artists already played (genre cosine of at least 0.3),
  more of the artist's own songs, and up to 10 new artists ranked against the
  artist's genres.
* **Genre mixes** for up to four genres, by taste weight times specificity. Each
  needs two played artists, and is skipped when it shares over 60% of them with a
  genre already chosen.

A new artist is in one mix only; Discovery Mix chooses last. New songs come from the
five best known an artist has in the catalog, which is the order it lists them in.
A mix with fewer than eight songs is dropped. Versions of one song ("Song (2011
Remaster)", "Song - Live") count as the same song.

**Ranking** (`ranking.rs`) of new artists:

1. Explicit one-hop parent/child genres join at weight 0.20, at most 12 each.
2. Specificity multiplies contributions by `ln(1 + artist_count / genre_artist_count)`.
   Each further matching genre adds 0.18, up to four. The total is divided by the
   square root of the candidate's own genre count.
3. Artists already heard keep 15%. Artists with no known catalog ID keep 40%: they
   are mostly obscure and harder to look up safely. Names in a writing system the
   listener never plays keep 10%, rising with its share of listening. The score is
   divided by `1 + wikidata_number / 1,000,000`: better known artists were entered
   first, and it is the only sign of popularity in the CC0 data.
4. A stable integer mixer adds up to 25% daily rotation, different for each mix.
   Genres over 4,096 artists use a rotating indexed window.
5. Artists are picked greedily, divided by `1 + 0.60 * already_picked_from_genre`.

**Playlist suggestions** use a taste made of the playlist's own songs, each counting
the same; listening and likes play no part. A page is up to eight new artists ranked
against that taste and four of the playlist's own, with up to two new songs from each,
one of every artist first. Songs already played, saved, or in any playlist are left
out. The order holds for a UTC day, so pages do not repeat an artist.

## Catalog resolution, refresh, and failure behavior

`server/src/api/discover.rs` looks the planned artists up with existing catalog
search and metadata code, starting with the service listened to most. No new
streaming path or provider credentials reach the client.

Stable catalog IDs take precedence. Without IDs, both the local alias lookup and
the catalog result must be unambiguous: exact normalized canonical/alias names,
a nonempty catalog artist ID, and only one matching artist identity on the
search page. Names known to collide anywhere in the scanned MusicBrainz core
are rejected. Diacritics and word boundaries are preserved; there is no fuzzy
artist matching. Imported, unplayed tracks are used before searching a service.

Each generation spends at most **160 catalog searches**, **3** at a time, with
**8 tracks per page**, an eight-second lookup timeout, and a 180-second deadline.
Artist matches cache for 24 hours and negative results for 6. The cache holds at
most 512 matches. Provider failures back off exponentially from 60 seconds to 30
minutes; rate limits get at least 5 minutes. Stale matches can survive outages for
up to seven days.

Mixes are made once per UTC day, for the connected services. A play does not
remake them, so a mix never changes while it is being listened to. If a service
failed along the way they are tried again after an hour, and after a minute when
nothing could be made. The previous mixes stay up meanwhile. Sign-in and sign-out
clear matches and mixes. Everything is process-local: a server restart makes the
day's mixes again, from the history as it is then.

Playlist suggestions are looked up when asked for, through the same match cache and
limits, and a page stops after 30 seconds with what it has. Clients keep at least ten
songs ready beyond the five they show, so a refresh does not wait for a lookup.

Clients poll every two seconds while mixes are being made. Opening a mix that is
not ready waits up to 45 seconds for it.

## API and privacy

* `GET /api/recommendations/mixes`: `mixes` (`id`, `title`, `detail`,
  `albumImageUrls`), `status`, and optional `refreshAfterMs`.
* `GET /api/recommendations/mixes/{id}`: the mix's songs. Songs from history are
  the client's own saved tracks; new ones use the provider track contract.
* `POST /api/recommendations/playlist` with the playlist's `songs` and a `page` from
  0: `songs` to suggest, and `more`, whether to ask for the next page.

Statuses are `loading`, `ready`, `insufficientHistory`, `noProviders`, `noMatches`,
`providerUnavailable`, `databaseUnavailable`, and `stateUnavailable`. Responses
use `Cache-Control: no-store` for the list and stay inside the existing
access-policy/CORS middleware.

The taste profile, ranking, SQLite database, and synchronized history remain on
the listener's AMBRA server, whether local or remote from the desktop. Ordinary
catalog searches reveal selected artist names to the connected music provider;
no history, play counts, taste weights, genre profile, or user comparisons are
uploaded. There is no centralized account, analytics, telemetry, recommendation
service, recurring license fee, or runtime Wikidata/MusicBrainz request.

## Validation and limitations

Rust tests cover the database, identity matching, taste weights, songs played
once, likes, ranking, mix planning, playlist suggestions, provider matching, caches, outages, lookup budgets,
sign-out races, and synchronized history becoming mixes. Frontend tests cover API
conversion/media rebasing, cancellation, Home row order, loading/empty states,
opening a mix, reconnects, and stale responses.

Wikidata genre coverage is incomplete and culturally uneven. Some genres lack
English labels. Sparse, ambiguous, or missing metadata can produce fewer than
a full set of mixes. Global MusicBrainz collision checks can reject
legitimate alternate identities conservatively. Catalog search covers only its
first eight tracks; services may contain homonyms absent from both source data
and that page. Stable provider IDs reduce this uncertainty but are incomplete,
especially for Qobuz. Market rights and catalog availability can change after a
match was cached. Pausing a song looks like hearing it, and two sessions playing at
once cut each other's plays short.

Automated provider tests exercise the real adapter and matching/caching boundary
with fixture transport outcomes. Live, authenticated provider playback still
requires account-specific manual validation; tests never read personal service
credentials or require paid API access.

## Implementation files

* Server integration: `server/src/main.rs`, `server/src/api.rs`,
  `server/src/user_state.rs`, `server/Cargo.toml`, `server/Cargo.lock`.
* Engine: `server/src/recommendations/{mod,database,taste,ranking,mixes,tests}.rs`.
  Catalog/background adapter: `server/src/api/discover.rs` and
  `server/src/api/discover/tests.rs`.
* Bundled data: `server/assets/README.md`, `recommendations-schema.sql`,
  `recommendations.sqlite.gz`, `recommendations.sqlite.manifest.json`.
* Release pipeline: `scripts/recommendations/{build.py,test_build.py,sources.json.gz,.gitignore}`.
* Desktop: `desktop/src/api/server.ts`, `desktop/src/hooks/useDiscover.ts`,
  `desktop/src/components/HomeView.tsx`, `desktop/src/components/TrackPlaybackMenu.tsx`,
  `desktop/tests/discoverApi.test.ts`, `desktop/tests/discoverHome.test.tsx`,
  `desktop/package.json`, `desktop/bun.lock`. Existing Home CSS is reused.
* Documentation: `README.md` and this document.
