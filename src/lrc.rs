//! Lyrics: plain text, LRC, and Lyricsfile.
//!
//! LRC gives a start time for each line, and enhanced LRC adds a start time
//! for each word: `[00:12.00]<00:12.00>Hello <00:12.50>world`. A Lyricsfile
//! is the YAML document of LRCLIB, which can also give word times.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// One word of a line, with the time that it is sung. The text keeps the
/// space after the word, so the words of a line join to its text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Word {
    pub time: Duration,
    pub text: String,
}

/// One line of lyrics. A synced line has a start time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    pub time: Option<Duration>,
    pub text: String,
    /// The words with their times. It is empty when the source gives no
    /// word times for this line.
    pub words: Vec<Word>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lyrics {
    pub lines: Vec<Line>,
    /// Every line has a start time, sorted from first to last.
    pub synced: bool,
    pub source: String,
    /// The web page of the source.
    pub link: Option<String>,
    /// The title and the artist that the source gives to the lyrics.
    /// Older cache entries do not have them.
    #[serde(default)]
    pub track: Option<(String, String)>,
}

impl Lyrics {
    pub fn plain(text: &str, source: String) -> Self {
        let lines = text
            .lines()
            .map(|l| Line {
                time: None,
                text: l.trim_end().to_owned(),
                words: Vec::new(),
            })
            .collect();
        Lyrics {
            lines,
            synced: false,
            source,
            link: None,
            track: None,
        }
    }

    /// Parses LRC text. It returns `None` when the text has no timed line.
    pub fn synced(text: &str, source: String) -> Option<Self> {
        Self::timed(parse(text), source)
    }

    /// Parses a Lyricsfile. It returns `None` when the document has no timed
    /// line or is not valid.
    pub fn lyricsfile(text: &str, source: String) -> Option<Self> {
        #[derive(Deserialize)]
        struct Doc {
            #[serde(default)]
            lines: Vec<DocLine>,
        }
        #[derive(Deserialize)]
        struct DocLine {
            #[serde(default)]
            text: String,
            start_ms: Option<u64>,
            #[serde(default)]
            words: Vec<DocWord>,
        }
        #[derive(Deserialize)]
        struct DocWord {
            #[serde(default)]
            text: String,
            start_ms: u64,
        }

        let doc: Doc = serde_norway::from_str(text).ok()?;
        let mut lines: Vec<Line> = doc
            .lines
            .into_iter()
            .filter_map(|l| {
                Some(Line {
                    time: Some(Duration::from_millis(l.start_ms?)),
                    text: l.text.trim().to_owned(),
                    words: l
                        .words
                        .into_iter()
                        .map(|w| Word {
                            time: Duration::from_millis(w.start_ms),
                            text: w.text,
                        })
                        .collect(),
                })
            })
            .collect();
        lines.sort_by_key(|l| l.time);
        Self::timed(lines, source)
    }

    fn timed(lines: Vec<Line>, source: String) -> Option<Self> {
        (!lines.is_empty()).then_some(Lyrics {
            lines,
            synced: true,
            source,
            link: None,
            track: None,
        })
    }

    /// Tells whether any line has word times.
    pub fn has_words(&self) -> bool {
        self.lines.iter().any(|l| !l.words.is_empty())
    }

    /// The index of the line that is sung at `position`.
    pub fn current(&self, position: Duration) -> Option<usize> {
        if !self.synced {
            return None;
        }
        let next = self
            .lines
            .partition_point(|l| l.time.is_some_and(|t| t <= position));
        next.checked_sub(1)
    }
}

impl Line {
    /// The number of characters of the text, not counting whitespace, that
    /// are sung at `position`. It is `None` when the line has no word times.
    pub fn sung(&self, position: Duration) -> Option<usize> {
        if self.words.is_empty() {
            return None;
        }
        Some(
            self.words
                .iter()
                .take_while(|w| w.time <= position)
                .map(|w| w.text.chars().filter(|c| !c.is_whitespace()).count())
                .sum(),
        )
    }
}

fn parse(text: &str) -> Vec<Line> {
    let mut offset_ms: i64 = 0;
    let mut lines = Vec::new();
    for raw in text.lines() {
        let mut rest = raw.trim();
        let mut times = Vec::new();
        while let Some(tag) = rest.strip_prefix('[') {
            let Some(end) = tag.find(']') else { break };
            let (body, after) = (&tag[..end], &tag[end + 1..]);
            if let Some(t) = timestamp(body) {
                times.push(t);
            } else if let Some(v) = body.strip_prefix("offset:") {
                offset_ms = v.trim().parse().unwrap_or(0);
            }
            rest = after;
        }
        if times.is_empty() {
            continue;
        }
        // A positive offset makes the lyrics appear sooner.
        let shift = |t: Duration| {
            let ms = (t.as_millis() as i64 - offset_ms).max(0) as u64;
            Duration::from_millis(ms)
        };
        let (text, words) = split_words(rest.trim());
        let words: Vec<Word> = words
            .into_iter()
            .map(|w| Word {
                time: shift(w.time),
                ..w
            })
            .collect();
        for t in times {
            lines.push(Line {
                time: Some(shift(t)),
                text: text.clone(),
                words: words.clone(),
            });
        }
    }
    lines.sort_by_key(|l| l.time);
    lines
}

