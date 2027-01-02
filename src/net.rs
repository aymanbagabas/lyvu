//! Lyrics, song, and artist details from web sources.
//!
//! - Lyrics: LRCLIB.
//! - Song and artist facts: Wikidata. MusicBrainz fills the gaps later, in
//!   the background, because it is slow and often busy.
//! - Stories and biographies: Wikipedia, through the Wikidata site links.
//! - Album artwork: the iTunes Search API.
//! - Artist photos: Wikidata (P18), then Deezer.
//! - Genius, when `LYVU_GENIUS_TOKEN` is set: the "About" text of the song
//!   and the artist, and the song details that the other sources do not have.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use icu_casemap::CaseMapper;
use icu_normalizer::properties::CanonicalCombiningClassMap;
use icu_normalizer::{ComposingNormalizerBorrowed, DecomposingNormalizerBorrowed};
use icu_properties::CodePointMapData;
use icu_properties::props::GeneralCategory;
use icu_segmenter::WordSegmenter;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::lrc::Lyrics;

const USER_AGENT: &str = concat!(
    "lyvu/",
    env!("CARGO_PKG_VERSION"),
    " ( https://github.com/aymanbagabas/lyvu )"
);

/// The track that the details are for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub duration: Option<Duration>,
}

/// A block of text in the song or artist view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Block {
    Heading(String),
    Field(&'static str, String),
    Text(String),
    Source(String),
}

pub type Doc = Vec<Block>;

/// The field names, so that a cached document gets the same names.
const FIELDS: [&str; 17] = [
    "Artist",
    "Featuring",
    "Album",
    "Released",
    "Length",
    "Lyricist",
    "Composer",
    "Writer",
    "Producer",
    "Genre",
    "Label",
    "Type",
    "Born",
    "Formed",
    "Died",
    "Ended",
    "From",
];

/// A [`Block`] as the cache keeps it, with an owned field name.
#[derive(Deserialize)]
enum CachedBlock {
    Heading(String),
    Field(String, String),
    Text(String),
    Source(String),
}

impl<'de> Deserialize<'de> for Block {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        Ok(match CachedBlock::deserialize(d)? {
            CachedBlock::Heading(t) => Block::Heading(t),
            CachedBlock::Field(name, value) => {
                let name = FIELDS
                    .iter()
                    .find(|f| **f == name)
                    .copied()
                    // A name from a newer version of Lyvu. It is small and rare.
                    .unwrap_or_else(|| Box::leak(name.into_boxed_str()));
                Block::Field(name, value)
            }
            CachedBlock::Text(t) => Block::Text(t),
            CachedBlock::Source(u) => Block::Source(u),
        })
    }
}

/// The note in a document when a source failed.
const PARTIAL: &str = "Some details did not load. Press R to try again.";

/// Tells if a source failed while the document was made, so that the
/// document must not go in the cache.
pub fn is_partial(doc: &Doc) -> bool {
    doc.iter()
        .any(|b| matches!(b, Block::Text(t) if t == PARTIAL))
}

/// Tells if a document has facts, and not only a "not found" message.
pub fn has_facts(doc: &Doc) -> bool {
    doc.iter().any(|b| matches!(b, Block::Field(..)))
}
type Result<T> = std::result::Result<T, String>;

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .user_agent(USER_AGENT)
            .timeout_global(Some(Duration::from_secs(15)))
            .http_status_as_error(false)
            .build()
            .into()
    })
}

/// Returns `None` for a 404 response.
fn get_json(url: &str, query: &[(&str, &str)]) -> Result<Option<Value>> {
    get_json_with(url, query, &[])
}

fn get_json_with(
    url: &str,
    query: &[(&str, &str)],
    headers: &[(&str, &str)],
) -> Result<Option<Value>> {
    let mut req = agent().get(url);
    for (k, v) in query {
        req = req.query(*k, *v);
    }
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let mut resp = req.call().map_err(|e| e.to_string())?;
    match resp.status().as_u16() {
        200 => resp
            .body_mut()
            .read_json()
            .map(Some)
            .map_err(|e| e.to_string()),
        404 => Ok(None),
        code => Err(format!("{url} returned HTTP {code}")),
    }
}

// -- Lyrics -----------------------------------------------------------------

/// Finds the lyrics with the most timing for the track: word times, then
/// line times, then plain text.
pub fn lyrics(track: &Track) -> Result<Option<Lyrics>> {
    let mut exact = None;
    let secs = track.duration.map(|d| d.as_secs().to_string());
    if let (Some(album), Some(secs)) = (&track.album, &secs) {
        let q = [
            ("track_name", track.title.as_str()),
            ("artist_name", track.artist.as_str()),
            ("album_name", album.as_str()),
            ("duration", secs.as_str()),
        ];
        exact = get_json("https://lrclib.net/api/get", &q)?.and_then(|r| from_lrclib(&r));
        if exact.as_ref().is_some_and(Lyrics::has_words) {
            return Ok(exact);
        }
    }

    // Other records of the same recording, such as one from a compilation,
    // can have word times.
    let title = clean_title(&track.title);
    // Without an artist, search all fields for the title.
    let q: &[(&str, &str)] = if track.artist.is_empty() {
        &[("q", title.as_str())]
    } else {
        &[
            ("track_name", title.as_str()),
            ("artist_name", track.artist.as_str()),
        ]
    };
    let found = match get_json("https://lrclib.net/api/search", q) {
        Ok(Some(Value::Array(found))) => found,
        Ok(_) => Vec::new(),
        // The exact record is enough when the search fails.
        Err(_) if exact.is_some() => Vec::new(),
        Err(e) => return Err(e),
    };
    let fits = |rec: &&Value| match (track.duration, rec["duration"].as_f64()) {
        (Some(d), Some(r)) => (d.as_secs_f64() - r).abs() <= 2.0,
        _ => true,
    };
    let rank = |l: &Lyrics| match (l.synced, l.has_words()) {
        (true, true) => 2,
        (true, false) => 1,
        _ => 0,
    };
    // The first of equal ranks wins, so the exact record wins a tie.
    let best = exact
        .into_iter()
        .chain(found.iter().filter(fits).filter_map(from_lrclib))
        .fold(None::<Lyrics>, |best, l| match best {
            Some(b) if rank(&b) >= rank(&l) => Some(b),
            _ => Some(l),
        });
    Ok(best)
}

fn from_lrclib(rec: &Value) -> Option<Lyrics> {
    let mut l = lrclib_lyrics(rec)?;
    l.link = rec["id"]
        .as_u64()
        .map(|id| format!("https://lrclib.net/tracks/{id}"));
    Some(l)
}

fn lrclib_lyrics(rec: &Value) -> Option<Lyrics> {
    let source = match rec["id"].as_u64() {
        Some(id) => format!("LRCLIB #{id}"),
        None => "LRCLIB".to_owned(),
    };
    if rec["instrumental"].as_bool() == Some(true) {
        return Some(Lyrics::plain("♪ Instrumental ♪", source));
    }
    if rec["hasWordSync"].as_bool() == Some(true)
        && let Some(l) = rec["lyricsfile"]
            .as_str()
            .and_then(|s| Lyrics::lyricsfile(s, source.clone()))
    {
        return Some(l);
    }
    if let Some(l) = rec["syncedLyrics"]
        .as_str()
        .and_then(|s| Lyrics::synced(s, source.clone()))
    {
        return Some(l);
    }
    rec["plainLyrics"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(|s| Lyrics::plain(s, source))
}

// -- Song -------------------------------------------------------------------

/// Instance types of an item that is a song and not a release of it: a
/// song, a single, a musical work, an audio track, and an audio recording.
/// An album with the title of the song is not the song.
const SONG_TYPES: [&str; 5] = ["Q7366", "Q134556", "Q105543609", "Q7302866", "Q3302947"];
/// Instance types of an album. A song is "part of" (P361) its album, but
/// "part of" can also point to a medley or a series.
const ALBUM_TYPES: [&str; 5] = ["Q482994", "Q208569", "Q209939", "Q222910", "Q169930"];

/// Keeps the song items and not an album with the title of the song.
/// Wikidata keeps the song and its singles as separate items. The song with
/// a Wikipedia article comes first. The others fill the facts that it does
/// not have.
fn songs<'a>(items: impl IntoIterator<Item = &'a Value>) -> Vec<&'a Value> {
    let mut items: Vec<&Value> = items
        .into_iter()
        .filter(|e| {
            ids(e, "P31")
                .iter()
                .any(|t| SONG_TYPES.contains(&t.as_str()))
        })
        .collect();
    items.sort_by_key(|e| enwiki(e).is_none());
    items
}

/// The properties of a song item that `song_doc` reads.
const SONG_PROPS: &str = "labels|aliases|descriptions|claims|sitelinks";

/// Makes the song document. The Wikidata item from the IDs of the track
/// (`qid`) joins the items of the title search when the search misses it.
pub fn song(track: &Track, qid: Option<&str>) -> Result<Doc> {
    let title = clean_title(&track.title);
    let artist = match first_artist(&track.artist) {
        "" => None,
        name => find_artist(name)?,
    };
    let filter = match &artist {
        Some(a) => format!("haswbstatement:P175={}", text(&a["id"])),
        None => format!(
            "haswbstatement:{}",
            SONG_TYPES.map(|t| format!("P31={t}")).join("|")
        ),
    };
    let hits = search(&format!("{filter} \"{}\"", unquote(&title)), 10)?;
    let found = entities(&hits, SONG_PROPS)?;
    let artist_lower = track.artist.to_lowercase();
    let items =
        best_title(
            songs(hits.iter().filter_map(|id| found.get(id)).filter(|e| {
                artist.is_some() || description(e).to_lowercase().contains(&artist_lower)
            }))
            .into_iter(),
            |e| {
                let secs = seconds(e, "P2047").map(|d| d.as_secs_f64());
                Some((titled(e, &title)?, far(track, secs)))
            },
        );
    // The search also finds the single items of the song, with more facts,
    // so the linked item joins them. A failed lookup keeps the search.
    let linked = match qid.filter(|q| !items.iter().any(|e| e["id"] == *q)) {
        Some(q) => match entities(&[q.to_owned()], SONG_PROPS) {
            Ok(found) => found,
            Err(e) if items.is_empty() => return Err(e),
            Err(_) => HashMap::new(),
        },
        None => HashMap::new(),
    };
    let items = songs(qid.and_then(|q| linked.get(q)).into_iter().chain(items));
    if items.is_empty() {
        return Ok(vec![Block::Text(
            "Wikidata has no song with this title and artist.".into(),
        )]);
    }
    song_doc(track, &items)
}

