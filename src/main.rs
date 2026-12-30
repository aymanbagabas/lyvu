//! Lyvu: lyrics, song stories, and artist details for the song that plays
//! now, with player controls.

mod cache;
mod images;
mod lrc;
mod net;
mod ui;

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use nowplaying::{
    Artwork, Client, Event as PlayerEvent, PlaybackStatus, Player, Repeat, Status, Watch,
};
use uncurses::ansi::winop::REQUEST_WINDOW_PIXEL_SIZE;
use uncurses::buffer::Bounded;
use uncurses::event::{Event, Key, MouseButton};
use uncurses::program::{MouseTracking, Program, ProgramOptions, StdioProgram};
use uncurses::terminal::Terminal;

use crate::lrc::Lyrics;
use crate::net::{Doc, Track};

const USAGE: &str = "\
Usage: lyvu [--player NAME] [--list]

Show the lyrics, the story, and the artist of the song that plays now.

Options:
  -p, --player NAME  Follow the player whose identifier contains NAME
  -l, --list         List the players, with * at the current one, or
                     only the players that match --player
  -h, --help         Show this help
  -V, --version      Show the version";

/// The help screen: a key and what it does.
pub const KEYS: &[(&str, &str)] = &[
    ("a, Tab", "Go to the next view"),
    ("1 2 3", "Go to Lyrics, Song, or Artist"),
    ("j k, ↑ ↓", "Scroll"),
    ("u d", "Scroll a page up or down"),
    ("g G", "Go to the top or the bottom"),
    ("f", "Follow the sung line again"),
    ("Space", "Play or pause"),
    ("[ ]", "Previous or next track"),
    ("s", "Turn shuffle on or off"),
    ("r", "Repeat: off, the list, or the track"),
    ("← →", "Seek 5 seconds"),
    ("+ -", "Show the lyrics sooner or later"),
    ("p", "Follow the next player"),
    ("R", "Load the view again, and update the cache"),
    ("h", "Show or hide the header and the bars"),
    ("?", "Show or hide this help"),
    ("q", "Quit"),
];

/// The help screen for the mouse.
pub const MOUSE: &[(&str, &str)] = &[
    ("Lyrics line", "Seek to the line"),
    ("<< |> >>", "Previous, play or pause, next"),
    ("Progress bar", "Click or drag to seek"),
    ("Time, bar", "Wheel to seek 5 seconds"),
    ("View name", "Go to the next view"),
    ("Artwork", "Show it large"),
    ("Link", "Open it in the browser"),
    ("Wheel", "Scroll"),
];

/// A thing that a click does.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Line(usize),
    NextView,
    Toggle,
    Previous,
    Next,
    /// The time in the status bar, where the wheel seeks.
    Time,
    /// The progress bar, from column `x`, `width` columns wide.
    Progress {
        x: u16,
        width: u16,
    },
    Follow,
    Open(String),
    /// The artwork at the left of the header.
    Art,
}

/// A part of one screen row that a click acts on.
#[derive(Debug, Clone)]
pub struct Target {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub action: Action,
}

impl Target {
    pub fn contains_point(&self, x: u16, y: u16) -> bool {
        y == self.y && x >= self.x && x < self.x + self.width
    }
}

/// The step of a lyrics timing change.
const NUDGE_MS: i64 = 250;

#[derive(Debug, Clone)]
pub enum Load<T> {
    Idle,
    Loading,
    Ready(T),
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Lyrics,
    Song,
    Artist,
}

impl View {
    pub const ALL: [View; 3] = [View::Lyrics, View::Song, View::Artist];

    pub fn name(self) -> &'static str {
        match self {
            View::Lyrics => "lyrics",
            View::Song => "song",
            View::Artist => "artist",
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }
}

enum Fetched {
    Lyrics(Result<Option<Lyrics>, String>),
    Song(Result<Doc, String>),
    Artist(Result<Option<Doc>, String>),
    /// The song document with the gaps filled from MusicBrainz.
    SongMore(Doc),
    /// The artist document with the gaps filled from MusicBrainz.
    ArtistMore(Doc),
    /// All the sources of the song answered.
    SongDone,
    /// All the sources of the artist answered.
    ArtistDone,
    Art(Result<Option<images::Art>, String>),
    Photo(Result<Option<images::Art>, String>),
}

/// The names that the song or the artist view looks up.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Lookup {
    /// The names of the player, while the sources look.
    Player,
    /// The names of the player, after all the sources answered.
    PlayerDone,
    /// The names that the lyrics gave, kept because `R` can load the
    /// lyrics again before the lookup starts.
    Lyrics(Track),
}

/// The photo of the artist. It stays while the tracks have the same artist.
#[derive(Default)]
pub struct Photo {
    /// The artist in lowercase, which is also the cache key.
    artist: String,
    pub art: Option<images::Art>,
    /// The photo is to load when the artist view shows.
    wanted: bool,
    /// The generation of the photo loads. It changes only with the artist
    /// and with `R`, so a load in flight stays good for the next track of
    /// the same artist.
    live: Arc<AtomicU64>,
}

impl Photo {
    fn follow(&mut self, artist: &str) {
        let artist = artist.to_lowercase();
        if artist != self.artist {
            self.artist = artist;
            self.art = None;
            self.reload();
        }
    }

    fn reload(&mut self) {
        self.wanted = !self.artist.is_empty();
        self.live.fetch_add(1, Ordering::Relaxed);
    }

    fn generation(&self) -> u64 {
        self.live.load(Ordering::Relaxed)
    }
}

