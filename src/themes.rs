//! Colour themes. A theme is six colours and its accents; the rest of the window's colours are
//! worked out from those, and moved until text on them can be read.
use crate::{App, Core, Deep, MainWindow, Theme, ThemeRow, model, with};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use slint::{Color, ComponentHandle};
use std::collections::HashMap;

/// 0xRRGGBB.
type Rgb = u32;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Look {
    pub id: String,
    pub name: String,
    /// Behind the panels, panels, raised, hovered, text, quieter text.
    base: [Rgb; 6],
    /// The first is the usual one.
    accents: Vec<Rgb>,
    /// The two colours it was made from here, for sharing it as a code.
    #[serde(default)]
    made: Option<(Rgb, Rgb)>,
}

pub const FIRST: &str = "black";
const COVER: &str = "cover";
const RADIUS: i32 = 14;

/// Black is ours, in the phone app's colours. The others are as published by each project. All are MIT licensed, Tokyo Night Apache 2.0.
/// Dracula's quieter text is ours: its own, a purple, is an accent here.
const BUILT_IN: &str = "\
black|Black|000000 000000 303034 46464c f5f5f7 b0b0b2|e64366 b38cff ff5c5c ff9f45 ffd35c 3ddc97 4fd6e0 4aa3ff\n\
mocha|Catppuccin Mocha|11111b 1e1e2e 313244 45475a cdd6f4 a6adc8|cba6f7 f5c2e7 f38ba8 fab387 f9e2af a6e3a1 94e2d5 89b4fa\n\
macchiato|Catppuccin Macchiato|181926 24273a 363a4f 494d64 cad3f5 a5adcb|c6a0f6 f5bde6 ed8796 f5a97f eed49f a6da95 8bd5ca 8aadf4\n\
frappe|Catppuccin Frappé|232634 303446 414559 51576d c6d0f5 a5adce|ca9ee6 f4b8e4 e78284 ef9f76 e5c890 a6d189 81c8be 8caaee\n\
latte|Catppuccin Latte|dce0e8 eff1f5 ccd0da bcc0cc 4c4f69 6c6f85|8839ef ea76cb d20f39 fe640b df8e1d 40a02b 179299 1e66f5\n\
nord|Nord|2e3440 3b4252 434c5e 4c566a eceff4 d8dee9|88c0d0 8fbcbb 81a1c1 bf616a d08770 ebcb8b a3be8c b48ead\n\
gruvbox|Gruvbox Dark|1d2021 282828 3c3836 504945 ebdbb2 bdae93|fabd2f fe8019 fb4934 b8bb26 8ec07c 83a598 d3869b\n\
gruvbox-light|Gruvbox Light|ebdbb2 fbf1c7 ebdbb2 d5c4a1 3c3836 665c54|af3a03 b57614 9d0006 79740e 427b58 076678 8f3f71\n\
tokyo|Tokyo Night|16161e 1a1b26 292e42 3b4261 c0caf5 a9b1d6|7aa2f7 bb9af7 7dcfff 9ece6a e0af68 ff9e64 f7768e\n\
dracula|Dracula|21222c 282a36 44475a 6272a4 f8f8f2 b6b7c0|bd93f9 ff79c6 8be9fd 50fa7b ffb86c ff5555 f1fa8c\n\
rose-pine|Rosé Pine|191724 1f1d2e 26233a 403d52 e0def4 908caa|ebbcba c4a7e7 eb6f92 f6c177 9ccfd8 31748f\n\
rose-dawn|Rosé Pine Dawn|faf4ed fffaf3 f2e9e1 dfdad9 464261 797593|b4637a d7827e 907aa9 ea9d34 56949f 286983\n\
everforest|Everforest|232a2e 2d353b 3d484d 475258 d3c6aa 9da9a0|a7c080 83c092 7fbbb3 d699b6 e67e80 e69875 dbbc7f\n\
kanagawa|Kanagawa|16161d 1f1f28 2a2a37 363646 dcd7ba c8c093|7e9cd8 957fb8 98bb6c e6c384 ffa066 e46876 7aa89f\n\
";