/// The song document of the song items of one song. The first item is the
/// main one.
fn song_doc(track: &Track, items: &[&Value]) -> Result<Doc> {
    let main = items[0];
    let claim = |p: &str| {
        items
            .iter()
            .map(|e| ids(e, p))
            .find(|v| !v.is_empty())
            .unwrap_or_default()
    };

    let parts: Vec<String> = dedup(items.iter().flat_map(|e| ids(e, "P361")).collect());
    let albums = entities(&parts, "labels|claims")?;
    let player_album = track.album.as_deref().map(clean_title);
    let mut albums: Vec<&Value> = parts
        .iter()
        .filter_map(|id| albums.get(id))
        .filter(|e| {
            ids(e, "P31")
                .iter()
                .any(|t| ALBUM_TYPES.contains(&t.as_str()))
        })
        .collect();
    albums.sort_by_key(|e| !player_album.as_deref().is_some_and(|a| same(&label(e), a)));

    let fields = [
        ("Artist", claim("P175")),
        ("Lyricist", claim("P676")),
        ("Composer", claim("P86")),
        ("Producer", claim("P162")),
        ("Genre", claim("P136")),
        ("Label", claim("P264")),
    ];
    let names = labels(&dedup(fields.iter().flat_map(|(_, v)| v.clone()).collect()))?;
    let join = |ids: &[String]| {
        let v = ids
            .iter()
            .filter_map(|id| names.get(id))
            .cloned()
            .collect::<Vec<_>>();
        dedup(v).into_iter().take(6).collect::<Vec<_>>().join(", ")
    };

    let mut doc = Vec::new();
    if let Some(d) = items.iter().map(|e| description(e)).find(|d| !d.is_empty()) {
        doc.push(Block::Text(d));
    }
    let (artist_field, people) = fields.split_at(1);
    push(&mut doc, "Artist", join(&artist_field[0].1));
    if let Some(album) = albums.first() {
        let year = date(album, "P577").map(|d| format!(" ({})", year(&d).to_owned()));
        push(
            &mut doc,
            "Album",
            format!("{}{}", label(album), year.unwrap_or_default()),
        );
    }
    if let Some(d) = earliest(items.iter().filter_map(|e| date(e, "P577"))) {
        push(&mut doc, "Released", d);
    }
    if let Some(len) = items.iter().find_map(|e| seconds(e, "P2047")) {
        push(&mut doc, "Length", clock(len));
    }
    for (name, v) in people {
        push(&mut doc, name, join(v));
    }

    let page = items.iter().find_map(|e| enwiki(e));
    match page.map(|p| wikipedia(&p)) {
        Some(Ok(Some((story, url)))) => {
            doc.push(Block::Heading(STORY.into()));
            doc.push(Block::Text(story));
            doc.push(Block::Source(url));
        }
        Some(Err(_)) => doc.push(Block::Text(PARTIAL.into())),
        _ => {}
    }
    doc.push(Block::Source(wikidata_url(main)));
    Ok(doc)
}

// -- Artist -----------------------------------------------------------------

/// Returns `None` when Wikidata has no music artist with this name.
pub fn artist(name: &str) -> Result<Option<Doc>> {
    let Some(a) = find_artist(name)? else {
        return Ok(None);
    };
    let person = ids(&a, "P31").iter().any(|t| t == "Q5");
    let members: Vec<(String, String)> = claims(&a, "P527")
        .map(|c| {
            let q = |p: &str| {
                c["qualifiers"][p][0]["datavalue"]["value"]["time"]
                    .as_str()
                    .map(|t| year(t.trim_start_matches('+')).to_owned())
            };
            let years = match (q("P580"), q("P582")) {
                (Some(b), Some(e)) => format!(" ({b}–{e})"),
                (Some(b), None) => format!(" ({b}–)"),
                _ => String::new(),
            };
            (text(&c["mainsnak"]["datavalue"]["value"]["id"]), years)
        })
        .collect();
    let (born, place, ended) = if person {
        ("P569", "P19", "P570")
    } else {
        ("P571", "P740", "P576")
    };
    let mut wanted = ids(&a, "P31");
    for p in [place, "P495", "P27", "P136", "P264"] {
        wanted.extend(ids(&a, p));
    }
    wanted.extend(members.iter().map(|(id, _)| id.clone()));
    let names = labels(&dedup(wanted))?;
    let join = |p: &str, n: usize| {
        let v = ids(&a, p)
            .iter()
            .filter_map(|id| names.get(id))
            .cloned()
            .collect::<Vec<_>>();
        dedup(v).into_iter().take(n).collect::<Vec<_>>().join(", ")
    };

    let mut doc = Vec::new();
    let d = description(&a);
    if !d.is_empty() {
        doc.push(Block::Text(d));
    }
    push(
        &mut doc,
        "Type",
        if person {
            "Person".into()
        } else {
            join("P31", 1)
        },
    );
    let start = [date(&a, born).unwrap_or_default(), join(place, 1)];
    let start = start
        .iter()
        .filter(|s| !s.is_empty())
        .cloned()
        .collect::<Vec<_>>();
    push(
        &mut doc,
        if person { "Born" } else { "Formed" },
        start.join(", "),
    );
    if let Some(end) = date(&a, ended) {
        push(&mut doc, if person { "Died" } else { "Ended" }, end);
    }
    let country = join("P495", 2);
    push(
        &mut doc,
        "From",
        if country.is_empty() {
            join("P27", 2)
        } else {
            country
        },
    );
    push(&mut doc, "Genre", join("P136", 6));
    push(&mut doc, "Label", join("P264", 4));

    if !members.is_empty() {
        doc.push(Block::Heading("Members".into()));
        doc.extend(
            members.iter().filter_map(|(id, years)| {
                names.get(id).map(|n| Block::Text(format!("• {n}{years}")))
            }),
        );
    }

    if let Some((bio, url)) = enwiki(&a).map(|p| wikipedia(&p)).transpose()?.flatten() {
        doc.push(Block::Heading(BIOGRAPHY.into()));
        doc.push(Block::Text(bio));
        doc.push(Block::Source(url));
    }
    doc.push(Block::Source(wikidata_url(&a)));
    Ok(Some(doc))
}

/// Finds the item of a music artist: an item with a MusicBrainz artist ID
/// (P434), whose English label or alias is the name.
fn find_artist(name: &str) -> Result<Option<Value>> {
    let hits = search(&format!("haswbstatement:P434 \"{}\"", unquote(name)), 5)?;
    let found = entities(&hits, "labels|aliases")?;
    let hit = hits
        .iter()
        .find(|id| found.get(*id).is_some_and(|e| named(e, name)));
    let Some(id) = hit else {
        return Ok(None);
    };
    let mut full = entities(
        std::slice::from_ref(id),
        "labels|descriptions|claims|sitelinks",
    )?;
    Ok(full.remove(id))
}

// -- Artwork ----------------------------------------------------------------

/// The largest image that Lyvu downloads, in bytes.
const MAX_IMAGE: u64 = 10 << 20;

/// The hits in `hits` whose first artist is that of the track, and whose
/// title fits the track best (see [`title_score`]). Of equal titles, a hit
/// with a length near the track length wins, and then a hit on the album of
/// the track comes first. `fields` gives the title, the artist, the length
/// in seconds, and the album of a hit.
fn same_track<'a>(
    track: &Track,
    hits: &'a Value,
    fields: impl Fn(&Value) -> (&Value, &Value, Option<f64>, &Value),
) -> Vec<&'a Value> {
    let want_artist = first_artist(&track.artist);
    let mut best = best_title(
        hits.as_array().into_iter().flatten().filter(|r| {
            want_artist.is_empty() || same(first_artist(&text(fields(r).1)), want_artist)
        }),
        |r| {
            let (title, _, secs, _) = fields(r);
            let (score, off) = (title_score(&text(title), &track.title)?, far(track, secs));
            // Other words and another length tell another recording, such
            // as `Bésame Mucho (En Vivo)`.
            (score == 0 || !off).then_some((score, off))
        },
    );
    let album = track.album.as_deref().map(clean_title);
    best.sort_by_key(|r| {
        !album
            .as_deref()
            .is_some_and(|a| same(&clean_title(&text(fields(r).3)), a))
    });
    best
}

/// Tells if the length of a hit, in seconds, is far from the track length,
/// as for a live recording or a radio edit. An unknown length is not far.
fn far(track: &Track, secs: Option<f64>) -> bool {
    match (track.duration, secs) {
        (Some(d), Some(s)) => (d.as_secs_f64() - s).abs() > 10.0,
        _ => false,
    }
}

/// Tells if both lengths are known and the hit is not [`far`]. An ID must
/// pass this, because it skips the title check of a search.
fn near(track: &Track, secs: Option<f64>) -> bool {
    track.duration.is_some() && secs.is_some() && !far(track, secs)
}

/// Finds the cover of the track with the iTunes Search API. A hit counts
/// only when its title and its first artist are those of the track (see
/// [`same_track`]).
pub fn artwork_url(track: &Track) -> Result<Option<String>> {
    let title = clean_title(&track.title);
    let term = format!("{} {title}", first_artist(&track.artist));
    let query = [("term", term.trim()), ("entity", "song"), ("limit", "10")];
    let found = get_json("https://itunes.apple.com/search", &query)?.unwrap_or_default();
    let hits = same_track(track, &found["results"], |r| {
        let secs = r["trackTimeMillis"].as_f64().map(|ms| ms / 1000.0);
        (
            &r["trackName"],
            &r["artistName"],
            secs,
            &r["collectionName"],
        )
    });
    // The address gives the size, and the service makes other sizes.
    Ok(hits
        .first()
        .and_then(|r| r["artworkUrl100"].as_str())
        .map(|url| url.replace("100x100", "300x300")))
}