/// Everything that the screen shows.
pub struct State {
    /// The last status of each player, by identifier.
    pub players: BTreeMap<String, Status>,
    /// The player that the system selects.
    current: Option<String>,
    /// The part of an identifier that the user selected, if any.
    pub pinned: Option<String>,
    pub active: Option<String>,
    pub status: Option<Status>,
    status_at: Instant,
    pub track: Option<Track>,
    generation: u64,
    /// The generation, for the cache writes of the worker threads.
    live: Arc<AtomicU64>,
    pub lyrics: Load<Option<Lyrics>>,
    /// The names that the song and the artist views look up.
    song_by: Lookup,
    artist_by: Lookup,
    /// Set by `R` until the track changes, so that a second lookup with
    /// the names of the lyrics also skips the cache.
    reloaded: bool,
    pub song: Load<Doc>,
    pub artist: Load<Option<Doc>>,
    pub view: View,
    pub scroll: [usize; 3],
    pub follow: bool,
    pub bars: bool,
    pub help: bool,
    message: Option<(String, Instant)>,
    /// The parts of the screen that a click acts on, from the last frame.
    pub targets: Vec<Target>,
    /// The last mouse position.
    pub hover: Option<(u16, u16)>,
    /// The position that a press or a drag on the progress bar selects. The
    /// release seeks to it.
    pub scrub: Option<Duration>,
    /// How much sooner the lyrics show, in milliseconds.
    pub offset_ms: i64,
    /// Set by `R`: the next load skips the cache.
    refresh: bool,
    pub graphics: images::Graphics,
    pub art: Option<images::Art>,
    pub photo: Photo,
    /// The size of a cell in pixels (width, height), for the shape of the
    /// artwork.
    pub cell: (u16, u16),
    /// The artwork of the track is to load.
    art_wanted: bool,
    /// The artwork shows large over the other views.
    pub expanded: bool,
    tx: Sender<(u64, Fetched)>,
}

impl State {
    fn new(pinned: Option<String>, tx: Sender<(u64, Fetched)>) -> Self {
        State {
            players: BTreeMap::new(),
            current: None,
            pinned,
            active: None,
            status: None,
            status_at: Instant::now(),
            track: None,
            generation: 0,
            live: Arc::new(AtomicU64::new(0)),
            lyrics: Load::Idle,
            song_by: Lookup::Player,
            artist_by: Lookup::Player,
            reloaded: false,
            song: Load::Idle,
            artist: Load::Idle,
            view: View::Lyrics,
            scroll: [0; 3],
            follow: true,
            bars: true,
            help: false,
            message: None,
            targets: Vec::new(),
            hover: None,
            scrub: None,
            offset_ms: 0,
            refresh: false,
            graphics: images::Graphics::default(),
            art: None,
            photo: Photo::default(),
            cell: CELL,
            art_wanted: false,
            expanded: false,
            tx,
        }
    }

    /// The playback position now, estimated from the last report.
    pub fn position(&self) -> Option<Duration> {
        let status = self.status.as_ref()?;
        let mut pos = status.position?;
        if status.playback == PlaybackStatus::Playing {
            let rate = status.rate.unwrap_or(1.0).max(0.0);
            pos += self.status_at.elapsed().mul_f64(rate);
        }
        Some(match status.metadata.duration {
            Some(d) => pos.min(d),
            None => pos,
        })
    }

    /// The position to show: the drag position while a drag goes on.
    pub fn shown_position(&self) -> Option<Duration> {
        self.scrub.or_else(|| self.position())
    }

    /// The position in the lyrics, with the timing offset.
    pub fn lyrics_position(&self) -> Option<Duration> {
        let pos = self.shown_position()?.as_millis() as i64;
        Some(Duration::from_millis((pos + self.offset_ms).max(0) as u64))
    }

    /// The target under the point, if any.
    pub fn target_at(&self, x: u16, y: u16) -> Option<&Target> {
        self.targets.iter().find(|t| t.contains_point(x, y))
    }

    pub fn message(&self) -> Option<&str> {
        self.message
            .as_ref()
            .filter(|(_, at)| at.elapsed() < Duration::from_secs(4))
            .map(|(m, _)| m.as_str())
    }

    fn say(&mut self, message: impl Into<String>) {
        self.message = Some((message.into(), Instant::now()));
    }

    fn on_player(&mut self, event: PlayerEvent) {
        match event {
            PlayerEvent::Changed { id, status } => {
                self.players.insert(id, status);
            }
            PlayerEvent::Removed { id } => {
                self.players.remove(&id);
            }
            PlayerEvent::Current(id) => self.current = id,
            _ => return,
        }
        self.select();
    }

    /// Follows the pinned player, else the one that the system selects.
    fn select(&mut self) {
        let active = match &self.pinned {
            Some(q) => {
                let q = q.to_lowercase();
                self.players
                    .keys()
                    .find(|id| id.to_lowercase().contains(&q))
                    .cloned()
            }
            None => self
                .current
                .clone()
                .filter(|id| self.players.contains_key(id))
                .or_else(|| self.players.keys().next().cloned()),
        };
        let status = active.as_ref().and_then(|id| self.players.get(id)).cloned();
        if status != self.status || active != self.active {
            self.status_at = Instant::now();
        }
        self.active = active;
        self.status = status;

        let track = self.status.as_ref().and_then(|s| {
            let m = &s.metadata;
            let title = m.title.clone().filter(|t| !t.trim().is_empty())?;
            Some(Track {
                title,
                artist: m.artist.clone().unwrap_or_default(),
                album: m.album.clone().filter(|a| !a.is_empty()),
                duration: m.duration,
            })
        });
        let same = |a: &Track, b: &Track| {
            (&a.title, &a.artist, &a.album) == (&b.title, &b.artist, &b.album)
        };
        match (&mut self.track, track) {
            (Some(old), Some(new)) if same(old, &new) => {
                // Some players give the length after the title.
                old.duration = old.duration.or(new.duration);
            }
            (_, new) => {
                self.track = new;
                self.next_generation();
                self.refresh = false;
                self.lyrics = Load::Idle;
                self.song_by = Lookup::Player;
                self.artist_by = Lookup::Player;
                self.reloaded = false;
                self.song = Load::Idle;
                self.artist = Load::Idle;
                self.scroll = [0; 3];
                self.follow = true;
                self.offset_ms = 0;
                self.scrub = None;
                self.art = None;
                self.art_wanted = true;
                self.expanded = false;
                self.photo
                    .follow(self.track.as_ref().map_or("", |t| &t.artist));
            }
        }
    }

