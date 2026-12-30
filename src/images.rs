//! The album artwork and the artist photo, in the cells of the terminal.
//!
//! Lyvu starts with half blocks: each cell shows two pixels, one in its top
//! half and one in its bottom half. It asks the terminal for the kitty
//! graphics protocol, and uses its Unicode placeholders when the terminal
//! answers. Then the terminal keeps the album artwork and the artist photo
//! as two images, and each place on the screen is a virtual placement of
//! one of them.

use std::io::{self, Cursor, Write};

use base64::Engine;
use image::imageops::FilterType;
use image::{ImageFormat, RgbImage};
use uncurses::ansi::graphics::{KITTY_PLACEHOLDER_DIACRITICS, write_kitty_graphics};
use uncurses::color::Color;
use uncurses::event::Event;
use uncurses::style::Style;
use uncurses::text::TextSurface;

/// The size of the artwork at the left of the header, in cells.
pub const HEADER: (u16, u16) = (4, 2);

/// The largest artwork in the song view, the artist view, and the expanded
/// view, in columns and in rows.
const MAX_COLS: u16 = 40;

/// The image IDs for the kitty protocol. They are in 16..=255, so the
/// placeholder color is a 256-color index that is not a named color.
pub const COVER: u8 = 108;
pub const PHOTO: u8 = 109;

/// The largest side of the image that goes to the terminal, in pixels. It
/// is large enough for a sharp expanded view.
const SIZE: u32 = 512;

/// The base64 bytes in one chunk of a kitty transmission.
const CHUNK: usize = 4096;

/// The number of half-block sizes that an artwork keeps encoded.
const KEEP: usize = 4;

type Rgb = (u8, u8, u8);

/// A place on the screen for the artwork. In kitty mode, each place is one
/// virtual placement, and the value is its placement ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Header = 1,
    Song = 2,
    Expanded = 3,
    Artist = 4,
}

/// The size of the artwork at the top of the song view or the artist view,
/// for a body of `width` columns.
/// `ratio` is the rows for each column that keep the shape of the artwork:
/// see [`Art::ratio`].
pub fn song_size(width: u16, ratio: f64) -> Option<(u16, u16)> {
    let (cols, rows) = fit(width.min(MAX_COLS), MAX_COLS, ratio);
    (cols >= HEADER.0).then_some((cols, rows))
}

/// The position and the size of the expanded artwork in an area: as large
/// as fits with a margin of one cell, but not larger than the song view
/// artwork, with the shape of the artwork, and in the middle.
pub fn expanded(x: u16, y: u16, w: u16, h: u16, ratio: f64) -> Option<((u16, u16), (u16, u16))> {
    let max_cols = w.saturating_sub(2).min(MAX_COLS);
    let max_rows = h.saturating_sub(2).min(MAX_COLS);
    let (cols, rows) = fit(max_cols, max_rows, ratio);
    (cols > 0 && rows > 0).then(|| ((x + (w - cols) / 2, y + (h - rows) / 2), (cols, rows)))
}

/// The largest size in cells, up to `max_cols` and `max_rows`, with `ratio`
/// rows for each column. A tall image gets fewer columns. The rows stay
/// below the number of kitty placeholder rows.
fn fit(max_cols: u16, max_rows: u16, ratio: f64) -> (u16, u16) {
    let rows = ((max_cols as f64 * ratio).round() as u16).max(1);
    if rows <= max_rows {
        return (max_cols, rows);
    }
    let cols = (max_rows as f64 / ratio).round() as u16;
    (cols.clamp(1, max_cols.max(1)), max_rows)
}

