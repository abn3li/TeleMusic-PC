//! Picked lines as a picture to share, a phone story's size, like the phone app's.
use crate::{Core, art::Pixels, lyrics::is_rtl, on_ui, with};
use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::RgbaImage;
use resvg::{tiny_skia, usvg};
use slint::{ComponentHandle, Image, Model};
use std::{borrow::Cow, collections::HashMap, io::Cursor, sync::Arc};

/// Past this the words get too small for a story.
const MOST: usize = 8;
const WIDTH: f32 = 1080.0;
const HEIGHT: f32 = 1920.0;
const EDGE: f32 = 96.0;
const TOP: f32 = 420.0;
const BOTTOM: f32 = HEIGHT - 230.0;
const FONT: &str = "Segoe UI";

#[derive(Clone)]
struct Card {
    /// Each line and its translation, or "".
    lines: Vec<(String, String)>,
    title: String,
    artist: String,
    cover: Option<Pixels>,
}

struct Pen {
    options: usvg::Options<'static>,
    known: HashMap<(String, bool), f32>,
}

fn escape(t: &str) -> String {
    let t: String = t.chars().filter(|c| !c.is_control()).collect();
    t.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn text(x: f32, y: f32, size: f32, bold: bool, alpha: f32, t: &str) -> String {
    let (weight, rtl) = (if bold { 700 } else { 400 }, is_rtl(t));
    // Marks at both ends keep an Arabic line's punctuation on its own side.
    let (mark, x, anchor) = if rtl { ("\u{200F}", WIDTH - x, "end") } else { ("", x, "start") };
    format!(
        r##"<text x="{x}" y="{y}" font-family="{FONT}" font-size="{size}" font-weight="{weight}" fill="#fff" fill-opacity="{alpha}" text-anchor="{anchor}">{mark}{}{mark}</text>"##,
        escape(t)
    )
}

/// A line of text: (offset, size, bold, alpha, text).
type Placed = (f32, f32, bool, f32, String);

impl Pen {
    fn new() -> Pen {
        let mut options = usvg::Options { font_family: FONT.into(), ..Default::default() };
        Arc::make_mut(&mut options.fontdb).load_system_fonts();
        Pen { options, known: HashMap::new() }
    }

    /// How wide a word is at size 1.
    fn width(&mut self, word: &str, bold: bool) -> f32 {
        if let Some(w) = self.known.get(&(word.to_owned(), bold)) {
            return *w;
        }
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="9000" height="300">{}</svg>"#,
            text(0.0, 200.0, 100.0, bold, 1.0, word)
        );
        let w = usvg::Tree::from_str(&svg, &self.options).map_or(0.0, |t| t.root().abs_bounding_box().width() / 100.0);
        self.known.insert((word.to_owned(), bold), w);
        w
    }

    fn wrap(&mut self, line: &str, size: f32, bold: bool, room: f32) -> Vec<String> {
        let space = 0.27 * size;
        let (mut rows, mut wide) = (vec![String::new()], 0.0);
        for word in line.split_whitespace() {
            let w = self.width(word, bold) * size;
            let row = rows.last_mut().unwrap();
            if row.is_empty() {
                row.push_str(word);
                wide = w;
            } else if wide + space + w <= room {
                row.push(' ');
                row.push_str(word);
                wide += space + w;
            } else {
                rows.push(word.to_owned());
                wide = w;
            }
        }
        rows
    }

    fn one_line(&mut self, t: &str, size: f32, bold: bool, room: f32) -> String {
        let mut rows = self.wrap(t, size, bold, room - size).into_iter();
        let first = rows.next().unwrap_or_default();
        if rows.next().is_some() { format!("{first}…") } else { first }
    }

    /// The lines at the largest size that fits, and their height.
    fn lay_out(&mut self, lines: &[(String, String)]) -> (Vec<Placed>, f32) {
        let room = WIDTH - EDGE * 2.0;
        let mut size = 84.0f32;
        loop {
            let (mut out, mut y, mut widest) = (vec![], 0.0, 0.0f32);
            for (line, other) in lines {
                for row in self.wrap(line, size, true, room) {
                    widest = widest.max(row.split(' ').map(|w| self.width(w, true) * size).fold(0.0, f32::max));
                    out.push((y + size, size, true, 1.0, row));
                    y += size * 1.3;
                }
                if !other.is_empty() {
                    let small = (size * 0.6).max(30.0);
                    y += size * 0.1;
                    for row in self.wrap(other, small, false, room) {
                        out.push((y + small, small, false, 0.75, row));
                        y += small * 1.35;
                    }
                }
                y += size * 0.45;
            }
            y -= size * 0.45;
            if (y <= BOTTOM - TOP && widest <= room) || size <= 40.0 {
                return (out, y);
            }
            size -= 4.0;
        }
    }
}