    /// Starts to load the lyrics, and the details of the visible view.
    fn load(&mut self) {
        self.retry_with_lyrics();
        let Some(track) = self.track.clone() else {
            return;
        };
        let generation = self.generation;
        // After `R`, skip the cache and replace its entries.
        let refresh = std::mem::take(&mut self.refresh);
        let key = cache::track_key(&track);
        let writer = |kind| cache::Writer::new(kind, key.clone(), generation, self.live.clone());
        if std::mem::take(&mut self.art_wanted)
            && let Some(id) = self.active.clone()
        {
            let (track, live) = (track.clone(), self.live.clone());
            spawn(&self.tx, generation, move || {
                let cache = |key: String| cache::Writer::new("art", key, generation, live.clone());
                Fetched::Art(load_art(&id, &track, refresh, cache))
            });
        }
        if self.view == View::Artist && std::mem::take(&mut self.photo.wanted) {
            let generation = self.photo.generation();
            let (key, live) = (self.photo.artist.clone(), self.photo.live.clone());
            let cache = cache::Writer::new("photo", key, generation, live);
            let artist = track.artist.clone();
            spawn(&self.tx, generation, move || {
                Fetched::Photo(load_photo(&artist, refresh, &cache))
            });
        }
        if let Load::Idle = self.lyrics {
            self.lyrics = Load::Loading;
            let (track, cache) = (track.clone(), writer("lyrics"));
            spawn(&self.tx, generation, move || {
                if !refresh && let Some(hit) = cache.load() {
                    return Fetched::Lyrics(Ok(Some(hit.value)));
                }
                let r = net::lyrics(&track);
                if let Ok(Some(lyrics)) = &r {
                    cache.store(lyrics, true);
                }
                Fetched::Lyrics(r)
            });
        }
        // The song goes in the cache under the names of the player, also
        // when the names of the lyrics found it.
        let names = |by: &Lookup| match by {
            Lookup::Lyrics(t) => t.clone(),
            _ => track.clone(),
        };
        let song_find = names(&self.song_by);
        let find = names(&self.artist_by);
        // Song and artist: the cache, or Wikidata, shows first. Then
        // MusicBrainz, which is slow, fills the gaps. Only a document from
        // sources that all answered goes in the cache. An entry without the
        // MusicBrainz part is incomplete, and the next load tries it again.
        match self.view {
            View::Song if matches!(self.song, Load::Idle) => {
                self.song = Load::Loading;
                let cache = writer("song");
                spawn_each(&self.tx, generation, Fetched::SongDone, move |send| {
                    let (doc, ok) = match cache.load::<Doc>().filter(|_| !refresh) {
                        Some(hit) if hit.complete => return send(Fetched::Song(Ok(hit.value))),
                        Some(hit) => {
                            send(Fetched::Song(Ok(hit.value.clone())));
                            (Some(hit.value), true)
                        }
                        None => {
                            let r = net::song(&song_find);
                            let ok = r.as_ref().is_ok_and(|d| !net::is_partial(d));
                            let doc = r.as_ref().ok().filter(|d| net::has_facts(d)).cloned();
                            if let Some(doc) = doc.as_ref().filter(|_| ok) {
                                cache.store(doc, false);
                            }
                            send(Fetched::Song(r));
                            (doc, ok)
                        }
                    };
                    // When MusicBrainz fails, the view and the cache entry stay
                    // as they are.
                    if let Ok(more) = net::song_more(&song_find, doc.clone()) {
                        if let Some(full) = more.doc.as_ref().or(doc.as_ref()).filter(|_| ok) {
                            cache.store(full, more.complete);
                        }
                        if let Some(full) = more.doc {
                            send(Fetched::SongMore(full));
                        }
                    }
                });
            }
            View::Artist if matches!(self.artist, Load::Idle) && find.artist.is_empty() => {
                self.artist = Load::Ready(None);
                if self.artist_by == Lookup::Player {
                    self.artist_by = Lookup::PlayerDone;
                }
            }
            View::Artist if matches!(self.artist, Load::Idle) => {
                self.artist = Load::Loading;
                let cache = cache::Writer::new(
                    "artist",
                    find.artist.to_lowercase(),
                    generation,
                    self.live.clone(),
                );
                spawn_each(&self.tx, generation, Fetched::ArtistDone, move |send| {
                    #[derive(serde::Serialize, serde::Deserialize)]
                    struct Found {
                        /// The name that the sources know.
                        name: String,
                        doc: Doc,
                    }
                    let (found, ok) = match cache.load::<Found>().filter(|_| !refresh) {
                        Some(hit) if hit.complete => {
                            return send(Fetched::Artist(Ok(Some(hit.value.doc))));
                        }
                        Some(hit) => {
                            send(Fetched::Artist(Ok(Some(hit.value.doc.clone()))));
                            (Some(hit.value), true)
                        }
                        None => {
                            let first = net::first_artist(&find.artist);
                            let mut name = find.artist.as_str();
                            let mut r = net::artist(name);
                            if matches!(r, Ok(None)) && first != name {
                                name = first;
                                r = net::artist(name);
                            }
                            let ok = r.is_ok();
                            let found = r.as_ref().ok().cloned().flatten().map(|doc| Found {
                                name: name.to_owned(),
                                doc,
                            });
                            if let Some(found) = &found {
                                cache.store(found, false);
                            }
                            send(Fetched::Artist(r));
                            (found, ok)
                        }
                    };
                    let name = found.as_ref().map_or_else(
                        || net::first_artist(&find.artist).to_owned(),
                        |f| f.name.clone(),
                    );
                    let doc = found.map(|f| f.doc);
                    if let Ok(more) = net::artist_more(&name, doc.clone()) {
                        if let Some(doc) = more.doc.clone().or(doc).filter(|_| ok) {
                            cache.store(&Found { name, doc }, more.complete);
                        }
                        if let Some(full) = more.doc {
                            send(Fetched::ArtistMore(full));
                        }
                    }
                });
            }
            _ => {}
        }
    }

    fn on_fetched(&mut self, generation: u64, fetched: Fetched) {
        if let Fetched::Photo(r) = fetched {
            // A failure keeps the photo that shows, if any.
            if let Ok(art) = r
                && generation == self.photo.generation()
            {
                self.photo.art = art;
            }
            return;
        }
        if generation != self.generation {
            return;
        }
        fn done<T>(r: Result<T, String>) -> Load<T> {
            r.map_or_else(Load::Failed, Load::Ready)
        }
        match fetched {
            Fetched::Lyrics(r) => self.lyrics = done(r),
            Fetched::Song(r) => self.song = done(r),
            Fetched::Artist(r) => self.artist = done(r),
            Fetched::SongMore(doc) => self.song = Load::Ready(doc),
            Fetched::ArtistMore(doc) => self.artist = Load::Ready(Some(doc)),
            // A failure keeps the artwork that shows, if any.
            Fetched::Art(Ok(art)) => {
                self.art = art;
                self.expanded &= self.art.is_some();
            }
            Fetched::SongDone if self.song_by == Lookup::Player => {
                self.song_by = Lookup::PlayerDone;
            }
            Fetched::ArtistDone if self.artist_by == Lookup::Player => {
                self.artist_by = Lookup::PlayerDone;
            }
            Fetched::SongDone | Fetched::ArtistDone => {}
            Fetched::Art(Err(_)) | Fetched::Photo(_) => {}
        }
    }

