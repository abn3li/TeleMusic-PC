# Privacy

TeleMusic has no server, no accounts of its own, no ads and no analytics. Nothing is sent to its
developer: not what you play, not crashes. Everything below happens between your PC and the
services you use.

## What stays on your PC

| What | How it's kept |
|---|---|
| Telegram sign-in | Locked with your Windows account's key (DPAPI) |
| Telegram API hash and proxy | Locked the same way |
| YouTube and Spotify sign-ins | Locked the same way. A YouTube sign-in that has ended is kept for three days, in case it works again |
| `youtube.log` | When the YouTube sign-in was renewed or ended, and which cookies were renewed. Never what is in them, your name or your songs |
| Addon links and keys | Locked the same way |
| Songs, playlists, likes, lyrics, settings | A database in `%LOCALAPPDATA%\TeleMusic`, not locked |
| Downloads | Plain files in `Music\TeleMusic`, or the folder you choose |

The lock keeps other people and other PCs out. A program already running as you can ask Windows to
open it, as with any app's sign-ins.

- Telegram and Google passwords are never kept. Google's is typed on Google's own page.
- A backup file has your songs, playlists, covers and lyrics, and the ids of Telegram chats songs came from. It has no sign-ins and isn't locked.
- When a YouTube song needs yt-dlp and you're signed in, your YouTube cookies are written to a temporary file for the seconds it runs, then removed. Only the copy of yt-dlp TeleMusic downloaded and checked gets them.
- After a crash, a note of what failed is kept for the next start. You can copy it yourself.

Uninstalling leaves your library. Delete `%LOCALAPPDATA%\TeleMusic` to remove everything.

## Who hears from the app, and what

Every service sees your internet address, as with any site you open.

| Service | When | What it's told |
|---|---|---|
| Telegram | You sign in | What any Telegram app sends |
| YouTube Music | Home, search, playing | Searches and songs played; as your account if you're signed in |
| YouTube Music, for Telegram songs | Telegram can't play one and YouTube Copies is on, or you like one and that goes to YouTube too | Title and artist, then the song played |
| YouTube sign-in | Signed in, every 10 minutes while the app is open | Your YouTube cookies, to have them renewed |
| YouTube history | Signed in, and YouTube History is on | Which songs you heard and how much of them |
| Apple Music | You open the full player while Moving Covers is on | The song's title, artist and album, and your PC's country. No account |
| Moving covers list ([vivimusicanvas](https://github.com/ViviMusicGroup/vivimusicanvas)) | Moving Covers is on | Nothing about the song: the whole list is fetched. The clip's own host sees which one was taken |
| Lyrics: lrc.red, BetterLyrics, LyricsPlus, LRCLIB, KuGou, lyrics.ovh | A song's lyrics are looked for | Title and artist, for some also album and length |
| Google Translate | Lyrics Translation is on | The lyrics |
| Deezer, iTunes | A cover is missing, or you use Find Artwork | Title and artist |
| Spotify | You import a link or sign in | The link, or your own request |
| GitHub | Once a day for updates, and to fetch yt-dlp and QuickJS | Nothing about you |
| DNS: Cloudflare, Google, AdGuard or an address of yours | Only if you choose one | The names of the sites the app opens. Encrypted, unless your address is a plain IP |
| Addons | Only ones you add | Title, artist and length of songs, and your keys for that addon |

## Turning things off

- **Settings › Player**: Moving Covers, YouTube Copies
- **Settings › Lyrics**: Translation, and each lyrics source
- **Settings › YouTube Music**: what goes to your account, history included
- **Settings › About**: Look for Updates
- **Settings**: Offline Mode, which uses no internet at all
