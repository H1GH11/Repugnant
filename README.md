# Repugnant

A lightweight Windows system tray app for fast Riot Client account switching, built with Tauri v2 (Rust + HTML/CSS/JS).

## Features
- **Low Idle RAM (~5–10 MB):** Destroys the WebView when closed and recreates it on demand.
- **DPAPI Encrypted Sessions:** Saved `RiotGamesPrivateSettings.yaml` tokens are encrypted per Windows user account.
- **Vanguard-Safe:** Only swaps session files while Riot Client is closed—never touches `vgc.exe` or game memory.
- **Quick-Switch Tray Menu:** Right-click the tray icon to switch accounts without opening the popup UI.

## Build from Source
1. Install [Node.js](https://nodejs.org/) and [Rust](https://rustup.rs/).
2. Run:
   ```powershell
   npm install
   npm run tauri build