/// A decoded artwork, ready for the terminal.
pub struct Art {
    /// The kitty image ID: [`COVER`] or [`PHOTO`].
    id: u8,
    /// At most `SIZE` pixels on each side, with the aspect of the artwork.
    image: RgbImage,
    /// The same image as PNG, for the kitty protocol.
    png: Vec<u8>,
    /// The half-block pixels for each size in cells, the last used last.
    blocks: Vec<((u16, u16), Vec<Rgb>)>,
    /// Whether the terminal has the image, in kitty mode.
    sent: bool,
    /// The size of each placement that the terminal has.
    placed: [Option<(u16, u16)>; 4],
    /// Kitty commands for the terminal, to send before the next frame.
    out: Vec<u8>,
}

pub fn decode(data: &[u8], id: u8) -> Result<Art, String> {
    let mut image = image::load_from_memory(data).map_err(|e| e.to_string())?;
    if image.width() > SIZE || image.height() > SIZE {
        image = image.thumbnail(SIZE, SIZE);
    }
    let image = image.to_rgb8();
    let mut png = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(Art::new(id, image, png))
}

impl Art {
    fn new(id: u8, image: RgbImage, png: Vec<u8>) -> Self {
        Art {
            id,
            image,
            png,
            blocks: Vec::new(),
            sent: false,
            placed: [None; 4],
            out: Vec::new(),
        }
    }

    /// The rows for each column that keep the shape of the artwork, for
    /// cells of `cell` pixels (width, height).
    pub fn ratio(&self, cell: (u16, u16)) -> f64 {
        let (w, h) = self.image.dimensions();
        (cell.0 as f64 * h as f64) / (cell.1 as f64 * w as f64)
    }

    /// Writes the artwork at `size` cells, with its top left cell at
    /// `(x, y)`.
    pub fn draw<S: TextSurface>(
        &mut self,
        s: &mut S,
        kitty: bool,
        place: Place,
        (x, y): (u16, u16),
        size: (u16, u16),
    ) {
        for row in 0..size.1 {
            self.draw_row(s, kitty, place, (x, y + row), size, row);
        }
    }

    /// Writes one row of the artwork at `size` cells.
    pub fn draw_row<S: TextSurface>(
        &mut self,
        s: &mut S,
        kitty: bool,
        place: Place,
        (x, y): (u16, u16),
        size: (u16, u16),
        row: u16,
    ) {
        for (i, (text, style)) in self.row(kitty, place, size, row).iter().enumerate() {
            s.set_str((x + i as u16, y), text, *style);
        }
    }

    /// The text and the style of each cell in one row of the artwork.
    fn row(
        &mut self,
        kitty: bool,
        place: Place,
        size: (u16, u16),
        row: u16,
    ) -> Vec<(String, Style)> {
        let (cols, _) = size;
        if kitty {
            self.place(place, size);
            // The foreground color gives the image, and the underline color
            // gives the placement.
            let style = Style::new()
                .fg(Color::Indexed(self.id))
                .underline_color(Color::Indexed(place as u8));
            return (0..cols)
                .map(|col| (placeholder(row, col), style))
                .collect();
        }
        let pixels = self.blocks(size);
        let at = |y: u16, x: u16| {
            let (r, g, b) = pixels[(y * cols + x) as usize];
            Color::Rgb(r, g, b)
        };
        (0..cols)
            .map(|col| {
                let style = Style::new().fg(at(row * 2, col)).bg(at(row * 2 + 1, col));
                ("▀".to_owned(), style)
            })
            .collect()
    }

    /// The pixels of the half blocks at `size` cells: two rows of pixels for
    /// each row of cells.
    fn blocks(&mut self, size: (u16, u16)) -> &[Rgb] {
        if let Some(i) = self.blocks.iter().position(|(s, _)| *s == size) {
            let used = self.blocks.remove(i);
            self.blocks.push(used);
        } else {
            let (w, h) = (size.0 as u32, size.1 as u32 * 2);
            let small = image::imageops::resize(&self.image, w, h, FilterType::Triangle);
            let pixels = small.pixels().map(|p| (p[0], p[1], p[2])).collect();
            if self.blocks.len() == KEEP {
                self.blocks.remove(0);
            }
            self.blocks.push((size, pixels));
        }
        &self.blocks[self.blocks.len() - 1].1
    }

