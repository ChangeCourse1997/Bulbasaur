# Bulbasaur: quick search for Windows

Press **Alt+Space**, type, press **Enter**. Bulbasaur finds apps and files anywhere on `C:\`. Files you actually open (documents, images, media, apps) rank above system files like `.dll`.

It's a single ~1 MB executable with no runtime to install. It uses 0% CPU while idle and about 30–35 MB of RAM for an index of roughly 575,000 files.

## Install

Bulbasaur is built with Rust. If you don't have Rust installed, open PowerShell and run:

```powershell
winget install Rustlang.Rustup
winget install Microsoft.VisualStudio.2022.BuildTools --override "--quiet --wait --add Microsoft.VisualStudio.Component.VC.Tools.x86.x64 --add Microsoft.VisualStudio.Component.Windows11SDK.26100"
```

Close and reopen your terminal, then verify with `cargo --version`.

```powershell
cargo build --release
target\release\bulbasaur.exe --install
```

`--install` asks for admin rights once. It registers a sign-in task that starts Bulbasaur with admin rights, so you never see a UAC prompt again. Admin rights are needed to read the NTFS Master File Table: indexing all of C:\ takes ~1–5 s instead of minutes, and live updates come from the change journal.

Programs and files you open from Bulbasaur are launched **through Explorer as your normal user**, not as admin.

After changing the code, double-click `build-and-run.bat`. It stops the running copy, rebuilds and starts it again. If the build fails, it restarts the previous version.

To remove it: `bulbasaur.exe --uninstall`. Settings stay in `%LOCALAPPDATA%\Bulbasaur`.

Without `--install` it still works if you just run the exe. It then walks the disk instead, which takes a few seconds and refreshes every 30 minutes. Its tray tooltip says "limited mode".

## Using it

| Key | Action |
| --- | --- |
| Alt+Space | Show / hide |
| ↑ ↓, PgUp PgDn, mouse wheel | Move through results |
| Enter / click | Open |
| Ctrl+Enter / Ctrl+O / Ctrl+click | Show in folder |
| Ctrl+Shift+Enter | Open in VS Code (a folder, or a file with its folder) |
| Ctrl+C (with no text selected) | Copy the full path |
| Ctrl+Backspace | Delete the previous word |
| Esc, or click elsewhere | Hide |

**Scopes:** start the query with a short keyword to search one folder:

| Query | Searches |
| --- | --- |
| `od resume` | OneDrive |
| `dl invoice` | Downloads |
| `doc`, `dt`, `pic`, `vid`, `mus`, `home`, `pf` | Documents, Desktop, Pictures, Videos, Music, user folder, Program Files |
| `od ` (keyword + space, nothing else) | The most recently changed files in that folder |

**Folders only:** start the query with a space, e.g. ` projects`. This works with scopes too: ` od resume` (folders named "resume" in OneDrive), or ` od ` (the most recently changed folders in OneDrive).

**Matching:** results are ordered as follows:

1. Exact name
2. Name start (`res` → `resume.pdf`)
3. Word start (`cv` → `my_cv.docx`, `Resume` in `MyResume.pdf`)
4. Anywhere in the name
5. Letters in order (`rsm` → `ReSuMe`)

Several words must all match: `report q3`.

**Ranking:** each result also gets these adjustments:

- **Boosted:**
  - Start-menu and Store apps
  - Documents, media, shortcuts, folders
  - Files in your user folders
  - Recently changed files
  - Things you open often
- **Penalised:**
  - System files (`dll`, `sys`, `mui`, `pdb`…)
  - Hidden files
  - Files inside `Windows`, `Program Files`, `AppData`
  - Tool folders such as `.venv`, `.cargo`, `site-packages`

## Calculator

Type a sum and the answer appears as the top result. **Enter** (or Ctrl+C) copies it.

- `12*1.08`, `(3+4)/2`, `2^10`, `200*15%` (= 30), `3 x 4`, `1,000*3`
- Functions: `sqrt(2)`, `cbrt`, `abs`, `round`, `floor`, `ceil`, `ln`, `log` (base 10), `log2`, `exp`, `sin`/`cos`/`tan` (degrees). Constants: `pi`, `e`, `tau`.
- Start with `=` to force a calculation, e.g. `=sqrt 2` or `=pi`. Without `=`, a query needs an operator or bracket. Dates like `2024-05` are always treated as a file search.

## System commands

Type the command name and press Enter:

| Command | Also matches |
| --- | --- |
| Lock | lock screen |
| Sleep | suspend |
| Restart | reboot |
| Shut down | shutdown, power off, turn off |
| Sign out | log off, log out |
| Empty recycle bin | empty bin, empty trash |
| Switch to dark/light mode | dark mode, light mode, toggle theme |
| Game boost / End game boost | gaming mode, boost |

Restart, Shut down, Sign out and Game boost ask for confirmation first. Windows asks before emptying the Recycle Bin. Commands rank at the top once you've typed 4+ letters, so `res` still finds your resume before Restart.

## Game boost

**Game boost** frees memory before you play. It closes:

- apps listed in `game_boost_close` (by default OneDrive, Teams, Edge, Chrome, Dropbox, Google Drive, Adobe Creative Cloud, Skype, Phone Link and Widgets), and
- any other app using at least `game_boost_min_mb` of RAM (default 400 MB).

It never closes apps in `game_boost_keep` (by default Steam, Epic, Discord, OBS, NVIDIA, Realtek audio, VS Code), Windows' own processes, Explorer, or the app in the foreground (your game). A box lists what will close and how much RAM each uses; nothing happens until you click Yes.

Apps with windows are asked to close normally, so they can still ask to save; if one is still showing a window after 3 seconds, it's left open. Background-only apps and leftover helper processes are ended. The standby memory list (cached file data) is then emptied. An overlay shows the result.

While a boost is active the command reads **End game boost**: it reopens the closed apps, with their original arguments, as your normal user. Packaged Store apps (e.g. the new Teams) may not reopen this way.

Freeing standby memory and closing apps that run as admin need the installed admin task (`--install`).

## Windows Settings

Type what you want to change and press Enter to open that Settings page: `bluetooth`, `wifi`, `internet`, `display`, `sound`, `vpn`, `night light`, `default apps`, `startup apps`, `windows update`, `storage`, `wallpaper`… Adding the word "settings" is fine (`bluetooth settings`).

Classic tools are included too: `control panel`, `device manager`, `env vars` (Environment Variables), `network connections`, `services`, `disk management`, `event viewer`, `power options`, `credential manager`.

Settings only match at the start of a word, so `tooth` doesn't find Bluetooth. Ctrl+C copies the page's `ms-settings:` link. The full list is in `src/settings.rs`.

## Web shortcuts

Type a keyword, a space and some text, then press **Enter** to open a web page with the text filled in. Ctrl+C copies the link.

| Query | Opens |
| --- | --- |
| `aram jinx` | `https://op.gg/lol/modes/aram-mayhem/jinx/build` |
| `aram Miss Fortune` | `https://op.gg/lol/modes/aram-mayhem/missfortune/build` |

