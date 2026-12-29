# Repugnant

A lightweight Windows system tray app for fast Riot Client account switching, built with Tauri v2 (Rust + HTML/CSS/JS).

## Features
- **Instant Account Switching:** Open the tray popup or right-click the tray icon to swap Riot accounts in seconds.
- **Vanguard-Safe:** Only swaps session files while Riot Client is closed—never touches Vanguard or game memory.
- **Secure & Local:** Saved sessions stay on your PC and are encrypted to your Windows user account.
- **Per-Account Tags & Auto-Launch:** Label accounts (e.g. `Main`, `Ranked`, `Alt`), drag to reorder, and optionally launch **VALORANT** or **League of Legends** automatically when switching.
- **Lightweight & Offline:** Runs quietly in the system tray with an optional **Start with Windows** toggle and no external network requests.
- **Themes & Shortcuts:** Follows your Windows light/dark theme (`system` → `light` → `dark`), press `1`–`9` to quick-switch, and `Escape` to close.

## Usage

### 1. Save Your First Account
1. Log into Riot Client with **"Stay signed in"** checked.
2. Left-click the **Repugnant** icon in your Windows system tray.
3. Click **+ Save Session** (or **Save** on the unsaved-session banner), enter a name (e.g., `Main Account`), and save.

### 2. Add Additional Accounts
> **Important:** Never click **"Sign Out"** inside the Riot Client—doing so revokes your saved session token.

1. Click **New Login** in Repugnant to safely clear the active session and open a fresh Riot login screen.
2. Log into your alt with **"Stay signed in"** checked.
3. Click **+ Save Session** and give it a name.

### 3. Switch & Manage Accounts
* **Popup UI:** Left-click the tray icon and click an account card (or press `1`–`9`) to switch.
* **Quick-Switch:** Right-click the tray icon and select an account directly from the menu.
* **Reorder:** Drag and drop cards—the order syncs automatically to the right-click tray menu.
* **Edit:** Click the pencil icon on a card to rename it, set a tag, or pick an auto-launch game.
* **Data Location:** Encrypted profiles and `config.json` are stored in `%APPDATA%\RiotTraySwitcher\` (accessible via the folder icon or **Open Profiles Folder** in the tray menu).

## Build from Source
1. Install [Node.js](https://nodejs.org/) and [Rust](https://rustup.rs/).
2. Run:
   ```powershell
   npm install
   npm run tauri build
   ```