    /// The title and the artist that the lyrics give, when they are not
    /// the names of the player.
    fn lyrics_track(&self) -> Option<Track> {
        let (Some(track), Load::Ready(Some(lyrics))) = (&self.track, &self.lyrics) else {
            return None;
        };
        let (title, artist) = lyrics.track.as_ref()?;
        let renamed = !net::same(&net::clean_title(title), &net::clean_title(&track.title))
            || !net::same(artist, &track.artist);
        renamed.then(|| Track {
            title: title.clone(),
            artist: artist.clone(),
            ..track.clone()
        })
    }

    /// Looks for the song or the artist again with the names that the
    /// lyrics give, when all the sources found nothing with the names of
    /// the player. Players can give names that the sources do not know,
    /// such as a video title. Each one looks again one time for each track.
    fn retry_with_lyrics(&mut self) {
        let Some(names) = self.lyrics_track() else {
            return;
        };
        if self.song_by == Lookup::PlayerDone
            && matches!(&self.song, Load::Ready(doc) if !net::has_facts(doc))
        {
            self.song_by = Lookup::Lyrics(names.clone());
            self.song = Load::Idle;
            self.refresh |= self.reloaded;
        }
        if self.artist_by == Lookup::PlayerDone && matches!(self.artist, Load::Ready(None)) {
            self.artist_by = Lookup::Lyrics(names);
            self.artist = Load::Idle;
            self.refresh |= self.reloaded;
        }
    }

    fn next_generation(&mut self) {
        self.generation += 1;
        self.live.store(self.generation, Ordering::Relaxed);
    }

    fn reload(&mut self) {
        // The new generation drops all loads in flight, so start them again.
        self.next_generation();
        self.refresh = true;
        self.art_wanted = true;
        self.reloaded = true;
        let view = self.view;
        if view == View::Lyrics || matches!(self.lyrics, Load::Loading) {
            self.lyrics = Load::Idle;
        }
        // A lookup that did not finish loses its last messages to the new
        // generation, so it starts again too, with the names of the player.
        let running = |by: &Lookup, idle: bool| *by == Lookup::Player && !idle;
        if view == View::Song
            || matches!(self.song, Load::Loading)
            || running(&self.song_by, matches!(self.song, Load::Idle))
        {
            self.song = Load::Idle;
            self.song_by = Lookup::Player;
        }
        if view == View::Artist
            || matches!(self.artist, Load::Loading)
            || running(&self.artist_by, matches!(self.artist, Load::Idle))
        {
            self.artist = Load::Idle;
            self.artist_by = Lookup::Player;
        }
        if view == View::Artist {
            self.photo.reload();
        }
    }

    fn next_view(&mut self) {
        self.view = View::ALL[(self.view.index() + 1) % View::ALL.len()];
    }

    fn scroll_by(&mut self, delta: isize) {
        if self.view == View::Lyrics {
            self.follow = false;
        }
        let s = &mut self.scroll[self.view.index()];
        *s = s.saturating_add_signed(delta);
    }
}

/// Finds the handle of a player from the watch.
fn find_player(client: &Client, id: &str) -> nowplaying::Result<Option<Player>> {
    // An identifier is the app, with `#2` and so on for later sessions.
    // A watch can number the sessions of one app in another order, so
    // the only session of the same app also matches. Never fall back to
    // another app: on macOS, the current player can be another app.
    let app = id.split('#').next().unwrap_or(id);
    let mut same_app: Vec<Player> = Vec::new();
    for p in client.players()? {
        if p.id() == id {
            return Ok(Some(p));
        }
        if p.app() == app {
            same_app.push(p);
        }
    }
    Ok((same_app.len() == 1).then(|| same_app.remove(0)))
}

/// Loads the artwork of the track: from the player `id`, else from the
/// web. Only the images that Lyvu downloads go in the cache.
///
/// This runs on a worker thread with its own client, because a call to the
/// player can be slow, and the main thread keeps its client for commands.
fn load_art(
    id: &str,
    track: &Track,
    refresh: bool,
    cache: impl Fn(String) -> cache::Writer,
) -> Result<Option<images::Art>, String> {
    let decode = |data: &[u8]| images::decode(data, images::COVER);
    let download = |key: String, url: &dyn Fn() -> Result<Option<String>, String>| {
        let cache = cache(key);
        if !refresh && let Some(art) = cache.load_bytes().and_then(|d| decode(&d).ok()) {
            return Ok(Some(art));
        }
        let Some(url) = url()? else {
            return Ok(None);
        };
        let data = net::download(&url)?;
        let art = decode(&data)?;
        cache.store_bytes(&data);
        Ok(Some(art))
    };
    // When the player has no artwork, or it fails, try the web.
    let artwork = Client::new()
        .and_then(|c| find_player(&c, id))
        .and_then(|p| p.map_or(Ok(None), |p| p.artwork()))
        .ok()
        .flatten();
    let from_player = match artwork {
        Some(Artwork::Bytes { data, .. }) => decode(&data).ok(),
        Some(Artwork::Url(url)) if url.starts_with("http://") || url.starts_with("https://") => {
            download(url.clone(), &|| Ok(Some(url.clone())))
                .ok()
                .flatten()
        }
        _ => None,
    };
    match from_player {
        Some(art) => Ok(Some(art)),
        None => {
            let key = format!("{}\n{}", track.artist, track.title).to_lowercase();
            download(key, &|| net::artwork_url(track))
        }
    }
}