Add your own under `[web]` in the settings (see below).

## Monitor brightness

**F9** dims and **F10** brightens the monitor under the mouse, in 5% steps. Hold the key to keep going. A small overlay at the bottom of that monitor shows the new level.

It talks to external monitors over DDC/CI. If the overlay says "No DDC/CI on this monitor", turn DDC/CI on in the monitor's own menu. Laptop panels aren't supported.

F9 and F10 are taken system-wide while Bulbasaur runs, so other apps no longer receive them. Change or disable them in the settings below.

## Firefox on this monitor

**Ctrl+Alt+F** brings Firefox to the monitor under the mouse:

- If a Firefox window is already on that monitor, it comes to the front (and is restored if minimized).
- Otherwise your most recently used Firefox window moves there and comes to the front.
- If no Firefox window is open on this virtual desktop, a new one opens on that monitor.

A maximized window stays maximized; any other window is centred. Firefox starts as your normal user, like everything else Bulbasaur opens.

Change or disable the key with `firefox_hotkey` below.

## Settings: `%LOCALAPPDATA%\Bulbasaur\config.toml`

The file is created on first run. Open it from the tray icon → *Open settings folder*. Restart Bulbasaur after editing (tray → Exit, then start it again).

- `hotkey`: the shortcut, e.g. `"alt+space"`, `"ctrl+space"`, `"ctrl+shift+f"`
- `[scopes]`: add your own, e.g. `nas = '\\HOME\personal_folder'` or `proj = 'C:\Users\Admin\OneDrive\projects'`
- `exclude_dir_names` / `exclude_paths`: folders that are never indexed
- `extra_roots`: other drives or network shares to index by walking them, e.g. `['Z:\']` or `['\\HOME\personal_folder']`. These are not live-updated; use tray → *Rebuild index*. A share that can't be reached during indexing (common right after sign-in, while the network connects) is retried for about 18 minutes; failures are written to `bulbasaur.log`. To search a share with a scope keyword, put the same path in both `extra_roots` and `[scopes]`.
  - **NAS files missing, log says "The user name or password is incorrect"?** Bulbasaur runs as admin, and Windows keeps admin sign-ins separate from normal ones, so a NAS password saved from a normal window may not be used. Open an **admin** Command Prompt (Win, type `cmd`, Ctrl+Shift+Enter) and run `cmdkey /add:HOME /user:chun /pass` (use your server and NAS user name), then `net use \\HOME\personal_folder` to check, then tray → *Rebuild index*. Redo this if the NAS password changes.