    /// Makes sure that the terminal has a placement of `size` cells for the
    /// place. A new placement with the same IDs replaces the old one.
    fn place(&mut self, place: Place, (cols, rows): (u16, u16)) {
        if !self.sent {
            self.transmit();
        }
        let slot = &mut self.placed[place as usize - 1];
        if *slot != Some((cols, rows)) {
            *slot = Some((cols, rows));
            let keys = format!(
                "a=p,U=1,i={},p={},c={cols},r={rows},q=2",
                self.id, place as u8
            );
            let _ = write_kitty_graphics(&mut self.out, &[&keys], b"");
        }
    }

    /// Sends the image. It replaces the last image with the same ID, and the
    /// terminal deletes the old placements.
    fn transmit(&mut self) {
        let data = base64::engine::general_purpose::STANDARD.encode(&self.png);
        let mut chunks = data.as_bytes().chunks(CHUNK).peekable();
        let mut first = true;
        while let Some(chunk) = chunks.next() {
            let more = if chunks.peek().is_some() {
                "m=1"
            } else {
                "m=0"
            };
            // Only the first chunk has the image keys. The others can have
            // only `m` and `q`.
            let keys = if first {
                format!("a=t,f=100,i={},q=2", self.id)
            } else {
                "q=2".into()
            };
            let _ = write_kitty_graphics(&mut self.out, &[&keys, more], chunk);
            first = false;
        }
        self.sent = true;
        self.placed = [None; 4];
    }

    /// Takes the kitty commands that the last draws made. Send them before
    /// the frame, so that the terminal has the image and the placements
    /// before the placeholders come.
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }
}

/// A kitty placeholder cell. Two marks give the row and the column of the
/// cell in the image.
fn placeholder(row: u16, col: u16) -> String {
    let d = KITTY_PLACEHOLDER_DIACRITICS;
    format!("\u{10EEEE}{}{}", d[row as usize], d[col as usize])
}

/// Tells whether a cell shows a kitty placeholder.
pub fn is_placeholder(text: &str) -> bool {
    text.starts_with('\u{10EEEE}')
}

/// Deletes the images and frees their data.
pub fn delete<W: Write>(w: &mut W) -> io::Result<()> {
    for id in [COVER, PHOTO] {
        write_kitty_graphics(w, &[&format!("a=d,d=I,i={id},q=2")], b"")?;
    }
    Ok(())
}

/// What the terminal tells about the kitty graphics protocol.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Graphics {
    /// The terminal shows kitty images.
    pub kitty: bool,
    /// The replies to [`query`](Self::query) did not all come yet.
    pub querying: bool,
}

impl Graphics {
    /// Asks for the kitty graphics protocol with a 1×1 image, then sends a
    /// primary device attributes request. All terminals answer the second
    /// request, and they answer in order, so its reply ends the query.
    pub fn query<W: Write>(&mut self, w: &mut W) -> io::Result<()> {
        write_kitty_graphics(w, &[&format!("a=q,i={COVER},s=1,v=1,f=24")], b"AAAA")?;
        w.write_all(b"\x1b[c")?;
        self.querying = true;
        Ok(())
    }

    /// Asks for the DA1 reply, so that the exit waits for the replies to
    /// the queries before it.
    pub fn fence<W: Write>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(b"\x1b[c")?;
        self.querying = true;
        Ok(())
    }

    /// Takes a reply to the query, and tells whether the event was one.
    pub fn take(&mut self, event: &Event) -> bool {
        if !self.querying {
            return false;
        }
        match event {
            Event::KittyGraphics { options, payload }
                if options
                    .iter()
                    .any(|(k, v)| k == "i" && *v == COVER.to_string()) =>
            {
                self.kitty |= payload == b"OK";
                true
            }
            Event::PrimaryDeviceAttributes(_) => {
                self.querying = false;
                true
            }
            _ => false,
        }
    }
}

