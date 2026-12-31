//! Drawing, in the layout of the old Lyvi: one column of text under a
//! two-line header with the title in bold and the artist, and a status bar
//! at the bottom with the view name and the scroll position. Lyvu adds
//! playback buttons and the time at the left of the status bar.
//!
//! The album artwork shows at the left of the header in the lyrics view,
//! and at the top of the song view. A click on the header artwork shows it
//! large over the screen. The artist photo shows at the top of the artist
//! view.
//!
//! On a short screen, the parts that matter least go first. On two rows,
//! the mini view shows only the header, with the time and the playback
//! buttons at the right.
//!
//! Each clickable part adds a [`Target`] while it is drawn, so the mouse
//! acts on what the last frame showed.

use nowplaying::{PlaybackStatus, Status};
use uncurses::cell::Cell;
use uncurses::style::{AttrFlags, Style};
use uncurses::text::TextSurface;

use crate::images::{self, Place};
use crate::lrc::Lyrics;
use crate::net::{Block, Doc, clock};
use crate::{Action, KEYS, Load, MOUSE, State, Target, View, offset_label};

/// The header line, which is also the terminal title.
pub fn header(state: &State) -> String {
    let Some(track) = &state.track else {
        return if state.view == View::Artist {
            "N/A".into()
        } else {
            "N/A - N/A".into()
        };
    };
    let artist = if track.artist.is_empty() {
        "N/A"
    } else {
        &track.artist
    };
    match state.view {
        View::Artist => artist.to_owned(),
        _ => format!("{artist} - {}", track.title),
    }
}

/// Where the parts of the screen go.
pub struct Layout {
    /// The number of header rows: 0, 1, or 2.
    pub header: u16,
    /// The first row and the number of rows of the text.
    pub body: (u16, u16),
    /// Whether the progress bar shows, on the row over the status bar or
    /// on the last row.
    pub progress: bool,
    /// Whether the status bar shows on the last row. Without it, the time
    /// and the playback buttons go at the right of the header.
    pub status: bool,
}

/// The layout of a screen `h` rows high. The two header rows stay at the
/// top, and the progress bar and the status bar stay at the bottom. The
/// text scrolls between them, under an empty line. On a short screen, the
/// parts that matter least go first: the empty line, the text, the
/// progress bar, the status bar, then the second header row.
pub fn layout(state: &State, h: u16) -> Layout {
    if !state.bars {
        return Layout {
            header: 0,
            body: (0, h),
            progress: false,
            status: false,
        };
    }
    let header = 2;
    // The empty line, one text row, the progress bar, and the status bar.
    let mut parts = [1; 4];
    for part in 0..parts.len() {
        if header + parts.iter().sum::<u16>() <= h {
            break;
        }
        parts[part] = 0;
    }
    let [gap, _, progress, status] = parts;
    let header = header.min(h);
    let top = header + gap;
    Layout {
        header,
        body: (top, h.saturating_sub(top + progress + status)),
        progress: progress == 1,
        status: status == 1,
    }
}

/// Draws the header at column `x`, with the width of each row: the title
/// in bold, then the artist in faint.
fn header_lines<S: TextSurface>(
    state: &State,
    s: &mut S,
    x: u16,
    (first_width, second_width): (u16, u16),
) {
    let or_na = |t: Option<&str>| match t {
        Some(t) if !t.is_empty() => t.to_owned(),
        _ => "N/A".to_owned(),
    };
    let track = state.track.as_ref();
    let title = or_na(track.map(|t| t.title.as_str()));
    let artist = or_na(track.map(|t| t.artist.as_str()));
    put(s, x, 0, first_width, &title, Style::new().bold());
    if second_width > 0 {
        put(s, x, 1, second_width, &artist, Style::new().faint());
    }
}

/// One row of the text, which can act on a click.
struct Row {
    text: String,
    style: Style,
    /// The column where the text starts, after the margin.
    indent: u16,
    action: Option<Action>,
    /// The number of characters at the start, not counting whitespace, to
    /// draw bold: the words of the line that are sung. The rest is faint.
    sung: Option<usize>,
    /// The width of plain text at the start, before the text that the
    /// action belongs to.
    lead: u16,
    /// The row of the artwork that the row shows, instead of text.
    art: Option<u16>,
}