/// Loads the photo of the artist: from the cache, else from Wikidata, else
/// from Deezer. Wikidata comes first, but a source that has no photo, or
/// whose image fails, gives the turn to the next one.
fn load_photo(
    artist: &str,
    refresh: bool,
    cache: &cache::Writer,
) -> Result<Option<images::Art>, String> {
    let decode = |data: &[u8]| images::decode(data, images::PHOTO);
    if !refresh && let Some(art) = cache.load_bytes().and_then(|d| decode(&d).ok()) {
        return Ok(Some(art));
    }
    let mut error = None;
    for find in [net::wikidata_photo as fn(&str) -> _, net::deezer_photo] {
        let found = find(artist).and_then(|url| {
            let Some(url) = url else { return Ok(None) };
            let data = net::download(&url)?;
            decode(&data).map(|art| Some((data, art)))
        });
        match found {
            Ok(Some((data, art))) => {
                cache.store_bytes(&data);
                return Ok(Some(art));
            }
            Ok(None) => {}
            Err(e) => error = Some(e),
        }
    }
    error.map_or(Ok(None), Err)
}

fn spawn(
    tx: &Sender<(u64, Fetched)>,
    generation: u64,
    work: impl FnOnce() -> Fetched + Send + 'static,
) {
    let tx = tx.clone();
    thread::spawn(move || {
        let _ = tx.send((generation, work()));
    });
}

/// Runs work that sends more than one result, such as a first result and
/// then a fuller one.
fn spawn_each(
    tx: &Sender<(u64, Fetched)>,
    generation: u64,
    done: Fetched,
    work: impl FnOnce(&dyn Fn(Fetched)) + Send + 'static,
) {
    let tx = tx.clone();
    thread::spawn(move || {
        let send = |fetched| {
            let _ = tx.send((generation, fetched));
        };
        work(&send);
        send(done);
    });
}

struct App {
    client: Client,
    /// The handle of the followed player, kept for its commands, with the
    /// identifier that the watch gives it.
    player: Option<(String, Player)>,
    watch: Option<Watch>,
    watch_retry: Instant,
    state: State,
    rx: Receiver<(u64, Fetched)>,
}

impl App {
    fn poll(&mut self) {
        while let Some(watch) = &mut self.watch {
            match watch.next_timeout(Duration::ZERO) {
                Some(Ok(event)) => self.state.on_player(event),
                Some(Err(err)) => self.state.say(err.to_string()),
                None if watch.is_finished() => {
                    self.watch = None;
                    self.watch_retry = Instant::now() + Duration::from_secs(3);
                    self.state.say("Lost the connection to the players.");
                }
                None => break,
            }
        }
        if self.watch.is_none() && Instant::now() >= self.watch_retry {
            match self.client.watch() {
                Ok(w) => {
                    // The new watch reports every player again.
                    self.state.players.clear();
                    self.watch = Some(w);
                }
                Err(_) => self.watch_retry = Instant::now() + Duration::from_secs(3),
            }
        }
        while let Ok((generation, fetched)) = self.rx.try_recv() {
            self.state.on_fetched(generation, fetched);
        }
        self.state.load();
    }

    /// Sends a command to the followed player. A command that `repeats` gives
    /// the same result when the player gets it two times.
    fn command(
        &mut self,
        name: &str,
        repeats: bool,
        run: impl Fn(&Player) -> nowplaying::Result<()>,
    ) {
        let Some(id) = self.state.active.clone() else {
            return self.state.say("No player to control.");
        };
        if let Some((kept, p)) = &self.player
            && *kept == id
        {
            // A kept handle can stop working, for example on macOS when the
            // app starts again. Then get a new handle. Send the command again
            // only if it repeats: the player can have done it before the
            // error, and a second `next` skips two tracks.
            match run(p) {
                Ok(()) => return,
                Err(err) => {
                    self.player = None;
                    if !repeats {
                        return self.state.say(format!("Cannot {name}: {err}"));
                    }
                }
            }
        }
        let result = match find_player(&self.client, &id) {
            Ok(Some(p)) => run(&self.player.insert((id, p)).1),
            Ok(None) => {
                return self
                    .state
                    .say(format!("Cannot {name}: {id} cannot take commands now."));
            }
            Err(err) => Err(err),
        };
        if let Err(err) = result {
            self.state.say(format!("Cannot {name}: {err}"));
        }
    }

    /// Sends pause or play for the known state. The toggle command makes
    /// some players, such as QuickTime, jump to another position.
    fn play_pause(&mut self) {
        let Some(status) = &self.state.status else {
            return self.state.say("No player to control.");
        };
        let caps = status.capabilities;
        match status.playback {
            PlaybackStatus::Playing if caps.pause => self.command("pause", true, Player::pause),
            PlaybackStatus::Paused | PlaybackStatus::Stopped if caps.play => {
                self.command("play", true, Player::play)
            }
            _ => self.command("play or pause", false, Player::toggle),
        }
    }

    /// Turns shuffle on or off, from the known state.
    fn shuffle(&mut self) {
        let Some(status) = &self.state.status else {
            return self.state.say("No player to control.");
        };
        if !status.capabilities.shuffle {
            return self.state.say("This player cannot shuffle.");
        }
        let on = status.shuffle != Some(true);
        let name = if on {
            "turn shuffle on"
        } else {
            "turn shuffle off"
        };
        self.command(name, true, |p| p.set_shuffle(on));
    }

    /// Goes to the next repeat mode, from the known state: off, the list,
    /// then the track.
    fn repeat(&mut self) {
        let Some(status) = &self.state.status else {
            return self.state.say("No player to control.");
        };
        if !status.capabilities.repeat {
            return self.state.say("This player cannot repeat.");
        }
        let (mode, name) = match status.repeat {
            Some(Repeat::List) => (Repeat::Track, "repeat the track"),
            Some(Repeat::Track) => (Repeat::Off, "turn repeat off"),
            _ => (Repeat::List, "repeat the list"),
        };
        self.command(name, true, |p| p.set_repeat(mode));
    }

    fn seek(&mut self, to: Duration) {
        if self
            .state
            .status
            .as_ref()
            .is_some_and(|s| !s.capabilities.seek)
        {
            return self.state.say("This player cannot seek.");
        }
        self.command("seek", true, |p| p.set_position(to));
    }

