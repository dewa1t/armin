# Armin

A light Apple Music player that lives in the Windows tray. Pick something on music.apple.com, send it to Armin with one click, and close the browser. The music keeps playing.

Armin uses about 140 MB of memory while playing and about 2 MB when idle.

## Features

- **Play in Armin** button on music.apple.com, and in the right-click menu of any Apple Music link
- Tracks, albums, playlists, stations and your own library playlists
- Current track and the playlist, album or station it comes from, in the tray menu and tooltip
- Add the current track to one of your playlists
- Volume in 1% steps: scroll on the tray icon
- Media keys and the Windows media controls
- **Start with Windows**, in the tray menu
- Optional [ListenBrainz](https://listenbrainz.org) listening history, off by default
- Tells you why music won't play: no connection, only previews, or a change on Apple's side
- After 10 minutes paused, the browser engine closes. Play picks up at the same track and second (stations start with new songs)

## Requirements

- Windows 11 (Windows 10 should work but is untested)
- An Apple Music subscription. Without one, Apple only plays previews
- A Chromium browser such as Brave, Chrome or Edge for the extension
- [WebView2](https://developer.microsoft.com/microsoft-edge/webview2/), which Windows 11 already has

## Install

1. Download the newest `Armin-v….zip` from [Releases](https://github.com/dewa1t/armin/releases) and unpack it somewhere permanent, such as `Documents\Armin`. The browser extension runs from this folder, so keep it.
2. Run `armin.exe`. Windows may warn you because the program is not signed. If you trust it, choose **More info**, then **Run anyway**.
3. Sign in to Apple Music in the window that opens.
4. In your browser, open the extensions page (`brave://extensions` or `chrome://extensions`), turn on **Developer mode**, choose **Load unpacked** and pick the `extension` folder.
5. Reload any open Apple Music tabs. The first time you use the button, allow the browser to open Armin.

To start Armin when you sign in to Windows, right-click its tray icon and tick **Start with Windows**.

**Update:** quit Armin from the tray, replace the files with the new ones, start it again, and click the reload icon on the extension's card.

**Remove:** untick **Start with Windows**, quit Armin, remove the extension, then delete the folder and `%LOCALAPPDATA%\armin`.

### Build it yourself

You need [Rust](https://rustup.rs) with the MSVC build tools and the Windows SDK. This builds Armin, puts it in `app\` and starts it:

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1
```

To publish a release, set the same version in `Cargo.toml` and `extension/manifest.json`, commit, and push a matching tag such as `v0.5.0`. GitHub builds the zip.

## Shortcuts

Bind these to keys with any hotkey tool. They control the running player.

| Command | Does |
|---|---|
| `armin.exe --toggle` | Play or pause |
| `armin.exe --next`, `--previous` | Change track |
| `armin.exe --volume 40`, `+1`, `-1` | Set or step the volume |
| `armin.exe --play <link>` | Play an Apple Music link |
| `armin.exe --startup` | Turn Start with Windows on or off |
| `armin.exe --listenbrainz <token>`, `off` | Connect or disconnect ListenBrainz |
| `armin.exe --show`, `--quit` | Open the window, or quit |

## ListenBrainz

Armin can add the songs you listen to to your ListenBrainz profile. Your listening history there is public.

1. Copy your user token from [listenbrainz.org/settings](https://listenbrainz.org/settings/).
2. In the Armin folder, run `.\armin.exe --listenbrainz <token>`. A notification says whether it worked.

A song counts after half of it or 4 minutes, whichever comes first. Previews and live radio are not sent. Without a connection, up to 1,000 songs wait on your PC and are sent later.

To disconnect, run `.\armin.exe --listenbrainz off`. This also deletes the token and any songs still waiting. Songs already on ListenBrainz stay there.

## How it works

Full Apple Music songs are encrypted, and Apple has no playback SDK for Windows apps, so a browser engine is needed. Armin runs Apple's own embeddable player in a hidden WebView2 (already part of Windows 11), removes its interface and blocks images and styling. Apple's code does the sign-in, streaming and decryption.

| Path | What it is |
|---|---|
| `src/main.rs` | Tray, commands, starting and stopping the engine |
| `src/player.js` | Runs inside Apple's page. If Apple changes its site, look here first |
| `src/scrobble.rs` | ListenBrainz: counting, sending and retrying |
| `src/win.rs` | Windows parts: single instance, link registration, scroll, notifications, HTTPS |
| `extension/` | The browser button. It opens `armin://` links |

Two settings look like easy memory savings but break full songs: `--disable-component-update` stops the DRM module from loading, and blocking `*.mp4` blocks the songs themselves.

## Privacy and security

- You sign in on Apple's page. Armin does not see or store your password.
- The session, last played item and a small log (memory use and errors, no song titles) stay in `%LOCALAPPDATA%\armin`.
- Only if you connect ListenBrainz: Armin sends it each song's title, artist, album, length, ISRC code and start time, plus Armin's name and version. Your token is stored encrypted, and unsent songs are kept in the same folder until they go through.
- The player only opens Apple's pages, and only Apple Music links are accepted.
- To save memory, Chromium's site isolation is turned off inside the player. This does not affect your browser.

## Limits

- 256 kbps AAC, the most Apple's web player offers. No lossless.
- Live radio cannot be added to playlists.
- Media keys do not wake the player after an idle shutdown. Use Play in the tray menu.
- It depends on Apple's website, so a change there can break it. Armin tells you when that seems to have happened.

## License

[MIT](LICENSE). The download also contains other people's open source packages; their licenses are in its `licenses` folder.

Armin is an unofficial project and is not affiliated with Apple. Apple Music is a trademark of Apple Inc.