impl Row {
    fn new(text: impl Into<String>, style: Style) -> Self {
        Row {
            text: text.into(),
            style,
            indent: 0,
            action: None,
            sung: None,
            lead: 0,
            art: None,
        }
    }
}

pub fn draw<S: TextSurface>(state: &mut State, s: &mut S) {
    s.clear();
    state.targets.clear();
    let (w, h) = (s.width(), s.height());
    if w < 10 || h == 0 {
        return;
    }
    if state.help {
        // A click anywhere closes the help, so it has no targets.
        return help(s, w, h);
    }
    // Lyvi pads the text by one column on each side.
    let width = w - 2;
    let lay = layout(state, h);
    let (top, height) = lay.body;
    let kitty = state.graphics.kitty;
    if lay.header > 0 {
        let mut x = 1;
        // The header artwork needs both header rows and room for text after
        // it. The song view shows it large in the body, so only the lyrics
        // view and the mini view have it.
        if lay.header == 2
            && w >= 24
            && (state.view == View::Lyrics || !lay.status)
            && let Some(art) = &mut state.art
        {
            art.draw(s, kitty, Place::Header, (1, 0), images::HEADER);
            let (cols, rows) = images::HEADER;
            // A click shows it large, when the text has room for it.
            if images::expanded(0, top, w, height, art.ratio(state.cell)).is_some() {
                for y in 0..rows {
                    target(state, 1, y, cols, Action::Art);
                }
            }
            x += cols + 1;
        }
        let mut right = [w - 1; 2];
        if !lay.status {
            header_controls(state, s, lay.header, x, &mut right);
        }
        let second = if lay.header == 2 { right[1] - x } else { 0 };
        header_lines(state, s, x, (right[0] - x, second));
    }

    let mut rows = Vec::new();
    let mut current = None;
    let cell = state.cell;
    // The song view starts with the album artwork, and the artist view with
    // the artist photo.
    let art_size = top_art(state).and_then(|(a, _)| images::song_size(width, a.ratio(cell)));
    let art_rows = |rows: &mut Vec<Row>| {
        if let Some((_, n)) = art_size {
            rows.extend((0..n).map(|r| Row {
                art: Some(r),
                ..Row::new("", Style::new())
            }));
            rows.push(Row::new("", Style::new()));
        }
    };
    if state.status.is_none() || state.track.is_none() {
        rows.push(Row::new("Not playing", Style::new()));
    } else {
        match state.view {
            View::Lyrics => current = lyrics(state, s, width, &mut rows),
            View::Song => {
                art_rows(&mut rows);
                document(s, width, &state.song, "No song info found", &mut rows);
            }
            View::Artist => {
                // No artist shows the "not found" text, as an empty failure.
                let artist = match &state.artist {
                    Load::Ready(None) => Load::Failed(String::new()),
                    Load::Ready(Some(d)) => Load::Ready(d.clone()),
                    Load::Idle => Load::Idle,
                    Load::Loading => Load::Loading,
                    Load::Failed(e) => Load::Failed(e.clone()),
                };
                art_rows(&mut rows);
                document(s, width, &artist, "No artist info found", &mut rows);
            }
        }
    }

    // Scroll. While it follows, the sung line stays in the middle.
    let max = rows.len().saturating_sub(height as usize);
    let scroll = &mut state.scroll[state.view.index()];
    if state.view == View::Lyrics
        && state.follow
        && let Some(c) = current
    {
        *scroll = c.saturating_sub(height as usize / 2);
    }
    *scroll = (*scroll).min(max);
    let scroll = *scroll;

    for (n, row) in rows.iter().skip(scroll).take(height as usize).enumerate() {
        let (x, y) = (1 + row.indent, top + n as u16);
        if let (Some(r), Some(size)) = (row.art, art_size) {
            if let Some((art, place)) = top_art(state) {
                art.draw_row(s, kitty, place, (x, y), size, r);
            }
            continue;
        }
        let text = fit(s, &row.text, width - row.indent);
        let mut style = row.style;
        let mut hot = false;
        if let Some(action) = &row.action {
            // A lyrics line acts on the whole row; a link on its text.
            let (tx, tw) = match action {
                Action::Line(_) => (0, w),
                _ => (x + row.lead, s.str_width(&text).saturating_sub(row.lead)),
            };
            hot = target(state, tx, y, tw, action.clone());
            if hot {
                style = highlight(style);
            }
        }
        match row.sung {
            Some(n) if !hot => {
                let (done, rest) = split_after(&text, n);
                let x = s.set_str((x, y), done, style.bold()).x;
                s.set_str((x, y), rest, style.faint());
            }
            _ if row.lead > 0 => {
                let (lead, rest) = text.split_at(text.len().min(row.lead as usize));
                let x = s.set_str((x, y), lead, row.style).x;
                s.set_str((x, y), rest, style);
            }
            _ => {
                s.set_str((x, y), &text, style);
            }
        }
    }

    if lay.status {
        let pos = match rows.len() {
            _ if height == 0 => String::new(),
            n if n <= height as usize => "All".to_owned(),
            _ if scroll == 0 => "Top".to_owned(),
            _ if scroll >= max => "Bot".to_owned(),
            _ => format!("{}%", scroll * 100 / max),
        };
        statusbar(state, s, w, h - 1, &pos);
    }
    if lay.progress {
        progress(state, s, w, h - 1 - lay.status as u16);
    }

    if state.expanded {
        // The large artwork closes when the text has no room for it.
        let fit = (state.art.as_ref())
            .and_then(|art| images::expanded(0, top, w, height, art.ratio(cell)));
        match (&mut state.art, fit) {
            (Some(art), Some((at, size))) => {
                // Nothing under the large artwork acts on the mouse.
                state.targets.clear();
                blur(s, w, h);
                art.draw(s, kitty, Place::Expanded, at, size);
            }
            _ => state.expanded = false,
        }
    }
}

