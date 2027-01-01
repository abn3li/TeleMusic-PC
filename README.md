<p align="center">
  <img src="docs/banner.png" alt="TeleMusic: Telegram and YouTube Music in one library, on your PC" width="100%">
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011-E64366?style=for-the-badge" alt="Windows 10 and 11">
  <img src="https://img.shields.io/badge/Rust-Slint-E64366?style=for-the-badge&logo=rust" alt="Rust and Slint">
  <img src="https://img.shields.io/badge/Memory-~150%E2%80%93200%20MB-E64366?style=for-the-badge" alt="Memory usage around 150 to 200 MB">
  <img src="https://img.shields.io/badge/License-GPLv3-E64366?style=for-the-badge" alt="GNU GPL v3 License">
  <img src="https://img.shields.io/badge/Status-Beta-E64366?style=for-the-badge" alt="Beta">
</p>

The desktop version of [TeleMusic for Android](https://github.com/abn3li/TeleMusic). Your Telegram music and YouTube Music in one library.

**Native and lightweight.** Built with Rust, with no browser inside. Memory usage is around 150–200 MB.

> **This is a beta.** Things can still break. [Tell us](https://github.com/abn3li/TeleMusic-PC/issues) when they do.

<p align="center">
  <img src="docs/showcase.png" alt="Home, the player with lyrics, the vinyl player, and Home in a light theme" width="100%">
</p>

---

## ✨ Features

### Your music
- **Telegram**: sync songs from your channels, groups and chats, or pick only the ones you want. They play while they download.
- **YouTube Music**: search, stream and download without an account. Sign in for your own Home, playlists and likes.
- **Import**: Spotify and YouTube playlists by link. Paste a YouTube link into Search to open it.
- **Files on your PC**: add a folder, and the files stay where they are.
- **Addons**: servers you add by link, for lossless copies and more lyrics. The song starts at once, then goes over to the lossless copy as it plays.

### Player
- **Classic**: pages in the cover's colours, with moving covers for songs that have one.
- **Vinyl**: a record you can turn by hand to move through the song.
- **Queue** you can drag into order, Start Radio, Autoplay and a sleep timer.
- **Media keys** and Windows' own media controls.

### Lyrics
- **Word by word** where that's known, from seven sources, with timing you can adjust.
- **Translation** under each line, and right-to-left Arabic.
- **Share** a few lines as a picture.

### Sound
- **Bit-perfect** output for sound devices that take the song's own rate.
- **Equalizer** with ten bands, kept for each sound device.
- **Crossfade**, Volume Normalization, and Signal Path to show what happens to the sound.

### Look
- **Black**, 13 open source themes, one that follows the cover, and your own from two colours or any Base16 file.
- **Library** as a shelf of spines, a grid or a list.

<p align="center">
  <img src="docs/themes.png" alt="The themes page" width="80%">
</p>

### And the rest
- **Lightweight**: memory usage around 150–200 MB, or about 260 MB while a moving cover plays.
- **Offline Mode**, downloads, and backups the phone app can read too.
- **Updates**: the app tells you what's new and installs it when you say so.
- **Connection**: encrypted DNS, and SOCKS5 or MTProto proxies for Telegram.

---

## 🚀 Getting Started

**Install:** download `TeleMusic-Setup` from [Releases](https://github.com/abn3li/TeleMusic-PC/releases). It needs 64-bit Windows 10 or 11, and no administrator.

Windows may show "Windows protected your PC", because the app isn't code-signed yet. You can compare the file with `SHA256SUMS.txt` on the release first, then choose **More info › Run anyway**.

**Telegram:** get a free `api_id` and `api_hash` from [my.telegram.org](https://my.telegram.org) → API Development Tools. In the app, open Settings › Telegram, enter them and sign in with a QR code or your number.

**YouTube Music:** works right away. Signing in is optional: Settings › YouTube Music.

**Spotify:** public playlists import by link. Your private playlists, liked songs and saved albums need a free Client ID from Spotify.

<details>
<summary><b>Keys</b></summary>

| Key | What it does |
|---|---|
| Space | Play or pause |
| ← → | Back or forward 5 seconds |
| Ctrl + ← → | Previous or next song |
| Ctrl + ↑ ↓ | Volume |
| Ctrl + K | Search |
| Ctrl + click | Select songs |
| Esc | Close or go back |

</details>

---

## 🔨 Build it yourself

You need 64-bit Windows 10 or 11. Install Git, Rust and GCC once, then open a new terminal:

```powershell
winget install Git.Git
winget install Rustlang.Rustup
winget install BrechtSanders.WinLibs.POSIX.UCRT
```

Get the code and build it:

```powershell
rustup default stable-x86_64-pc-windows-gnu
git clone https://github.com/abn3li/TeleMusic-PC.git
cd TeleMusic-PC
cargo build --release
```

The app is `target\release\telemusic.exe`. [BUILDING.md](BUILDING.md) covers the installer, the tests and how the code is laid out.

---

## 🔒 Privacy

No ads, no analytics, no server of ours. Your sign-ins are locked with your Windows account's key. [PRIVACY.md](PRIVACY.md) lists every service the app talks to, what each is told, and how to turn it off. Found a security problem? See [SECURITY.md](SECURITY.md).

---

## 🛠️ Tech Stack

| Category | Technology |
|---|---|
| **Language** | [Rust](https://www.rust-lang.org) |
| **UI** | [Slint](https://slint.dev) |
| **Playback** | [Rodio](https://github.com/RustAudio/rodio), [CPAL](https://github.com/RustAudio/cpal) and [Symphonia](https://github.com/pdeljanov/Symphonia) |
| **Telegram** | [grammers](https://codeberg.org/Lonami/grammers) |
| **Database** | [SQLite](https://sqlite.org) with [rusqlite](https://github.com/rusqlite/rusqlite) |
| **Networking** | [reqwest](https://github.com/seanmonstar/reqwest) and [Tokio](https://tokio.rs) |
| **Installer** | [Inno Setup](https://jrsoftware.org/isinfo.php) |

---

## 🙏 Credits

**Made by** [abn3li](https://github.com/abn3li).

**Design**
- [YesPlayMusic](https://github.com/qier222/YesPlayMusic) by qier222 inspired the look: the home page, the album shelf, pages in the cover's colours, the floating bar and the large lyrics. No code was taken from it.
- [Feishin](https://github.com/jeffvli/feishin), [Nuclear](https://github.com/nukeop/nuclear) and [Metrolist](https://github.com/MetrolistGroup/Metrolist) were studied along the way.
- The Vinyl player and the features come from [TeleMusic for Android](https://github.com/abn3li/TeleMusic).

**Themes:** [Catppuccin](https://github.com/catppuccin/catppuccin), [Nord](https://github.com/nordtheme/nord), [Gruvbox](https://github.com/morhetz/gruvbox), [Tokyo Night](https://github.com/folke/tokyonight.nvim), [Dracula](https://github.com/dracula/dracula-theme), [Rosé Pine](https://github.com/rose-pine/rose-pine-theme), [Everforest](https://github.com/sainnhe/everforest) and [Kanagawa](https://github.com/rebelot/kanagawa.nvim).

**Fonts:** [Archivo](https://github.com/Omnibus-Type/Archivo) by Omnibus-Type, and [Noto Sans Arabic](https://github.com/notofonts/arabic) by the Noto Project.

**YouTube songs:** [yt-dlp](https://github.com/yt-dlp/yt-dlp) and [QuickJS-NG](https://github.com/quickjs-ng/quickjs), which the app downloads from their own projects.

**Moving covers:** Apple Music, and [vivimusicanvas](https://github.com/ViviMusicGroup/vivimusicanvas) by the Vivi Music community.

**Lyrics:** [LRCLIB](https://lrclib.net), [lrc.red](https://lrc.red), BetterLyrics, LyricsPlus, KuGou, YouTube Music and lyrics.ovh. Translations by Google Translate.

**Covers and song details:** Deezer and iTunes.

**Pictures on this page:** the songs and artists are made up. The covers are photos from [Unsplash](https://unsplash.com) by Alexander Shustov, Anton Sulsky, Arvee Marie, Ben Moore, Daniel Ebersole, Daniel Robert, Danka & Peter, Diogo Tavares, Emanuele Pinna, Fré Sonneveld, Gabe Rodriguez, Georgia Dixon, Glen Carrie, Isaak Dury, Jerry Adney, Kenneth Thewissen, Laurice Solomon, Linh Nguyen, Lucas Boesche, Martin Wessely, Oliver Pacas, Orlova Maria, Paul Jarvis, Rula Sibai, Schicka, Steven Spassov, Tim de Groot, Vadim Sherbakov, Vladimir Kramer, Wojtek Witkowski and petradr.

Every library inside the app, with its licence, is in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

---

## 💬 Community

Questions and support: [t.me/telemusicco](https://t.me/telemusicco)

---

## 📄 License

Copyright (c) 2026 abn3li.

TeleMusic for PC is free software: you can redistribute it and/or modify it under the terms of the GNU General Public License as published by the Free Software Foundation, version 3 only (`GPL-3.0-only`). It is distributed without any warranty; see [LICENSE](LICENSE) and [COPYING](COPYING).

TeleMusic isn't affiliated with Telegram, YouTube, Google, Apple or Spotify. Their names belong to them. Download only music you have the right to keep.
