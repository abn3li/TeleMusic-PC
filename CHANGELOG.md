# Changelog

## 0.1.0-beta.2

Most of what the first beta was missing from TeleMusic for Android.

### New
- **Home**, laid out like the phone app's: moods to pick from, Top Picks, song mixes, new releases, Daily Mix, Rediscover and your top artists
- **Black**: a new theme in the phone app's colours, and the one the app starts with. A theme you picked yourself stays
- **Playlist and album pages** with a large, sharper cover over its own colours
- **Library** in one place: All shows your playlists, albums and artists together, with Liked Songs, Telegram Songs and Downloads first
- **Liked Songs** has your YouTube Music likes too, each song once, and can show only those from Telegram or YouTube
- **Your own copy first**: a song picked from YouTube plays from Telegram or this PC when your library has it
- **Downloads** also lists the songs kept as you played them
- **Auto Upgrade**: with an addon that has lossless copies, a song starts at once with the original and goes over to the lossless copy while it plays, at the same moment of the song. The player shows how much of it has arrived. The next song's copy is made ready early, so it starts with it
- **Songs instead of videos**: when a YouTube music video has a song version, that plays, so its length, lyrics and lossless copy fit. A copy of another length is compared by its sound, and used only when it's the same recording
- **YouTube copies**: when Telegram can't play a song, the same one on YouTube Music plays. You can turn this off in Settings › Player
- **Playlist covers**: pick one of the playlist's own songs' covers, or a picture of yours
- **Find Lyrics**: the search button beside the lyrics shows what each source has, and takes a title and artist you type. Settings › Lyrics chooses which sources are asked
- **Not Interested**: right-click a song or a card on Home when you're signed in to YouTube Music
- **YouTube sync**: choose who can see new playlists, whether your YouTube library shows and whether taking a like back counts there. You can also like your older songs all at once
- **YouTube links**: paste one into Search to play the song or open the playlist, album or artist
- **Spotify albums**: the ones you saved, once you're signed in with your Client ID
- **DNS** at an address of your own, encrypted or plain
- **Windows Font** in place of the app's own letters

### Fixed
- Following Windows goes back to the theme you had, not to another one
- The closed player no longer shows at the bottom while the window is resized
- YouTube Music no longer signs you out after a few hours: the sign-in is kept fresh while the app is open, and one YouTube turns away is kept for three days and tried again

### Missing features
In TeleMusic for Android, but not here yet:
- **Spotify**: signing in without a Client ID
- **YouTube links**: opening one from another app straight in TeleMusic
- **Lyrics**: blurred lines

## 0.1.0-beta.1

The first public beta of TeleMusic for PC. Native and lightweight, built with Rust.

### Your music
- **Telegram**: sync songs from channels, groups and chats, or pick only the ones you want. They play while they download
- **YouTube Music**: search, play and download without an account. Sign in for your own Home, playlists and likes
- **Import** Spotify and YouTube playlists by link
- **Files on your PC**: add a folder, and the files stay where they are
- **Addons**: servers you add by link, for lossless copies and more lyrics
- **Downloads** and Offline Mode
- **Edit** a song's info, and find its artwork

### Player
- **Classic**, with moving covers for songs that have one, and **Vinyl**, a record you can turn by hand
- **Queue** you can drag into order, Start Radio, Autoplay and a sleep timer
- **Media keys**, Windows' own media controls, and keyboard shortcuts

### Lyrics
- **Word by word** where that's known, from seven sources, with timing you can adjust
- **Translation** under each line, and right-to-left Arabic
- **Share** a few lines as a picture

### Sound
- **Bit-perfect** output for sound devices that take the song's own rate
- **Equalizer** with ten bands, kept for each sound device
- **Crossfade**, Volume Normalization, and Signal Path to show what happens to the sound

### Look
- **13 open source themes**, one that follows the cover, and your own from two colours or any Base16 file
- **Follow Windows** between a light and a dark theme
- **Library** as a shelf of spines, a grid or a list

### And the rest
- **Backups** in a file or on Telegram, which the phone app can read too
- **Updates**: a box says when a new version is out and what's in it. You can put it off or skip it
- **Connection**: encrypted DNS, and SOCKS5 or MTProto proxies for Telegram
- **Privacy**: no ads and no analytics. Your sign-ins are locked with your Windows account

### Missing features
In TeleMusic for Android, but not here yet:
- **Spotify**: signing in without a Client ID, and importing your saved albums from the account
- **YouTube fallback**: playing the YouTube copy when a Telegram song can't play
- **YouTube sync**: choosing what syncs, who can see new playlists, and liking your older songs all at once
- **YouTube links**: opening one from another app straight in TeleMusic
- **Lyrics**: choosing the sources, searching by a title and artist you type, and blurred lines
- **Home**: marking a song as Not Interested
- **Playlist covers** you choose yourself
- **DNS**: an address of your own
- **Font**: using the system's font

Android Auto, home-screen widgets, app icons and Data Saver are made for phones, so they stay there.

### Good to know
- Windows may warn before installing, because the app isn't code-signed yet
- Telegram needs your own free api_id and api_hash from my.telegram.org
- Reading your private Spotify playlists needs a free Client ID of your own