/// Puts the playback buttons and the time at the right of the header, when
/// the status bar does not show. With two header rows, the time goes on
/// the first and the buttons on the second. With one, the time goes before
/// the buttons. Each shows only with room for the header text before it.
/// `right` is the right edge of the text on each header row, and moves to
/// the left of what goes there.
fn header_controls<S: TextSurface>(
    state: &mut State,
    s: &mut S,
    rows: u16,
    x: u16,
    right: &mut [u16; 2],
) {
    let Some(status) = state.status.clone() else {
        return;
    };
    let controls = controls(&status);
    let bw = controls_width(s, &controls);
    let by = usize::from(rows == 2);
    if x + bw + 2 < right[by] {
        let bx = right[by] - bw;
        buttons(state, s, controls, bx, by as u16);
        right[by] = bx - 2;
    }
    let time = time_label(state, &status);
    let tw = s.str_width(&time);
    if tw > 0 && x + tw + 2 < right[0] {
        let tx = right[0] - tw;
        target(state, tx, 0, tw, Action::Time);
        s.set_str((tx, 0), &time, Style::new());
        right[0] = tx - 2;
    }
}

/// The artwork at the top of the view, and its place.
fn top_art(state: &mut State) -> Option<(&mut images::Art, Place)> {
    match state.view {
        View::Lyrics => None,
        View::Song => state.art.as_mut().map(|a| (a, Place::Song)),
        View::Artist => state.photo.art.as_mut().map(|a| (a, Place::Artist)),
    }
}

/// Makes the screen faint and without colors, and removes the artwork.
fn blur<S: TextSurface>(s: &mut S, w: u16, h: u16) {
    for y in 0..h {
        for x in 0..w {
            if let Some(cell) = s.cell_mut((x, y).into()) {
                if cell.content() == "▀" || images::is_placeholder(cell.content()) {
                    *cell = Cell::new(" ", 1);
                }
                cell.set_style(Style::new().faint());
            }
        }
    }
}

/// Adds a target, and tells whether the mouse is over it.
fn target(state: &mut State, x: u16, y: u16, width: u16, action: Action) -> bool {
    let t = Target {
        x,
        y,
        width,
        action,
    };
    let hot = state.hover.is_some_and(|(hx, hy)| t.contains_point(hx, hy));
    state.targets.push(t);
    hot
}

/// The style of a clickable item under the mouse: bold, and not faint.
fn highlight(mut style: Style) -> Style {
    style.attrs.remove(AttrFlags::FAINT);
    style.bold()
}

/// Writes a clickable label, bold under the mouse, and returns the column
/// after it.
fn button<S: TextSurface>(
    state: &mut State,
    s: &mut S,
    x: u16,
    y: u16,
    label: &str,
    style: Style,
    action: Action,
) -> u16 {
    let width = s.str_width(label);
    let style = if target(state, x, y, width, action) {
        highlight(style)
    } else {
        style
    };
    s.set_str((x, y), label, style).x
}

