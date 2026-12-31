//! Lyrics as the app keeps them: LRC, with each word's time where that's known.
use anyhow::Result;
use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// Milliseconds; None when the lyrics have no timing.
    pub at: Option<i64>,
    pub text: String,
    /// Each word's own time, if known.
    pub words: Vec<Word>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub from: i64,
    pub to: i64,
    pub text: String,
}

/// "<00:01.000>one <00:01.500>two<00:01.900>": the text alone, and its pieces with their times.
fn split_words(row: &str) -> (String, Vec<(i64, &str)>) {
    let (mut text, mut pieces, mut rest) = (String::new(), vec![], row);
    let mut at = None;
    while !rest.is_empty() {
        let tag = rest.match_indices('<').find_map(|(i, _)| {
            let (inner, _) = rest[i + 1..].split_once('>')?;
            Some((i, time(inner)?, i + inner.len() + 2))
        });
        let (piece, next) = tag.map_or((rest, None), |(i, t, end)| (&rest[..i], Some((t, end))));
        text += piece;
        if let Some(t) = at {
            pieces.push((t, piece));
        }
        let Some((t, end)) = next else { break };
        at = Some(t);
        rest = &rest[end..];
        if rest.is_empty() {
            pieces.push((t, ""));
        }
    }
    (text.split_whitespace().collect::<Vec<_>>().join(" "), pieces)
}

/// Whole words from timed pieces: syllables joined, and a piece of several words shared out.
fn words(pieces: &[(i64, &str)], end: i64) -> Vec<Word> {
    let mut out: Vec<Word> = vec![];
    let mut open = false;
    for (i, (from, piece)) in pieces.iter().enumerate() {
        let to = pieces.get(i + 1).map_or(end.max(*from), |p| p.0.max(*from));
        let long = piece.chars().count().max(1) as i64;
        let mut done = 0;
        for part in piece.split_inclusive(char::is_whitespace) {
            let word = part.trim_end();
            let (a, b) =
                (from + (to - from) * done / long, from + (to - from) * (done + part.chars().count() as i64) / long);
            done += part.chars().count() as i64;
            if !word.is_empty() {
                match out.last_mut().filter(|_| open) {
                    Some(last) => {
                        last.text += word;
                        last.to = b;
                    }
                    None => out.push(Word { from: a, to: b, text: word.to_owned() }),
                }
            }
            open = word.len() == part.len();
        }
    }
    out
}

pub fn parse(plain: &str, synced: &str) -> Vec<Line> {
    let mut lines: Vec<Line> = vec![];
    for row in synced.lines() {
        let mut rest = row.trim();
        let mut times = vec![];
        while let Some((tag, after)) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
            match time(tag) {
                Some(t) => times.push(t),
                None if times.is_empty() => break,
                None => {}
            }
            rest = after.trim_start();
        }
        let (text, pieces) = split_words(rest);
        // A repeated line's word times are those of one of its places only.
        let words = if times.len() == 1 { words(&pieces, pieces.last().map_or(0, |p| p.0 + 600)) } else { vec![] };
        lines.extend(times.into_iter().map(|t| Line { at: Some(t), text: text.clone(), words: words.clone() }));
    }
    if lines.is_empty() {
        return plain.lines().map(|l| Line { at: None, text: l.trim().to_owned(), words: vec![] }).collect();
    }
    lines.sort_by_key(|l| l.at);
    lines
}

fn time(tag: &str) -> Option<i64> {
    let (m, s) = tag.split_once(':')?;
    let s: f64 = s.replace(':', ".").parse().ok()?;
    Some(m.trim().parse::<i64>().ok()? * 60_000 + (s * 1000.0).round() as i64)
}

/// The line being sung at `ms`.
pub fn active(lines: &[Line], ms: i64) -> Option<usize> {
    lines.partition_point(|l| l.at.is_some_and(|t| t <= ms)).checked_sub(1)
}

/// "Song (feat. X) [Official Video]" -> "Song"
pub fn clean(title: &str) -> String {
    let mut out = title.to_owned();
    for (open, close) in [('(', ')'), ('[', ']')] {
        while let Some(a) = out.find(open) {
            let inner = out[a..].to_lowercase();
            let noise = ["feat", "ft.", "official", "video", "audio", "lyric", "remaster", "with "]
                .iter()
                .any(|w| inner.contains(w));
            match out[a..].find(close) {
                Some(b) if noise => out.replace_range(a..a + b + close.len_utf8(), ""),
                _ => break,
            }
        }
    }
    let out = out.trim();
    if out.is_empty() { title.to_owned() } else { out.to_owned() }
}