/// Finds the cover of the track on Deezer: by the Deezer ID or an ISRC of
/// the track (`ids`), else with a track search. A hit of the search counts
/// only when its title and its first artist are those of the track.
pub fn deezer_cover(track: &Track, ids: Option<&Ids>) -> Result<Option<String>> {
    let (deezer, isrcs) = ids.map_or((None, &[][..]), |i| (i.deezer.clone(), &i.isrcs[..]));
    let keys = deezer
        .into_iter()
        .chain(isrcs.iter().map(|c| format!("isrc:{c}")));
    for key in keys {
        // A failed lookup leaves the turn to the search. An ID can point to
        // another edit of the song, so the length must fit too.
        let found = get_json(&format!("https://api.deezer.com/track/{key}"), &[]);
        let hit = found
            .ok()
            .flatten()
            .filter(|h| near(track, h["duration"].as_f64()));
        if let Some(url) = hit.as_ref().and_then(deezer_album_cover) {
            return Ok(Some(url));
        }
    }
    let artist = first_artist(&track.artist).replace('"', "");
    let title = clean_title(&track.title).replace('"', "");
    let q = format!("artist:\"{artist}\" track:\"{title}\"");
    let query = [("q", q.as_str()), ("limit", "10")];
    let found = get_json("https://api.deezer.com/search/track", &query)?;
    Ok(found.and_then(|f| deezer_cover_pick(&f, track)))
}

/// The first album cover of the hits of the track. For an album without a
/// cover, Deezer gives an address with an empty hash, such as
/// `/images/cover//1000x1000-...`.
fn deezer_cover_pick(found: &Value, track: &Track) -> Option<String> {
    let hits = same_track(track, &found["data"], |r| {
        let secs = r["duration"].as_f64();
        (
            &r["title"],
            &r["artist"]["name"],
            secs,
            &r["album"]["title"],
        )
    });
    hits.into_iter().find_map(deezer_album_cover)
}

fn deezer_album_cover(hit: &Value) -> Option<String> {
    ["cover_xl", "cover_big"]
        .iter()
        .filter_map(|k| hit["album"][*k].as_str())
        .find(|url| !url.contains("/cover//"))
        .map(str::to_owned)
}

/// Finds a photo of the artist in Wikidata (P18), as an address on
/// Wikimedia Commons.
pub fn wikidata_photo(artist: &str) -> Result<Option<String>> {
    let first = first_artist(artist);
    let mut found = find_artist(artist)?;
    if found.is_none() && first != artist {
        found = find_artist(first)?;
    }
    // A statement with the preferred rank comes first.
    let file = found.as_ref().and_then(|a| {
        claims(a, "P18")
            .min_by_key(|c| c["rank"] != "preferred")
            .and_then(|c| c["mainsnak"]["datavalue"]["value"].as_str())
            .map(str::to_owned)
    });
    Ok(file.map(|f| {
        let name: String = f
            .replace(' ', "_")
            .bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    (b as char).to_string()
                }
                _ => format!("%{b:02X}"),
            })
            .collect();
        format!("https://commons.wikimedia.org/wiki/Special:FilePath/{name}?width=500")
    }))
}

/// Finds a photo of the artist on Deezer.
pub fn deezer_photo(artist: &str) -> Result<Option<String>> {
    let first = first_artist(artist);
    let names = if first == artist {
        vec![artist]
    } else {
        vec![artist, first]
    };
    for name in names {
        let query = [("q", name), ("limit", "5")];
        let found = get_json("https://api.deezer.com/search/artist", &query)?;
        if let Some(url) = found.and_then(|f| deezer_pick(&f, name)) {
            return Ok(Some(url));
        }
    }
    Ok(None)
}

/// The photo of the first artist with the name in a Deezer search. For an
/// artist without a photo, Deezer gives a picture address with an empty
/// hash, such as `/images/artist//500x500-...`.
fn deezer_pick(found: &Value, name: &str) -> Option<String> {
    let hit = found["data"]
        .as_array()?
        .iter()
        .find(|a| same(&text(&a["name"]), name))?;
    ["picture_big", "picture_xl"]
        .iter()
        .filter_map(|k| hit[*k].as_str())
        .find(|url| !url.contains("/artist//"))
        .map(str::to_owned)
}

pub fn download(url: &str) -> Result<Vec<u8>> {
    let mut resp = agent().get(url).call().map_err(|e| e.to_string())?;
    match resp.status().as_u16() {
        200 => resp
            .body_mut()
            .with_config()
            .limit(MAX_IMAGE)
            .read_to_vec()
            .map_err(|e| e.to_string()),
        code => Err(format!("{url} returned HTTP {code}")),
    }
}

// -- Wikidata ---------------------------------------------------------------

const WIKIDATA: &str = "https://www.wikidata.org/w/api.php";

/// Returns the item IDs that a Wikidata full-text search finds, best first.
fn search(query: &str, limit: usize) -> Result<Vec<String>> {
    let limit = limit.to_string();
    let found = get_json(
        WIKIDATA,
        &[
            ("action", "query"),
            ("list", "search"),
            ("srsearch", query),
            ("srnamespace", "0"),
            ("srlimit", &limit),
            ("format", "json"),
        ],
    )?
    .unwrap_or_default();
    Ok(found["query"]["search"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| text(&r["title"]))
        .collect())
}

/// Gets items by ID, with the English Wikipedia site link. Wikidata keeps
/// most names in the "mul" language, and English names only when they are
/// different.
fn entities(ids: &[String], props: &str) -> Result<HashMap<String, Value>> {
    let mut out = HashMap::new();
    for chunk in ids.chunks(50) {
        let joined = chunk.join("|");
        let found = get_json(
            WIKIDATA,
            &[
                ("action", "wbgetentities"),
                ("ids", &joined),
                ("props", props),
                ("languages", "en|mul"),
                ("sitefilter", "enwiki"),
                ("format", "json"),
            ],
        )?
        .unwrap_or_default();
        if let Some(Value::Object(map)) = found.get("entities") {
            out.extend(map.clone());
        }
    }
    Ok(out)
}

/// Returns the English labels of items, by ID.
fn labels(ids: &[String]) -> Result<HashMap<String, String>> {
    Ok(entities(ids, "labels")?
        .into_iter()
        .map(|(id, e)| (id, label(&e)))
        .filter(|(_, l)| !l.is_empty())
        .collect())
}

/// The statements of a property, without the deprecated ones.
fn claims<'a>(e: &'a Value, p: &str) -> impl Iterator<Item = &'a Value> {
    e["claims"][p]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["rank"] != "deprecated")
}

/// The item IDs that a property points to.
fn ids(e: &Value, p: &str) -> Vec<String> {
    claims(e, p)
        .filter_map(|c| c["mainsnak"]["datavalue"]["value"]["id"].as_str())
        .map(str::to_owned)
        .collect()
}

/// The earliest date of a property, as precise as Wikidata knows it.
fn date(e: &Value, p: &str) -> Option<String> {
    earliest(claims(e, p).filter_map(|c| {
        let v = &c["mainsnak"]["datavalue"]["value"];
        let t = v["time"].as_str()?.strip_prefix('+')?;
        let len = match v["precision"].as_u64()? {
            11.. => 10,
            10 => 7,
            9 => 4,
            _ => return None,
        };
        t.get(..len).map(str::to_owned)
    }))
}

/// The earliest year, and the most precise date in that year. A bare `1975`
/// often stands next to `1975-10-31`.
fn earliest(dates: impl Iterator<Item = String>) -> Option<String> {
    dates.min_by(|a, b| year(a).cmp(year(b)).then(b.len().cmp(&a.len())))
}

/// A duration property in seconds.
fn seconds(e: &Value, p: &str) -> Option<Duration> {
    claims(e, p).find_map(|c| {
        let v = &c["mainsnak"]["datavalue"]["value"];
        if !v["unit"].as_str()?.ends_with("/Q11574") {
            return None;
        }
        let s: f64 = v["amount"].as_str()?.parse().ok()?;
        Some(Duration::from_secs_f64(s))
    })
}

fn label(e: &Value) -> String {
    let l = &e["labels"];
    text(if l["en"].is_null() {
        &l["mul"]["value"]
    } else {
        &l["en"]["value"]
    })
}

/// The label and the aliases of the item.
fn names(e: &Value) -> impl Iterator<Item = String> + '_ {
    let aliases = ["en", "mul"]
        .iter()
        .flat_map(|lang| e["aliases"][lang].as_array().into_iter().flatten())
        .map(|a| text(&a["value"]));
    std::iter::once(label(e)).chain(aliases)
}

/// Tells if a label or an alias of the item is the name.
fn named(e: &Value, name: &str) -> bool {
    names(e).any(|n| same(&n, name))
}

/// The best [`title_score`] of the label and the aliases of the item.
fn titled(e: &Value, title: &str) -> Option<usize> {
    names(e).filter_map(|n| title_score(&n, title)).min()
}

fn description(e: &Value) -> String {
    text(&e["descriptions"]["en"]["value"])
}

fn enwiki(e: &Value) -> Option<String> {
    e["sitelinks"]["enwiki"]["title"]
        .as_str()
        .map(str::to_owned)
}

fn wikidata_url(e: &Value) -> String {
    format!("https://www.wikidata.org/wiki/{}", text(&e["id"]))
}

// -- Wikipedia --------------------------------------------------------------