/// The status bar. Like Lyvi, the right side shows the view and the scroll
/// position. The left side has the playback buttons and the time.
fn statusbar<S: TextSurface>(state: &mut State, s: &mut S, w: u16, y: u16, pos: &str) {
    let right = format!("{}{:>10}", state.view.name(), pos);
    let mut rx = w.saturating_sub(s.str_width(&right));
    button(
        state,
        s,
        rx,
        y,
        state.view.name(),
        Style::new(),
        Action::NextView,
    );
    s.set_str(
        (rx + s.str_width(state.view.name()), y),
        &format!("{pos:>10}"),
        Style::new(),
    );
    // The lyrics timing offset goes just before the view name.
    if state.offset_ms != 0 {
        let offset = offset_label(state.offset_ms);
        rx = rx.saturating_sub(s.str_width(&offset) + 2);
        s.set_str((rx, y), &offset, Style::new());
    }

    let Some(status) = state.status.clone() else {
        return;
    };
    let mut x = buttons(state, s, controls(&status), 0, y) + 2;
    let time = time_label(state, &status);
    // The wheel seeks on the time, but a click does nothing, so it does not
    // change under the mouse.
    let width = s.str_width(&time);
    target(state, x, y, width, Action::Time);
    x = s.set_str((x, y), &time, Style::new()).x;

    let mut extra = Vec::new();
    if state.view == View::Lyrics && !state.follow {
        extra.push(("follow".to_owned(), Some(Action::Follow)));
    }
    if let Some(m) = state.message() {
        extra.push((m.to_owned(), None));
    }
    for (text, action) in extra {
        // The gap goes before the item, out of its click area.
        x += 2;
        let room = rx.saturating_sub(x + 1);
        if room == 0 {
            break;
        }
        let text = fit(s, &text, room);
        x = match action {
            Some(a) => button(state, s, x, y, &text, Style::new().bold(), a),
            None => s.set_str((x, y), &text, Style::new()).x,
        };
    }
}