/// Reads `mm:ss`, `mm:ss.xx`, or `mm:ss:xx`.
fn timestamp(s: &str) -> Option<Duration> {
    let (min, sec) = s.split_once(':')?;
    let min: u64 = min.trim().parse().ok()?;
    let sec = sec.replacen(':', ".", 1);
    let sec: f64 = sec.trim().parse().ok()?;
    if !(0.0..60.0).contains(&sec) {
        return None;
    }
    Some(Duration::from_secs(min * 60) + Duration::from_secs_f64(sec))
}

/// Splits enhanced-LRC word times, such as `<00:12.34>`, from the text. It
/// returns the text without them, and the timed words. Text before the first
/// time has no word time, so it is kept only in the text.
fn split_words(s: &str) -> (String, Vec<Word>) {
    let mut text = String::new();
    let mut words: Vec<Word> = Vec::new();
    let mut rest = s;
    loop {
        let tag = rest.find('<').and_then(|start| {
            let len = rest[start + 1..].find('>')?;
            let time = timestamp(&rest[start + 1..start + 1 + len])?;
            Some((start, start + len + 2, time))
        });
        let Some((start, end, time)) = tag else {
            push_text(&mut text, &mut words, rest);
            break;
        };
        push_text(&mut text, &mut words, &rest[..start]);
        words.push(Word {
            time,
            text: String::new(),
        });
        rest = &rest[end..];
    }
    // A time at the end of a line marks the end of the last word.
    words.retain(|w| !w.text.trim().is_empty());
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (text, words)
}

fn push_text(text: &mut String, words: &mut [Word], s: &str) {
    text.push_str(s);
    if let Some(last) = words.last_mut() {
        last.text.push_str(s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    #[test]
    fn parses_repeated_times_offset_and_word_times() {
        let text = "[ar:Queen]\n[offset:500]\n[00:01.00][00:10.50]Mama\n[00:05.25]<00:05.25>just <00:06.00>killed<00:07.00>\n";
        let lyrics = Lyrics::synced(text, String::new()).unwrap();
        let got: Vec<_> = lyrics
            .lines
            .iter()
            .map(|l| (l.time, l.text.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (Some(ms(500)), "Mama"),
                (Some(ms(4750)), "just killed"),
                (Some(ms(10000)), "Mama")
            ]
        );
        let words: Vec<_> = lyrics.lines[1]
            .words
            .iter()
            .map(|w| (w.time, w.text.as_str()))
            .collect();
        assert_eq!(words, [(ms(4750), "just "), (ms(5500), "killed")]);
    }

    #[test]
    fn finds_the_current_line() {
        let lyrics = Lyrics::synced("[00:02.00]a\n[00:04.00]b", String::new()).unwrap();
        assert_eq!(lyrics.current(Duration::from_secs(1)), None);
        assert_eq!(lyrics.current(Duration::from_secs(2)), Some(0));
        assert_eq!(lyrics.current(Duration::from_secs(9)), Some(1));
        assert!(!lyrics.has_words());
    }

    #[test]
    fn plain_text_is_not_synced() {
        assert!(Lyrics::synced("just words", String::new()).is_none());
    }

    #[test]
    fn parses_a_lyricsfile_with_word_times() {
        let text = "version: '1.0'\nmetadata:\n  title: T\nlines:\n- text: I've been tryna call\n  start_ms: 27170\n  end_ms: 28268\n  words:\n  - text: 'I''ve '\n    start_ms: 27209\n  - text: 'been '\n    start_ms: 27598\n  - text: 'tryna '\n    start_ms: 27889\n  - text: call\n    start_ms: 28200\n- text: Yeah\n  start_ms: 13120\n";
        let lyrics = Lyrics::lyricsfile(text, String::new()).unwrap();
        assert!(lyrics.synced && lyrics.has_words());
        assert_eq!(lyrics.lines[0].text, "Yeah");
        let line = &lyrics.lines[1];
        assert_eq!(line.time, Some(ms(27170)));
        assert_eq!(line.sung(ms(27500)), Some(4));
        assert_eq!(line.sung(ms(27900)), Some(13));
        assert_eq!(lyrics.lines[0].sung(ms(20000)), None);
    }
}
