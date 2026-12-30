//! Lyvu: lyrics, song stories, and artist details for the song that plays
//! now, with player controls.

mod cache;
mod lrc;
mod net;
mod ui;

use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use nowplaying::{Client, Event as PlayerEvent, PlaybackStatus, Player, Status, Watch};
use uncurses::buffer::Bounded;
use uncurses::event::{Event, Key, MouseButton};
use uncurses::program::{MouseTracking, Program, ProgramOptions};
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
    ("← →", "Seek 5 seconds"),
    ("+ -", "Show the lyrics sooner or later"),
    ("p", "Follow the next player"),
    ("r", "Load the view again, and update the cache"),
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
    /// Set by `r`: the next load skips the cache.
    refresh: bool,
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
                self.song = Load::Idle;
                self.artist = Load::Idle;
                self.scroll = [0; 3];
                self.follow = true;
                self.offset_ms = 0;
                self.scrub = None;
            }
        }
    }

    /// Starts to load the lyrics, and the details of the visible view.
    fn load(&mut self) {
        let Some(track) = self.track.clone() else {
            return;
        };
        let generation = self.generation;
        // After `r`, skip the cache and replace its entries.
        let refresh = std::mem::take(&mut self.refresh);
        let key = cache::track_key(&track);
        let writer = |kind| cache::Writer::new(kind, key.clone(), generation, self.live.clone());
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
        // Song and artist: the cache, or Wikidata, shows first. Then
        // MusicBrainz, which is slow, fills the gaps. Only a document from
        // sources that all answered goes in the cache. An entry without the
        // MusicBrainz part is incomplete, and the next load tries it again.
        match self.view {
            View::Song if matches!(self.song, Load::Idle) => {
                self.song = Load::Loading;
                let cache = writer("song");
                spawn_each(&self.tx, generation, move |send| {
                    let (doc, ok) = match cache.load::<Doc>().filter(|_| !refresh) {
                        Some(hit) if hit.complete => return send(Fetched::Song(Ok(hit.value))),
                        Some(hit) => {
                            send(Fetched::Song(Ok(hit.value.clone())));
                            (Some(hit.value), true)
                        }
                        None => {
                            let r = net::song(&track);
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
                    if let Ok(more) = net::song_more(&track, doc.clone()) {
                        if let Some(full) = more.doc.as_ref().or(doc.as_ref()).filter(|_| ok) {
                            cache.store(full, more.complete);
                        }
                        if let Some(full) = more.doc {
                            send(Fetched::SongMore(full));
                        }
                    }
                });
            }
            View::Artist if matches!(self.artist, Load::Idle) && track.artist.is_empty() => {
                self.artist = Load::Ready(None);
            }
            View::Artist if matches!(self.artist, Load::Idle) => {
                self.artist = Load::Loading;
                let cache = cache::Writer::new(
                    "artist",
                    track.artist.to_lowercase(),
                    generation,
                    self.live.clone(),
                );
                spawn_each(&self.tx, generation, move |send| {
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
                            let first = net::first_artist(&track.artist);
                            let mut name = track.artist.as_str();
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
                        || net::first_artist(&track.artist).to_owned(),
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
        let view = self.view;
        if view == View::Lyrics || matches!(self.lyrics, Load::Loading) {
            self.lyrics = Load::Idle;
        }
        if view == View::Song || matches!(self.song, Load::Loading) {
            self.song = Load::Idle;
        }
        if view == View::Artist || matches!(self.artist, Load::Loading) {
            self.artist = Load::Idle;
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

fn spawn(
    tx: &Sender<(u64, Fetched)>,
    generation: u64,
    work: impl FnOnce() -> Fetched + Send + 'static,
) {
    spawn_each(tx, generation, move |send| send(work()));
}

/// Runs work that sends more than one result, such as a first result and
/// then a fuller one.
fn spawn_each(
    tx: &Sender<(u64, Fetched)>,
    generation: u64,
    work: impl FnOnce(&dyn Fn(Fetched)) + Send + 'static,
) {
    let tx = tx.clone();
    thread::spawn(move || {
        work(&|fetched| {
            let _ = tx.send((generation, fetched));
        })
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
        let result = match self.find_player(&id) {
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

    /// Finds the handle of a player from the watch.
    fn find_player(&self, id: &str) -> nowplaying::Result<Option<Player>> {
        // An identifier is the app, with `#2` and so on for later sessions.
        // A watch can number the sessions of one app in another order, so
        // the only session of the same app also matches. Never fall back to
        // another app: on macOS, the current player can be another app.
        let app = id.split('#').next().unwrap_or(id);
        let mut same_app: Vec<Player> = Vec::new();
        for p in self.client.players()? {
            if p.id() == id {
                return Ok(Some(p));
            }
            if p.app() == app {
                same_app.push(p);
            }
        }
        Ok((same_app.len() == 1).then(|| same_app.remove(0)))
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
        let page = height.saturating_sub(4).max(1) as isize;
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
        } else if key.matches("r") {
            s.reload();
        } else if key.matches("p") {
            self.next_player();
        } else if key.matches("space") {
            self.play_pause();
        } else if key.matches("]") {
            self.command("go to the next track", false, Player::next);
        } else if key.matches("[") {
            self.command("go to the previous track", false, Player::previous);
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

fn fail(message: &str) -> ! {
    eprintln!("lyvu: {message}");
    std::process::exit(1);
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
        let mut title = String::new();
        let mut hand = false;
        loop {
            app.poll();
            ui::draw(&mut app.state, program.screen_mut());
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
                if let Event::Resize(_) = event {
                    program.autoresize()?;
                }
                let height = program.screen().height();
                if !app.on_event(event, height) {
                    return Ok(());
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