/// An artwork from an image, for tests.
#[cfg(test)]
pub fn test_art(id: u8, image: RgbImage) -> Art {
    let mut png = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .unwrap();
    Art::new(id, image, png)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_a_4x4_image_into_half_blocks() {
        let color = |x: u32, y: u32| (x as u8 * 60, y as u8 * 60, 200 - x as u8 * 10);
        let image = RgbImage::from_fn(4, 4, |x, y| {
            let (r, g, b) = color(x, y);
            image::Rgb([r, g, b])
        });
        let mut art = decode(&test_art(COVER, image).png, COVER).unwrap();
        for row in 0..2 {
            let cells = art.row(false, Place::Header, HEADER, row);
            for (col, (text, style)) in cells.iter().enumerate() {
                let rgb = |y| {
                    let (r, g, b) = color(col as u32, y);
                    Some(Color::Rgb(r, g, b))
                };
                assert_eq!(text, "▀");
                assert_eq!(style.fg, rgb(row as u32 * 2));
                assert_eq!(style.bg, rgb(row as u32 * 2 + 1));
            }
        }
        // Each size is encoded one time, and only the last few stay.
        for cols in 4..10 {
            art.row(false, Place::Song, (cols, cols / 2), 0);
            art.row(false, Place::Song, (cols, cols / 2), 1);
        }
        let sizes: Vec<_> = art.blocks.iter().map(|(s, _)| *s).collect();
        assert_eq!(sizes, [(6, 3), (7, 3), (8, 4), (9, 4)]);
        assert!(art.take_output().is_empty());
    }

    #[test]
    fn placeholders_give_the_cell_the_image_and_the_placement() {
        let mut art = test_art(COVER, RgbImage::new(8, 8));
        let row = art.row(true, Place::Song, (4, 2), 1);
        let (p, d0, d1) = ("\u{10EEEE}", "\u{305}", "\u{30D}");
        let (d2, d3) = ("\u{30E}", "\u{310}");
        let text: Vec<&str> = row.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(text, [d0, d1, d2, d3].map(|c| format!("{p}{d1}{c}")));
        for (_, style) in &row {
            assert_eq!(style.fg, Some(Color::Indexed(COVER)));
            assert_eq!(style.underline_color, Some(Color::Indexed(2)));
            assert_eq!(style.bg, None);
        }

        // The image goes first, then one placement for each new size.
        let commands = |out: Vec<u8>| -> Vec<String> {
            String::from_utf8(out)
                .unwrap()
                .split_terminator("\x1b\\")
                .map(|c| c.strip_prefix("\x1b_G").unwrap().to_owned())
                .collect()
        };
        let out = commands(art.take_output());
        assert!(out[0].starts_with("a=t,f=100,i=108,q=2,m=0;"));
        assert_eq!(out[1..], ["a=p,U=1,i=108,p=2,c=4,r=2,q=2"]);
        art.row(true, Place::Song, (4, 2), 0);
        art.row(true, Place::Header, (4, 2), 0);
        art.row(true, Place::Song, (6, 3), 0);
        assert_eq!(
            commands(art.take_output()),
            [
                "a=p,U=1,i=108,p=1,c=4,r=2,q=2",
                "a=p,U=1,i=108,p=2,c=6,r=3,q=2",
            ]
        );
    }

    #[test]
    fn transmits_in_chunks_with_the_keys_in_the_first() {
        // A chunk of 4096 base64 bytes holds 3072 bytes.
        let mut art = test_art(COVER, RgbImage::new(1, 1));
        art.png = (0..3072 * 2 + 30).map(|i| i as u8).collect();
        art.transmit();
        let out = String::from_utf8(art.take_output()).unwrap();
        let codes: Vec<(&str, &str)> = out
            .split_terminator("\x1b\\")
            .map(|c| c.strip_prefix("\x1b_G").unwrap().split_once(';').unwrap())
            .collect();
        let (keys, data): (Vec<&str>, Vec<&str>) = codes.into_iter().unzip();
        assert_eq!(keys, ["a=t,f=100,i=108,q=2,m=1", "q=2,m=1", "q=2,m=0"]);
        assert_eq!(
            data.iter().map(|d| d.len()).collect::<Vec<_>>(),
            [4096, 4096, 40]
        );
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(data.concat())
            .unwrap();
        assert_eq!(decoded, art.png);
    }

    #[test]
    fn the_song_artwork_follows_the_width_up_to_a_bound() {
        // A square artwork in cells twice as high as they are wide.
        assert_eq!(song_size(100, 0.5), Some((40, 20)));
        assert_eq!(song_size(31, 0.5), Some((31, 16)));
        assert_eq!(song_size(4, 0.5), Some((4, 2)));
        assert_eq!(song_size(3, 0.5), None);
        // Cells of 7×16 pixels need fewer rows, so no empty pixels show
        // above and under the artwork.
        let art = test_art(COVER, RgbImage::new(4, 4));
        assert_eq!(song_size(100, art.ratio((7, 16))), Some((40, 18)));
        // A wide artwork needs fewer rows.
        let art = test_art(COVER, RgbImage::new(8, 4));
        assert_eq!(song_size(100, art.ratio((1, 2))), Some((40, 10)));
        // A very tall artwork keeps the bound in rows too, and gets fewer
        // columns. Kitty placeholders cannot give more rows.
        assert_eq!(song_size(100, 8.0), Some((5, 40)));
        assert_eq!(song_size(100, 100.0), None);
        assert_eq!(expanded(0, 0, 80, 500, 8.0), Some(((37, 230), (5, 40))));
    }

    #[test]
    fn the_expanded_artwork_is_as_large_as_fits_in_the_middle() {
        // The height limits it: 20 rows less the margins.
        assert_eq!(expanded(0, 2, 100, 20, 0.5), Some(((32, 3), (36, 18))));
        // The width limits it: 30 columns less the margins.
        assert_eq!(expanded(0, 0, 30, 40, 0.5), Some(((1, 13), (28, 14))));
        assert_eq!(expanded(0, 0, 4, 3, 0.5), Some(((1, 1), (2, 1))));
        assert_eq!(expanded(0, 0, 50, 2, 0.5), None);
        // A large area keeps the bound of the song view artwork.
        assert_eq!(expanded(0, 0, 200, 60, 0.5), Some(((80, 20), (40, 20))));
    }

    #[test]
    fn the_kitty_reply_upgrades_until_the_attributes_come() {
        let kitty = |id: &str, payload: &[u8]| Event::KittyGraphics {
            options: vec![("i".into(), id.into())],
            payload: payload.to_vec(),
        };
        let da1 = Event::PrimaryDeviceAttributes(vec![Some(62), Some(22)]);
        let run = |events: &[Event]| {
            let mut g = Graphics::default();
            g.query(&mut Vec::new()).unwrap();
            let taken: Vec<bool> = events.iter().map(|e| g.take(e)).collect();
            (g, taken)
        };
        let done = |kitty| Graphics {
            kitty,
            querying: false,
        };

        let (g, taken) = run(&[Event::FocusIn, kitty("108", b"OK"), da1.clone()]);
        assert_eq!((g, taken), (done(true), vec![false, true, true]));

        let (g, _) = run(&[kitty("108", b"ENOTSUPPORTED:"), da1.clone()]);
        assert_eq!(g, done(false));

        // A reply for another image does not count, and a late reply is not
        // taken.
        let (g, taken) = run(&[kitty("7", b"OK"), da1.clone(), kitty("108", b"OK")]);
        assert_eq!((g, taken), (done(false), vec![false, true, false]));

        let (g, _) = run(&[Event::FocusIn]);
        assert!(g.querying && !g.kitty);
    }
}