/// Returns the summary of an English Wikipedia page and its address.
fn wikipedia(title: &str) -> Result<Option<(String, String)>> {
    let page = title.replace(' ', "_");
    let Some(summary) = get_json(
        &format!("https://en.wikipedia.org/api/rest_v1/page/summary/{page}"),
        &[],
    )?
    else {
        return Ok(None);
    };
    let extract = text(&summary["extract"]);
    let link = summary["content_urls"]["desktop"]["page"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("https://en.wikipedia.org/wiki/{page}"));
    Ok((!extract.is_empty()).then_some((extract, link)))
}

// -- MusicBrainz ------------------------------------------------------------

/// Details from MusicBrainz that fill the gaps of a Wikidata document.
#[derive(Default)]
struct Extra {
    fields: Vec<(&'static str, String)>,
    /// The name of each member, and the text to show for the member.
    members: Vec<(String, String)>,
    /// The story or biography, with the address of the page.
    story: Option<(String, String)>,
    source: String,
}

impl Extra {
    fn field(&mut self, name: &'static str, value: String) {
        if !value.is_empty() {
            self.fields.push((name, value));
        }
    }
}

/// The IDs of a track in other sources, found through its MusicBrainz
/// recording. The next load of the track follows them in place of a title
/// search.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Ids {
    pub recording: String,
    /// The length of the recording, in seconds.
    pub length: f64,
    pub work: Option<String>,
    pub wikidata: Option<String>,
    pub isrcs: Vec<String>,
    pub deezer: Option<String>,
    /// The Genius page that the recording links to. The page of the work
    /// is that of the original song, which is wrong for a cover.
    pub genius: Option<String>,
}

impl Ids {
    /// Tells if the IDs fit the track. The cache key has only the artist and
    /// the title, so another recording, such as a live one, has the IDs too.
    pub fn fits(&self, track: &Track) -> bool {
        near(track, Some(self.length))
    }
}

/// What `song_more` found.
pub struct More {
    /// The document, or `None` when MusicBrainz adds nothing.
    pub doc: Option<Doc>,
    /// `false` when a later lookup failed: the document then has only the
    /// details that loaded, and a cached document with all the details must
    /// stay.
    pub all: bool,
    /// `None` when a MusicBrainz lookup failed, so the cached IDs stay.
    /// Else the IDs of the track, or `None` when no recording fits.
    pub ids: Option<Option<Ids>>,
}

/// Adds the MusicBrainz details to a song document.
pub fn song_more(track: &Track, doc: Option<Doc>) -> Result<More> {
    let mut doc = doc.unwrap_or_default();

    let title = clean_title(&track.title);
    let mut query = format!("recording:\"{}\"", lucene(&title));
    if !track.artist.is_empty() {
        let artist = lucene(first_artist(&track.artist));
        query.push_str(&format!(" AND artist:\"{artist}\""));
    }
    let found =
        musicbrainz("recording", &[("query", &query), ("limit", "25")])?.unwrap_or_default();
    let recordings = found["recordings"].as_array().cloned().unwrap_or_default();
    let fits = |r: &&Value| {
        r["score"].as_u64().unwrap_or(0) >= 90
            && match (track.duration, r["length"].as_u64()) {
                (Some(d), Some(ms)) => (d.as_millis() as i64 - ms as i64).abs() <= 5000,
                _ => true,
            }
    };
    let album = track.album.as_deref().map(clean_title);
    let on_album = |r: &Value| -> Option<Value> {
        let album = album.as_deref()?;
        r["releases"]
            .as_array()?
            .iter()
            .find(|rel| same(&clean_title(&text(&rel["title"])), album))
            .cloned()
    };
    // The note tells a live recording or a mix from the studio one.
    let studio = |r: &&Value| {
        let note = text(&r["disambiguation"]).to_lowercase();
        !note
            .split(|c: char| !c.is_alphanumeric())
            .any(|w| VERSIONS.contains(&w))
    };
    let recordings = best_title(recordings.iter().filter(fits).filter(studio), |r| {
        title_score(&text(&r["title"]), &title)
    });
    // Prefer the recording on the album that plays. Else prefer the
    // earliest one, which is usually the original and not a compilation.
    let rec = recordings
        .iter()
        .find(|r| on_album(r).is_some())
        .or_else(|| {
            recordings
                .iter()
                .min_by_key(|r| r["first-release-date"].as_str().unwrap_or("9999"))
        });
    let Some(rec) = rec else {
        return Ok(More {
            doc: None,
            all: true,
            ids: Some(None),
        });
    };

    let id = text(&rec["id"]);
    let mut extra = Extra {
        source: format!("https://musicbrainz.org/recording/{id}"),
        ..Extra::default()
    };
    extra.field("Artist", credit(&rec["artist-credit"]));
    if let Some(rel) = on_album(rec) {
        let date = rel["date"].as_str().map(|d| format!(" ({})", year(d)));
        extra.field(
            "Album",
            format!("{}{}", text(&rel["title"]), date.unwrap_or_default()),
        );
    }
    extra.field("Released", text(&rec["first-release-date"]));
    if let Some(ms) = rec["length"].as_u64() {
        extra.field("Length", clock(Duration::from_millis(ms)));
    }

    let full = musicbrainz(
        &format!("recording/{id}"),
        &[("inc", "work-rels+artist-rels+genres+isrcs+url-rels")],
    )?
    .unwrap_or_default();
    let work = full["relations"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["type"] == "performance")
        .map(|r| text(&r["work"]["id"]));
    let mut all = true;
    let work = work
        .and_then(|w| {
            let r = musicbrainz(&format!("work/{w}"), &[("inc", "artist-rels+url-rels")]);
            keep(r, &mut all)
        })
        .unwrap_or_default();
    let ids = all.then(|| hub(track, rec, &full, &work));
    // Wikidata search misses some songs that the work links to, such as
    // "Something" by The Beatles.
    let qid = wikidata_link(&work["relations"]);
    let linked = match &qid {
        Some(q) if !has_facts(&doc) => keep(song_by_id(track, q), &mut all),
        _ => None,
    };
    // A partial document must not replace a cached one.
    all &= !linked.as_ref().is_some_and(is_partial);
    let linked = linked.filter(|d| !is_partial(d));
    let found = linked.is_some();
    if let Some(linked) = linked {
        doc = linked;
    }
    let people = |kind: &str| {
        let mut names: Vec<String> = [&full["relations"], &work["relations"]]
            .into_iter()
            .filter_map(Value::as_array)
            .flatten()
            .filter(|r| r["type"] == kind)
            .map(|r| text(&r["artist"]["name"]))
            .collect();
        names = dedup(names);
        names.join(", ")
    };
    // Lyricist and Composer come before Writer: `fill` drops the writer when
    // one of them is known.
    for (name, kind) in [
        ("Lyricist", "lyricist"),
        ("Composer", "composer"),
        ("Writer", "writer"),
        ("Producer", "producer"),
    ] {
        extra.field(name, people(kind));
    }
    extra.field("Genre", genres(&full["genres"]));
    // The linked document has tried the story already.
    if !found && !has_heading(&doc, STORY) {
        extra.story = qid.and_then(|q| keep(story_of(&q), &mut all));
    }

    let doc = (fill(&mut doc, extra, STORY) || found).then_some(doc);
    Ok(More { doc, all, ids })
}

/// The song document of a Wikidata item, or `None` when the item is not a
/// song.
fn song_by_id(track: &Track, qid: &str) -> Result<Option<Doc>> {
    let found = entities(&[qid.to_owned()], SONG_PROPS)?;
    let items = songs(found.get(qid));
    if items.is_empty() {
        return Ok(None);
    }
    song_doc(track, &items).map(Some)
}

/// The IDs of the recording that MusicBrainz chose, with its `full` lookup
/// and its `work`. The recording must have the length and the title of the
/// track, so that the IDs of a mix or an edit never stick to it.
fn hub(track: &Track, rec: &Value, full: &Value, work: &Value) -> Option<Ids> {
    let secs = rec["length"].as_f64().or(full["length"].as_f64());
    let secs = secs.map(|ms| ms / 1000.0);
    let title = title_score(&text(&rec["title"]), &clean_title(&track.title));
    if !near(track, secs) || title.is_none() {
        return None;
    }
    let link = |site: &str| {
        let urls = full["relations"].as_array().into_iter().flatten();
        urls.filter_map(|r| r["url"]["resource"].as_str())
            .find(|u| u.starts_with(site))
            .map(str::to_owned)
    };
    let deezer = link("https://www.deezer.com/track/");
    let deezer = deezer.and_then(|u| u.rsplit('/').next().map(str::to_owned));
    Some(Ids {
        recording: text(&rec["id"]),
        length: secs?,
        work: work["id"].as_str().map(str::to_owned),
        wikidata: wikidata_link(&work["relations"]),
        isrcs: full["isrcs"]
            .as_array()
            .into_iter()
            .flatten()
            .map(text)
            .collect(),
        deezer,
        genius: link("https://genius.com/"),
    })
}

/// The value of a lookup. A failed lookup gives `None` and clears `all`.
fn keep<T>(r: Result<Option<T>>, all: &mut bool) -> Option<T> {
    r.unwrap_or_else(|_| {
        *all = false;
        None
    })
}

