# Security

## Reporting a problem

Please don't open a public issue for something that could hurt people who use the app. Use
**Security › Report a vulnerability** on this repository instead. Say what an attacker could do, how
to reproduce it, and the version. Never include your own sign-ins or keys.

Only the newest release gets fixes.

## What the app does to stay safe

- **Sign-ins are locked** with your Windows account's key: Telegram, YouTube, Spotify, addon links, and the proxy's password.
- **Google's sign-in is Google's own page**, in a window that is a process of its own. Your password goes to Google and never passes through the app.
- **Updates** come only from this repository's releases, over HTTPS. The installer must have the size and SHA-256 that GitHub publishes for it, or it isn't run. Nothing is downloaded or installed until you say so.
- **yt-dlp and QuickJS** are checked the same way before they run, and yt-dlp ignores any settings file on the PC.
- **Links are checked**: a secure link is never followed to an open one, and an internet site can't send the app to a device on your home network.
- **Sizes are limited**: covers, lyrics, clips, lists and addon answers are cut off when they're too big.
- **A backup from someone else** can't make the app open files on another computer.

## What it can't do

- The exe **isn't code-signed**, so Windows SmartScreen may warn before the first install. Compare the file with `SHA256SUMS.txt` on the release: `Get-FileHash TeleMusic-Setup-*.exe`.
- The checksum guards against a broken or swapped download, not against someone who took over this repository.
- A program already running as you can read what you can.