    fn seek_by(&mut self, forward: bool) {
        let Some(pos) = self.state.position() else {
            return;
        };
        let step = Duration::from_secs(5);
        self.seek(if forward {
            pos + step
        } else {
            pos.saturating_sub(step)
        });
    }

    /// Goes from the current player to each player in turn, then back.
    fn next_player(&mut self) {
        let s = &mut self.state;
        let ids: Vec<&String> = s.players.keys().collect();
        let next = match (&s.pinned, &s.active) {
            (Some(_), Some(active)) => ids
                .iter()
                .position(|id| *id == active)
                .and_then(|i| ids.get(i + 1)),
            _ => ids.first(),
        };
        s.pinned = next.map(|id| (*id).clone());
        let message = match &s.pinned {
            Some(id) => format!("Following {id}"),
            None => "Following the current player".into(),
        };
        s.select();
        s.say(message);
    }

    /// Returns `false` to quit.
    fn on_event(&mut self, event: Event, height: u16) -> bool {
        if self.state.graphics.take(&event) {
            return true;
        }
        if self.state.expanded {
            return self.on_expanded_event(event);
        }
        match event {
            Event::KeyPress(key) => return self.on_key(&key, height),
            Event::MouseWheel(m) => {
                self.state.hover = Some((m.x, m.y));
                let up = match m.button {
                    MouseButton::WheelUp => true,
                    MouseButton::WheelDown => false,
                    _ => return true,
                };
                match self.state.target_at(m.x, m.y).map(|t| &t.action) {
                    Some(Action::Time | Action::Progress { .. }) => self.seek_by(!up),
                    _ => self.state.scroll_by(if up { -3 } else { 3 }),
                }
            }
            Event::MouseClick(m) if m.button == MouseButton::Left => {
                self.state.hover = Some((m.x, m.y));
                if self.state.help {
                    self.state.help = false;
                } else if let Some(t) = self.state.target_at(m.x, m.y).cloned() {
                    self.act(t.action, m.x);
                }
            }
            Event::MouseMove(m) => {
                self.state.hover = Some((m.x, m.y));
                if self.state.scrub.is_some() {
                    self.state.scrub = self.progress_at(m.x);
                }
            }
            Event::MouseRelease(_) => {
                if let Some(to) = self.state.scrub.take() {
                    self.state.follow = true;
                    self.seek(to);
                }
            }
            Event::FocusOut => self.state.hover = None,
            _ => {}
        }
        true
    }

    /// While the artwork shows large, a click, Esc, or `q` closes it, and
    /// other events do nothing.
    fn on_expanded_event(&mut self, event: Event) -> bool {
        match event {
            Event::KeyPress(key) if key.matches("ctrl+c") => return false,
            Event::KeyPress(key) if key.matches_any(["q", "escape"]) => self.state.expanded = false,
            Event::MouseClick(_) => self.state.expanded = false,
            Event::MouseMove(m) => self.state.hover = Some((m.x, m.y)),
            _ => {}
        }
        true
    }

    fn act(&mut self, action: Action, x: u16) {
        match action {
            Action::Line(i) => {
                let time = match &self.state.lyrics {
                    Load::Ready(Some(l)) => l.lines[i].time,
                    _ => None,
                };
                if let Some(time) = time {
                    // Seek so that the line shows at once, with the offset.
                    let ms = time.as_millis() as i64 - self.state.offset_ms;
                    self.state.follow = true;
                    self.seek(Duration::from_millis(ms.max(0) as u64));
                }
            }
            Action::NextView => self.state.next_view(),
            Action::Toggle => self.play_pause(),
            Action::Previous => self.command("go to the previous track", false, Player::previous),
            Action::Next => self.command("go to the next track", false, Player::next),
            Action::Time => {}
            Action::Progress { .. } => {
                if self
                    .state
                    .status
                    .as_ref()
                    .is_some_and(|s| s.capabilities.seek)
                {
                    self.state.scrub = self.progress_at(x);
                } else {
                    self.state.say("This player cannot seek.");
                }
            }
            Action::Follow => self.state.follow = true,
            Action::Art => self.state.expanded = true,
            Action::Open(url) => {
                if let Err(err) = open_url(&url) {
                    self.state.say(format!("Cannot open {url}: {err}"));
                }
            }
        }
    }

    /// The track position at column `x` of the progress bar. A column out
    /// of the bar gives the nearest end, so a drag can go past the ends.
    fn progress_at(&self, x: u16) -> Option<Duration> {
        let duration = self.state.status.as_ref()?.metadata.duration?;
        let (start, width) = self.state.targets.iter().find_map(|t| match t.action {
            Action::Progress { x, width } => Some((x, width)),
            _ => None,
        })?;
        let cell = x.clamp(start, start + width - 1) - start;
        let fraction = if width > 1 {
            cell as f64 / (width - 1) as f64
        } else {
            0.0
        };
        Some(duration.mul_f64(fraction))
    }

    /// Shows the lyrics sooner or later.
    fn nudge(&mut self, sooner: bool) {
        let s = &mut self.state;
        s.offset_ms += if sooner { NUDGE_MS } else { -NUDGE_MS };
        s.follow = true;
    }

    fn on_key(&mut self, key: &Key, height: u16) -> bool {
        let page = ui::body(&self.state, height).1.max(1) as isize;
        let s = &mut self.state;
        if key.matches_any(["q", "ctrl+c"]) {
            return false;
        }
        if s.help {
            s.help = false;
            return true;
        }
        let views = View::ALL.len();
        if key.matches_any(["a", "tab"]) {
            s.next_view();
        } else if key.matches("shift+tab") {
            s.view = View::ALL[(s.view.index() + views - 1) % views];
        } else if let Some(i) = ["1", "2", "3"].iter().position(|k| key.matches(k)) {
            s.view = View::ALL[i];
        } else if key.matches_any(["j", "down"]) {
            s.scroll_by(1);
        } else if key.matches_any(["k", "up"]) {
            s.scroll_by(-1);
        } else if key.matches_any(["d", "pagedown", "ctrl+d"]) {
            s.scroll_by(page);
        } else if key.matches_any(["u", "pageup", "ctrl+u"]) {
            s.scroll_by(-page);
        } else if key.matches_any(["g", "home"]) {
            s.scroll_by(isize::MIN);
        } else if key.matches_any(["G", "end"]) {
            s.scroll_by(isize::MAX);
        } else if key.matches("f") {
            s.follow = true;
        } else if key.matches("h") {
            s.bars = !s.bars;
        } else if key.matches("?") {
            s.help = true;
        } else if key.matches("R") {
            s.reload();
        } else if key.matches("p") {
            self.next_player();
        } else if key.matches("space") {
            self.play_pause();
        } else if key.matches("]") {
            self.command("go to the next track", false, Player::next);
        } else if key.matches("[") {
            self.command("go to the previous track", false, Player::previous);
        } else if key.matches("s") {
            self.shuffle();
        } else if key.matches("r") {
            self.repeat();
        } else if key.matches_any(["+", "="]) {
            self.nudge(true);
        } else if key.matches("-") {
            self.nudge(false);
        } else if key.matches("right") {
            self.seek_by(true);
        } else if key.matches("left") {
            self.seek_by(false);
        }
        true
    }
}