/// The playback buttons: the label, the style, and the action of each.
type Controls = [(&'static str, Style, Action); 3];

/// The playback buttons for `status`. A button that the player does not
/// support is faint.
fn controls(status: &Status) -> Controls {
    let caps = &status.capabilities;
    let dim = |on: bool| {
        if on {
            Style::new()
        } else {
            Style::new().faint()
        }
    };
    let toggle = if status.playback == PlaybackStatus::Playing {
        "||"
    } else {
        "|>"
    };
    let can_toggle = caps.toggle || caps.play || caps.pause;
    [
        ("<<", dim(caps.previous), Action::Previous),
        (toggle, dim(can_toggle), Action::Toggle),
        (">>", dim(caps.next), Action::Next),
    ]
}

/// The width of the buttons, with one space between them.
fn controls_width<S: TextSurface>(s: &S, controls: &Controls) -> u16 {
    let labels: u16 = controls.iter().map(|(l, ..)| s.str_width(l)).sum();
    labels + controls.len().saturating_sub(1) as u16
}

/// Draws the buttons at `x`, with one space between them, and returns the
/// column after them.
fn buttons<S: TextSurface>(
    state: &mut State,
    s: &mut S,
    controls: Controls,
    mut x: u16,
    y: u16,
) -> u16 {
    for (n, (label, style, action)) in controls.into_iter().enumerate() {
        if n > 0 {
            x += 1;
        }
        x = button(state, s, x, y, label, style, action);
    }
    x
}

/// The position and the length of the track, as in "1:07 / 5:55".
fn time_label(state: &State, status: &Status) -> String {
    match (state.shown_position(), status.metadata.duration) {
        (Some(p), Some(d)) => format!("{} / {}", clock(p), clock(d)),
        (Some(p), None) => clock(p),
        _ => String::new(),
    }
}

/// The progress bar: a solid line up to the position, which ends in `╼`,
/// then a dashed line. It fills the row.
fn progress<S: TextSurface>(state: &mut State, s: &mut S, w: u16, y: u16) {
    let Some(status) = &state.status else {
        return;
    };
    let Some(duration) = status.metadata.duration.filter(|d| !d.is_zero()) else {
        return;
    };
    let fraction = state.shown_position().map_or(0.0, |p| {
        (p.as_secs_f64() / duration.as_secs_f64()).clamp(0.0, 1.0)
    });
    let head = (fraction * (w - 1) as f64).round() as u16;
    target(state, 0, y, w, Action::Progress { x: 0, width: w });
    s.set_str((0, y), &"─".repeat(head as usize), Style::new());
    s.set_str((head, y), "╼", Style::new());
    let rest = (w - head - 1) as usize;
    s.set_str((head + 1, y), &"╌".repeat(rest), Style::new().faint());
}

/// Adds the lyrics rows, and returns the index of the sung row among them.
fn lyrics<S: TextSurface>(state: &State, s: &S, width: u16, rows: &mut Vec<Row>) -> Option<usize> {
    let lyrics: &Lyrics = match &state.lyrics {
        Load::Idle | Load::Loading => {
            rows.push(Row::new("Searching for lyrics…", Style::new()));
            return None;
        }
        Load::Failed(e) => {
            rows.push(Row::new(
                format!("Cannot load the lyrics: {e}"),
                Style::new(),
            ));
            return None;
        }
        Load::Ready(None) => {
            rows.push(Row::new("No lyrics found", Style::new()));
            return None;
        }
        Load::Ready(Some(l)) => l,
    };

    let current = state.lyrics_position().and_then(|p| lyrics.current(p));
    let start = rows.len();
    let mut sung = None;
    let position = state.lyrics_position();
    for (i, line) in lyrics.lines.iter().enumerate() {
        let is_current = Some(i) == current;
        if is_current {
            sung = Some(rows.len() - start);
        }
        // With word times, the sung line turns bold word by word.
        let mut words = is_current
            .then(|| position.and_then(|p| line.sung(p)))
            .flatten();
        // Sung lines are regular and the lines to come are faint. Before the
        // first line starts, all lines are to come. Plain lyrics are regular.
        let style = match current {
            _ if !lyrics.synced => Style::new(),
            Some(c) if i == c && words.is_none() => Style::new().bold(),
            Some(c) if i <= c => Style::new(),
            _ => Style::new().faint(),
        };
        for part in wrap(s, &line.text, width) {
            let mut row = Row::new(part, style);
            row.action = lyrics.synced.then_some(Action::Line(i));
            if let Some(left) = &mut words {
                let here = row.text.chars().filter(|c| !c.is_whitespace()).count();
                row.sung = Some((*left).min(here));
                *left = left.saturating_sub(here);
            }
            rows.push(row);
        }
    }
    rows.push(Row::new("", Style::new()));
    let lead = "-- Lyrics from ";
    let mut row = Row::new(format!("{lead}{}", lyrics.source), Style::new().faint());
    if let Some(link) = &lyrics.link {
        row.action = Some(Action::Open(link.clone()));
        row.lead = s.str_width(lead);
    }
    rows.push(row);
    sung
}

/// Adds the rows of a song or artist document.
fn document<S: TextSurface>(s: &S, width: u16, load: &Load<Doc>, none: &str, rows: &mut Vec<Row>) {
    let doc = match load {
        Load::Idle | Load::Loading => {
            rows.push(Row::new("Searching…", Style::new()));
            return;
        }
        Load::Failed(e) if e.is_empty() => {
            rows.push(Row::new(none, Style::new()));
            return;
        }
        Load::Failed(e) => {
            rows.push(Row::new(
                format!("Cannot load the details: {e}"),
                Style::new(),
            ));
            return;
        }
        Load::Ready(d) => d,
    };
    let label_width = 16;
    for (n, block) in doc.iter().enumerate() {
        match block {
            Block::Heading(t) => {
                if n > 0 {
                    rows.push(Row::new("", Style::new()));
                }
                rows.push(Row::new(t.clone(), Style::new().bold()));
            }
            Block::Field(label, value) => {
                let parts = wrap(s, value, width.saturating_sub(label_width).max(1));
                for (i, part) in parts.into_iter().enumerate() {
                    let label = if i == 0 { *label } else { "" };
                    let text = format!("{label:<w$}{part}", w = label_width as usize);
                    rows.push(Row::new(text, Style::new()));
                }
            }
            Block::Text(t) => {
                rows.extend(
                    wrap(s, t, width)
                        .into_iter()
                        .map(|p| Row::new(p, Style::new())),
                );
            }
            Block::Source(url) => {
                // A run of links has a blank line before it.
                if n > 0 && !matches!(doc[n - 1], Block::Source(_)) {
                    rows.push(Row::new("", Style::new()));
                }
                let mut row = Row::new(url.clone(), Style::new().faint());
                row.action = Some(Action::Open(url.clone()));
                rows.push(row);
            }
        }
    }
}

/// The help screen. It fills the screen, in the layout of the lyrics: a
/// bold header with the name and version, then the keys and the mouse
/// actions.
fn help<S: TextSurface>(s: &mut S, w: u16, h: u16) {
    let keys = KEYS.iter().chain(MOUSE);
    let key_width = keys.map(|(k, _)| s.str_width(k)).max().unwrap_or(0) + 2;
    let title = concat!("lyvu ", env!("CARGO_PKG_VERSION"));

    let mut lines: Vec<(&str, &str, Style)> = vec![
        (title, "", Style::new().bold()),
        ("", "", Style::new()),
        ("Keys", "", Style::new().bold()),
    ];
    lines.extend(KEYS.iter().map(|(k, t)| (*k, *t, Style::new())));
    lines.push(("", "", Style::new()));
    lines.push(("Mouse", "", Style::new().bold()));
    lines.extend(MOUSE.iter().map(|(k, t)| (*k, *t, Style::new())));
    lines.push(("", "", Style::new()));
    lines.push((
        "-- Press a key or click to go back",
        "",
        Style::new().faint(),
    ));

    let width = w - 2;
    for (y, (key, what, style)) in lines.into_iter().take(h as usize).enumerate() {
        let y = y as u16;
        put(s, 1, y, width, key, style);
        if !what.is_empty() && key_width < width {
            put(s, 1 + key_width, y, width - key_width, what, Style::new());
        }
    }
}

// -- Text helpers -----------------------------------------------------------

/// Writes `text` at `(x, y)`, cut to `max` columns.
fn put<S: TextSurface>(s: &mut S, x: u16, y: u16, max: u16, text: &str, style: Style) {
    let text = fit(s, text, max);
    s.set_str((x, y), &text, style);
}

/// Cuts `text` to `max` columns, with an ellipsis at the end of a cut.
fn fit<S: TextSurface>(s: &S, text: &str, max: u16) -> String {
    if s.str_width(text) <= max {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let cw = s.str_width(ch.encode_utf8(&mut [0; 4]));
        if used + cw + 1 > max {
            break;
        }
        out.push(ch);
        used += cw;
    }
    if max > 0 {
        out.push('…');
    }
    out
}

/// Splits `text` after its `n`th character that is not whitespace.
fn split_after(text: &str, n: usize) -> (&str, &str) {
    if n == 0 {
        return ("", text);
    }
    let mut seen = 0;
    for (i, c) in text.char_indices() {
        if !c.is_whitespace() {
            seen += 1;
            if seen == n {
                return text.split_at(i + c.len_utf8());
            }
        }
    }
    (text, "")
}

/// Breaks `text` into rows of at most `width` columns, at spaces when it can.
fn wrap<S: TextSurface>(s: &S, text: &str, width: u16) -> Vec<String> {
    let mut rows = Vec::new();
    let mut row = String::new();
    let mut used = 0;
    for word in text.split_whitespace() {
        let ww = s.str_width(word);
        if used > 0 && used + 1 + ww > width {
            rows.push(std::mem::take(&mut row));
            used = 0;
        }
        if ww > width {
            // Break a word that is wider than a row.
            for ch in word.chars() {
                let cw = s.str_width(ch.encode_utf8(&mut [0; 4]));
                if used + cw > width {
                    rows.push(std::mem::take(&mut row));
                    used = 0;
                }
                row.push(ch);
                used += cw;
            }
            continue;
        }
        if used > 0 {
            row.push(' ');
            used += 1;
        }
        row.push_str(word);
        used += ww;
    }
    rows.push(row);
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use uncurses::buffer::Surface;
    use uncurses::color::{Color, Profile};
    use uncurses::screen::Screen;

    /// Draws a screen of 40×10 cells, and returns it with its output.
    fn render(state: &mut State) -> (Screen<Vec<u8>>, String) {
        let mut screen = Screen::new(Vec::new(), (40, 10));
        screen.set_color_profile(Profile::TrueColor);
        draw(state, &mut screen);
        screen.render().unwrap();
        let out = String::from_utf8(screen.writer().clone()).unwrap();
        (screen, out)
    }

    fn text(screen: &Screen<Vec<u8>>, y: u16) -> String {
        (0..40)
            .map(|x| screen.cell((x, y).into()).unwrap().content().to_owned())
            .collect()
    }

    fn state(kitty: bool) -> State {
        let mut state = State::new(None, std::sync::mpsc::channel().0);
        let image = image::RgbImage::from_fn(4, 4, |x, y| image::Rgb([x as u8, y as u8, 9]));
        state.art = Some(images::test_art(images::COVER, image));
        state.graphics.kitty = kitty;
        state
    }

    #[test]
    fn the_header_moves_right_of_the_half_block_artwork() {
        let (screen, _) = render(&mut state(false));
        // With no track, the title and the artist are N/A.
        assert!(text(&screen, 0).starts_with(" ▀▀▀▀ N/A"));
        assert!(text(&screen, 1).starts_with(" ▀▀▀▀ N/A"));
        let style = screen.cell((2, 1).into()).unwrap().style();
        assert_eq!(style.fg, Some(Color::Rgb(1, 2, 9)));
        assert_eq!(style.bg, Some(Color::Rgb(1, 3, 9)));

        let mut state = state(false);
        state.art = None;
        let (screen, _) = render(&mut state);
        assert!(text(&screen, 0).starts_with(" N/A"));
        assert!(text(&screen, 1).starts_with(" N/A"));
    }

    #[test]
    fn a_placeholder_is_one_cell_and_goes_out_as_it_is() {
        let (screen, out) = render(&mut state(true));
        let cell = screen.cell((2, 1).into()).unwrap();
        assert_eq!(cell.content(), "\u{10EEEE}\u{30D}\u{30D}");
        assert_eq!(cell.width(), 1);
        assert_eq!(screen.cell((5, 0).into()).unwrap().content(), " ");
        assert_eq!(screen.cell((6, 0).into()).unwrap().content(), "N");
        // The image ID is the foreground, and the placement ID the underline
        // color, without an underline.
        assert!(
            out.contains("\x1b[38;5;108;58:5:1m\u{10EEEE}\u{305}\u{305}\u{10EEEE}\u{305}\u{30D}")
        );
    }

    #[test]
    fn the_expanded_artwork_hides_the_screen_under_it() {
        let mut state = state(true);
        state.expanded = true;
        let (screen, out) = render(&mut state);
        assert!(state.targets.is_empty());
        // The header artwork is gone, and the header is faint.
        assert!(text(&screen, 0).starts_with("      N/A"));
        let header = screen.cell((6, 0).into()).unwrap().style();
        assert!(header.attrs.contains(AttrFlags::FAINT) && !header.attrs.contains(AttrFlags::BOLD));
        // The lyrics view body is 5 rows from row 3, under the empty line,
        // so the artwork is 3 rows high.
        assert_eq!(layout(&state, 10).body, (3, 5));
        assert_eq!(images::expanded(0, 3, 40, 5, 0.5), Some(((17, 4), (6, 3))));
        let cell = screen.cell((17, 4).into()).unwrap();
        assert_eq!(cell.content(), "\u{10EEEE}\u{305}\u{305}");
        assert_eq!(cell.style().underline_color, Some(Color::Indexed(3)));
        let commands = state.art.as_mut().unwrap().take_output();
        let commands = String::from_utf8(commands).unwrap();
        assert!(commands.ends_with("\x1b_Ga=p,U=1,i=108,p=3,c=6,r=3,q=2\x1b\\"));
        assert!(out.contains("\x1b[2m"));
    }

    #[test]
    fn the_artwork_cannot_show_large_on_a_short_screen() {
        // Five rows leave one text row, which has no room for it.
        let mut state = state(false);
        state.expanded = true;
        let mut screen = Screen::new(Vec::new(), (40, 5));
        draw(&mut state, &mut screen);
        assert!(!state.expanded);
        let header = screen.cell((6, 0).into()).unwrap().style();
        assert!(!header.attrs.contains(AttrFlags::FAINT));
        // So a click on the header artwork does nothing.
        assert!(state.target_at(2, 0).is_none());
        // Ten rows have room, so the click works again.
        render(&mut state);
        assert_eq!(state.target_at(2, 0).unwrap().action, Action::Art);
    }

    #[test]
    fn the_artist_photo_is_the_first_block_of_the_artist_view() {
        let mut state = state(true);
        state.view = View::Artist;
        state.status = Some(Default::default());
        state.track = Some(crate::net::Track {
            title: "Bohemian Rhapsody".into(),
            artist: "Queen".into(),
            album: None,
            duration: None,
        });
        state.artist = Load::Failed(String::new());
        // A wide photo, so that it is 38 columns by 2 rows.
        let photo = image::RgbImage::new(16, 2);
        state.photo.art = Some(images::test_art(images::PHOTO, photo));
        let (screen, out) = render(&mut state);
        assert!(text(&screen, 0).starts_with(" Bohemian Rhapsody "));
        assert!(text(&screen, 1).starts_with(" Queen "));
        assert_eq!(text(&screen, 2).trim(), "");
        for y in [3, 4] {
            let cell = screen.cell((1, y).into()).unwrap();
            assert!(images::is_placeholder(cell.content()));
            assert_eq!(cell.style().fg, Some(Color::Indexed(images::PHOTO)));
            assert_eq!(cell.style().underline_color, Some(Color::Indexed(4)));
            assert!(images::is_placeholder(
                screen.cell((38, y).into()).unwrap().content()
            ));
        }
        assert_eq!(text(&screen, 5).trim(), "");
        assert!(text(&screen, 6).starts_with(" No artist info found"));
        assert!(out.contains(";38;5;109;58:5:4m\u{10EEEE}\u{305}\u{305}"));
        // Only the photo goes to the terminal: the album artwork does not
        // show in this view.
        let photo = state.photo.art.as_mut().unwrap().take_output();
        let photo = String::from_utf8(photo).unwrap();
        assert!(photo.starts_with("\x1b_Ga=t,f=100,i=109,q=2,m=0;"));
        assert!(photo.ends_with("\x1b_Ga=p,U=1,i=109,p=4,c=38,r=2,q=2\x1b\\"));
        assert!(state.art.as_mut().unwrap().take_output().is_empty());
    }

    #[test]
    fn a_short_screen_drops_the_parts_that_matter_least() {
        let mut state = state(false);
        let at = |state: &State, h| {
            let l = layout(state, h);
            (l.header, l.body, l.progress, l.status)
        };
        // Each view has the same layout.
        for view in [View::Lyrics, View::Song, View::Artist] {
            state.view = view;
            assert_eq!(at(&state, 10), (2, (3, 5), true, true));
            assert_eq!(at(&state, 5), (2, (2, 1), true, true));
            assert_eq!(at(&state, 4), (2, (2, 0), true, true));
            assert_eq!(at(&state, 3), (2, (2, 0), false, true));
            assert_eq!(at(&state, 2), (2, (2, 0), false, false));
            assert_eq!(at(&state, 1), (1, (1, 0), false, false));
        }
    }

    #[test]
    fn the_time_and_the_buttons_go_in_the_header_with_no_status_bar() {
        let mut state = state(false);
        state.track = Some(crate::net::Track {
            title: "Song".into(),
            artist: "Band".into(),
            album: None,
            duration: None,
        });
        let mut status = Status::default();
        status.metadata.duration = Some(std::time::Duration::from_secs(355));
        state.status = Some(status);
        state.scrub = Some(std::time::Duration::from_secs(67));
        // The mini view has the header artwork in each view.
        state.view = View::Artist;
        let mut screen = Screen::new(Vec::new(), (40, 2));
        draw(&mut state, &mut screen);
        assert_eq!(text(&screen, 0), " ▀▀▀▀ Song                  1:07 / 5:55 ");
        assert_eq!(text(&screen, 1), " ▀▀▀▀ Band                     << |> >> ");
        assert_eq!(state.target_at(32, 1).unwrap().action, Action::Previous);
        assert_eq!(state.target_at(29, 0).unwrap().action, Action::Time);

        // With one row, the time goes before the buttons.
        let mut screen = Screen::new(Vec::new(), (40, 1));
        draw(&mut state, &mut screen);
        assert_eq!(text(&screen, 0), " Song             1:07 / 5:55  << |> >> ");
    }

    #[test]
    fn splits_after_the_sung_characters() {
        assert_eq!(split_after("I've been tryna", 0), ("", "I've been tryna"));
        assert_eq!(split_after("I've been tryna", 4), ("I've", " been tryna"));
        assert_eq!(split_after("I've been tryna", 99), ("I've been tryna", ""));
    }
}
