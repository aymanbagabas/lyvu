# lyvu

Lyrics, song stories, and artist details for the song that plays now, in
your terminal. The interface follows the old
[Lyvi](https://github.com/ok100/lyvi/tree/legacy): one column of text, a
two-line header with the title in bold and the artist, and a status bar
with the view and the scroll position. Lyvu adds a progress bar and
playback buttons.

![Lyvu shows the lyrics, the song, and the artist of "Bohemian Rhapsody"](assets/demo.gif)

- **Player detection and controls:** [nowplaying](https://github.com/aymanbagabas/nowplaying),
  which reads the native media API of each system: MediaRemote on macOS,
  MPRIS on Linux and the BSDs, and the system media controls on Windows.
- **Terminal UI:** [uncurses](https://github.com/aymanbagabas/uncurses).
- **Lyrics:** [LRCLIB](https://lrclib.net). Synced lyrics follow the song:
  lines already sung are regular, and lines to come are faint. The sung line
  is bold. When LRCLIB has word times for the song, the words of the sung
  line turn bold one by one, and the rest of that line stays faint. Lyvu prefers
  a record with word times, then one with line times, then plain lyrics.
- **Song and artist details:** [Wikidata](https://www.wikidata.org) for
  credits, albums, dates, and band members, and
  [Wikipedia](https://en.wikipedia.org) for the story of the song and the
  biography of the artist. [MusicBrainz](https://musicbrainz.org) then adds
  more credits, genres, and the roles of band members in the background. It
  is often busy, so the view shows first and does not wait for it.
- **Artwork:** the album artwork shows at the left of the header in the
  lyrics view, and large at the top of the song view. Click the header
  artwork to show it over the screen; a click, `Esc`, or `q` closes it.
  Lyvu reads the artwork from the player, and else finds it with the
  [iTunes Search API](https://performance-partners.apple.com/search-api).
  A photo of the artist shows at the top of the artist view. It comes from
  Wikidata, and else from [Deezer](https://www.deezer.com). In terminals
  with the kitty graphics protocol (Unicode placeholders), Lyvu shows the
  images. In other terminals, it shows their colors with half blocks.
  Lyvu asks the terminal at start, and changes to the image when the
  terminal answers.
- **Short screens:** as the screen gets shorter, the parts that matter
  least go first: the empty line under the header, the text, the progress
  bar, then the status bar. On two rows, the mini view shows the header
  artwork, the title, and the artist, with the time and the playback
  buttons at the right.
- **Cache:** Lyvu keeps the lyrics, the details, and the downloaded images
  that it finds in the user cache directory (`~/Library/Caches/lyvu` on
  macOS, `$XDG_CACHE_HOME/lyvu` or `~/.cache/lyvu` on Linux, and
  `%LOCALAPPDATA%\lyvu` on Windows). A cached song loads with no requests.
  Press `R` to load the view and its images again, and replace their cache
  entries. Lyvu removes entries that it did not use for 90 days.

## Run

```sh
cargo run --release
cargo run --release -- --list             # list the players
cargo run --release -- --player spotify   # follow one player
```

`--player` follows the first player whose identifier contains the name, in
any case. `--list` shows the identifiers, and marks the current player with
`*`. With `--player`, it shows only the players that match the name.

## Keys

| Key | Action |
|---|---|
| `a`, `Tab`, `1` `2` `3` | Change the view: lyrics, song, artist |
| `j` `k`, `↑` `↓`, `g` `G` | Scroll |
| `u` `d`, `Page Up` `Page Down` | Scroll a page up or down |
| `f` | Follow the sung line again after a scroll |
| `Space`, `[` `]` | Play or pause, previous or next track |
| `s` | Turn shuffle on or off |
| `r` | Repeat: off, the list, or the track |
| `←` `→` | Seek 5 seconds |
| `+` `-` | Show the lyrics sooner or later, in steps of 0.25 seconds |
| `p` | Follow the next player |
| `R` | Load the view again, and update the cache |
| `h` | Show or hide the header, the progress bar, and the status bar |
| `?` | Show the help |
| `q` | Quit |

## Mouse

| Where | Action |
|---|---|
| Lyrics line | Click to seek to the line |
| `<<` `\|>` `>>` | Click for previous, play or pause, next. `\|>` shows `\|\|` while the song plays. |
| Progress bar | Click or drag to seek. While you drag, the lyrics and the time show the new position |
| Time, progress bar | Turn the wheel to seek 5 seconds |
| View name | Click to go to the next view |
| Artwork | Click to show it large |
| `follow` | Click to follow the sung line again |
| Link | Click to open it in the browser |
| Text | Turn the wheel to scroll |

The pointer becomes a hand over a clickable item in terminals that support
pointer shapes.