fn main() {
    let mut pinned = None;
    let mut list = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return println!("{USAGE}"),
            "-V" | "--version" => return println!("lyvu {}", env!("CARGO_PKG_VERSION")),
            "-p" | "--player" => match args.next() {
                Some(name) => pinned = Some(name),
                None => fail("--player needs a NAME"),
            },
            "-l" | "--list" => list = true,
            other => fail(&format!("unknown argument {other:?}\n\n{USAGE}")),
        }
    }
    let client = Client::new().unwrap_or_else(|e| fail(&format!("cannot reach the players: {e}")));
    if list {
        return list_players(&client, pinned.as_deref())
            .unwrap_or_else(|e| fail(&format!("cannot list the players: {e}")));
    }
    let watch = client
        .watch()
        .unwrap_or_else(|e| fail(&format!("cannot watch the players: {e}")));
    thread::spawn(cache::prune);
    if let Err(err) = run(client, watch, pinned) {
        fail(&err.to_string());
    }
}

/// Prints each player with its state and track, as `now list` does. A
/// `pinned` name keeps only the players that `--player` can follow.
fn list_players(client: &Client, pinned: Option<&str>) -> nowplaying::Result<()> {
    let current = client.current()?.map(|p| p.id().to_owned());
    let pinned = pinned.map(str::to_lowercase);
    for p in client.players()? {
        if pinned
            .as_ref()
            .is_some_and(|q| !p.id().to_lowercase().contains(q))
        {
            continue;
        }
        let mark = if current.as_deref() == Some(p.id()) {
            '*'
        } else {
            ' '
        };
        // One player that does not answer must not hide the others.
        let (playback, track) = match p.status() {
            Ok(status) => {
                let m = status.metadata;
                let track = [m.artist, m.title]
                    .into_iter()
                    .flatten()
                    .filter(|s| !s.trim().is_empty())
                    .collect::<Vec<_>>()
                    .join(" - ");
                (status.playback.to_string(), track)
            }
            Err(_) => ("unknown".to_owned(), String::new()),
        };
        println!("{mark} {:<40} {playback:<8} {track}", p.id());
    }
    Ok(())
}

/// Writes an offset such as `+0.25s`.
pub fn offset_label(ms: i64) -> String {
    format!(
        "{}{:.2}s",
        if ms < 0 { "-" } else { "+" },
        ms.abs() as f64 / 1000.0
    )
}

fn open_url(url: &str) -> io::Result<()> {
    use std::process::{Command, Stdio};
    let mut cmd = if cfg!(target_os = "macos") {
        Command::new("open")
    } else if cfg!(windows) {
        let mut c = Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler");
        c
    } else {
        Command::new("xdg-open")
    };
    cmd.arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
}

/// The cell size when the terminal does not give its size in pixels. Cells
/// are about twice as high as they are wide.
const CELL: (u16, u16) = (1, 2);

/// The size of a cell in pixels, from the window size. It is `None` when
/// the terminal does not give the window size in pixels.
fn cell_size(program: &StdioProgram) -> Option<(u16, u16)> {
    program
        .get_window_size()
        .ok()
        .and_then(|w| w.estimated_cell_pixel_size())
        .map(|c| (c.width, c.height))
}

/// The size of a cell in pixels, from a window of `pixels` and `cells`.
fn cell_from(pixels: (u16, u16), cells: (u16, u16)) -> Option<(u16, u16)> {
    let (w, h) = (
        pixels.0.checked_div(cells.0)?,
        pixels.1.checked_div(cells.1)?,
    );
    (w > 0 && h > 0).then_some((w, h))
}

fn fail(message: &str) -> ! {
    eprintln!("lyvu: {message}");
    std::process::exit(1);
}

/// Waits for the replies to the graphics query, so that they do not go to
/// the shell after Lyvu stops. Then deletes the kitty image.
fn quit(program: &mut StdioProgram, graphics: &mut images::Graphics) -> io::Result<()> {
    // A terminal answers in some milliseconds. The limit is for a terminal
    // that does not answer at all.
    let end = Instant::now() + Duration::from_secs(1);
    while graphics.querying {
        let Some(left) = end.checked_duration_since(Instant::now()) else {
            break;
        };
        if let Some(event) = program.read_event_timeout(left)? {
            graphics.take(&event);
        }
    }
    if graphics.kitty {
        images::delete(program.screen_mut())?;
        program.screen_mut().flush()?;
    }
    Ok(())
}

