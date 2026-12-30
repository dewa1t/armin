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
- After 10 minutes paused, the browser engine closes. Play picks up at the same track and second (stations start with new songs)

## Requirements

- Windows 11 (Windows 10 should work but is untested)
- An Apple Music subscription. Without one, Apple only plays previews
- A Chromium browser such as Brave, Chrome or Edge for the extension
- To build: [Rust](https://rustup.rs) with the MSVC build tools and the Windows SDK

## Install

1. In PowerShell, from this folder:

   ```powershell
   powershell -ExecutionPolicy Bypass -File .\install.ps1
   ```

   This builds Armin, puts it in `app\` and starts it. Run it again after pulling changes.
2. Sign in to Apple Music in the window that opens.
3. In your browser, open the extensions page (`brave://extensions` or `chrome://extensions`), turn on **Developer mode**, choose **Load unpacked** and pick the `extension` folder.
4. Reload any open Apple Music tabs. The first time you use the button, allow the browser to open Armin.

## Shortcuts

Bind these to keys with any hotkey tool. They control the running player.

| Command | Does |
|---|---|
| `armin.exe --toggle` | Play or pause |
| `armin.exe --next`, `--previous` | Change track |
| `armin.exe --volume 40`, `+1`, `-1` | Set or step the volume |
| `armin.exe --play <link>` | Play an Apple Music link |
| `armin.exe --show`, `--quit` | Open the window, or quit |

## How it works

Full Apple Music songs are encrypted, and Apple has no playback SDK for Windows apps, so a browser engine is needed. Armin runs Apple's own embeddable player in a hidden WebView2 (already part of Windows 11), removes its interface and blocks images and styling. Apple's code does the sign-in, streaming and decryption.

| Path | What it is |
|---|---|
| `src/main.rs` | Tray, commands, starting and stopping the engine |
| `src/player.js` | Runs inside Apple's page. If Apple changes its site, look here first |
| `src/win.rs` | Windows parts: single instance, link registration, scroll, notifications |
| `extension/` | The browser button. It opens `armin://` links |

Two settings look like easy memory savings but break full songs: `--disable-component-update` stops the DRM module from loading, and blocking `*.mp4` blocks the songs themselves.

## Privacy and security

- You sign in on Apple's page. Armin does not see or store your password.
- The session, last played item and a small log (memory use and errors, no song titles) stay in `%LOCALAPPDATA%\armin`.
- The player only opens Apple's pages, and only Apple Music links are accepted.
- To save memory, Chromium's site isolation is turned off inside the player. This does not affect your browser.

## Limits

- 256 kbps AAC, the most Apple's web player offers. No lossless.
- Live radio cannot be added to playlists.
- Media keys do not wake the player after an idle shutdown. Use Play in the tray menu.
- It depends on Apple's website, so a change there can break it.

Armin is an unofficial project and is not affiliated with Apple. Apple Music is a trademark of Apple Inc.