fn render(card: &Card) -> Result<RgbaImage> {
    let mut pen = Pen::new();
    let (r, g, b) = card.cover.as_ref().map_or((62, 62, 70), crate::art::tint);
    // Dark enough for white words.
    let k = (105.0 / r.max(g).max(b).max(1) as f32).min(1.0);
    let back = [r, g, b].map(|c| (c as f32 * k) as u8);
    let mut svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{HEIGHT}"><rect width="100%" height="100%" fill="#{:02x}{:02x}{:02x}"/>"##,
        back[0], back[1], back[2]
    );
    svg += r##"<clipPath id="c"><rect x="96" y="150" width="168" height="168" rx="22"/></clipPath><rect x="96" y="150" width="168" height="168" rx="22" fill="#fff" fill-opacity=".15"/>"##;
    if let Some(p) = &card.cover {
        let cover = RgbaImage::from_raw(p.width(), p.height(), p.as_bytes().to_vec()).context("No cover")?;
        let small = image::imageops::resize(&cover, 336, 336, image::imageops::FilterType::Triangle);
        let mut png = Cursor::new(vec![]);
        small.write_to(&mut png, image::ImageFormat::Png)?;
        svg += &format!(
            r##"<image x="96" y="150" width="168" height="168" clip-path="url(#c)" href="data:image/png;base64,{}"/>"##,
            STANDARD.encode(png.into_inner())
        );
    }
    let room = WIDTH - EDGE - 296.0;
    for (t, y, size, bold, alpha) in [(&card.title, 222.0, 44.0, true, 1.0), (&card.artist, 276.0, 38.0, false, 0.7)] {
        let t = pen.one_line(t, size, bold, room);
        // Beside the cover, on its side whatever the script.
        svg +=
            &text(if is_rtl(&t) { WIDTH - 296.0 - pen.wide(&t, size, bold) } else { 296.0 }, y, size, bold, alpha, &t);
    }
    let (rows, tall) = pen.lay_out(&card.lines);
    let from = TOP + (BOTTOM - TOP - tall).max(0.0) / 2.0;
    for (y, size, bold, alpha, row) in rows {
        svg += &text(EDGE, from + y, size, bold, alpha, &row);
    }
    svg += &text(EDGE, HEIGHT - 110.0, 34.0, true, 0.6, "TeleMusic");
    svg += "</svg>";
    let tree = usvg::Tree::from_str(&svg, &pen.options)?;
    let mut picture = tiny_skia::Pixmap::new(WIDTH as u32, HEIGHT as u32).context("No room for the picture")?;
    resvg::render(&tree, tiny_skia::Transform::identity(), &mut picture.as_mut());
    // Nothing is see-through, so there's no alpha to undo.
    RgbaImage::from_raw(WIDTH as u32, HEIGHT as u32, picture.take()).context("No picture")
}

impl Pen {
    fn wide(&mut self, t: &str, size: f32, bold: bool) -> f32 {
        self.width(t, bold) * size
    }
}

impl Core {
    pub fn share_mode(&mut self, on: bool) {
        self.app().set_sharing(on);
        self.app().set_share_count(0);
        let lines = self.app().get_lyrics();
        for i in 0..lines.row_count() {
            if let Some(mut l) = lines.row_data(i).filter(|l| l.picked) {
                l.picked = false;
                lines.set_row_data(i, l);
            }
        }
    }

    pub fn share_pick(&mut self, at: usize) {
        let (app, lines) = (self.app(), self.app().get_lyrics());
        let Some(mut l) = lines.row_data(at).filter(|l| !l.text.trim().is_empty()) else { return };
        let count = app.get_share_count();
        if !l.picked && count as usize >= MOST {
            return self.toast(format!("A picture holds {MOST} lines"));
        }
        app.set_share_count(if l.picked { count - 1 } else { count + 1 });
        l.picked = !l.picked;
        lines.set_row_data(at, l);
    }