/// Adds the MusicBrainz details to an artist document, as `song_more` does.
pub fn artist_more(name: &str, doc: Option<Doc>) -> Result<(Option<Doc>, bool)> {
    let mut doc = doc.unwrap_or_default();
    let person = doc
        .iter()
        .any(|b| matches!(b, Block::Field("Type", t) if t == "Person"));

    // The ID from Wikidata saves a search, and a lookup by ID is busy less
    // often than a search.
    let id = match find_artist(name).ok().flatten().and_then(|a| {
        claims(&a, "P434").find_map(|c| {
            c["mainsnak"]["datavalue"]["value"]
                .as_str()
                .map(str::to_owned)
        })
    }) {
        Some(id) => id,
        None => {
            let query = format!("artist:\"{}\"", lucene(name));
            let found =
                musicbrainz("artist", &[("query", &query), ("limit", "5")])?.unwrap_or_default();
            let hit = found["artists"].as_array().and_then(|a| {
                a.iter().find(|a| {
                    a["score"].as_u64().unwrap_or(0) >= 90 && same(&text(&a["name"]), name)
                })
            });
            match hit {
                Some(hit) => text(&hit["id"]),
                None => return Ok((None, true)),
            }
        }
    };
    let a = musicbrainz(
        &format!("artist/{id}"),
        &[("inc", "artist-rels+url-rels+genres")],
    )?
    .unwrap_or_default();
    if a.is_null() {
        return Ok((None, true));
    }

    let person = person || a["type"] == "Person";
    let mut extra = Extra {
        source: format!("https://musicbrainz.org/artist/{id}"),
        ..Extra::default()
    };
    extra.field("Type", text(&a["type"]));
    let place = text(&a["begin-area"]["name"]);
    let start = [text(&a["life-span"]["begin"]), place]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    extra.field(if person { "Born" } else { "Formed" }, start.join(", "));
    extra.field(
        if person { "Died" } else { "Ended" },
        text(&a["life-span"]["end"]),
    );
    extra.field("From", text(&a["area"]["name"]));
    extra.field("Genre", genres(&a["genres"]));
    extra.members = a["relations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["type"] == "member of band" && r["direction"] == "backward")
        .map(|r| {
            let years = match (r["begin"].as_str(), r["end"].as_str()) {
                (Some(b), Some(e)) => format!(" ({}–{})", year(b), year(e)),
                (Some(b), None) if r["ended"] != true => format!(" ({}–)", year(b)),
                _ => String::new(),
            };
            let roles: Vec<&str> = r["attributes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|a| !matches!(*a, "original" | "founder" | "additional"))
                .collect();
            let roles = if roles.is_empty() {
                String::new()
            } else {
                format!(": {}", roles.join(", "))
            };
            let name = text(&r["artist"]["name"]);
            (name.clone(), format!("{name}{years}{roles}"))
        })
        .collect();
    let mut all = true;
    if !has_heading(&doc, BIOGRAPHY) {
        extra.story = wikidata_link(&a["relations"]).and_then(|q| keep(story_of(&q), &mut all));
    }

    Ok((fill(&mut doc, extra, BIOGRAPHY).then_some(doc), all))
}

const STORY: &str = "The story";
const BIOGRAPHY: &str = "Biography";

/// Fields that list names. The names of both sources join in them.
const LISTS: [&str; 6] = [
    "Lyricist", "Composer", "Writer", "Producer", "Genre", "Label",
];

/// Adds the details of another source (MusicBrainz or Genius) to a
/// document. A list field gets the names that it does not have. Another
/// field keeps its value, and gets the new value only when it is missing. A
/// writer adds nothing to a lyricist or a composer, so it is not added then.
/// Returns `true` when it adds a detail.
fn fill(doc: &mut Doc, extra: Extra, story_heading: &str) -> bool {
    let mut added = false;
    // A document with no facts holds only a "not found" message.
    if !doc.iter().any(|b| matches!(b, Block::Field(..))) {
        let empty = extra.fields.is_empty() && extra.members.is_empty() && extra.story.is_none();
        if empty {
            return false;
        }
        doc.retain(|b| !matches!(b, Block::Text(t) if t.starts_with("Wikidata has no")));
    }

    let mut at = doc
        .iter()
        .rposition(|b| matches!(b, Block::Field(..)))
        .map_or(
            usize::from(matches!(doc.first(), Some(Block::Text(_)))),
            |i| i + 1,
        );
    for (name, value) in extra.fields {
        if name == "Writer" && (has_field(doc, "Lyricist") || has_field(doc, "Composer")) {
            continue;
        }
        let old = doc.iter_mut().find_map(|b| match b {
            Block::Field(l, v) if *l == name => Some(v),
            _ => None,
        });
        match old {
            None => {
                doc.insert(at, Block::Field(name, value));
                at += 1;
                added = true;
            }
            Some(old) if LISTS.contains(&name) => {
                // Long genre lists are noise.
                let room = match name {
                    "Genre" => 6usize.saturating_sub(old.split(", ").count()),
                    _ => usize::MAX,
                };
                let new: Vec<&str> = value
                    .split(", ")
                    .filter(|n| !old.split(", ").any(|o| same(o, n)))
                    .take(room)
                    .collect();
                if !new.is_empty() {
                    old.push_str(&format!(", {}", new.join(", ")));
                    added = true;
                }
            }
            Some(_) => {}
        }
    }

    // The members go before the biography.
    if !extra.members.is_empty() {
        if !has_heading(doc, "Members") {
            let at = doc
                .iter()
                .position(|b| matches!(b, Block::Heading(h) if h == story_heading))
                .unwrap_or(doc.len());
            doc.insert(at, Block::Heading("Members".into()));
        }
        let start = doc
            .iter()
            .position(|b| matches!(b, Block::Heading(h) if h == "Members"))
            .map_or(0, |i| i + 1);
        let mut end = start
            + doc[start..]
                .iter()
                .take_while(|b| matches!(b, Block::Text(_)))
                .count();
        for (name, line) in extra.members {
            // A Wikidata member is `• Name (years)`. MusicBrainz adds the
            // roles to it.
            let known = doc[start..end].iter_mut().find_map(|b| match b {
                Block::Text(t) => {
                    let n = t.trim_start_matches("• ");
                    let n = n.split(" (").next().unwrap_or(n);
                    same(n, &name).then_some(t)
                }
                _ => None,
            });
            match known {
                Some(t) => {
                    if let Some((_, roles)) = line.split_once(": ")
                        && !t.contains(": ")
                    {
                        t.push_str(&format!(": {roles}"));
                        added = true;
                    }
                }
                None => {
                    doc.insert(end, Block::Text(format!("• {line}")));
                    end += 1;
                    added = true;
                }
            }
        }
    }
    if let Some((story, url)) = extra.story.filter(|_| !has_heading(doc, story_heading)) {
        let at = doc.len();
        let section = [
            Block::Heading(story_heading.into()),
            Block::Text(story),
            Block::Source(url),
        ];
        doc.splice(at..at, section);
        added = true;
    }
    if added {
        let source = Block::Source(extra.source);
        if !doc.contains(&source) {
            doc.push(source);
        }
    }
    added
}

fn has_field(doc: &Doc, label: &str) -> bool {
    doc.iter()
        .any(|b| matches!(b, Block::Field(l, _) if *l == label))
}

fn has_heading(doc: &Doc, heading: &str) -> bool {
    doc.iter()
        .any(|b| matches!(b, Block::Heading(h) if h == heading))
}

/// Returns the English Wikipedia summary of a Wikidata item.
fn story_of(qid: &str) -> Result<Option<(String, String)>> {
    let found = entities(&[qid.to_owned()], "sitelinks")?;
    match found.get(qid).and_then(enwiki) {
        Some(page) => wikipedia(&page),
        None => Ok(None),
    }
}

/// MusicBrainz allows one request each second for each client. Its search
/// is busy at times and gives 503, so a busy request tries again.
fn musicbrainz(path: &str, query: &[(&str, &str)]) -> Result<Option<Value>> {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let url = format!("https://musicbrainz.org/ws/2/{path}");
    for attempt in 0..5 {
        {
            let mut last = LAST.lock().unwrap();
            let gap = Duration::from_millis(if attempt == 0 { 1100 } else { 2000 });
            if let Some(t) = *last {
                thread::sleep(gap.saturating_sub(t.elapsed()));
            }
            *last = Some(Instant::now());
        }
        let mut req = agent().get(&url).query("fmt", "json");
        for (k, v) in query {
            req = req.query(*k, *v);
        }
        let mut resp = req.call().map_err(|e| e.to_string())?;
        match resp.status().as_u16() {
            503 => continue,
            200 => {
                return resp
                    .body_mut()
                    .read_json()
                    .map(Some)
                    .map_err(|e| e.to_string());
            }
            404 => return Ok(None),
            code => return Err(format!("MusicBrainz returned HTTP {code}")),
        }
    }
    Err("MusicBrainz is busy".into())
}

fn wikidata_link(relations: &Value) -> Option<String> {
    relations
        .as_array()?
        .iter()
        .find(|r| r["type"] == "wikidata")?["url"]["resource"]
        .as_str()?
        .rsplit('/')
        .next()
        .map(str::to_owned)
}

fn genres(v: &Value) -> String {
    let mut list: Vec<&Value> = v.as_array().into_iter().flatten().collect();
    list.sort_by_key(|g| std::cmp::Reverse(g["count"].as_i64().unwrap_or(0)));
    list.iter()
        .filter_map(|g| g["name"].as_str())
        .take(6)
        .collect::<Vec<_>>()
        .join(", ")
}

fn credit(v: &Value) -> String {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            format!(
                "{}{}",
                text(&c["name"]),
                c["joinphrase"].as_str().unwrap_or("")
            )
        })
        .collect()
}

fn lucene(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

// -- Genius -----------------------------------------------------------------

/// The Genius details of a song or an artist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Genius {
    /// The "About" text. Its paragraphs are on separate lines.
    pub about: Option<String>,
    /// Fields that fill the gaps of the other sources.
    pub fields: Doc,
    /// The Genius page.
    pub url: String,
}

/// The heading of the Genius text.
const ABOUT: &str = "About";

fn genius(token: &str, path: &str, query: &[(&str, &str)]) -> Result<Value> {
    let auth = format!("Bearer {token}");
    let url = format!("https://api.genius.com/{path}");
    match get_json_with(&url, query, &[("Authorization", &auth)]) {
        Err(e) if e.ends_with("HTTP 401") => Err("the Genius token is not valid".into()),
        r => Ok(r?.map(|v| v["response"].clone()).unwrap_or_default()),
    }
}

/// The search hits that are songs.
fn genius_hits(found: &Value) -> impl Iterator<Item = &Value> {
    found["hits"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|h| h["type"] == "song")
        .map(|h| &h["result"])
}

