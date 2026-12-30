//! Drawing, in the layout of the old Lyvi: one column of text with a bold
//! `Artist - Title` header that scrolls with it, and a status bar at the
//! bottom with the view name and the scroll position. Lyvu adds playback
//! buttons and the time at the left of the status bar.
//!
//! Each clickable part adds a [`Target`] while it is drawn, so the mouse
//! acts on what the last frame showed.

use nowplaying::PlaybackStatus;
use uncurses::style::{AttrFlags, Style};
use uncurses::text::TextSurface;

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
        }
    }
}

pub fn draw<S: TextSurface>(state: &mut State, s: &mut S) {
    s.clear();
    state.targets.clear();
    let (w, h) = (s.width(), s.height());
    if w < 10 || h < 2 {
        return;
    }
    if state.help {
        // A click anywhere closes the help, so it has no targets.
        return help(s, w, h);
    }
    // Lyvi pads the text by one column on each side.
    let width = w - 2;
    // The header and a blank line stay at the top, and the progress bar and
    // the status bar stay at the bottom. The text scrolls between them.
    let bars = state.bars && h > 4;
    let (top, height) = if bars { (2, h - 4) } else { (0, h) };
    if bars {
        put(s, 1, 0, width, &header(state), Style::new().bold());
    }

    let mut rows = Vec::new();
    let mut current = None;
    if state.status.is_none() || state.track.is_none() {
        rows.push(Row::new("Not playing", Style::new()));
    } else {
        match state.view {
            View::Lyrics => current = lyrics(state, s, width, &mut rows),
            View::Song => document(s, width, &state.song, "No song info found", &mut rows),
            View::Artist => {
                // No artist shows the "not found" text, as an empty failure.
                let artist = match &state.artist {
                    Load::Ready(None) => Load::Failed(String::new()),
                    Load::Ready(Some(d)) => Load::Ready(d.clone()),
                    Load::Idle => Load::Idle,
                    Load::Loading => Load::Loading,
                    Load::Failed(e) => Load::Failed(e.clone()),
                };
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

    if bars {
        let pos = match rows.len() {
            n if n <= height as usize => "All".to_owned(),
            _ if scroll == 0 => "Top".to_owned(),
            _ if scroll >= max => "Bot".to_owned(),
            _ => format!("{}%", scroll * 100 / max),
        };
        progress(state, s, w, h - 2);
        statusbar(state, s, w, h - 1, &pos);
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
    let caps = status.capabilities;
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
    let mut x = 0;
    x = button(state, s, x, y, "<<", dim(caps.previous), Action::Previous) + 1;
    x = button(state, s, x, y, toggle, dim(can_toggle), Action::Toggle) + 1;
    x = button(state, s, x, y, ">>", dim(caps.next), Action::Next) + 2;
    let time = match (state.shown_position(), status.metadata.duration) {
        (Some(p), Some(d)) => format!("{} / {}", clock(p), clock(d)),
        (Some(p), None) => clock(p),
        _ => String::new(),
    };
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
    use super::split_after;

    #[test]
    fn splits_after_the_sung_characters() {
        assert_eq!(split_after("I've been tryna", 0), ("", "I've been tryna"));
        assert_eq!(split_after("I've been tryna", 4), ("I've", " been tryna"));
        assert_eq!(split_after("I've been tryna", 99), ("I've been tryna", ""));
    }
}
