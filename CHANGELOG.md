# Changelog

All notable changes to this project are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
uses [Semantic Versioning](https://semver.org/).

## [0.1.0] - Unreleased

The first release.

### Added

- Synced lyrics from [LRCLIB](https://lrclib.net). The sung line is bold,
  and lines to come are faint. With word times, the words of the sung line
  turn bold one by one.
- `+` and `-` show the lyrics sooner or later, in steps of 0.25 seconds.
- A song view with the story of the song and its credits, from Wikidata,
  Wikipedia, and MusicBrainz.
- An artist view with the biography and the band members of the artist,
  from the same sources.
- With a token in `LYVU_GENIUS_TOKEN`, the song and artist views show the
  "About" text from [Genius](https://genius.com) before the other sections,
  and, for a song, Genius adds the details that the other sources do not
  have.
- The album artwork and a photo of the artist. The artwork comes from the
  player, else from the iTunes Search API, else from Deezer. Lyvu reads
  JPEG, PNG, WebP, and GIF images. Terminals with the kitty graphics
  protocol show the images. Other terminals show their colors with half
  blocks.
- Playback controls through
  [nowplaying](https://github.com/aymanbagabas/nowplaying): MediaRemote on
  macOS, MPRIS on Linux and the BSDs, and the system media controls (GSMTC)
  on Windows.
- Keys to play, pause, seek, and go to the previous or next track.
- `s` turns shuffle on or off. `r` changes the repeat mode.
- Full mouse support: click a lyrics line to seek to it, click or drag the
  progress bar, click the buttons, the view name, the artwork, and links,
  and turn the wheel to scroll or seek.
- A disk cache of the lyrics, the details, and the images. The key is the
  artist and the title that the player gives. A cached result shows at once,
  then Lyvu asks the web again and shows the newer result. When the web
  fails, the cached result stays. `R` loads the view again without the cache
  and updates the cache. Lyvu removes entries that it did not use for 90
  days.
- `--list` shows the players. `--player NAME` follows one player.
- A layout for short screens. On two rows, a mini view shows the artwork,
  the title, the artist, the time, and the playback buttons.
- The terminal title shows the artist and the title of the song.

[0.1.0]: https://github.com/aymanbagabas/lyvu/releases/tag/v0.1.0