/// Genius gives `?` when a song or an artist has no "About" text.
fn genius_about(item: &Value) -> Option<String> {
    let about = item["description"]["plain"].as_str()?.trim();
    (!about.is_empty() && about != "?").then(|| about.to_owned())
}

/// Finds the song on Genius. Of the hits of the artist, the page that the
/// MusicBrainz recording links to (`link`) wins over the best title.
pub fn genius_song(token: &str, track: &Track, link: Option<&str>) -> Result<Option<Genius>> {
    let title = clean_title(&track.title);
    let artist = first_artist(&track.artist);
    let found = genius(token, "search", &[("q", &format!("{artist} {title}"))])?;
    let Some(id) = genius_pick(&found, &title, artist, link) else {
        return Ok(None);
    };
    let song = genius(token, &format!("songs/{id}"), &[("text_format", "plain")])?;
    Ok(song["song"]
        .is_object()
        .then(|| genius_song_from(&song["song"])))
}

fn genius_pick(found: &Value, title: &str, artist: &str, link: Option<&str>) -> Option<u64> {
    let hits: Vec<&Value> = genius_hits(found)
        .filter(|r| artist.is_empty() || same(&text(&r["primary_artist"]["name"]), artist))
        .collect();
    let linked = hits.iter().find(|r| link == r["url"].as_str()).copied();
    let best = || {
        best_title(hits.iter().copied(), |r| {
            title_score(&text(&r["title"]), title)
        })
    };
    linked.or_else(|| best().first().copied())?["id"].as_u64()
}

fn genius_song_from(song: &Value) -> Genius {
    let names = |v: &Value| {
        let names = v.as_array().into_iter().flatten().map(|a| text(&a["name"]));
        names.collect::<Vec<_>>().join(", ")
    };
    let mut fields = Vec::new();
    push(&mut fields, "Featuring", names(&song["featured_artists"]));
    push(&mut fields, "Album", text(&song["album"]["name"]));
    push(&mut fields, "Released", text(&song["release_date"]));
    push(&mut fields, "Writer", names(&song["writer_artists"]));
    push(&mut fields, "Producer", names(&song["producer_artists"]));
    Genius {
        about: genius_about(song),
        fields,
        url: text(&song["url"]),
    }
}

/// Searches for the artist by the full name, then by the first name of a
/// list such as "Queen & David Bowie".
pub fn genius_artist(token: &str, track: &Track) -> Result<Option<Genius>> {
    let name = track.artist.as_str();
    let first = first_artist(name);
    for name in std::iter::once(name).chain((first != name).then_some(first)) {
        let found = genius(token, "search", &[("q", name)])?;
        let id = genius_hits(&found)
            .map(|r| &r["primary_artist"])
            .find(|a| same(&text(&a["name"]), name))
            .and_then(|a| a["id"].as_u64());
        if let Some(id) = id {
            let artist = genius(token, &format!("artists/{id}"), &[("text_format", "plain")])?;
            let artist = &artist["artist"];
            return Ok(genius_about(artist).map(|about| Genius {
                about: Some(about),
                fields: Vec::new(),
                url: text(&artist["url"]),
            }));
        }
    }
    Ok(None)
}

/// Adds the Genius details to a song or artist document. The "About" text
/// goes before the other sections. The fields go through `fill`, so a list
/// field gets the names that it does not have, and another field gets the
/// Genius value only when it is missing.
pub fn with_genius(mut doc: Doc, genius: &Genius) -> Doc {
    if let Some(about) = &genius.about {
        let at = doc
            .iter()
            .position(|b| matches!(b, Block::Heading(_)))
            .unwrap_or(doc.len());
        // A blank line goes between the paragraphs.
        let lines = about.lines().map(str::trim).filter(|l| !l.is_empty());
        let paragraphs = lines.flat_map(|l| [Block::Text(String::new()), Block::Text(l.into())]);
        let mut section = vec![Block::Heading(ABOUT.into())];
        section.extend(paragraphs.skip(1));
        section.push(Block::Source(genius.url.clone()));
        doc.splice(at..at, section);
    }
    let fields = genius.fields.iter().filter_map(|b| match b {
        Block::Field(name, value) => Some((*name, value.clone())),
        _ => None,
    });
    let extra = Extra {
        fields: fields.collect(),
        source: genius.url.clone(),
        ..Extra::default()
    };
    fill(&mut doc, extra, STORY);
    doc
}

// -- Helpers ----------------------------------------------------------------

fn push(doc: &mut Doc, name: &'static str, value: String) {
    if !value.is_empty() {
        doc.push(Block::Field(name, value));
    }
}

fn dedup(mut v: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    v.retain(|x| seen.insert(x.clone()));
    v
}

/// Compares names without case, accents, spaces, and punctuation, so that
/// `Don’t Stop Me Now` is the same as `Don't stop me now`.
fn same(a: &str, b: &str) -> bool {
    let (a, b) = (fold(a), fold(b));
    !a.is_empty() && a == b
}

/// Words that make a longer title another recording of the song.
const VERSIONS: [&str; 12] = [
    "live",
    "remix",
    "mix",
    "acoustic",
    "demo",
    "instrumental",
    "karaoke",
    "cover",
    "edit",
    "version",
    "remaster",
    "remastered",
];

/// Tells how well the title of a hit fits the title from the player, after
/// [`clean_title`]. Case, accents, and punctuation do not count, and `&` is
/// the same as `and`. The same title gives 0. Else a part of the hit title
/// must be the player title, such as `Say It Ain't So` in `Say It Ain't So,
/// Joe`, and the score is the number of the other words. Punctuation
/// divides the parts, so `Sweet Child` is not a part of `Sweet Child O'
/// Mine`. A part can start with `the`, `a`, or `an`, as in `(Sittin' On) The
/// Dock of the Bay`. A hit with another word such as `live` is another
/// recording.
fn title_score(hit: &str, player: &str) -> Option<usize> {
    let (hit, player) = (clean_title(hit), clean_title(player));
    if same(&hit, &player) {
        return Some(0);
    }
    let parts = |s: &str| -> Vec<Vec<String>> {
        s.replace(" - ", ",")
            .replace('&', " and ")
            .split(|c: char| "()[],:;/\"“”".contains(c))
            .map(|p| {
                words(p)
                    .map(fold)
                    .filter(|w: &String| !w.is_empty())
                    .collect::<Vec<_>>()
            })
            .filter(|p| !p.is_empty())
            .collect()
    };
    // A one-word title such as `Hello` is not `Hello, Goodbye`, but a
    // leading part in brackets is a subtitle, as in `(I Can't Get No)
    // Satisfaction`.
    let subtitle = hit.starts_with(['(', '[']);
    let (hit, player) = (parts(&hit), parts(&player).concat());
    let words = hit.concat();
    // A title of emoji only has no words.
    if player.is_empty() {
        return None;
    }
    if words.concat() == player.concat() {
        return Some(0);
    }
    // A run of Chinese or Japanese is one word (see [`words`]), but it is a
    // full title.
    let cjk = player
        .concat()
        .chars()
        .all(|c| matches!(c, '\u{3005}'..='\u{3007}' | '\u{3040}'..='\u{9fff}' | '\u{20000}'..='\u{3ffff}'));
    if player.len() < 2 && !subtitle && !cjk {
        return None;
    }
    let article = |p: &[String]| ["the", "a", "an"].contains(&p[0].as_str()) && p[1..] == player;
    let at = hit.iter().position(|p| *p == player || article(p))?;
    let mut others = hit.iter().enumerate().filter(|(i, _)| *i != at);
    let version = others.any(|(_, p)| p.iter().any(|w| VERSIONS.contains(&w.as_str())));
    (!version).then_some(words.len() - player.len())
}

/// The letters and digits of the text without accents and case, for a
/// compare: `Größe` is `grosse`. Only accent marks (combining classes 200 and
/// up) go. Other marks make another word, such as kana voiced marks and Thai
/// tone marks, so they stay.
fn fold(s: &str) -> String {
    let classes = CanonicalCombiningClassMap::new();
    let kinds = CodePointMapData::<GeneralCategory>::new();
    // Variation selectors and enclosing marks, as in emoji, are no text.
    let mark = |c: char| {
        matches!(
            kinds.get(c),
            GeneralCategory::NonspacingMark | GeneralCategory::SpacingMark
        ) && !matches!(c, '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}')
            && classes.get32_u8(c.into()) < 200
    };
    let text = DecomposingNormalizerBorrowed::new_nfkd().normalize(s);
    let key: String = CaseMapper::new()
        .fold_string(&text)
        .chars()
        .filter(|&c| c.is_alphanumeric() || mark(c))
        .collect();
    // Marks alone, such as the variation selector of an emoji, are no text.
    if key.chars().any(char::is_alphanumeric) {
        key
    } else {
        String::new()
    }
}

/// The words of the text. Thai, Lao, Khmer, and Burmese have no spaces, so a
/// model divides them. A run of Chinese or Japanese stays one word, because
/// the dictionaries for them add about 2.4 MB to the binary.
fn words(s: &str) -> impl Iterator<Item = &str> {
    let mut start = 0;
    WordSegmenter::new_lstm(Default::default())
        .segment_str(s)
        .iter_with_word_type()
        .filter_map(move |(end, kind)| {
            let word = &s[start..end];
            start = end;
            kind.is_word_like().then_some(word)
        })
}

/// The hits with the best score, such as a [`title_score`]: the same title,
/// else the titles with the fewest other words.
fn best_title<'a, K: Ord + Copy>(
    hits: impl Iterator<Item = &'a Value>,
    score: impl Fn(&Value) -> Option<K>,
) -> Vec<&'a Value> {
    let scored: Vec<_> = hits.filter_map(|h| Some((score(h)?, h))).collect();
    let best = scored.iter().map(|(s, _)| *s).min();
    scored
        .into_iter()
        .filter(|(s, _)| Some(*s) == best)
        .map(|(_, h)| h)
        .collect()
}