- `brightness_down` / `brightness_up`: brightness keys (default `"f9"` / `"f10"`; `""` turns a key off)
- `brightness_step`: percent per key press (default `5`)
- `vscode_path`: full path of `Code.exe` for Ctrl+Shift+Enter. Leave it `""` to find VS Code automatically.
- `firefox_hotkey`: brings Firefox to the monitor under the mouse (default `"ctrl+alt+f"`; `""` turns it off)
- `firefox_path`: full path of `firefox.exe`. Leave it `""` to find Firefox automatically.
- `game_boost_close` / `game_boost_keep`: exe names (e.g. `"chrome.exe"`) that Game boost always closes / never closes
- `game_boost_min_mb`: Game boost also closes any other app using at least this many MB of RAM (default `400`)
- `[web]`: web shortcuts, `keyword = "link"`. In the link, `{slug}` becomes the text in lower case with only letters and digits (`Kai'Sa` → `kaisa`). `{}` becomes the text as typed, URL-encoded. For example `aram = "https://op.gg/lol/modes/aram-mayhem/{slug}/build"` or `yt = "https://www.youtube.com/results?search_query={}"`. If you add a `[web]` section, it replaces the built-in `aram` shortcut, so include `aram` in it if you still want it.

## Other command-line options

- `--query "text"`: open the search box with text already typed
- `--quit`: tell the running copy to exit
- `--no-elevate`: don't hand over to the installed admin task
- `--bench out.txt [queries…]`: diagnostic; prints index time, memory and top results

## How it works

| File | Role |
| --- | --- |
| `src/index/mft.rs` | `FSCTL_ENUM_USN_DATA` reads every file record from the MFT. A thread then blocks in `FSCTL_READ_USN_JOURNAL` (no CPU while idle) and applies creates, renames and deletes, batched at most twice a second. |
| `src/index/walk.rs` | Fallback parallel `FindFirstFileExW` walk at background priority. |
| `src/index/mod.rs` | Compact index: a 16-byte entry per file plus one shared name buffer. Paths are rebuilt only for displayed rows. |
| `src/search.rs` | Parallel scan of all names (~2–4 ms per keystroke) and scoring. A newer keystroke cancels the older search. |
| `src/settings.rs` | Static table of Windows Settings pages (`ms-settings:` links) and Control Panel tools. |
| `src/apps.rs` | Apps from `shell:AppsFolder` (desktop and Store apps). |
| `src/ui.rs` | Plain Win32/GDI popup and tray icon. The window is created once and only shown or hidden. |
| `src/shell.rs` | Launches items unelevated through Explorer, plus install/uninstall of the sign-in task. |
| `src/rank.rs` | File-type classes and launch history (`history.json`). |
| `src/firefox.rs` | Firefox hotkey: moves the most recent Firefox window to the monitor under the mouse, or launches a new one, waits for it with shell-hook messages (only until it appears, at most 15 s) and moves that. |
| `src/gameboost.rs` | Game boost: picks and closes apps on a short-lived thread, purges the standby list, saves what to reopen in `gameboost.json`. |
