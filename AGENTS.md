# AGENTS.md

Instructions for coding agents that work on this repository.

## Project

Lyvu is a terminal app that shows the lyrics, the story, and the artist of
the song that plays now, with playback controls. The interface follows the
old [Lyvi](https://github.com/ok100/lyvi/tree/legacy).

| File | What it does |
|---|---|
| `src/main.rs` | Arguments, the app state, the event loop, keys, mouse actions, and player commands. |
| `src/ui.rs` | Drawing: the header, the text views, the progress bar, the status bar, and the help screen. |
| `src/lrc.rs` | Lyrics parsing: plain text, LRC with optional word times, and the Lyricsfile YAML of LRCLIB. |
| `src/net.rs` | Web lookups: lyrics from LRCLIB, song and artist details from Wikidata, Wikipedia, MusicBrainz, and Genius, album artwork from iTunes Search and Deezer, and artist photos from Wikidata and Deezer. |
| `src/cache.rs` | The disk cache of lyrics, song documents, and artist documents, as JSON files, and of downloaded images, as image files. |
| `src/images.rs` | The album artwork and the artist photo in cells: decoding, half blocks, kitty Unicode placeholders and placements, and the kitty graphics query. |

- [nowplaying](https://github.com/aymanbagabas/nowplaying) (`nowplaying-rs`,
  lib name `nowplaying`) detects and controls the players. Lyvu polls its
  `Watch` from the event loop, so player events need no extra thread.
- [uncurses](https://github.com/aymanbagabas/uncurses) draws the screen and
  reads keys and mouse events.
- Web lookups run on worker threads. Each result carries a generation
  number, and the app drops results from an old track or an old reload.

## Build and test

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

- The minimum Rust version is 1.89 (`rust-version` in `Cargo.toml`), because
  `nowplaying-rs` needs it. Check it with the 1.89 toolchain.
- `nowplaying-rs` comes from its `v0.1.1` Git tag, because the registry
  mirror did not have the crate yet. Change it to a crates.io version when
  the mirror has it.

## Live tests

Lyvu sends playback commands to real players.

- Never press `Space`, `[`, `]`, `←`, or `→`, and never click the playback
  buttons, the progress bar, or a lyrics line, while a person's player is
  the current one. Read-only use, such as scrolling, changing views, and
  moving the mouse, is safe.
- On macOS, `nowplaying` sees only the system's now playing app. A test
  player that starts playback takes that place from the person's music app.
  Ask before you start one, and stop it when you finish.
- A good macOS test player is a small Swift program that plays a silent file
  and sets `MPNowPlayingInfoCenter` and `MPRemoteCommandCenter`. It can give
  a title, an artist, and an album. QuickTime gives only the file name, and a
  title alone finds the wrong lyrics.
- QuickTime jumps to another position when it gets the toggle command. That
  is why Lyvu sends `pause` or `play` for the known state.
- Use `tui-test` to drive Lyvu in a headless terminal. Its `mouse scroll`
  command reports position (0, 0), so write the SGR mouse sequence with
  `tui-test write` to test the wheel at a position.

## Web sources

- Send the `User-Agent` in `src/net.rs` with each request. LRCLIB and
  Wikimedia require an app name, a version, and a link.
- MusicBrainz is slow and often answers 503. Never make a view wait for it.
  Without a cache entry, the view thread sends the Wikidata document first.
  Then it calls `net::song_more` or `net::artist_more` and sends the merged
  document. When MusicBrainz fails, the view stays as it is, with no message.
- When `net::song` finds no song, `net::song_more` makes the document from
  the Wikidata item that the work of the MusicBrainz recording links to.
  Wikidata search misses some songs, such as "Something" by The Beatles.
- `net::song_more` also gives the IDs of the track (`net::Ids`): the
  recording, the work, the Wikidata item of the work, the ISRCs, and the
  Deezer track and the Genius page that the recording links to. The
  recording must be within 10 s of the player length and its title must fit
  (`net::hub`), so an edit of another length gives no IDs. Each view uses
  the cached IDs and never waits for them. The Wikidata item replaces a
  title search that misses it (the search also finds the singles, with more
  facts). Deezer tries its track ID and then the ISRCs before its search,
  and a hit must be within 10 s of the player length. Genius prefers the
  hit of the recording link. Never use the Genius link of a work: it points
  to the original song, so a cover gets the wrong page.
- `musicbrainz()` keeps 1.1 s between requests and tries a 503 again, up to
  5 times. Use the MusicBrainz ID from Wikidata (P434) for a lookup by ID,
  because a search is busy more often.
- `net::fill` adds the details of MusicBrainz or Genius to a document: list
  fields (`LISTS`) join the names of both, other fields keep the first
  value, MusicBrainz adds the roles of known members and the members that
  Wikidata does not have, and the Wikidata story or biography stays. It does
  not add Writer when the document has Lyricist or Composer.
- `net::find_artist` finds an artist through a Wikidata search for items with
  a MusicBrainz artist ID (`haswbstatement:P434`). `net::song` searches for
  items with that performer (`haswbstatement:P175=Q…`). An artist hit counts
  only when its label or an alias is the name.
- `net::title_score` compares song titles for Wikidata, Genius, iTunes,
  Deezer, and MusicBrainz. The same title gives 0. Case, accents,
  punctuation, and `&` against `and` do not count. Else one part of the hit
  (divided by brackets, commas, and similar marks) must be the player title,
  and the score is the number of the other words. A one-word title must be
  the same, unless the hit starts with a part in brackets. A version word
  such as `live` or `mix` in another part rejects the hit. Each source takes
  the hits with the lowest score. Wikidata takes only song items. MusicBrainz
  rejects a recording with a version word in its disambiguation note.
- `net::fold` and `net::words` use ICU4X. `fold` removes accents (NFKD and
  the accent marks) and does full case folding, so `ß` is `ss`.
  `clean_title` applies NFKC, so full-width brackets divide parts. `words`
  uses the LSTM word segmenter, which divides Thai, Lao, Khmer, and Burmese
  titles into words. A run of Chinese or Japanese stays one word: the
  dictionaries for them add about 2.4 MB to the binary.
- iTunes and Deezer (`net::same_track`) also use the length. Of equal
  titles, a hit within 10 s of the player length wins, and then a hit on the
  player album. A title with other words and a far length is rejected, such
  as `Bésame Mucho (En Vivo)`. Wikidata uses its length (P2047) to choose
  between equal titles.
- Wikidata keeps most names in the `mul` language, not in `en`. Ask for
  `en|mul`, and use `mul` when `en` is missing.
- A song often has several items: the song, its singles, and releases.
  `net::song` keeps only the items of a song type (`SONG_TYPES`), so an
  album with the title of the song is never the song. It puts the item with
  an English Wikipedia article first, and takes missing facts from the other
  items.
- "Part of" (P361) is the album only when its target is an album type.
  Publication date is P577, lyrics by is P676, composer is P86, producer is
  P162, and band members are P527 with start (P580) and end (P582) times.
- LRCLIB gives word times only in the `lyricsfile` field of records with
  `hasWordSync`. `net::lyrics` prefers word times, then line times, then
  plain lyrics, and accepts a search result only when its length is within
  2 seconds of the track.
- Genius is used only when `LYVU_GENIUS_TOKEN` is set. Its load and cache
  entry (`genius-song`, `genius-artist`) are separate from the song and
  artist documents. `ui::join` calls `net::with_genius` when it draws, so
  Genius never delays the view. The "About" section goes before the other
  sections. The Genius fields go through `net::fill`: a list field gets the
  names that it does not have, and another field gets the Genius value only
  when it is missing. When Wikidata and MusicBrainz find no artist, the
  artist view shows the Genius text alone. Never scrape the Genius pages: the
  terms forbid it, and the lyrics are licensed.

## Cache

- The key of a track is the artist and the title that the player gives, in
  lowercase (`cache::track_key`). The album and the length are not in the
  key. The artist entries and the photo use the artist alone. The artwork
  uses the artist and the album, so the tracks of an album share one image
  (`cache::art_key`). Without an album, it uses the key of the track.
- The cache is a source. A load sends the cached value at once, then asks
  the web. A value that the web finds goes in the cache and replaces the
  value that shows. When the web fails or finds nothing, the cached value
  stays. Without a cached value, the view shows the result or the error.
- Cache only results that were found. Never cache "not found" or a failure.
  A song document with `net::is_partial` (Wikipedia failed) is not cached,
  and nothing is cached when Wikidata failed.
- An entry does not expire. `R` sets `State::refresh`, and the next load
  skips the cache and writes each new result over the old entry.
- The `ids` entry (`net::Ids`, key `cache::track_key`) keeps the IDs that
  the song load found. The song, Genius, and artwork loads read it when they
  start, so new IDs take effect at the next load of the track. `R` ignores
  the entry, and the song load replaces it. A failed MusicBrainz keeps it,
  and a full answer without IDs clears it.
- The artwork comes from the player, else from iTunes
  (`net::artwork_url`), else from Deezer: by the cached IDs
  (`net::deezer_id_cover`), then by a search (`net::deezer_cover`). The artist
  photo comes from Wikidata, else from Deezer. A source that has no image,
  or whose image fails, gives the turn to the next one (`load_image`).
- `cache::prune` runs when Lyvu starts. It removes entries whose file time
  is older than 90 days. `cache::load` updates the file time, so the time
  tells when the entry was used last.
- Workers write through `cache::Writer`. It drops the writes of a load that
  `R` or a new track replaced, so an old worker cannot overwrite newer data.
- The worker threads read and write the cache. The UI thread never waits
  for the disk.
- Change `cache::VERSION` when the JSON format of an entry, `Lyrics`, or
  `Block` changes. The old entries are then not read, and `prune` removes them.

## Interface

- Keep the Lyvi layout: a two-line header (the title in bold, then the
  artist) at the top, the text with a one-column margin, then the progress bar and the
  status bar. These four rows stay in place, and only the text scrolls. `h`
  hides them.
- The header has two rows in each view: the title, then the artist.
- On a short screen, `ui::layout` drops parts in this order: the empty line,
  the text, the progress bar, the status bar, then the second header row.
  Without the status bar, the time and the playback buttons go at the right
  of the header, and the header artwork shows in each view.
- The status bar keeps the playback buttons and the time. On a narrow
  screen, it drops the offset, then the position, then the view name. A
  message replaces everything after the buttons until it expires, or the
  whole status bar when there are no buttons.
- Lyrics lines that are sung are regular, and lines to come are faint. The
  sung line is bold. With word times, its sung words are bold and the rest
  is faint.
- Lyvu adds notes under the lyrics with a `-- ` prefix, in faint text.
- The song and artist views draw all the links (`Block::Source`) at the end,
  in one run. A note (`Block::Text`) that follows a field has a blank line
  above it.
- The song view adds "No story found" when it draws a song with facts and no
  section. Keep this note out of the documents, so that the cache never keeps
  it.
- Mouse support is a priority. Each clickable item adds a `Target` while it
  is drawn, so the mouse acts on what the last frame showed. Under the mouse,
  an item is bold, not underlined. Keep the gap between items out of their
  targets.
- Keep the button labels as ASCII: `<<`, `|>`, `||`, and `>>`.
- When you add a key or a mouse action, update `KEYS` or `MOUSE` in
  `src/main.rs`, which feed the help screen, and the tables in `README.md`.

## Release

- A `v*` tag runs `.github/workflows/release.yml`. GoReleaser builds the
  binaries and the Linux packages, makes the GitHub release, and publishes
  to Gemfury, Homebrew, Scoop, the WinGet fork, and the AUR. Then the
  workflow publishes the crate to crates.io. Open the WinGet PR to
  `microsoft/winget-pkgs` by hand.
- Before a tag, set the version in `Cargo.toml`, and give its section in
  `CHANGELOG.md` the date. The release notes are that section.
- crates.io does not accept git dependencies. `nowplaying-rs` must be a
  crates.io version before the first publish.
- Run `goreleaser release --snapshot --clean --skip=publish` to try the
  release build without a publish.

## Conventions

- Commits use [Conventional Commits](https://www.conventionalcommits.org/),
  with a scope when one fits: `feat(ui): ...`, `fix(net): ...`,
  `fix(lrc): ...`, `docs: ...`, `build: ...`. The subject is lowercase and
  has no final period.
- Sign off every commit (`git commit -s`).
- Make one logical change in each commit.
- Write American English in code, comments, and docs.
- Add a comment only where the code needs an explanation. Explain why, not
  what.
- A new feature is complete only when a user can see it in Lyvu and in
  `README.md`.
- Do not add a dependency for something small that the code can do.