/// Removes quotes, which would end a phrase in a search.
fn unquote(s: &str) -> String {
    s.replace('"', " ")
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

fn year(date: &str) -> &str {
    date.get(..4).unwrap_or(date)
}

pub fn clock(d: Duration) -> String {
    let s = d.as_secs();
    format!("{}:{:02}", s / 60, s % 60)
}

/// The first of several artists that a player joins, such as `A, B` or
/// `A feat. B`. A name with `&` stays whole, because duos use it.
pub fn first_artist(artist: &str) -> &str {
    let lower = artist.to_lowercase();
    let cut = [", ", " feat. ", " feat ", " ft. ", " featuring "]
        .iter()
        .filter_map(|sep| lower.find(sep))
        .min()
        .unwrap_or(artist.len());
    artist[..cut].trim()
}

/// Removes version notes, such as ` - Remastered 2011` or `(feat. B)`, that
/// the databases keep out of titles.
pub fn clean_title(title: &str) -> String {
    const NOTES: [&str; 9] = [
        "remaster", "feat", "ft.", "version", "edit", "mono", "stereo", "mix", "deluxe",
    ];
    let is_note = |s: &str| {
        let s = s.to_lowercase();
        NOTES.iter().any(|n| s.contains(n))
    };
    // NFKC changes full-width forms, such as `（`, to the ASCII forms.
    let mut out = ComposingNormalizerBorrowed::new_nfkc()
        .normalize(title)
        .into_owned();
    // Some players give the file name as the title.
    for ext in [".mp3", ".m4a", ".flac", ".ogg", ".opus", ".wav", ".aac"] {
        if out.to_lowercase().ends_with(ext) {
            out.truncate(out.len() - ext.len());
        }
    }
    if let Some(i) = out.rfind(" - ")
        && is_note(&out[i..])
    {
        out.truncate(i);
    }
    for (open, close) in [('(', ')'), ('[', ']')] {
        while let Some(start) = out.rfind(open) {
            let Some(len) = out[start..].find(close) else {
                break;
            };
            if !is_note(&out[start..start + len]) {
                break;
            }
            out.replace_range(start..=start + len, "");
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_the_song_document_of_a_linked_item() {
        // The item that the MusicBrainz work of "Something" links to. It
        // has no claims that need another request.
        let item = serde_json::json!({
            "id": "Q210485",
            "descriptions": {"en": {"value": "song by the Beatles"}},
            "claims": {
                "P31": [{"mainsnak": {"datavalue": {"value": {"id": SONG_TYPES[0]}}}}],
                "P577": [{"mainsnak": {"datavalue": {"value": {"time": "+1969-10-06T00:00:00Z", "precision": 11}}}}],
            },
        });
        let track = Track {
            title: "Something".into(),
            artist: "The Beatles".into(),
            album: None,
            duration: None,
        };
        let items = songs([&item]);
        assert_eq!(
            song_doc(&track, &items).unwrap(),
            [
                Block::Text("song by the Beatles".into()),
                Block::Field("Released", "1969-10-06".into()),
                Block::Source("https://www.wikidata.org/wiki/Q210485".into()),
            ]
        );
    }

    #[test]
    fn keeps_the_ids_of_a_recording_that_fits_the_track() {
        let track = Track {
            title: "Shallow".into(),
            artist: "Lady Gaga".into(),
            album: None,
            duration: Some(Duration::from_secs(216)),
        };
        let rec =
            |title: &str, ms: u64| serde_json::json!({"id": "r", "title": title, "length": ms});
        let full = serde_json::json!({
            "isrcs": ["USUM71813192"],
            "relations": [
                {"url": {"resource": "https://www.deezer.com/track/560736542"}},
                {"url": {"resource": "https://genius.com/Lady-gaga-and-bradley-cooper-shallow-lyrics"}},
            ],
        });
        let work = serde_json::json!({"id": "w", "relations": [
            {"type": "wikidata", "url": {"resource": "https://www.wikidata.org/wiki/Q56228837"}},
        ]});
        assert_eq!(
            hub(&track, &rec("Shallow", 215_000), &full, &work),
            Some(Ids {
                recording: "r".into(),
                length: 215.0,
                work: Some("w".into()),
                wikidata: Some("Q56228837".into()),
                isrcs: vec!["USUM71813192".into()],
                deezer: Some("560736542".into()),
                genius: Some(
                    "https://genius.com/Lady-gaga-and-bradley-cooper-shallow-lyrics".into()
                ),
            })
        );
        // Another edit of the song, or another song, gives no IDs.
        assert_eq!(hub(&track, &rec("Shallow", 240_000), &full, &work), None);
        let unknown = Track {
            duration: None,
            ..track.clone()
        };
        assert_eq!(hub(&unknown, &rec("Shallow", 215_000), &full, &work), None);
        assert_eq!(
            hub(&track, &rec("Always Remember Us", 215_000), &full, &work),
            None
        );
    }

    #[test]
    fn takes_the_genius_song_of_the_recording_link() {
        let hit = |id: u64, title: &str, artist: &str, url: &str| {
            serde_json::json!({"type": "song", "result": {
                "id": id, "title": title, "url": url, "primary_artist": {"name": artist},
            }})
        };
        let found = serde_json::json!({"hits": [
            hit(1, "Hurt", "Nine Inch Nails", "https://genius.com/Nine-inch-nails-hurt-lyrics"),
            hit(2, "Hurt (Live)", "Johnny Cash", "https://genius.com/Johnny-cash-hurt-live-lyrics"),
            hit(3, "Hurt", "Johnny Cash", "https://genius.com/Johnny-cash-hurt-lyrics"),
        ]});
        let live = Some("https://genius.com/Johnny-cash-hurt-live-lyrics");
        assert_eq!(genius_pick(&found, "Hurt", "Johnny Cash", None), Some(3));
        assert_eq!(genius_pick(&found, "Hurt", "Johnny Cash", live), Some(2));
        // The link does not pass over the artist check.
        let other = Some("https://genius.com/Nine-inch-nails-hurt-lyrics");
        assert_eq!(genius_pick(&found, "Hurt", "Johnny Cash", other), Some(3));
    }

    #[test]
    fn takes_songs_and_not_albums() {
        let item = |id: &str, kind: &str, wiki: bool| {
            let mut e = serde_json::json!({"id": id, "claims": {"P31": [{"mainsnak": {"datavalue": {"value": {"id": kind}}}}]}});
            if wiki {
                e["sitelinks"]["enwiki"]["title"] = id.into();
            }
            e
        };
        let ids = |v: Vec<&Value>| v.iter().map(|e| text(&e["id"])).collect::<Vec<_>>();
        // An album with the same title and an article does not win over the song.
        let album = item("album", "Q482994", true);
        let (song, single, work) = (
            item("song", SONG_TYPES[0], false),
            item("single", SONG_TYPES[1], true),
            item("work", SONG_TYPES[2], false),
        );
        assert_eq!(ids(songs([&album, &song])), ["song"]);
        assert_eq!(
            ids(songs([&album, &song, &single, &work])),
            ["single", "song", "work"]
        );
        assert!(songs([&album]).is_empty());
    }

    #[test]
    fn cleans_version_notes_from_titles() {
        assert_eq!(clean_title("Let It Be - Remastered 2009"), "Let It Be");
        assert_eq!(clean_title("Stay (feat. Justin Bieber)"), "Stay");
        assert_eq!(clean_title("Song 2"), "Song 2");
        assert_eq!(clean_title("Hey - You"), "Hey - You");
        assert_eq!(clean_title("Help! (Live)"), "Help! (Live)");
        assert_eq!(clean_title("Bohemian Rhapsody.m4a"), "Bohemian Rhapsody");
    }

    #[test]
    fn fits_player_titles_to_hit_titles() {
        let score = title_score;
        assert_eq!(score("Hey Jude - Remastered 2015", "Hey Jude"), Some(0));
        assert_eq!(score("Bamboléo", "Bamboleo"), Some(0));
        assert_eq!(score("Déjà-Vu", "Deja Vu"), Some(0));
        assert_eq!(score("Rock and Roll", "Rock & Roll"), Some(0));
        assert_eq!(score("Say It Ain't So, Joe", "Say It Ain't So"), Some(1));
        assert_eq!(
            score("(Sittin' On) The Dock of the Bay", "Dock of the Bay"),
            Some(3)
        );
        assert_eq!(
            score("(I Can't Get No) Satisfaction", "Satisfaction"),
            Some(4)
        );
        assert_eq!(
            score("[I Can't Get No] Satisfaction", "Satisfaction"),
            Some(4)
        );
        assert_eq!(score("Hello, Goodbye", "Hello"), None);
        assert_eq!(score("Sweet Child O' Mine", "Sweet Child"), None);
        assert_eq!(score("Hotel California (Live)", "Hotel California"), None);
        assert_eq!(score("Free Bird, Live at Fox", "Free Bird"), None);
        assert_eq!(score("Free Bird (Live-Acoustic)", "Free Bird"), None);
        assert_eq!(score("Brown-Eyed Girl, Pt. 1", "Brown Eyed Girl"), Some(2));
        assert_eq!(score("🪐", "❤️"), None);
        // Full-width brackets, words without spaces, and `ß`.
        assert_eq!(
            score("Sukiyaki Song（上を向いて歩こう）", "Sukiyaki Song"),
            Some(1)
        );
        assert_eq!(score("ความฝันกับจักรวาล (Dream)", "ความฝันกับจักรวาล"), Some(1));
        assert_eq!(score("夜に駆ける (Yoru Ni Kakeru)", "夜に駆ける"), Some(3));
        assert_eq!(score("上を向いて歩こう", "上を向いて"), None);
        assert_eq!(score("Strassenjunge", "Straßenjunge"), Some(0));
        assert!(same("Édith Piaf", "Edith PIAF"));
        assert!(!same("かがみ", "かかみ"));
        assert!(!same("เก็บ", "เกบ"));
        assert_eq!(score("𠮷 (Yoshi)", "𠮷"), Some(1));
        assert_eq!(score("〇 (Maru)", "〇"), Some(1));
        assert!(!same("☀️", "❤️"));
        assert!(same("❤️ Band", "❤ Band"));
    }

    #[test]
    fn takes_the_first_artist() {
        assert_eq!(first_artist("Queen, David Bowie"), "Queen");
        assert_eq!(first_artist("Daft Punk feat. Pharrell"), "Daft Punk");
        assert_eq!(first_artist("Simon & Garfunkel"), "Simon & Garfunkel");
        assert_eq!(first_artist("Radiohead"), "Radiohead");
    }

    #[test]
    fn fills_a_document_with_musicbrainz_details() {
        let mut doc = vec![
            Block::Text("British rock band".into()),
            Block::Field("Type", "musical group".into()),
            Block::Field("Genre", "progressive rock, art rock".into()),
            Block::Heading("Members".into()),
            Block::Text("• Alan Parsons (1975–1990)".into()),
            Block::Heading(BIOGRAPHY.into()),
            Block::Text("A band.".into()),
            Block::Source("https://en.wikipedia.org/wiki/X".into()),
            Block::Source("https://www.wikidata.org/wiki/Q1".into()),
        ];
        let extra = Extra {
            fields: vec![
                ("Type", "Group".into()),
                ("From", "United Kingdom".into()),
                ("Genre", "Art Rock, pop rock".into()),
            ],
            members: vec![
                (
                    "Alan Parsons".into(),
                    "Alan Parsons (1975–1990): keyboard".into(),
                ),
                ("Eric Woolfson".into(), "Eric Woolfson: vocals".into()),
            ],
            story: Some(("Other.".into(), "https://x".into())),
            source: "https://musicbrainz.org/artist/1".into(),
        };
        assert!(fill(&mut doc, extra, BIOGRAPHY));
        let fields: Vec<_> = doc
            .iter()
            .filter_map(|b| match b {
                Block::Field(l, v) => Some(format!("{l}: {v}")),
                _ => None,
            })
            .collect();
        assert_eq!(
            fields,
            [
                "Type: musical group",
                "Genre: progressive rock, art rock, pop rock",
                "From: United Kingdom",
            ]
        );
        assert!(doc.contains(&Block::Text("• Alan Parsons (1975–1990): keyboard".into())));
        assert!(doc.contains(&Block::Text("• Eric Woolfson: vocals".into())));
        // The biography that Wikidata found stays the only one.
        assert!(!doc.contains(&Block::Text("Other.".into())));
        assert_eq!(
            doc.last(),
            Some(&Block::Source("https://musicbrainz.org/artist/1".into()))
        );
    }

    #[test]
    fn reads_a_cached_document() {
        let doc = vec![
            Block::Text("British rock band".into()),
            Block::Field("Genre", "rock".into()),
            Block::Field("Mood", "calm".into()),
            Block::Source("https://x".into()),
        ];
        let json = serde_json::to_string(&doc).unwrap();
        assert_eq!(serde_json::from_str::<Doc>(&json).unwrap(), doc);
    }

    #[test]
    fn picks_a_deezer_cover_of_the_same_track() {
        let found = serde_json::json!({"data": [
            {"title": "Mrs. Robinson", "artist": {"name": "The Lemonheads"},
             "album": {"cover_xl": "https://x/images/cover/a/1000x1000.jpg"}},
            {"title": "Mrs. Robinson", "artist": {"name": "Simon & Garfunkel"},
             "album": {"cover_xl": "https://x/images/cover//1000x1000.jpg"}},
            {"title": "Mrs. Robinson (Remastered)", "artist": {"name": "Simon & Garfunkel"},
             "album": {"cover_xl": "https://x/images/cover//1000x1000.jpg",
                       "cover_big": "https://x/images/cover/b/500x500.jpg"}},
        ]});
        let track = |artist: &str| Track {
            title: "Mrs. Robinson".into(),
            artist: artist.into(),
            album: None,
            duration: None,
        };
        assert_eq!(
            deezer_cover_pick(&found, &track("Simon & Garfunkel")).as_deref(),
            Some("https://x/images/cover/b/500x500.jpg")
        );
        assert_eq!(deezer_cover_pick(&found, &track("Paul Simon")), None);
    }

    #[test]
    fn picks_a_hit_near_the_track_length() {
        let found = serde_json::json!([
            {"title": "Bésame Mucho (En Vivo)", "length": 420, "album": "Vivo"},
            {"title": "Bésame Mucho", "length": 380, "album": "Vivo"},
            {"title": "Bésame Mucho", "length": 325, "album": "Grandes Éxitos"},
            {"title": "Bésame Mucho", "length": 324, "album": "Romances"},
        ]);
        let track = |duration: Option<u64>| Track {
            title: "Bésame Mucho".into(),
            artist: String::new(),
            album: Some("Romances".into()),
            duration: duration.map(Duration::from_secs),
        };
        let pick = |found: &Value, track: &Track| {
            same_track(track, found, |r| {
                (&r["title"], &r["artist"], r["length"].as_f64(), &r["album"])
            })
            .iter()
            .map(|r| r["length"].as_u64().unwrap())
            .collect::<Vec<_>>()
        };
        assert_eq!(pick(&found, &track(Some(324))), [324, 325]);
        assert_eq!(pick(&found, &track(None)), [324, 380, 325]);
        // Other words need a near length.
        let live = serde_json::json!([found[0]]);
        assert_eq!(pick(&live, &track(Some(324))), [0u64; 0]);
        assert_eq!(pick(&live, &track(Some(425))), [420]);
    }

    #[test]
    fn picks_a_deezer_photo_of_the_same_artist() {
        let found = serde_json::json!({"data": [
            {"name": "Simon", "picture_big": "https://x/images/artist/aa/500x500.jpg"},
            {"name": "Simon & Garfunkel",
             "picture_big": "https://x/images/artist//500x500.jpg",
             "picture_xl": "https://x/images/artist//1000x1000.jpg"},
            {"name": "The Alan Parsons Project",
             "picture_xl": "https://x/images/artist/bb/1000x1000.jpg"},
        ]});
        // A placeholder is no photo.
        assert_eq!(deezer_pick(&found, "simon & garfunkel"), None);
        assert_eq!(
            deezer_pick(&found, "The Alan-Parsons Project").as_deref(),
            Some("https://x/images/artist/bb/1000x1000.jpg")
        );
        assert_eq!(deezer_pick(&found, "Garfunkel"), None);
        assert_eq!(
            deezer_pick(&serde_json::json!({"error": {}}), "Simon"),
            None
        );
    }

    #[test]
    fn reads_a_genius_song() {
        let song = serde_json::json!({
            "url": "https://genius.com/Queen-dont-stop-me-now-lyrics",
            "description": {"plain": "First part.\n\nSecond part."},
            "album": {"name": "Jazz"},
            "release_date": "1979-01-26",
            "featured_artists": [],
            "writer_artists": [{"name": "Freddie Mercury"}],
            "producer_artists": [{"name": "Queen"}, {"name": "Roy Thomas Baker"}],
        });
        let genius = genius_song_from(&song);
        assert_eq!(genius.about.as_deref(), Some("First part.\n\nSecond part."));
        assert_eq!(
            genius.fields,
            [
                Block::Field("Album", "Jazz".into()),
                Block::Field("Released", "1979-01-26".into()),
                Block::Field("Writer", "Freddie Mercury".into()),
                Block::Field("Producer", "Queen, Roy Thomas Baker".into()),
            ]
        );
        let empty = serde_json::json!({"description": {"plain": "?"}});
        assert_eq!(genius_song_from(&empty).about, None);
    }

    #[test]
    fn adds_genius_details_to_a_document() {
        let url = "https://genius.com/x";
        let doc = vec![
            Block::Field("Album", "Jazz".into()),
            Block::Field("Composer", "Freddie Mercury".into()),
            Block::Field("Producer", "Roy Thomas Baker".into()),
            Block::Heading(STORY.into()),
            Block::Text("Story.".into()),
            Block::Source("https://en.wikipedia.org/wiki/X".into()),
            Block::Source("https://www.wikidata.org/wiki/Q1".into()),
        ];
        let genius = Genius {
            about: Some("First.\n\nSecond.".into()),
            fields: vec![
                Block::Field("Album", "Other".into()),
                Block::Field("Writer", "Freddie Mercury".into()),
                Block::Field("Producer", "Queen".into()),
            ],
            url: url.into(),
        };
        assert_eq!(
            with_genius(doc, &genius),
            [
                Block::Field("Album", "Jazz".into()),
                Block::Field("Composer", "Freddie Mercury".into()),
                Block::Field("Producer", "Roy Thomas Baker, Queen".into()),
                Block::Heading(ABOUT.into()),
                Block::Text("First.".into()),
                Block::Text(String::new()),
                Block::Text("Second.".into()),
                Block::Source(url.into()),
                Block::Heading(STORY.into()),
                Block::Text("Story.".into()),
                Block::Source("https://en.wikipedia.org/wiki/X".into()),
                Block::Source("https://www.wikidata.org/wiki/Q1".into()),
            ]
        );
    }

    #[test]
    fn adds_a_writer_only_with_no_lyricist_or_composer() {
        let writer = |fields: Vec<(&'static str, String)>| {
            let mut doc = vec![Block::Field("Album", "Jazz".into())];
            let extra = Extra {
                fields,
                source: "https://x".into(),
                ..Extra::default()
            };
            fill(&mut doc, extra, STORY);
            has_field(&doc, "Writer")
        };
        assert!(writer(vec![("Writer", "B".into())]));
        assert!(!writer(vec![
            ("Lyricist", "A".into()),
            ("Writer", "B".into())
        ]));
    }

    #[test]
    fn matches_names_and_dates() {
        assert!(same("Don’t Stop Me Now", "don't stop me now"));
        assert!(same("Simon & Garfunkel", "Simon &  Garfunkel"));
        assert!(!same("Queen", "Queens"));
        let dates = ["1976", "1975", "1975-10-31"].map(String::from);
        assert_eq!(earliest(dates.into_iter()).as_deref(), Some("1975-10-31"));
    }
}
