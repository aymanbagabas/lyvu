<h1 align="center">lyvu</h1>

<p align="center">
  Lyrics, song stories, and artist details for the song that plays now, in your terminal.
</p>

<p align="center">
  <a href="https://github.com/aymanbagabas/lyvu/releases"><img alt="Latest release" src="https://img.shields.io/github/v/release/aymanbagabas/lyvu"></a>
  <a href="https://crates.io/crates/lyvu"><img alt="Crates.io" src="https://img.shields.io/crates/v/lyvu.svg"></a>
  <a href="https://github.com/aymanbagabas/lyvu/actions/workflows/ci.yml?query=branch%3Amain"><img alt="CI" src="https://github.com/aymanbagabas/lyvu/actions/workflows/ci.yml/badge.svg?branch=main"></a>
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue.svg"></a>
  <a href="https://www.rust-lang.org"><img alt="Rust 1.89+" src="https://img.shields.io/badge/rust-1.89%2B-orange.svg"></a>
</p>

<p align="center">
  <img src="assets/demo.gif" alt="Lyvu shows the lyrics, the song, and the artist of &quot;Don&#39;t Stop Me Now&quot;" width="521">
</p>

Lyvu finds the song that plays now in your media player. It shows the synced
lyrics, the story of the song, and the biography of the artist. It also gives
you playback controls, with the keyboard or the mouse.

## Features

- **Synced lyrics** from [LRCLIB](https://lrclib.net). The sung line is bold.
  When LRCLIB has word times, the words turn bold one by one.
- **The story of the song** and **the biography of the artist** from
  [Wikipedia](https://en.wikipedia.org) and [Genius](https://genius.com),
  with credits, albums, dates, genres, and band members from
  [Wikidata](https://www.wikidata.org) and
  [MusicBrainz](https://musicbrainz.org).
- **Album artwork and artist photos.** The artwork comes from the player,
  else from the iTunes Search API, else from Deezer. Terminals with the
  kitty graphics protocol show the images. Other terminals show them with
  half blocks.
- **Playback controls:** play, pause, previous, next, seek, shuffle, and
  repeat.
- **Full mouse support:** click a lyrics line to seek to it, drag the
  progress bar, click the buttons, the links, and the artwork.
- **All platforms:** macOS, Linux, the BSDs, and Windows, through
  [nowplaying](https://github.com/aymanbagabas/nowplaying).
- **Any screen size:** on a short screen, the parts that matter least go
  first, down to a two-row mini view.
- **A cache,** so a song that you played before shows at once. Then Lyvu
  asks the web again and shows the newer result. `R` skips the cache.

## Installation

### Homebrew (macOS, Linux)

```sh
brew install aymanbagabas/tap/lyvu
```

### WinGet (Windows)

```sh
winget install AymanBagabas.Lyvu
```

### Scoop (Windows)

```sh
scoop bucket add aymanbagabas https://github.com/aymanbagabas/scoop-bucket
scoop install lyvu
```

### Debian and Ubuntu

```sh
echo 'deb [trusted=yes] https://repo.aymanbagabas.com/apt/ /' | sudo tee /etc/apt/sources.list.d/aymanbagabas.list
sudo apt update && sudo apt install lyvu
```

### Fedora and RHEL

```sh
echo '[aymanbagabas]
name=Ayman Bagabas
baseurl=https://repo.aymanbagabas.com/yum/
enabled=1
gpgcheck=0' | sudo tee /etc/yum.repos.d/aymanbagabas.repo
sudo yum install lyvu
```

### Arch Linux (AUR)

```sh
yay -S lyvu-bin
```

### Cargo

With [Cargo](https://doc.rust-lang.org/cargo/) (Rust 1.89 or later):

```sh
cargo install lyvu
```

Or download the prebuilt binary with
[cargo-binstall](https://github.com/cargo-bins/cargo-binstall):

```sh
cargo binstall lyvu
```

### Prebuilt binaries

Download an archive for your system from the
[latest release](https://github.com/aymanbagabas/lyvu/releases/latest), and
put the `lyvu` binary on your `PATH`. The Linux binaries are static, so they
run on any distribution.

## Usage

Play a song, then run:

```sh
lyvu
```

Lyvu follows the player that plays now. To follow one player, give a part of
its identifier:

```sh
lyvu --list             # list the players, with * at the current one
lyvu --player spotify   # follow the first player whose identifier contains "spotify"
```

## Views

Press `1`, `2`, or `3`, or click the view name in the status bar.

- **Lyrics:** the lyrics follow the song. Lines that are sung are regular,
  and lines to come are faint.
- **Song:** the album artwork, the credits, and the story of the song.
- **Artist:** a photo, the details, the band members, and the biography of
  the artist.

## Keys

| Key | Action |
|---|---|
| `1` `2` `3`, `a`, `Tab` | Go to the lyrics, the song, or the artist view |
| `j` `k`, `↑` `↓` | Scroll |
| `u` `d`, `Page Up` `Page Down` | Scroll a page up or down |
| `g` `G` | Go to the top or the bottom |
| `f` | Follow the sung line again after a scroll |
| `Space` | Play or pause |
| `[` `]` | Previous or next track |
| `←` `→` | Seek 5 seconds |
| `s` | Turn shuffle on or off |
| `r` | Repeat: off, the list, or the track |
| `+` `-` | Show the lyrics 0.25 seconds sooner or later |
| `p` | Follow the next player |
| `R` | Load the view again without the cache, and update the cache |
| `h` | Show or hide the header and the bars |
| `?` | Show the help |
| `Ctrl+Z` | Suspend (not on Windows) |
| `q` | Quit |

## Mouse

| Where | Action |
|---|---|
| Lyrics line | Click to seek to the line |
| `<<` `\|>` `>>` | Click for previous, play or pause, or next |
| Progress bar | Click or drag to seek |
| Time, progress bar | Turn the wheel to seek 5 seconds |
| View name | Click to go to the next view |
| Header artwork | Click to show it large. A click, `Esc`, or `q` closes it. |
| `follow` | Click to follow the sung line again |
| Link | Click to open it in the browser |
| Text | Turn the wheel to scroll |

In terminals that support pointer shapes, the pointer becomes a hand over a
clickable item.

## Configuration

Lyvu reads these environment variables:

| Variable | What it does |
|---|---|
| `LYVU_GENIUS_TOKEN` | A [Genius API](https://genius.com/api-clients) access token. With it, the song and artist views show the Genius "About" text and, for a song, the details that the other sources do not have. |

## Credits

- [nowplaying](https://github.com/aymanbagabas/nowplaying) finds and controls
  the players: MediaRemote on macOS, MPRIS on Linux and the BSDs, and the
  system media controls on Windows.
- [uncurses](https://github.com/aymanbagabas/uncurses) draws the terminal
  interface.
- [Lyvi](https://github.com/ok100/lyvi/tree/legacy) and
  [glyr](https://github.com/sahib/glyr) gave the idea.
- The lyrics, the details, and the images come from LRCLIB, Wikidata,
  Wikipedia, MusicBrainz, Genius, the iTunes Search API, and Deezer.

## License

[MIT](LICENSE)
