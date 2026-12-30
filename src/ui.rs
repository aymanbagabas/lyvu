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
//! Each clickable part adds a [`Target`] while it is drawn, so the mouse
//! acts on what the last frame showed.

use nowplaying::PlaybackStatus;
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

/// The first row and the number of rows of the text, on a screen `h` rows
/// high. The header stays at the top, and the progress bar and the status
/// bar stay at the bottom. The text scrolls between them. In the lyrics
/// view, an empty line goes under the two header lines.
pub fn body(state: &State, h: u16) -> (u16, u16) {
    if !state.bars || h <= 4 {
        (0, h)
    } else if state.view == View::Lyrics && h > 5 {
        (3, h - 5)
    } else {
        (2, h - 4)
    }
}

/// Draws the header at column `x`. The lyrics view has two lines: the title
/// in bold, then the artist in faint. The song view shows only the title, and the
/// artist view only the artist.
fn header_lines<S: TextSurface>(state: &State, s: &mut S, x: u16, width: u16) {
    let or_na = |t: &str| {
        if t.is_empty() {
            "N/A".to_owned()
        } else {
            t.to_owned()
        }
    };
    let (first, second) = match (&state.track, state.view) {
        (None, View::Lyrics) => ("N/A".to_owned(), "N/A".to_owned()),
        (None, _) => ("N/A".to_owned(), String::new()),
        (Some(t), View::Lyrics) => (or_na(&t.title), or_na(&t.artist)),
        (Some(t), View::Song) => (or_na(&t.title), String::new()),
        (Some(t), View::Artist) => (or_na(&t.artist), String::new()),
    };
    put(s, x, 0, width, &first, Style::new().bold());
    put(s, x, 1, width, &second, Style::new().faint());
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
    if w < 10 || h < 2 {
        return;
    }
    if state.help {
        // A click anywhere closes the help, so it has no targets.
        return help(s, w, h);
    }
    // Lyvi pads the text by one column on each side.
    let width = w - 2;
    let bars = state.bars && h > 4;
    let (top, height) = body(state, h);
    // The header artwork needs room for some text after it.
    let kitty = state.graphics.kitty;
    // Only the lyrics view has the header artwork. The song view shows it
    // large in the body.
    let header_art = bars && w >= 24 && state.view == View::Lyrics;
    match &mut state.art {
        Some(art) if header_art => {
            art.draw(s, kitty, Place::Header, (1, 0), images::HEADER);
            let (cols, rows) = images::HEADER;
            for y in 0..rows {
                target(state, 1, y, cols, Action::Art);
            }
            header_lines(state, s, cols + 2, width - cols - 1);
        }
        _ if bars => header_lines(state, s, 1, width),
        _ => {}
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

    if state.expanded {
        // Nothing under the large artwork acts on the mouse.
        state.targets.clear();
        blur(s, w, h);
        if let Some(art) = &mut state.art
            && let Some((at, size)) = images::expanded(0, top, w, height, art.ratio(cell))
        {
            art.draw(s, kitty, Place::Expanded, at, size);
        }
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
        assert_eq!(body(&state, 10), (3, 5));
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
        assert!(text(&screen, 0).starts_with(" Queen "));
        assert_eq!(text(&screen, 1).trim(), "");
        for y in [2, 3] {
            let cell = screen.cell((1, y).into()).unwrap();
            assert!(images::is_placeholder(cell.content()));
            assert_eq!(cell.style().fg, Some(Color::Indexed(images::PHOTO)));
            assert_eq!(cell.style().underline_color, Some(Color::Indexed(4)));
            assert!(images::is_placeholder(
                screen.cell((38, y).into()).unwrap().content()
            ));
        }
        assert_eq!(text(&screen, 4).trim(), "");
        assert!(text(&screen, 5).starts_with(" No artist info found"));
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
    fn splits_after_the_sung_characters() {
        assert_eq!(split_after("I've been tryna", 0), ("", "I've been tryna"));
        assert_eq!(split_after("I've been tryna", 4), ("I've", " been tryna"));
        assert_eq!(split_after("I've been tryna", 99), ("I've been tryna", ""));
    }
}
