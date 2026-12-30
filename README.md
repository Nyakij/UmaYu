<p align="center">
  <img src="docs/readme/hero.png" alt="UmaYu: your Uma Musume (Global) companion. Plan careers on the community meta, race them in a real simulator, and keep your whole collection at hand. Free and open source, for Windows 10 and 11, runs offline." width="100%">
</p>

<p align="center">
  <a href="https://github.com/Nyakij/UmaYu/releases/latest"><img src="https://img.shields.io/github/v/release/Nyakij/UmaYu?style=for-the-badge&label=download&logo=windows&logoColor=white&color=60a5fa&labelColor=1e3454" alt="Download the latest release"></a>
  <a href="https://github.com/Nyakij/UmaYu/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/Nyakij/UmaYu/ci.yml?branch=main&style=for-the-badge&label=tests&logo=githubactions&logoColor=white&labelColor=1e3454" alt="Build and tests"></a>
  <img src="https://img.shields.io/badge/rust-egui-b7410e?style=for-the-badge&logo=rust&logoColor=white&labelColor=1e3454" alt="Built with Rust and egui">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0-a78bfa?style=for-the-badge&labelColor=1e3454" alt="GPL-3.0-or-later"></a>
</p>

<h3 align="center">Plan it. Race it. Log what happened.</h3>

<p align="center">
  A desktop companion for your <b>Uma Musume: Pretty Derby</b> account on the Global server. It knows your umas and cards at their real limit breaks, reads the community meta for every Champions Meeting, and races your builds in a port of Moomoolator's engine before you spend a single career on them.
</p>

<br>

<table>
  <tr>
    <td width="50%"><img src="docs/readme/home.png" alt="Home: the next Champions Meeting at a glance, live from the game's news, with the course drawn, what the meta recommends and your best umas for it."></td>
    <td width="50%"><img src="docs/readme/plan.png" alt="Plan: careers built on the community meta. Pick a CM and a trainee; decks start from the PvP meta sheet and simulated careers rank the rest."></td>
  </tr>
  <tr>
    <td width="50%"><img src="docs/readme/autopick.png" alt="Auto-pick: skills that win together. It races every skill on offer, keeps the set that gains the most, and checks it in 1,000 races."></td>
    <td width="50%"><img src="docs/readme/race.png" alt="Race sim: Moomoolator's engine in Rust. Race two builds 1,000 times and see where the lengths are won, speed and HP, and what each skill is worth."></td>
  </tr>
  <tr>
    <td width="50%"><img src="docs/readme/collection.png" alt="Collection: everything you own at your level, with effects at your limit break, the skills each card teaches, and every skill that can trigger on a course."></td>
    <td width="50%"><img src="docs/readme/ask.png" alt="Ask: an assistant that works the app. It plans, picks and races a career in plain English, and asks before it saves. Free models built in, or local models through Ollama."></td>
  </tr>
  <tr>
    <td width="50%"><img src="docs/readme/music.png" alt="Music: jukebox, local sound archives and live multi-track audio player with interactive vinyl turntable scrubbing and offline 16-bit WAV export."></td>
    <td width="50%"><img src="docs/readme/live3d.png" alt="Live 3D: Winning Live concerts in 3D with choreography, dynamic cameras, synced multi-track vocals, custom lineups, subtitles, and stage FX powered locally by UmaYuLive."></td>
  </tr>
</table>

<details>
<summary><b>…and everything else it does</b></summary>

<br>