    pub fn share_make(&mut self) {
        let Some(song) = &self.current else { return };
        let app = self.app();
        let translated = app.get_translating();
        let picked = app
            .get_lyrics()
            .iter()
            .filter(|l| l.picked)
            .map(|l| (l.text.to_string(), if translated { l.other.to_string() } else { String::new() }))
            .collect();
        let card = Card {
            lines: picked,
            title: song.title.clone(),
            artist: song.artist.clone(),
            cover: app.get_cover().to_rgba8(),
        };
        app.set_share_picture(Image::default());
        app.set_dialog("share".into());
        self.rt.spawn_blocking(move || {
            let r = render(&card);
            on_ui(move |c| match r {
                Ok(p) => {
                    c.app().set_share_picture(Image::from_rgba8(Pixels::clone_from_slice(
                        p.as_raw(),
                        p.width(),
                        p.height(),
                    )));
                    c.share = Some((p, card.title));
                }
                Err(e) => {
                    c.app().set_dialog("".into());
                    c.toast(format!("Couldn't draw the picture: {e:#}"));
                }
            });
        });
    }

    fn share_copy(&mut self) {
        let Some((p, _)) = &self.share else { return };
        let picture = arboard::ImageData {
            width: p.width() as usize,
            height: p.height() as usize,
            bytes: Cow::Borrowed(p.as_raw()),
        };
        let done = arboard::Clipboard::new().and_then(|mut c| c.set_image(picture));
        self.toast(if done.is_ok() { "Picture copied. Paste it anywhere." } else { "Couldn't copy the picture" });
    }

    fn share_save(&mut self) {
        let Some((p, title)) = self.share.clone() else { return };
        let title: String =
            title.chars().filter(|c| !r#"\/:*?"<>|"#.contains(*c) && !c.is_control()).take(60).collect();
        let pick = async move {
            rfd::AsyncFileDialog::new()
                .set_file_name(format!("{} lyrics.png", title.trim()))
                .add_filter("Picture", &["png"])
                .save_file()
                .await
        };
        self.spawn(pick, move |c, file| {
            if let Some(f) = file {
                let saved = p.save_with_format(f.path(), image::ImageFormat::Png);
                c.toast(if saved.is_ok() { "Picture saved" } else { "Couldn't save the picture" });
            }
        });
    }
}

pub fn connect(ui: &crate::MainWindow) {
    let app = ui.global::<crate::App>();
    app.on_share_mode(|on| _ = with(|c| c.share_mode(on)));
    app.on_share_make(|| _ = with(|c| c.share_make()));
    app.on_share_copy(|| _ = with(|c| c.share_copy()));
    app.on_share_save(|| _ = with(|c| c.share_save()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_a_card() {
        let mut cover = Pixels::new(300, 300);
        cover.make_mut_slice().fill(slint::Rgba8Pixel { r: 200, g: 60, b: 40, a: 255 });
        let line = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        let lines = vec![
            line("A made-up line & <long> enough that it has to wrap somewhere", "سطر مؤلف للتجربة فقط!"),
            line("سطر ثانٍ بالعربية، يبدأ من اليمين.", ""),
            line("the third", ""),
        ];
        let p =
            render(&Card { lines, title: "Test Song".into(), artist: "Someone".into(), cover: Some(cover) }).unwrap();
        if let Ok(to) = std::env::var("TELEMUSIC_CARD") {
            p.save(to).unwrap();
        }
        // White words on the left half and, for the Arabic, against the right edge.
        let white = |x: std::ops::Range<u32>, y: std::ops::Range<u32>| {
            y.flat_map(|y| x.clone().map(move |x| (x, y)))
                .filter(|(x, y)| p.get_pixel(*x, *y).0[..3].iter().all(|c| *c > 220))
                .count()
        };
        assert!(white(90..400, 420..1690) > 500 && white(700..984, 420..1690) > 500);
        assert_eq!(white(986..1080, 330..1690), 0);
        assert!((103..=105).contains(&p.get_pixel(5, 5).0[0]));
    }
}
