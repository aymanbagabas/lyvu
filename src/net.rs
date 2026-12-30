//! Lyrics, song, and artist details from web sources.
//!
//! - Lyrics: LRCLIB.
//! - Song and artist facts: MusicBrainz.
//! - Stories and biographies: Wikipedia, found through the Wikidata link
//!   that MusicBrainz keeps.

use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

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
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Heading(String),
    Field(&'static str, String),
    Text(String),
    Source(String),
}

pub type Doc = Vec<Block>;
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
    match get_status(url, query)? {
        (200, v) | (404, v) => Ok(v),
        (code, _) => Err(format!("{url} returned HTTP {code}")),
    }
}

/// Returns the status code, and the body of a 200 response.
fn get_status(url: &str, query: &[(&str, &str)]) -> Result<(u16, Option<Value>)> {
    let mut req = agent().get(url);
    for (k, v) in query {
        req = req.query(*k, *v);
    }
    let mut resp = req.call().map_err(|e| e.to_string())?;
    let code = resp.status().as_u16();
    if code != 200 {
        return Ok((code, None));
    }
    let body = resp.body_mut().read_json().map_err(|e| e.to_string())?;
    Ok((code, Some(body)))
}

/// MusicBrainz allows one request each second for each client. Its search
/// is busy at times and gives 503, so a busy request tries again.
fn musicbrainz(path: &str, query: &[(&str, &str)]) -> Result<Option<Value>> {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let url = format!("https://musicbrainz.org/ws/2/{path}");
    let mut q = query.to_vec();
    q.push(("fmt", "json"));
    for attempt in 0..5 {
        {
            let mut last = LAST.lock().unwrap();
            let gap = Duration::from_millis(if attempt == 0 { 1100 } else { 2000 });
            if let Some(t) = *last {
                thread::sleep(gap.saturating_sub(t.elapsed()));
            }
            *last = Some(Instant::now());
        }
        match get_status(&url, &q)? {
            (503, _) => continue,
            (200, v) | (404, v) => return Ok(v),
            (code, _) => return Err(format!("MusicBrainz returned HTTP {code}")),
        }
    }
    Err("MusicBrainz is busy. Press r to try again.".into())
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

pub fn song(track: &Track) -> Result<Doc> {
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
    let album = track
        .album
        .as_deref()
        .map(|a| clean_title(a).to_lowercase());
    let on_album = |r: &Value| -> Option<Value> {
        let album = album.as_deref()?;
        r["releases"]
            .as_array()?
            .iter()
            .find(|rel| clean_title(&text(&rel["title"])).to_lowercase() == album)
            .cloned()
    };
    // Prefer the recording on the album that plays. Else prefer the
    // earliest one, which is usually the original and not a compilation.
    let rec = recordings
        .iter()
        .filter(fits)
        .find(|r| on_album(r).is_some())
        .or_else(|| {
            recordings
                .iter()
                .filter(fits)
                .min_by_key(|r| r["first-release-date"].as_str().unwrap_or("9999"))
        })
        .or(recordings.first());
    let Some(rec) = rec else {
        return Ok(vec![Block::Text(
            "MusicBrainz has no recording with this title and artist.".into(),
        )]);
    };

    let mut doc = vec![Block::Heading(text(&rec["title"]))];
    doc.push(Block::Field("Artist", credit(&rec["artist-credit"])));
    if let Some(ms) = rec["length"].as_u64() {
        doc.push(Block::Field("Length", clock(Duration::from_millis(ms))));
    }
    if let Some(date) = rec["first-release-date"].as_str() {
        doc.push(Block::Field("First released", date.to_owned()));
    }
    if let Some(rel) = on_album(rec) {
        let date = rel["date"].as_str().map(|d| format!(" ({d})"));
        let value = format!("{}{}", text(&rel["title"]), date.unwrap_or_default());
        doc.push(Block::Field("Album", value));
    }

    let id = text(&rec["id"]);
    // MusicBrainz is busy at times. Show what loaded, and tell what did not.
    let mut missed = false;
    let mut keep = |r: Result<Option<Value>>| {
        r.unwrap_or_else(|_| {
            missed = true;
            None
        })
        .unwrap_or_default()
    };
    let full = keep(musicbrainz(
        &format!("recording/{id}"),
        &[("inc", "work-rels+artist-rels+tags")],
    ));
    push_people(&mut doc, &full["relations"]);
    push_tags(&mut doc, &full["tags"]);

    let work = full["relations"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["type"] == "performance")
        .map(|r| text(&r["work"]["id"]));
    let mut wiki = None;
    if let Some(work) = work {
        let w = keep(musicbrainz(
            &format!("work/{work}"),
            &[("inc", "artist-rels+url-rels")],
        ));
        push_people(&mut doc, &w["relations"]);
        wiki = wikidata_link(&w["relations"]);
    }
    let story = wiki.map(|q| {
        wikipedia(&q).unwrap_or_else(|_| {
            missed = true;
            None
        })
    });

    match story.flatten() {
        Some((story, url)) => {
            doc.push(Block::Heading("The story".into()));
            doc.push(Block::Text(story));
            doc.push(Block::Source(url));
        }
        None if missed => doc.push(Block::Text(
            "Some details did not load because a source is busy. Press r to try again.".into(),
        )),
        None => doc.push(Block::Text(
            "No story is known for this song. Wikipedia has no article for it.".into(),
        )),
    }
    doc.push(Block::Source(format!(
        "https://musicbrainz.org/recording/{id}"
    )));
    Ok(doc)
}

// -- Artist -----------------------------------------------------------------

/// Returns `None` when MusicBrainz has no artist with this name.
pub fn artist(name: &str) -> Result<Option<Doc>> {
    let query = format!("artist:\"{}\"", lucene(name));
    let found = musicbrainz("artist", &[("query", &query), ("limit", "5")])?.unwrap_or_default();
    let Some(hit) = found["artists"]
        .as_array()
        .and_then(|a| a.first())
        .filter(|a| a["score"].as_u64().unwrap_or(0) >= 90)
    else {
        return Ok(None);
    };
    let id = text(&hit["id"]);
    let a = musicbrainz(
        &format!("artist/{id}"),
        &[("inc", "url-rels+artist-rels+tags")],
    )?
    .unwrap_or_default();

    let mut doc = vec![Block::Heading(text(&a["name"]))];
    if let Some(d) = a["disambiguation"].as_str().filter(|d| !d.is_empty()) {
        doc.push(Block::Text(d.to_owned()));
    }
    if let Some(t) = a["type"].as_str() {
        doc.push(Block::Field("Type", t.to_owned()));
    }
    let place = [&a["area"]["name"], &a["begin-area"]["name"]]
        .iter()
        .filter_map(|v| v.as_str())
        .collect::<Vec<_>>();
    if let Some(p) = place.first() {
        doc.push(Block::Field("From", (*p).to_owned()));
    }
    let span = &a["life-span"];
    if let Some(begin) = span["begin"].as_str() {
        let end = span["end"].as_str().unwrap_or(if span["ended"] == true {
            "?"
        } else {
            "present"
        });
        doc.push(Block::Field("Active", format!("{begin} – {end}")));
    }
    push_tags(&mut doc, &a["tags"]);

    let rels = a["relations"].as_array().cloned().unwrap_or_default();
    let members: Vec<String> = rels
        .iter()
        .filter(|r| r["type"] == "member of band" && r["direction"] == "backward")
        .map(|r| {
            let years = match (r["begin"].as_str(), r["end"].as_str()) {
                (Some(b), Some(e)) => format!(" ({}–{})", year(b), year(e)),
                (Some(b), None) if r["ended"] != true => format!(" ({}–)", year(b)),
                _ => String::new(),
            };
            format!("{}{years}", text(&r["artist"]["name"]))
        })
        .collect();
    if !members.is_empty() {
        doc.push(Block::Heading("Members".into()));
        doc.extend(members.into_iter().map(|m| Block::Text(format!("• {m}"))));
    }

    if let Some((bio, url)) = wikidata_link(&a["relations"])
        .map(|q| wikipedia(&q))
        .transpose()?
        .flatten()
    {
        doc.push(Block::Heading("Biography".into()));
        doc.push(Block::Text(bio));
        doc.push(Block::Source(url));
    }
    doc.push(Block::Source(format!(
        "https://musicbrainz.org/artist/{id}"
    )));
    Ok(Some(doc))
}

// -- Wikipedia --------------------------------------------------------------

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

/// Returns the English Wikipedia summary and the page address.
fn wikipedia(qid: &str) -> Result<Option<(String, String)>> {
    let url = format!("https://www.wikidata.org/wiki/Special:EntityData/{qid}.json");
    let Some(data) = get_json(&url, &[])? else {
        return Ok(None);
    };
    let Some(title) = data["entities"][qid]["sitelinks"]["enwiki"]["title"].as_str() else {
        return Ok(None);
    };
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

// -- Helpers ----------------------------------------------------------------

fn push_people(doc: &mut Doc, relations: &Value) {
    for (kind, label) in [
        ("composer", "Composer"),
        ("lyricist", "Lyricist"),
        ("writer", "Writer"),
        ("producer", "Producer"),
    ] {
        let mut names: Vec<String> = relations
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["type"] == kind)
            .map(|r| text(&r["artist"]["name"]))
            .collect();
        names.dedup();
        if !names.is_empty() {
            doc.push(Block::Field(label, names.join(", ")));
        }
    }
}

fn push_tags(doc: &mut Doc, tags: &Value) {
    let mut tags: Vec<&Value> = tags.as_array().into_iter().flatten().collect();
    tags.sort_by_key(|t| std::cmp::Reverse(t["count"].as_i64().unwrap_or(0)));
    let names: Vec<&str> = tags
        .iter()
        .filter_map(|t| t["name"].as_str())
        .take(6)
        .collect();
    if !names.is_empty() {
        doc.push(Block::Field("Tags", names.join(", ")));
    }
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

fn lucene(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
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
    let mut out = title.to_owned();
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
    fn cleans_version_notes_from_titles() {
        assert_eq!(clean_title("Let It Be - Remastered 2009"), "Let It Be");
        assert_eq!(clean_title("Stay (feat. Justin Bieber)"), "Stay");
        assert_eq!(clean_title("Song 2"), "Song 2");
        assert_eq!(clean_title("Hey - You"), "Hey - You");
        assert_eq!(clean_title("Help! (Live)"), "Help! (Live)");
        assert_eq!(clean_title("Bohemian Rhapsody.m4a"), "Bohemian Rhapsody");
    }

    #[test]
    fn takes_the_first_artist() {
        assert_eq!(first_artist("Queen, David Bowie"), "Queen");
        assert_eq!(first_artist("Daft Punk feat. Pharrell"), "Daft Punk");
        assert_eq!(first_artist("Simon & Garfunkel"), "Simon & Garfunkel");
        assert_eq!(first_artist("Radiohead"), "Radiohead");
    }
}