- 📅 **Home `"Coming up"` event board & live CM schedule**: horizontal stacked date-column board (plus vertical view) with `Show both` / `Live now` / `Ended` status filters synchronized with category counts, a `Today` divider, 2-month pagination, expandable `Info` details, clickable featured Uma/Card thumbnails, countdowns in your time zone, and CM-disabled skill flags (auto-pick never buys those).
- 📖 **Encyclopedia tab (`Support cards` & `Umamusume`)**: browse every Global card and trainee (plus optional read-only local Global/JP `master.mdb` sources via toggleable `Source` chips and `uma.moe` API v3 sync). Preview card effects (`Selected | MLB | Δ` + Unique Effect), `5★` icons and `P1–P5` Potential skills, **Recommended decks (Beta)** (two-stage deep 6-card optimizer + optional AI review, declarative `⭐ Scenario` core reservation, What-If `Friend LB`/`Unowned LB` selectors, and an expandable **inline AI chat deck refinement panel**), and **Inheritance (Beta)** (affinity, spark gap analysis, and `uma.moe` Borrow User IDs).
- 🏋️ **Five training scenarios & deep deck optimizer**: plans cover **URA Finale**, **Unity Cup**, **Trackblazer**, **Grand Concert**, and **Grandmasters** (defaulting to the latest active Global scenario). Planner Step 4 runs whole-deck optimization off the UI thread with optional AI review while honoring locked slots, paired with interactive 4-diamond `0LB–3LB`/`MLB` selectors across Encyclopedia, Planner, and Collection (`Preview LB` with `Δ` column).
- 🛒 **Skill shop mode**: at the end of a real career, enter your final stats and SP and tick what's on offer; auto-pick works on exactly that.
- 🎯 **Three aims for skills**: win the CM race in lengths, Team Trials (gains weighted by how often they trigger), or rating points for a parent's spark stars.
- ⚠️ **Aptitude warnings**: a grade below B for the goal shows what it costs her, from the simulator's own coefficients.
- 📈 **Race sim charts & optional Race 3D (Developer mode)**: gap distribution, where along the course the lengths are won, median speed and HP with replay, skill timeline, skill value, and stat sensitivity. Enable opt-in **Developer mode** in `Settings → Appearance` to unlock experimental Race 3D replay options.
- 🃏 **Compare two cards** side by side at your levels, filter cards by a skill they teach or an effect's minimum, and see the community tier list on every skill.
- 💬 **Ask AI assistant (Beta Chat UI, 5 backends & rich visuals)**: default ambient **Beta AI Chat UI** (switchable to Classic) renders bordered Markdown tables with CSV copy, Mermaid flowcharts/sequence diagrams, charts, KPI grids, 3×2 deck widgets, `#id` copy tags, and **3 contextual follow-up chips**. Supports **OpenCode** (free built-in models), **Ollama** (local offline), **Claude API**, **Google Gemini API** (Dec 2026 catalog, default `gemini-helium`), and **Command Code Provider API** (`api.commandcode.ai/provider/v1`), with a 1-click **Thinking & Reasoning** toggle, **Hybrid Local + Online Web Search** (native Gemini/Claude search or opt-in SerpAPI), multimodal attachments, local chat history, and opt-in sealed chat logs (`DPAPI` + `HMAC-SHA256`).
- 🔒 **Hardened local security & privacy**: unified encrypted vault (`%APPDATA%\UmaYu\vault.dat`, DPAPI with dynamic entropy + optional **Master Passphrase** using `PBKDF2-HMAC-SHA256` 210k + `AES-256-GCM`), RAM sealing (`CryptProtectMemory` + `VirtualLock`), streaming secret redaction, 15 s auto-remask key inputs, sensitive env stripping on child processes, and early Windows process hardening (`LOAD_LIBRARY_SEARCH_SYSTEM32`, mitigation policies, dump suppression).
- 🧩 **Setup in minutes**: click what you own on art grids, paste a list, or load a profile file. ⚙ Settings → Profile → Save my data puts your whole account in one file.
- 🔄 **Clean slate reset (`Start over`)**: ⚙ Settings → Profile → Start over empties the app back to a fresh first-run state, saving your current data to `profiles\backups` first so nothing is lost.
- 🌐 **Bilingual UI & desktop polish**: switch smoothly between **English** and **Vietnamese**, with a bounded-stage splash startup, clean shutdown, system tray controls (with close prompt), and multi-monitor window layout (`Ctrl+Shift+L`).
- 📦 **Packaging menu (`UmaYu-package.bat`)**: interactive menu at the project root to package UmaYu into either a standalone release ZIP (`dist\UmaYu-<date>.zip`) or a Windows Installer setup (`dist\UmaYu-<date>-Setup.exe`) via Inno Setup without bundling private data.
- 🎬 **Winning Live Viewer (Beta, optional)**: customize and watch 3D winning concerts using your local game installation (Global or JP). Features an automatic setup & build pipeline for the external companion fork `UmaYuLive` ([build guide](docs/umayu_live_build.md)), full choreography, dynamic cameras, facial emotions, lipsync, stage FX (cyalume, monitor, laser), built-in Lite 2D fallback, synced multi-track vocals, custom SRT/LRC/CSV subtitles, FFmpeg video recording (`F9`), lossless PNG screenshots (`F12`), and dock/pop-up/toolbar controls. Runs 100% offline with zero asset redistribution.
- 🎵 **Game Audio & Music tab (Beta, optional)**: connect to your local game installation (Global or JP) in Settings → Game audio to browse sound files, listen to Jukebox songs (Short & Game-size with automatic fallback), **scrub the interactive vinyl turntable** (CW/CCW drag, `±4×`, reverse playback, warm analog phono filter, surface crackle/rumble, inertia), mix multi-track Live concerts with synced karaoke lyrics, pop out a detached mini-player, and export 16-bit PCM WAV to `exports/audio/`. Runs 100% locally and offline.
- ⌨️ **Keyboard shortcuts**: `Ctrl+1–7` for tabs (`1` Home, `2` Collection, `3` Encyclopedia, `4` Career, `5` Ask, `6` Music and `7` Live when enabled), `Ctrl+,` for Settings, `Ctrl+F` to search, `Ctrl+S` to save the plan, `Ctrl+N` for a new Ask chat, `Ctrl+Shift+L` to arrange 3D/control windows, `F5` to reload, `?` for Help, plus Live playback keys (`Space`, `0–9`, `← →`, `M`, `L`, `C`, `F9` record, `F11` fullscreen, `F12` screenshot).
- 🦙 **Local models with Ollama**: run the assistant's model on your own PC through [Ollama](https://ollama.com), fully offline, so questions and game data never leave the machine. Pick it in ⚙ Settings → AI assistant → Answered by, next to OpenCode's free models, Claude, Google Gemini, and Command Code; the [guide](docs/guide.txt) covers the install and which model fits your graphics card.
- 🤖 **MCP server**: the assistant's tools work in Claude Code and Claude Desktop too ([below](#-use-it-with-claude-code)).