pub const LANGUAGES: [(&str, &str); 12] = [
    ("ar", "Arabic"),
    ("en", "English"),
    ("ku", "Kurdish"),
    ("fa", "Persian"),
    ("tr", "Turkish"),
    ("fr", "French"),
    ("es", "Spanish"),
    ("de", "German"),
    ("ru", "Russian"),
    ("hi", "Hindi"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
];

/// One translation per line, empty where the line already reads that way.
pub async fn translate(http: &reqwest::Client, lines: &[String], lang: &str) -> Result<Vec<String>> {
    let mut out = vec![];
    // Long songs go in a few requests rather than one huge one.
    for part in lines.chunks(60) {
        let mut got: Vec<String> = ask(http, &part.join("\n"), lang).await?.split('\n').map(str::to_owned).collect();
        if got.len() != part.len() {
            got.clear();
            for line in part {
                got.push(if line.trim().is_empty() {
                    String::new()
                } else {
                    ask(http, line, lang).await?.replace('\n', " ")
                });
            }
        }
        out.extend(got.iter().zip(part).map(|(g, l)| {
            let same = g.trim().to_lowercase() == l.trim().to_lowercase();
            if same { String::new() } else { g.trim().to_owned() }
        }));
    }
    Ok(out)
}

async fn ask(http: &reqwest::Client, text: &str, lang: &str) -> Result<String> {
    let answer: Value = http
        .post("https://translate.googleapis.com/translate_a/single")
        .query(&[("client", "gtx"), ("sl", "auto"), ("tl", lang), ("dt", "t")])
        .form(&[("q", text)])
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(answer[0].as_array().into_iter().flatten().filter_map(|p| p[0].as_str()).collect())
}

pub fn is_rtl(text: &str) -> bool {
    text.chars()
        .find(|c| c.is_alphabetic())
        .is_some_and(|c| matches!(c, '\u{0590}'..='\u{08FF}' | '\u{FB1D}'..='\u{FEFC}'))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_lrc() {
        let l = parse("", "[ar:X]\n[00:10.50]one\n[00:05.00][00:20.00] two\n[bad]");
        assert_eq!(
            l.iter().map(|l| (l.at.unwrap(), l.text.as_str())).collect::<Vec<_>>(),
            [(5000, "two"), (10500, "one"), (20000, "two")]
        );
        assert_eq!(active(&l, 4000), None);
        assert_eq!(active(&l, 10500), Some(1));
        assert_eq!(active(&l, 99999), Some(2));
        assert_eq!(parse("a\nb", "")[1], Line { at: None, text: "b".into(), words: vec![] });
        assert_eq!(active(&parse("a\nb", ""), 5000), None);
    }
    #[test]
    fn reads_words() {
        let l = parse(
            "",
            "[00:01.000]<00:01.000>one <00:01.500>two three<00:02.500>\n[00:04.00]a < b\n[00:05.00]<00:05.000>last",
        );
        assert_eq!((l[0].text.as_str(), l[1].text.as_str()), ("one two three", "a < b"));
        assert_eq!(
            l[0].words.iter().map(|w| (w.text.as_str(), w.from, w.to)).collect::<Vec<_>>(),
            [("one", 1000, 1500), ("two", 1500, 1944), ("three", 1944, 2500)]
        );
        assert!(l[1].words.is_empty() && l[2].words[0].to > 5000);
    }
    #[test]
    fn cleans_titles() {
        assert_eq!(clean("Song (feat. X) [Official Video]"), "Song");
        assert_eq!(clean("(Everything) I Do"), "(Everything) I Do");
        assert!(is_rtl("  أغنية") && !is_rtl("Song أغنية"));
    }

    // Asks the translator: cargo test -- --ignored
    #[tokio::test]
    #[ignore]
    async fn live_translation_keeps_the_lines() {
        let lines: Vec<String> = ["Hello my love", "", "See you tomorrow", "مرحبا"].map(String::from).into();
        let t = translate(&reqwest::Client::new(), &lines, "ar").await.unwrap();
        assert!(t.len() == 4 && is_rtl(&t[0]) && t[1].is_empty() && is_rtl(&t[2]) && t[3].is_empty(), "{t:?}");
    }
}