fn run(client: Client, watch: Watch, pinned: Option<String>) -> io::Result<()> {
    let (tx, rx) = mpsc::channel();
    let mut app = App {
        client,
        player: None,
        watch: Some(watch),
        watch_retry: Instant::now(),
        state: State::new(pinned, tx),
        rx,
    };
    let mut program = Program::with_options(
        Terminal::stdio(),
        ProgramOptions {
            // Motion reports give hover and drags on the progress bar.
            mouse: Some(MouseTracking::MOTION),
            ..ProgramOptions::default()
        },
    )?;
    let result = (|| {
        program.init()?;
        program.enter_alt_screen()?;
        program.hide_cursor()?;
        program.enable_focus_events()?;
        // The replies come as events. Until then, the artwork uses half
        // blocks and the default cell size. The pixel size request goes
        // before the graphics query, which waits for the last reply.
        match cell_size(&program) {
            Some(cell) => app.state.cell = cell,
            None => program.screen_mut().write_all(REQUEST_WINDOW_PIXEL_SIZE)?,
        }
        app.state.graphics.query(program.screen_mut())?;
        let mut title = String::new();
        let mut hand = false;
        loop {
            app.poll();
            ui::draw(&mut app.state, program.screen_mut());
            // The kitty commands of the frame go out before it.
            for art in [&mut app.state.art, &mut app.state.photo.art]
                .into_iter()
                .flatten()
            {
                program.screen_mut().write_all(&art.take_output())?;
            }
            program.screen_mut().render()?;

            // Like Lyvi, the terminal title is the header.
            let header = ui::header(&app.state);
            if header != title {
                program.set_title(&header)?;
                title = header;
            }

            // Show a hand over things that a click acts on.
            let over = app.state.hover.is_some_and(|(x, y)| {
                app.state.scrub.is_some()
                    || app
                        .state
                        .target_at(x, y)
                        .is_some_and(|t| t.action != Action::Time)
            });
            if over != hand {
                hand = over;
                if hand {
                    program.set_pointer_shape("pointer")?;
                } else {
                    program.reset_pointer_shape()?;
                }
            }

            // Wake each 50 ms to move the sung word on.
            let Some(mut event) = program.read_event_timeout(Duration::from_millis(50))? else {
                continue;
            };
            loop {
                match event {
                    Event::Resize(_) => {
                        program.autoresize()?;
                        match cell_size(&program) {
                            Some(cell) => app.state.cell = cell,
                            None => {
                                program.request_window_pixel_size()?;
                                app.state.graphics.fence(program.screen_mut())?;
                            }
                        }
                    }
                    Event::WindowPixelSize(px) => {
                        let screen = program.screen();
                        let cells = (screen.width(), screen.height());
                        if let Some(cell) = cell_from((px.width, px.height), cells) {
                            app.state.cell = cell;
                        }
                    }
                    _ => {}
                }
                let height = program.screen().height();
                if !app.on_event(event, height) {
                    return quit(&mut program, &mut app.state.graphics);
                }
                match program.try_read_event()? {
                    Some(next) => event = next,
                    None => break,
                }
            }
        }
    })();
    let finish = program.finish();
    result.and(finish)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::Block;

    #[test]
    fn looks_again_with_the_names_of_the_lyrics() {
        let mut state = State::new(None, mpsc::channel().0);
        state.track = Some(Track {
            title: "Hotel California (Official Video)".into(),
            artist: "EaglesVEVO".into(),
            album: None,
            duration: None,
        });
        let mut lyrics = Lyrics::plain("On a dark desert highway", "LRCLIB".into());
        lyrics.track = Some(("Hotel California".into(), "Eagles".into()));
        state.lyrics = Load::Ready(Some(lyrics.clone()));
        let not_found = || Load::Ready(vec![Block::Text("Wikidata has no song.".into())]);
        state.song = not_found();
        state.artist = Load::Ready(None);

        // MusicBrainz can still find the song with the names of the player.
        state.retry_with_lyrics();
        assert!(matches!(state.song, Load::Ready(_)));

        // Each one looks again when all of its sources answered.
        state.on_fetched(0, Fetched::SongDone);
        state.retry_with_lyrics();
        assert!(matches!(&state.song_by, Lookup::Lyrics(t) if t.artist == "Eagles"));
        assert!(matches!(state.song, Load::Idle));
        assert!(matches!(state.artist, Load::Ready(None)));
        let found = state.lyrics_track().unwrap();
        assert_eq!(
            (found.title.as_str(), found.artist.as_str()),
            ("Hotel California", "Eagles")
        );
        state.on_fetched(0, Fetched::ArtistDone);
        state.retry_with_lyrics();
        assert!(matches!(state.artist_by, Lookup::Lyrics(_)));

        // It looks again only one time for each track.
        state.song = not_found();
        state.on_fetched(0, Fetched::SongDone);
        state.retry_with_lyrics();
        assert!(matches!(state.song, Load::Ready(_)));

        // After `R`, the second look skips the cache too. The done message
        // of the old generation does not count.
        state.view = View::Song;
        state.reload();
        state.refresh = false;
        state.song = not_found();
        state.on_fetched(0, Fetched::SongDone);
        state.retry_with_lyrics();
        assert_eq!(state.song_by, Lookup::Player);
        state.on_fetched(state.generation, Fetched::SongDone);
        state.retry_with_lyrics();
        assert!(state.refresh && matches!(state.song, Load::Idle));

        // `R` on the lyrics keeps the names of a second look that did not
        // start yet, but it starts a running one again from the player.
        state.view = View::Lyrics;
        state.song_by = Lookup::Lyrics(found.clone());
        state.song = Load::Idle;
        state.artist = Load::Loading;
        state.reload();
        assert_eq!(state.song_by, Lookup::Lyrics(found));
        assert!(matches!(state.lyrics, Load::Idle) && state.lyrics_track().is_none());
        assert_eq!(state.artist_by, Lookup::Player);
        assert!(matches!(state.artist, Load::Idle));

        // The same names cannot find more, so it does not look again.
        lyrics.track = Some((
            "hotel california (official video)".into(),
            "eaglesvevo".into(),
        ));
        state.lyrics = Load::Ready(Some(lyrics));
        assert!(state.lyrics_track().is_none());
    }

    #[test]
    fn gives_the_cell_size_from_the_window_pixels() {
        assert_eq!(cell_from((800, 480), (100, 24)), Some((8, 20)));
        // A terminal that does not know its pixel size can answer zeros.
        assert_eq!(cell_from((0, 0), (100, 24)), None);
        assert_eq!(cell_from((800, 480), (0, 0)), None);
    }

    #[test]
    fn the_photo_loads_again_only_for_another_artist() {
        let mut photo = Photo::default();
        photo.follow("Queen");
        assert!(std::mem::take(&mut photo.wanted));
        let generation = photo.generation();
        photo.art = Some(images::test_art(images::PHOTO, image::RgbImage::new(1, 1)));
        photo.follow("QUEEN");
        assert!(!photo.wanted && photo.art.is_some());
        assert_eq!(photo.generation(), generation);
        photo.follow("Supertramp");
        assert!(photo.wanted && photo.art.is_none());
        photo.follow("");
        assert!(!photo.wanted);
    }
}