</details>

<br>

<p align="center">
  <img src="docs/readme/themes.png" alt="Make it yours: six themes, dark or light. Seiun Sky (dark), Sakura (light), Sunset (dark), Starry night (dark), Track day (light) and Ink (high contrast)." width="100%">
</p>

<p align="center">
  <a href="https://github.com/Nyakij/UmaYu/releases/latest"><img src="docs/readme/start.png" alt="Get started, up and running in a minute: 1. Download the zip from Releases and unzip it anywhere. 2. Run umayu.exe; Windows may ask first, so click More info, then Run anyway. 3. Load a profile file, or click the umas and cards you own." width="100%"></a>
</p>

<p align="center">
  <a href="https://github.com/Nyakij/UmaYu/releases/latest"><b>⬇️ Download the latest release</b></a>
  &nbsp;·&nbsp;
  <a href="CHANGELOG.md">What's new</a>
  &nbsp;·&nbsp;
  <a href="https://github.com/Nyakij/UmaYu/issues/new/choose">Report a bug or suggest an idea</a>
</p>

<p align="center"><sub>Windows 10 or 11, 64-bit. Your data stays on your computer, in the <code>account</code> folder next to the app.<br>Every release is built and tested by <a href="https://github.com/Nyakij/UmaYu/actions">GitHub Actions</a> from the tagged source.</sub></p>

## 🧠 How the picks work

Every pick is labelled for what it is: game data, simulator output, community meta, or opinion.

- **Meta first for cards.** For a plan aimed at a Champions Meeting, each card gets a rating (★ to ★★★) from how many of the community sheet's decks for that CM and running style include it: Whale, Standard and Beginner decks, and honorable mentions. A copy at a low limit break counts for less.
- **Races for skills.** Auto-pick races each skill on offer in the simulator, then builds the set step by step, adding whichever skill gains the most on top of those already chosen per skill point, and checks the final set in 1,000 races. The sheet's skill advice breaks ties by default; in Step 5 you can make it count more, or not at all.
- **Simulation for the rest.** Among cards with the same rating, and for anything the sheet doesn't cover, each card is scored by what it adds to simulated careers in the CM's scenario (stats toward your targets, skill points, scenario links), plus the lengths its skills gain on the course in the race simulator.
- **Suggestions, not a solved optimum.** The career model's assumptions are listed, each marked sourced or assumed, in [`knowledge/scenarios.json`](knowledge/scenarios.json). The race engine is checked against umalator.app on every test run.

## 🤖 Use it with Claude Code

Open the folder in Claude Code. You can use Claude Code to keep your roster up to date from screenshots, simulate saved plans, log real results, and keep evidence-backed opinions in `insights.md`.

`umayu.exe --mcp <folder>` serves the same tools the Ask tab uses (your roster, the game data, the meta sheet, the CM schedule, the planner and the race simulator) as an MCP server over stdio. Point it at your UmaYu folder.

**Claude Code:**

```
claude mcp add umalord -- C:\path\to\UmaYu\umayu.exe --mcp C:\path\to\UmaYu
```

**Claude Desktop**, in `claude_desktop_config.json`:

