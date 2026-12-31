# Third-party notices

TeleMusic for PC's own code is under GPL-3.0-only ([LICENSE](LICENSE)). It includes or uses the
work below, which keeps its own licences.

## Inside the exe

| What | Licence | Text |
|---|---|---|
| Rust libraries, listed one by one | each its own | [RUST-CRATES.txt](licenses/RUST-CRATES.txt) |
| [Slint](https://slint.dev), the window | GPL-3.0-only, one of the three it offers | [LICENSE](LICENSE) |
| [Symphonia](https://github.com/pdeljanov/Symphonia), the decoders, and the other MPL libraries in the list | MPL-2.0; used unchanged, their source is on crates.io | [MPL-2.0.txt](licenses/MPL-2.0.txt) |
| [grammers](https://codeberg.org/Lonami/grammers), Telegram | MIT or Apache-2.0 | [Apache-2.0.txt](licenses/Apache-2.0.txt) |
| [SQLite](https://sqlite.org), the library's database | Public domain | |
| Microsoft WebView2Loader.dll, the sign-in window | BSD-3-Clause | [LICENSE.txt](assets/webview2/LICENSE.txt) |
| [Archivo](https://github.com/Omnibus-Type/Archivo), by Omnibus-Type | SIL Open Font License 1.1 | [Archivo-OFL.txt](licenses/Archivo-OFL.txt) |
| [Noto Sans Arabic](https://github.com/notofonts/arabic), by the Noto Project | SIL Open Font License 1.1 | [NotoSansArabic-OFL.txt](licenses/NotoSansArabic-OFL.txt) |
| Colours of Catppuccin, Nord, Gruvbox, Dracula, Rosé Pine, Everforest, Kanagawa | MIT | [THEMES.txt](licenses/THEMES.txt) |
| Colours of Tokyo Night | Apache-2.0 | [Apache-2.0.txt](licenses/Apache-2.0.txt) |

The app's mark is TeleMusic's own. The other icons are drawn for this app.

## Downloaded by the app, not part of it

Some YouTube songs need these. The app fetches them from their own releases on GitHub and checks
them against the checksums published there before running them.

- [yt-dlp](https://github.com/yt-dlp/yt-dlp): Unlicense. Its Windows exe also bundles parts under other licences, listed in its project.
- [QuickJS-NG](https://github.com/quickjs-ng/quickjs): MIT.

## Used to build it

[Inno Setup](https://jrsoftware.org/isinfo.php) makes the installer, and its setup program is what you run.
[WinLibs](https://winlibs.com) GCC links the exe; parts of its runtime are in it, under GPL-3.0 with the GCC Runtime Library Exception.

`python tools/licenses.py` writes the list of Rust libraries again after `Cargo.lock` changes.
