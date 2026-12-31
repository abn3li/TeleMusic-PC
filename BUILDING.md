# Building TeleMusic for PC

## You need

- Windows 10 or 11, 64-bit
- [Rust](https://rustup.rs) 1.101 or newer, with `x86_64-pc-windows-gnu`
- GCC from [WinLibs](https://winlibs.com) (x86_64, UCRT), its `mingw64\bin` on the PATH
- [Inno Setup 6](https://jrsoftware.org/isinfo.php), only for the installer

## Build

    cargo build --release

The exe is `target\release\telemusic.exe`. It stands alone. If the project sits in a deep folder,
set `CARGO_TARGET_DIR` to a short path: Windows limits paths to 260 characters.

For the installer, copy the exe to `dist\TeleMusic.exe`, then:

    iscc installer\TeleMusic.iss

## Test

    cargo fmt --check
    cargo clippy --all-targets
    cargo test                  # quick, needs no internet
    cargo test -- --ignored     # asks the real services, and needs ffmpeg and a sound device

`TELEMUSIC_DATA` names a folder to use in place of your own library.

A debug build also walks through the app by itself and saves pictures when `TELEMUSIC_SHOTS` names a
folder. `TELEMUSIC_TOUR` picks the walk; [src/shots.rs](src/shots.rs) has them all. `TELEMUSIC_YOUTUBE`,
`TELEMUSIC_SPOTIFY`, `TELEMUSIC_ADDON` and `TELEMUSIC_UPDATES` point it at stand-ins for those services.

## Finding your way in the code

The window is in `ui/`, written in Slint; what it does is in `src/`, written in Rust.
`ui/state.slint` is where they meet: `App` lists everything Rust shows and every call the window makes.

| Where | What |
|---|---|
| `src/main.rs` | Opens the library and the window |
| `src/app/mod.rs` | `Core`, the app's whole state, and how to reach it |
| `src/app/` | What the app does, one subject a file, each with a `connect` for its own buttons |
| `telegram`, `mtproxy`, `session`, `youtube`, `account`, `sign_in`, `spotify`, `import`, `addons`, `tools` | Where music comes from |
| `player`, `stream`, `early`, `sound`, `exclusive`, `queue`, `media_keys` | How it plays |
| `lyrics`, `words`, `card`, `clips`, `apple`, `art`, `history`, `themes` | What goes with it |
| `db`, `backup`, `updates`, `web`, `dns`, `crash`, `single`, `frame` | The library, updates, safe fetching, the window's frame |

## Releasing

1. Set the version in `Cargo.toml`, such as `0.1.0-beta.2`, and add it to `CHANGELOG.md`.
2. If `Cargo.lock` changed: `python tools/licenses.py`.
3. Push a tag with the same version: `v0.1.0-beta.2`.

[release.yml](.github/workflows/release.yml) then tests, builds, and makes a **draft** release with the
installer and `SHA256SUMS.txt`. Read it, then publish it by hand. The app offers an update only when the
tag is `vX.Y.Z` or `vX.Y.Z-beta.N` and the installer is called `TeleMusic-Setup-<version>.exe`. People on
a beta are offered betas and final versions; everyone else only final ones.