```json
{
  "mcpServers": {
    "umalord": { "command": "C:\\path\\to\\UmaYu\\umayu.exe", "args": ["--mcp", "C:\\path\\to\\UmaYu"] }
  }
}
```

Without the app's window, the tools that write files (`save_plan`, `log_result`, `update_owned`) run when called, so leave your client's per-tool approval on. Plans it saves appear in the app's Planner under Saved plans.

## 🎵 Game Audio Plug-in

UmaYu includes an optional, privacy-respecting audio player and multi-track live stage mixer that reads assets directly from your local game installation (Global, Steam JP, or DMM JP).

- **How to enable & Navigation:**
  - Open **⚙ Settings** (top right or `Ctrl+,`) → **Game audio**, tick **Enable game audio plug-in**, and click **Auto-detect** (or select your game's `Persistent` folder manually).
  - The plug-in is disabled by default, keeping UmaYu completely lightweight and clean for users who do not have the game installed.
  - Once enabled, a **🎵 Music (Beta)** tab appears in the top navigation bar (accessible anytime via **Ctrl+6**).
- **100% Local & Offline Privacy Guarantee:** All asset reading, decryption (CRIWARE ACB/AWB/HCA), UnityFS score decompression, and audio playback happen entirely offline on your computer. No game files, audio streams, or user data are ever uploaded or transmitted anywhere.
- **Dedicated Sub-Tabs & Vinyl Player:**
  - **📁 Files (Asset Explorer):** Browse raw game sound archives categorized into 6 sections: *BGM*, *Cutin*, *Jingle*, *Live*, *System*, and *Voice*. Features instant background search indexing, cue inspection, duration and format metadata, individual cue previewing, and batch archive extraction.
  - **📻 Jukebox Player:** Browse the game's full jukebox catalog with dual **Short** preview and full **Game-size** playback, smart automatic fallback, real-time search, category/version filters, and an **interactive vinyl turntable** supporting circular hold-and-drag scrubbing (CW/CCW `±4×`, true reverse playback, warm analog phono low-pass filtering, surface crackle/rumble, inertia, and animated tonearm).
  - **Detached Mini-Player & Live Mixes:** Pop out the Jukebox deck into a floating mini-player window, or drive multi-channel live concert vocals (backing `oke`, audience SFX, UnityFS score parsing, synced karaoke lyrics, and per-slot singing mode/volume/solo controls).
- **Persistent Bottom Mini-Player:**
  - A persistent control bar sits at the bottom of the Music tab across all sub-tabs.
  - Provides quick play/pause, stop, seamless loop toggle, high-precision seek bar with current and total time display, master volume slider, and one-click WAV export without interrupting browsing.
- **💾 Audio Export (`exports/audio/`):**
  - Export single wave cues, complete ACB/AWB archives, jukebox tracks, and full multi-channel live mixes directly to standard 16-bit PCM RIFF WAV format.
  - All exported files are saved to the `exports/audio/` folder located directly next to the app executable.

## 🎬 Winning Live Viewer Plug-in

UmaYu includes an optional, privacy-respecting 3D concert viewer that reads assets directly from your local game installation (Global, Steam JP, or DMM JP):

- **How to enable & Navigation:**
  - Open **⚙ Settings** (top right or `Ctrl+,`) → **Game audio**, and tick **Enable Winning Live viewer (Beta)**.
  - The plug-in is disabled by default, keeping UmaYu lightweight when not in use.
  - Once enabled, an **🎬 Live (Beta)** tab appears in the top navigation bar (accessible anytime via **Ctrl+7**, or **Ctrl+6** when Music is disabled).
- **100% Local & Clean-room Architecture:**
  - Developed clean-room in Rust with loopback IPC to the optional external companion fork **UmaYuLive** (auto-download, patch, and build pipeline right inside **Settings → Game audio**, or manual build via the [build guide](docs/umayu_live_build.md)).
  - All asset reading, decryption, 3D model assembly, and motion playback run completely offline from your local game files with zero asset bundling or redistribution.
- **Two Dedicated Sub-Tabs & Controls:**
  - **🎭 Studio:** Full 3D concert stage viewport (or built-in Lite 2D fallback) with real-time dance choreography, interactive camera director (Auto, Stage, Free orbit/fly), dynamic stage FX (cyalume, monitor, laser), synchronized multi-track vocals, custom subtitles (SRT/LRC/CSV), FFmpeg video recording (`F9`), lossless PNG screenshots (`F12`), per-slot character/costume customizer, 2D stage formation diagram, and multi-monitor layout with dock/pop-up/toolbar controls (`Ctrl+Shift+L`).
  - **📋 Songs:** Complete catalog table of winning concerts with song IDs, member counts, default outfits, stage IDs, and vocal track readiness.
  - **🏁 Race 3D (Developer mode):** Experimental 3D race replays are hidden by default and unlocked only when **Developer mode** is enabled in **Settings → Appearance**.

## 🛠️ Build from source

<details>
<summary>Toolchain, tests, game data and releases</summary>

<br>

Needs [Rust](https://rustup.rs) with the `stable-x86_64-pc-windows-gnu` toolchain and its `llvm-tools` component.

```powershell
cd app
powershell -ExecutionPolicy Bypass -File setup-toolchain.ps1
cargo build --release
```

The exe is `app/target/release/umayu.exe`. `cargo test --release` runs the tests, including a check of the race engine against umalator.app.

Game data lives in `knowledge/data/`. To refresh it from uma.guide, umalator.app, the meta sheet and the skill tier list (needs Python 3):

```powershell
python -I -X utf8 tools/update_knowledge.py
```

Add `--only meta` to refresh just the meta sheet. `UmaYu-package.bat` at the repository root provides an interactive menu to package into either a release ZIP (`dist\UmaYu-<date>.zip`) or a Windows Installer setup (`dist\UmaYu-<date>-Setup.exe`, requires Inno Setup 6 with `ISCC.exe` on PATH or `ISCC_PATH`). Both formats can also be packaged directly via `tools/package.ps1 -Build [-Format Zip|Setup]`; packaging never includes your account or settings. `tools/readme_art.ps1` redraws the art on this page from fresh screenshots.

**Releasing:** add the version's section to [CHANGELOG.md](CHANGELOG.md), bump `version` in `app/Cargo.toml`, then push a tag:

```powershell
git tag v0.2.1
git push origin v0.2.1
```

The [Release workflow](.github/workflows/release.yml) builds, tests and packages it, and publishes the release with that changelog section as its notes.

</details>

## 🐛 Bugs and ideas

[Open an issue](https://github.com/Nyakij/UmaYu/issues/new/choose). There's a short form for bug reports and one for ideas. Issues are public, so don't attach your profile file unless you're happy to share it.

## 💙 Credits

- **Game data:** [uma.guide](https://uma.guide): umas, cards, skills, races and events.
- **Race simulator:** a port of [Moomoolator](https://umalator.app) ([TheCing/uma-tools](https://github.com/TheCing/uma-tools)), which builds on alpha123's Umalator and kachi-dev's VFalator.
- **Winning Live reference:** [UmaViewer](https://github.com/katboi01/UmaViewer) by katboi01: design inspiration and foundation for the 3D Winning Live concert viewer. UmaYu communicates via loopback IPC with an external customized fork ([UmaYuLive](docs/umayu_live_build.md)) maintained outside the GPL repository, respecting UmaViewer's copyright boundaries while providing authentic choreography and camera timelines.
- **Game audio reference:** [UmamusumeExplorer](https://github.com/MarshmallowAndroid/UmamusumeExplorer) by MarshmallowAndroid: inspiration and reference for the game audio concept.
- **Audio & asset decoding:** [cridecoder](https://crates.io/crates/cridecoder) (CRIWARE ACB/AWB/HCA decoding), [cpal](https://crates.io/crates/cpal) (low-latency WASAPI output), [rusqlite](https://crates.io/crates/rusqlite) (SQLite manifest reading), and [lz4_flex](https://crates.io/crates/lz4_flex) (pure Rust UnityFS LZ4 block decompression).
- **Meta picks:** the community "PvP Deck & Uma Recommendation" sheet by Lightning, Daptrius and Henry.
- **Skill tiers:** the community "Uma Musume Skills Spreadsheet" tier list by Dylan, formatted by sayaduck.
- **Guides:** GameTora, uma.guide and other community guides, each cited in [`knowledge/mechanics.md`](knowledge/mechanics.md).
- **Chibi art:** [GameTora](https://gametora.com).

**License:** [GPL-3.0-or-later](LICENSE), because the race simulator ports Moomoolator, which is GPL-3.0-or-later.

<p align="center">
  <img src="app/assets/chibi/seiun_102002_0010.png" width="110" alt="Chibi Seiun Sky">
</p>

<p align="center"><sub>Uma Musume: Pretty Derby is © Cygames, Inc. UmaYu is an unofficial fan project, not affiliated with or endorsed by Cygames.</sub></p>