/// The other of a theme's light and dark sides, for following Windows.
const SIDES: [(&str, &str); 3] = [("mocha", "latte"), ("gruvbox", "gruvbox-light"), ("rose-pine", "rose-dawn")];

fn built_in() -> Vec<Look> {
    let colours = |s: &str| s.split(' ').filter_map(|c| Rgb::from_str_radix(c, 16).ok()).collect::<Vec<_>>();
    BUILT_IN
        .lines()
        .filter_map(|l| {
            let mut p = l.split('|');
            let (id, name) = (p.next()?.into(), p.next()?.into());
            Some(Look { id, name, base: colours(p.next()?).try_into().ok()?, accents: colours(p.next()?), made: None })
        })
        .collect()
}

fn parts(c: Rgb) -> [f32; 3] {
    [16, 8, 0].map(|s| (c >> s & 0xFF) as f32)
}

/// `a` moved towards `b`, by 0 to 1.
fn mix(a: Rgb, b: Rgb, k: f32) -> Rgb {
    let (x, y) = (parts(a), parts(b));
    (0..3).fold(0, |c, i| c << 8 | (x[i] + (y[i] - x[i]) * k).round().clamp(0.0, 255.0) as Rgb)
}

/// How bright a colour looks, by WCAG.
fn light(c: Rgb) -> f32 {
    let [r, g, b] = parts(c).map(|v| {
        let v = v / 255.0;
        if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn contrast(a: Rgb, b: Rgb) -> f32 {
    let (a, b) = (light(a), light(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// `c` moved towards `to` until it stands out from `on`.
fn readable(c: Rgb, on: Rgb, to: Rgb, least: f32) -> Rgb {
    (0..=20).map(|i| mix(c, to, i as f32 * 0.05)).find(|c| contrast(*c, on) >= least).unwrap_or(to)
}

/// A whole theme from a background and an accent.
fn make(id: String, name: String, page: Rgb, accent: Rgb) -> Look {
    let dark = light(page) < 0.2;
    let ink = if dark { 0xFFFFFF } else { 0x17131A };
    let pan = mix(page, 0xFFFFFF, if dark { 0.055 } else { 0.62 });
    let up = mix(page, 0xFFFFFF, 0.12);
    let dim = readable(mix(ink, pan, 0.36), up, ink, 4.5);
    Look {
        id,
        name,
        base: [page, pan, up, mix(up, ink, 0.08), ink, dim],
        accents: vec![accent],
        made: Some((page, accent)),
    }
}

/// A theme in the playing cover's colour.
fn from_cover(c: Color) -> Look {
    let c = rgb(c);
    make(COVER.into(), "From the Cover".into(), mix(c, 0, 0.8), mix(c, 0xFFFFFF, 0.3))
}

/// `c` made as dark as `most`, and no darker than half of that, keeping its hue.
fn dim(c: Rgb, most: f32) -> Rgb {
    // Covers are averaged on the way here, which dulls them.
    let p = parts(c);
    let mid = p.iter().sum::<f32>() / 3.0;
    let c = p.iter().fold(0, |c, v| c << 8 | (mid + (v - mid) * 1.5).round().clamp(0.0, 255.0) as Rgb);
    let c = (0..=50).map(|i| mix(c, 0, i as f32 * 0.02)).find(|c| light(*c) <= most).unwrap_or(0);
    (0..=50).map(|i| mix(c, 0xFFFFFF, i as f32 * 0.02)).find(|c| light(*c) >= most * 0.5).unwrap_or(c)
}

/// The look of an album's page: its cover's colour over everything, dark or light as the theme is.
fn wash(c: Rgb, dark: bool) -> Look {
    let (base, accent) = if dark {
        let page = dim(c, 0.028);
        let up = mix(page, mix(c, 0xFFFFFF, 0.6), 0.2);
        let ink = mix(0xFFFFFF, c, 0.07);
        let accent = readable(mix(c, 0xFFFFFF, 0.4), up, ink, 4.5);
        (
            [page, mix(page, 0xFFFFFF, 0.03), up, mix(up, ink, 0.1), ink, readable(mix(ink, page, 0.3), up, ink, 4.5)],
            accent,
        )
    } else {
        let (up, ink) = (mix(c, 0xFFFFFF, 0.66), mix(0x121016, c, 0.12));
        (
            [
                mix(c, 0xFFFFFF, 0.76),
                mix(c, 0xFFFFFF, 0.84),
                up,
                mix(up, ink, 0.1),
                ink,
                readable(mix(ink, up, 0.35), up, ink, 4.5),
            ],
            mix(c, 0, 0.4),
        )
    };
    Look { id: String::new(), name: "wash".into(), base, accents: vec![accent], made: None }
}

/// The full player: ground, card, text, quieter text, quietest, and text on a light button.
fn deep(c: Rgb) -> [Rgb; 6] {
    let ground = dim(c, 0.062);
    let card = mix(ground, mix(c, 0xFFFFFF, 0.25), 0.2);
    let ink = mix(0xFFFFFF, c, 0.06);
    let second = readable(mix(0xFFFFFF, c, 0.38), card, 0xFFFFFF, 4.5);
    [ground, card, ink, second, readable(mix(second, ground, 0.4), ground, 0xFFFFFF, 3.2), mix(ground, 0, 0.4)]
}

fn rgb(c: Color) -> Rgb {
    c.as_argb_encoded() & 0xFF_FFFF
}

struct Tokens {
    dark: bool,
    field: Rgb,
    ink: Rgb,
    second: Rgb,
    third: Rgb,
    accent: Rgb,
    act: Rgb,
    on: Rgb,
    hues: Vec<Rgb>,
}

fn tokens(l: &Look, accent: usize) -> Tokens {
    let [page, pan, up, _, ink, dim] = l.base;
    let dark = light(pan) < 0.2;
    let field = mix(pan, up, 0.42);
    let accent = *l.accents.get(accent).or(l.accents.first()).unwrap_or(&ink);
    let night = if light(ink) < light(page) { ink } else { page };
    Tokens {
        dark,
        field,
        ink,
        second: readable(dim, up, ink, 4.0),
        third: readable(mix(dim, pan, 0.28), pan, ink, 3.0),
        accent,
        act: readable(accent, field, ink, 4.0),
        on: match (contrast(accent, 0xFFFFFF), contrast(accent, night)) {
            (w, n) if w.max(n) < 3.0 => readable(night, accent, 0, 4.0),
            (w, n) if w >= n => 0xFFFFFF,
            _ => night,
        },
        // Always eight, so the window can count on them.
        hues: l.accents.iter().cycle().take(8).map(|h| readable(*h, field, ink, 3.0)).collect(),
    }
}

/// A code made here (TM1-background-accent-corners), or a Base16 file.
fn read(id: String, text: &str) -> Result<(Look, Option<i32>)> {
    let text = text.trim();
    let hex = |s: &str| (s.len() == 6).then(|| Rgb::from_str_radix(s, 16).ok()).flatten();
    if let Some(code) = text.strip_prefix("TM1-") {
        let p: Vec<&str> = code.split('-').collect();
        if let [page, accent, r] = p[..]
            && let (Some(page), Some(accent), Ok(r @ 0..=26)) = (hex(page), hex(accent), r.parse())
        {
            return Ok((make(id, "My Theme".into(), page, accent), Some(r)));
        }
        bail!("This code isn't complete. It looks like TM1-1b1030-ffb347-18.");
    }
    let low = text.to_ascii_lowercase();
    let mut c = [0; 16];
    for (i, c) in c.iter_mut().enumerate() {
        let after = low
            .split_once(&format!("base0{i:x}"))
            .context("This isn't a theme TeleMusic knows. Use a TM1 code or a whole Base16 file.")?
            .1;
        let value: String =
            after.chars().skip_while(|c| !c.is_ascii_hexdigit()).take_while(char::is_ascii_hexdigit).collect();
        *c = hex(&value).with_context(|| format!("The colour base0{i:X} can't be read."))?;
    }
    let name = text
        .split(['\n', ',', '{'])
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| matches!(k.trim().trim_matches('"').to_ascii_lowercase().as_str(), "name" | "scheme"))
        .map(|(_, v)| v.trim().trim_matches(['"', '\'', '}']).chars().take(40).collect::<String>())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "Base16".into());
    let page = mix(c[0], 0, if light(c[0]) < 0.2 { 0.25 } else { 0.08 });
    let base = [page, c[0], c[1], c[2], c[5], mix(c[5], c[0], 0.28)];
    let accents = [0xD, 0xE, 8, 9, 0xA, 0xB, 0xC, 0xF].map(|i| c[i]).to_vec();
    Ok((Look { id, name, base, accents, made: None }, None))
}

fn colour(c: Rgb) -> Color {
    Color::from_argb_encoded(0xFF00_0000 | c)
}

/// The colours of the sign-in window: its bar, its text and its notes.
pub fn window_colours(ui: &MainWindow) -> [String; 3] {
    let t = ui.global::<Theme>();
    [t.get_side(), t.get_ink(), t.get_second()].map(|c| format!("{:08x}", c.as_argb_encoded()))
}

pub struct Looks {
    all: Vec<Look>,
    own: Vec<Look>,
    now: String,
    /// The accent picked in each theme.
    accents: HashMap<String, usize>,
    radius: i32,
    follow: bool,
    /// The theme Windows's last turn between light and dark put away.
    before: String,
}

impl Looks {
    pub fn open(setting: impl Fn(&str) -> Option<String>) -> Self {
        let read = |k: &str| setting(k).unwrap_or_default();
        let saved = read("theme");
        let mut looks = Self {
            all: built_in(),
            own: serde_json::from_str::<Vec<Look>>(&read("own_themes")).unwrap_or_default(),
            // The themes of earlier versions.
            now: match saved.as_str() {
                "light" => "latte".into(),
                "" | "dark" | "system" => FIRST.into(),
                id => id.into(),
            },
            accents: serde_json::from_str(&read("accents")).unwrap_or_default(),
            radius: read("corners").parse().unwrap_or(RADIUS).clamp(0, 26),
            follow: saved == "system" || read("follow_windows") == "1",
            before: read("theme_before"),
        };
        if looks.now != COVER && looks.find(&looks.now).is_none() {
            looks.now = FIRST.into();
        }
        looks
    }

    fn find(&self, id: &str) -> Option<&Look> {
        self.all.iter().chain(&self.own).find(|l| l.id == id)
    }

    /// The theme to go to when Windows turns dark or light, if this one isn't already.
    fn other_side(&self, dark: bool) -> Option<String> {
        let is = |l: &Look| tokens(l, 0).dark == dark;
        if is(self.find(&self.now)?) {
            return None;
        }
        // Back to the one it came from, or else this theme's other side.
        if let Some(l) = self.find(&self.before).filter(|l| is(l)) {
            return Some(l.id.clone());
        }
        let other = SIDES.iter().find_map(|(d, l)| match self.now.as_str() {
            now if now == *d => Some(*l),
            now if now == *l => Some(*d),
            _ => None,
        });
        Some(other.unwrap_or(if dark { FIRST } else { "latte" }).into())
    }

    pub fn show(&self, ui: &MainWindow) {
        let (app, t) = (ui.global::<App>(), ui.global::<Theme>());
        let cover = from_cover(app.get_tint());
        let look = self.find(&self.now).unwrap_or(&cover);
        let at = self.accents.get(&self.now).copied().unwrap_or(0).min(look.accents.len().saturating_sub(1));
        // A page beside its cover wears the cover's colour.
        let washed = Some(app.get_page_tint()).filter(|c| c.alpha() > 0).map(|c| wash(rgb(c), tokens(look, at).dark));
        let worn = washed.as_ref().unwrap_or(look);
        let k = tokens(worn, if washed.is_some() { 0 } else { at });
        let [page, pan, up, hi, ..] = worn.base.map(colour);
        t.set_dark(k.dark);
        t.set_page(page);
        t.set_side(pan);
        t.set_raised(up);
        t.set_lifted(hi);
        t.set_field(colour(k.field));
        t.set_ink(colour(k.ink));
        t.set_second(colour(k.second));
        t.set_third(colour(k.third));
        t.set_accent(colour(k.accent));
        t.set_act(colour(k.act));
        t.set_on(colour(k.on));
        t.set_hues(model(k.hues.into_iter().map(colour).collect()));
        t.set_corner(self.radius);
        let (d, [ground, card, ink, second, third, on]) = (ui.global::<Deep>(), deep(rgb(app.get_tint())).map(colour));
        d.set_ground(ground);
        d.set_card(card);
        d.set_ink(ink);
        d.set_second(second);
        d.set_third(third);
        d.set_on(on);
        app.set_theme(self.now.as_str().into());
        app.set_theme_name(look.name.as_str().into());
        app.set_accents(model(look.accents.iter().copied().map(colour).collect()));
        app.set_accent_at(at as i32);
        app.set_follow_windows(self.follow);
        let row = |l: &Look| {
            let [page, pan, up, ..] = l.base.map(colour);
            let at = self.accents.get(&l.id).copied().unwrap_or(0);
            ThemeRow {
                id: l.id.as_str().into(),
                name: l.name.as_str().into(),
                page,
                pan,
                up,
                accent: colour(tokens(l, at).accent),
                own: self.own.iter().any(|o| o.id == l.id),
                code: l
                    .made
                    .filter(|_| l.id != COVER)
                    .map(|(p, a)| format!("TM1-{p:06x}-{a:06x}-{}", self.radius))
                    .unwrap_or_default()
                    .into(),
            }
        };
        app.set_themes(model(self.all.iter().chain([&cover]).chain(&self.own).map(row).collect()));
    }
}

impl Core {
    pub fn change_looks(&mut self, change: impl FnOnce(&mut Looks)) {
        change(&mut self.looks);
        let l = &self.looks;
        let flag = if l.follow { "1" } else { "0" };
        for (k, v) in [
            ("theme", l.now.clone()),
            ("accents", serde_json::to_string(&l.accents).unwrap_or_default()),
            ("corners", l.radius.to_string()),
            ("follow_windows", flag.into()),
            ("theme_before", l.before.clone()),
            ("own_themes", serde_json::to_string(&l.own).unwrap_or_default()),
        ] {
            _ = self.db.set_setting(k, &v);
        }
        l.show(&self.ui);
    }

    pub fn pick_theme(&mut self, id: &str) {
        self.change_looks(|l| l.now = id.into());
    }

    /// The playing song has another cover.
    pub fn cover_changed(&self) {
        self.looks.show(&self.ui);
    }

    /// The open page's cover colour, or none.
    pub fn wear(&self, tint: Option<(u8, u8, u8)>) {
        let c = tint.map_or(Color::from_argb_u8(0, 0, 0, 0), |(r, g, b)| Color::from_rgb_u8(r, g, b));
        if self.app().get_page_tint() != c {
            self.app().set_page_tint(c);
            self.looks.show(&self.ui);
        }
    }

    /// Windows is dark or light now: go to that side of the theme.
    fn windows_is(&mut self, dark: bool) {
        if !self.looks.follow {
            return;
        }
        if let Some(other) = self.looks.other_side(dark) {
            self.change_looks(|l| l.before = std::mem::replace(&mut l.now, other));
        }
    }

    pub fn theme_add(&mut self, text: &str) {
        let id = format!("own-{:08x}", rand::random::<u32>());
        let said = match read(id.clone(), text) {
            Ok((look, radius)) => {
                let said = format!("Added {}.", look.name);
                self.change_looks(|l| {
                    l.own.push(look);
                    l.now = id;
                    l.radius = radius.unwrap_or(l.radius);
                });
                said
            }
            Err(e) => e.to_string(),
        };
        self.app().set_theme_text(said.into());
    }

    fn theme_make(&mut self, name: &str, page: Color, accent: Color) {
        let id = format!("own-{:08x}", rand::random::<u32>());
        let name = if name.trim().is_empty() { "My Theme" } else { name.trim() };
        let look = make(id.clone(), name.chars().take(40).collect(), rgb(page), rgb(accent));
        self.change_looks(|l| {
            l.own.push(look);
            l.now = id;
        });
    }

    fn theme_file(&self) {
        let pick = async {
            let file = rfd::AsyncFileDialog::new()
                .add_filter("Base16 theme", &["yaml", "yml", "json", "txt"])
                .pick_file()
                .await?;
            // A theme is a few hundred bytes: anything big is another kind of file.
            let size = tokio::fs::metadata(file.path()).await.ok()?.len();
            Some(if size > 64 << 10 {
                String::new()
            } else {
                tokio::fs::read_to_string(file.path()).await.unwrap_or_default()
            })
        };
        self.spawn(pick, |c, text: Option<String>| {
            if let Some(t) = text {
                c.theme_add(&t)
            }
        });
    }
}

pub fn connect(ui: &MainWindow) {
    let app = ui.global::<App>();
    macro_rules! on {
        ($name:ident, |$c:ident $(, $arg:ident)*| $body:expr) => {
            app.$name(move |$($arg),*| { with(|$c| { $body; }); })
        };
    }
    on!(on_set_theme, |c, id| c.pick_theme(&id));
    on!(on_set_accent, |c, i| c.change_looks(|l| _ = l.accents.insert(l.now.clone(), i.max(0) as usize)));
    on!(on_set_corner, |c, r| c.change_looks(|l| l.radius = r.clamp(0, 26)));
    on!(on_set_follow_windows, |c, v| c.change_looks(|l| l.follow = v));
    on!(on_windows_is, |c, dark| c.windows_is(dark));
    on!(on_theme_add, |c, text| c.theme_add(&text));
    on!(on_theme_make, |c, name, page, accent| c.theme_make(&name, page, accent));
    on!(on_theme_file, |c| c.theme_file());
    on!(on_theme_remove, |c, id| c.change_looks(|l| {
        l.own.retain(|o| o.id != id.as_str());
        l.accents.remove(id.as_str());
        if l.now == id.as_str() {
            l.now = FIRST.into();
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(l: &Look) {
        for at in 0..l.accents.len() {
            let (k, [_, pan, up, ..]) = (tokens(l, at), l.base);
            for (what, a, b, least) in [
                ("text", k.ink, up, 4.5),
                ("quiet text", k.second, up, 4.0),
                ("hints", k.third, pan, 3.0),
                ("accent text", k.act, k.field, 4.0),
                ("text on the accent", k.on, k.accent, 3.0),
            ] {
                assert!(contrast(a, b) >= least, "{} accent {at}: {what} {:.2}", l.name, contrast(a, b));
            }
            assert_eq!(k.hues.len(), 8);
        }
    }

    #[test]
    fn every_theme_can_be_read() {
        let all = built_in();
        assert_eq!(all.len(), 14);
        assert_eq!(all[0].id, FIRST);
        all.iter().for_each(check);
        for (d, l) in SIDES {
            let side = |id: &str| tokens(all.iter().find(|t| t.id == id).unwrap(), 0).dark;
            assert!(side(d) && !side(l));
        }
        // Whatever the cover or the person picks.
        for c in [(0, 0, 0), (255, 255, 255), (255, 230, 0), (10, 10, 90), (128, 128, 128)] {
            let c = Color::from_rgb_u8(c.0, c.1, c.2);
            check(&from_cover(c));
            check(&wash(rgb(c), true));
            check(&wash(rgb(c), false));
            assert!(tokens(&wash(rgb(c), true), 0).dark && !tokens(&wash(rgb(c), false), 0).dark);
            let [ground, card, ink, second, third, on] = deep(rgb(c));
            for (a, b, least) in [(ink, card, 5.0), (second, card, 4.0), (third, ground, 3.0), (on, ink, 7.0)] {
                assert!(contrast(a, b) >= least, "player {:?}: {a:06x} on {b:06x} {:.2}", c, contrast(a, b));
            }
        }
        for (page, accent) in
            [(0xFFF7D6, 0xFFE600), (0, 0), (0x808080, 0x808080), (0xFFFFFF, 0xFFFFFF), (0x1B1030, 0xFFB347)]
        {
            check(&make("x".into(), "x".into(), page, accent));
        }
    }

    #[test]
    fn reads_codes_and_base16() {
        let (l, r) = read("a".into(), " TM1-1b1030-ffb347-18\n").unwrap();
        assert_eq!((l.made, r), (Some((0x1B1030, 0xFFB347)), Some(18)));
        for bad in ["", "TM1-", "TM1-1b1030-ffb347-99", "TM1-xyz-ffb347-3", "base00: 282c34", "hello"] {
            assert!(read("a".into(), bad).is_err(), "{bad}");
        }
        let file = include_str!("../assets/test/onedark.yaml");
        let (l, r) = read("a".into(), file).unwrap();
        assert_eq!((l.name.as_str(), l.base[1], l.accents[0], r), ("OneDark", 0x282C34, 0x61AFEF, None));
        check(&l);
        // The same theme as JSON, on one line.
        let json = serde_json::json!({"name": "One", "palette": (0..16).map(|i| (format!("base0{i:X}"), format!("#{:06x}", i * 0x101010))).collect::<HashMap<_, _>>()}).to_string();
        let l = read("a".into(), &json).unwrap().0;
        assert_eq!((l.name.as_str(), l.base[4]), ("One", 0x505050));
    }

    #[test]
    fn follows_windows_there_and_back() {
        let with =
            |v: &'static [(&str, &str)]| Looks::open(move |k| v.iter().find(|x| x.0 == k).map(|x| x.1.to_owned()));
        let mut l = with(&[("follow_windows", "1")]);
        assert_eq!(l.other_side(true), None);
        for dark in ["black", "mocha", "gruvbox", "nord"] {
            (l.now, l.before) = (dark.into(), String::new());
            let light = l.other_side(false).unwrap();
            assert_eq!(light, if dark == "gruvbox" { "gruvbox-light" } else { "latte" });
            l.before = std::mem::replace(&mut l.now, light);
            assert_eq!(l.other_side(true).as_deref(), Some(dark));
        }
        let l = with(&[("theme", "gruvbox-light"), ("theme_before", "own-gone")]);
        assert_eq!(l.other_side(true).as_deref(), Some("gruvbox"));
    }

    #[test]
    fn takes_over_old_settings() {
        let with =
            |v: &'static [(&str, &str)]| Looks::open(move |k| v.iter().find(|x| x.0 == k).map(|x| x.1.to_owned()));
        assert_eq!(with(&[]).now, FIRST);
        assert_eq!(with(&[("theme", "light")]).now, "latte");
        assert!(with(&[("theme", "system")]).follow);
        assert_eq!(with(&[("theme", "own-gone")]).now, FIRST);
        assert_eq!(with(&[("theme", "nord")]).now, "nord");
        assert_eq!(with(&[("theme", COVER)]).now, COVER);
    }
}
