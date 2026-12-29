const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const appEl = document.querySelector(".app");
const listEl = document.getElementById("account-list");
const addBtn = document.getElementById("add-btn");
const newLoginBtn = document.getElementById("new-login-btn");
const folderBtn = document.getElementById("folder-btn");
const themeBtn = document.getElementById("theme-toggle");
const unsavedBanner = document.getElementById("unsaved-banner");
const unsavedSaveBtn = document.getElementById("unsaved-save-btn");
const toastEl = document.getElementById("toast");

const modalOverlay = document.getElementById("modal-overlay");
const modalTitle = document.getElementById("modal-title");
const modalDescription = document.getElementById("modal-description");
const modalFields = document.getElementById("modal-fields");
const modalMetaFields = document.getElementById("modal-meta-fields");
const modalInput = document.getElementById("modal-input");
const modalTagInput = document.getElementById("modal-tag-input");
const modalGameSelect = document.getElementById("modal-game-select");
const modalCancel = document.getElementById("modal-cancel");
const modalConfirm = document.getElementById("modal-confirm");

const THEME_CYCLE = ["system", "light", "dark"];
const GAME_SHORT_LABELS = {
  valorant: "VAL",
  league_of_legends: "LoL",
};

const ICONS = {
  system: `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="2" y="3" width="20" height="14" rx="2" ry="2"></rect><line x1="8" y1="21" x2="16" y2="21"></line><line x1="12" y1="17" x2="12" y2="21"></line></svg>`,
  light: `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="5"></circle><line x1="12" y1="1" x2="12" y2="3"></line><line x1="12" y1="21" x2="12" y2="23"></line><line x1="4.22" y1="4.22" x2="5.64" y2="5.64"></line><line x1="18.36" y1="18.36" x2="19.78" y2="19.78"></line><line x1="1" y1="12" x2="3" y2="12"></line><line x1="21" y1="12" x2="23" y2="12"></line><line x1="4.22" y1="19.78" x2="5.64" y2="18.36"></line><line x1="18.36" y1="5.64" x2="19.78" y2="4.22"></line></svg>`,
  dark: `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M21 12.79A9 9 0 1 1 11.21 3 7 7 0 0 0 21 12.79z"></path></svg>`,
  drag: `<svg width="12" height="12" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><circle cx="9" cy="6" r="1.8"></circle><circle cx="15" cy="6" r="1.8"></circle><circle cx="9" cy="12" r="1.8"></circle><circle cx="15" cy="12" r="1.8"></circle><circle cx="9" cy="18" r="1.8"></circle><circle cx="15" cy="18" r="1.8"></circle></svg>`,
  edit: `<svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 20h9"></path><path d="M16.5 3.5a2.121 2.121 0 0 1 3 3L7 19l-4 1 1-4L16.5 3.5z"></path></svg>`,
  close: `<svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><line x1="18" y1="6" x2="6" y2="18"></line><line x1="6" y1="6" x2="18" y2="18"></line></svg>`,
};

const systemLightQuery = window.matchMedia("(prefers-color-scheme: light)");

let toastTimer;
let draggedAlias = null;
let isBusy = false;
let currentThemePref = "system";
let currentAccounts = [];
let lastStateSignature = "";
let activeModalCancel = null;
let didMigrateLegacyPrefs = false;

// --- UI Helpers ---

function replayPopupAnimation() {
  appEl.classList.remove("animate-in");
  void appEl.offsetWidth;
  appEl.classList.add("animate-in");
}

function hideToast() {
  clearTimeout(toastTimer);
  toastEl.classList.add("hidden");
}

function setBusy(busy) {
  isBusy = busy;
  appEl.classList.toggle("busy", busy);
}

function showToast(msg, { duration = 2500, isWarning = false } = {}) {
  toastEl.textContent = msg;
  toastEl.classList.toggle("warning", isWarning);
  toastEl.classList.remove("hidden");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => toastEl.classList.add("hidden"), duration);
}

function formatRelativeTime(unixSecs) {
  if (!unixSecs) return "";
  const delta = Math.max(0, Math.floor(Date.now() / 1000) - unixSecs);
  if (delta < 60) return "Just now";
  if (delta < 3600) return `${Math.floor(delta / 60)}m ago`;
  if (delta < 86400) return `${Math.floor(delta / 3600)}h ago`;
  const days = Math.floor(delta / 86400);
  return `${days}d ago`;
}

function applyTheme(pref) {
  currentThemePref = THEME_CYCLE.includes(pref) ? pref : "system";
  const isLight =
    currentThemePref === "light" ||
    (currentThemePref === "system" && systemLightQuery.matches);

  appEl.classList.toggle("light", isLight);
  themeBtn.innerHTML = ICONS[currentThemePref];

  const label =
    currentThemePref.charAt(0).toUpperCase() + currentThemePref.slice(1);
  themeBtn.title = `Theme: ${label} (click to cycle)`;
  themeBtn.setAttribute("aria-label", `Theme: ${label}`);
}

systemLightQuery.addEventListener("change", () => {
  if (currentThemePref === "system") {
    applyTheme("system");
  }
});

function isModalOpen() {
  return !modalOverlay.classList.contains("hidden");
}

function openModal({
  title,
  description = "",
  defaultValue = "",
  tagValue = "",
  gameValue = "none",
  confirmText = "Save",
  showInput = true,
  showMeta = false,
  destructive = false,
}) {
  return new Promise((resolve) => {
    modalTitle.textContent = title;
    modalDescription.textContent = description;
    modalDescription.classList.toggle("hidden", !description);
    modalConfirm.textContent = confirmText;
    modalConfirm.classList.toggle("danger", destructive);

    modalFields.classList.toggle("hidden", !showInput);
    modalMetaFields.classList.toggle("hidden", !showMeta);
    modalInput.value = defaultValue;
    modalTagInput.value = tagValue || "";
    modalGameSelect.value = gameValue || "none";
    modalOverlay.classList.remove("hidden");

    if (showInput) {
      modalInput.focus();
      modalInput.select();
    } else if (destructive) {
      modalCancel.focus();
    } else {
      modalConfirm.focus();
    }

    const getResult = () => {
      if (!showInput) return true;
      if (showMeta) {
        return {
          name: modalInput.value.trim(),
          tag: modalTagInput.value.trim(),
          autoLaunchGame: modalGameSelect.value,
        };
      }
      return modalInput.value.trim();
    };

    const onKeyDown = (e) => {
      if (e.key === "Escape") {
        e.preventDefault();
        cleanup(null);
      } else if (e.key === "Enter") {
        if (showInput && (e.target === modalInput || e.target === modalTagInput)) {
          e.preventDefault();
          cleanup(getResult());
        } else if (!showInput && document.activeElement !== modalCancel) {
          e.preventDefault();
          cleanup(true);
        }
      }
    };

    const onOverlayClick = (e) => {
      if (e.target === modalOverlay) cleanup(null);
    };

    const cleanup = (result) => {
      activeModalCancel = null;
      modalOverlay.classList.add("hidden");
      modalConfirm.classList.remove("danger");
      modalConfirm.onclick = null;
      modalCancel.onclick = null;
      modalOverlay.removeEventListener("click", onOverlayClick);
      document.removeEventListener("keydown", onKeyDown);
      resolve(result);
    };

    activeModalCancel = () => cleanup(null);
    document.addEventListener("keydown", onKeyDown);
    modalOverlay.addEventListener("click", onOverlayClick);
    modalConfirm.onclick = () => cleanup(getResult());
    modalCancel.onclick = () => cleanup(null);
  });
}

// --- Legacy localStorage Migration ---

async function migrateLegacyLocalStorage(state) {
  if (didMigrateLegacyPrefs) return false;
  didMigrateLegacyPrefs = true;

  const legacyOrderRaw = localStorage.getItem("accountOrder");
  const legacyTheme = localStorage.getItem("theme");
  if (!legacyOrderRaw && !legacyTheme) return false;

  let changed = false;
  if ((!state.accountOrder || state.accountOrder.length === 0) && legacyOrderRaw) {
    try {
      const legacyOrder = JSON.parse(legacyOrderRaw);
      if (Array.isArray(legacyOrder) && legacyOrder.length > 0) {
        await invoke("set_account_order", { order: legacyOrder });
        changed = true;
      }
    } catch {
      // Ignore malformed legacy data
    }
    localStorage.removeItem("accountOrder");
  }

  if (state.theme === "system" && (legacyTheme === "light" || legacyTheme === "dark")) {
    await invoke("set_theme", { theme: legacyTheme });
    applyTheme(legacyTheme);
    changed = true;
    localStorage.removeItem("theme");
  }

  return changed;
}

// --- Actions ---

async function promptSaveSession() {
  if (isBusy) return;
  const alias = await openModal({ title: "Save Current Session", confirmText: "Save" });
  if (!alias) return;

  try {
    let res = await invoke("save_account", { alias, overwrite: false });
    if (res.status === "exists") {
      const existing = res.existingAlias || res.alias || alias;
      const confirmed = await openModal({
        title: `Overwrite "${existing}"?`,
        description: "This will replace the saved session token for this account.",
        confirmText: "Overwrite",
        showInput: false,
        destructive: true,
      });
      if (!confirmed) return;
      res = await invoke("save_account", { alias: res.alias || alias, overwrite: true });
    }

    if (res.warning) {
      showToast(`Saved '${res.alias}' — ${res.warning}`, { duration: 5000, isWarning: true });
    } else {
      showToast(`Saved '${res.alias}'`);
    }
    await loadAccounts();
  } catch (err) {
    showToast(String(err), { duration: 4000, isWarning: true });
  }
}

async function triggerSwitch(alias) {
  if (isBusy) return;
  setBusy(true);
  try {
    showToast(`Switching to ${alias}...`, { duration: 10000 });
    let res = await invoke("switch_account", { alias, force: false });
    if (res.status === "game_running") {
      setBusy(false);
      const games = (res.games || []).join(", ");
      const confirmed = await openModal({
        title: "Game Currently Running",
        description: `${games} is running. Switching now will force-close it and could cause an AFK or dodge penalty.`,
        confirmText: "Close & Switch",
        showInput: false,
        destructive: true,
      });
      if (!confirmed) {
        showToast("Switch cancelled");
        return;
      }
      setBusy(true);
      showToast(`Closing game & switching to ${alias}...`, { duration: 10000 });
      res = await invoke("switch_account", { alias, force: true });
    }
    showToast(res.message || `Switched to '${alias}'`);
    await loadAccounts();
  } catch (err) {
    showToast(String(err), { duration: 5000, isWarning: true });
  } finally {
    setBusy(false);
  }
}

// --- Account List Rendering ---

function buildSubtitle(account) {
  const parts = [];
  parts.push(account.isActive ? "Active session" : "Click to switch");

  const rel = formatRelativeTime(account.lastUsed);
  if (rel) parts.push(rel);

  const gameShort = GAME_SHORT_LABELS[account.autoLaunchGame];
  if (gameShort) parts.push(`Launches ${gameShort}`);

  return parts.join(" · ");
}

function createAccountCard(account, index) {
  const { alias, isActive, tag, autoLaunchGame } = account;

  const card = document.createElement("div");
  card.className = `account-card${isActive ? " active" : ""}`;
  card.draggable = true;
  card.dataset.alias = alias;
  card.tabIndex = 0;
  card.setAttribute("role", "button");
  card.setAttribute("aria-label", `Switch to ${alias}`);

  card.innerHTML = `
    <span class="drag-handle" title="Drag to reorder" aria-hidden="true">${ICONS.drag}</span>
    <div class="avatar" aria-hidden="true"></div>
    <div class="info">
      <div class="name-row">
        <span class="name"></span>
      </div>
      <span class="tag"></span>
    </div>
    <div class="card-actions">
      <button class="icon-btn edit" title="Edit account" aria-label="Edit account">${ICONS.edit}</button>
      <button class="icon-btn delete" title="Delete account" aria-label="Delete account">${ICONS.close}</button>
    </div>
  `;

  card.querySelector(".avatar").textContent = alias[0].toUpperCase();
  card.querySelector(".name").textContent = alias;

  if (tag) {
    const badge = document.createElement("span");
    badge.className = "meta-badge";
    badge.textContent = tag;
    card.querySelector(".name-row").appendChild(badge);
  }

  const subtitle = card.querySelector(".tag");
  subtitle.textContent = buildSubtitle(account);
  if (index < 9) {
    card.title = `Press ${index + 1} to quick-switch`;
  }

  card.addEventListener("click", () => triggerSwitch(alias));
  card.addEventListener("keydown", (e) => {
    if (e.target === card && (e.key === "Enter" || e.key === " ")) {
      e.preventDefault();
      triggerSwitch(alias);
    }
  });

  card.querySelector(".edit").addEventListener("click", async (e) => {
    e.stopPropagation();
    const result = await openModal({
      title: `Edit "${alias}"`,
      defaultValue: alias,
      tagValue: tag || "",
      gameValue: autoLaunchGame || "none",
      confirmText: "Save",
      showMeta: true,
    });
    if (!result || !result.name) return;

    try {
      const res = await invoke("update_account", {
        oldAlias: alias,
        newAlias: result.name,
        tag: result.tag || null,
        autoLaunchGame: result.autoLaunchGame,
      });
      showToast(res.message || `Updated '${res.alias}'`);
      await loadAccounts();
    } catch (err) {
      showToast(String(err), { duration: 4000, isWarning: true });
    }
  });

  card.querySelector(".delete").addEventListener("click", async (e) => {
    e.stopPropagation();
    const confirmed = await openModal({
      title: `Delete "${alias}"?`,
      description: "This removes the saved session file from your PC. It does not delete your Riot account.",
      confirmText: "Delete",
      showInput: false,
      destructive: true,
    });
    if (!confirmed) return;

    try {
      await invoke("delete_account", { alias });
      await loadAccounts();
    } catch (err) {
      showToast(String(err), { duration: 4000, isWarning: true });
    }
  });

  // Drag-and-drop reordering synced to config.json (and the tray menu)
  card.addEventListener("dragstart", () => {
    draggedAlias = alias;
    card.classList.add("dragging");
  });

  card.addEventListener("dragend", () => {
    card.classList.remove("dragging");
    document.querySelectorAll(".drag-over").forEach((el) => el.classList.remove("drag-over"));
  });

  card.addEventListener("dragover", (e) => {
    e.preventDefault();
    if (draggedAlias && draggedAlias !== alias) {
      card.classList.add("drag-over");
    }
  });

  card.addEventListener("dragleave", () => card.classList.remove("drag-over"));

  card.addEventListener("drop", async (e) => {
    e.preventDefault();
    card.classList.remove("drag-over");
    if (!draggedAlias || draggedAlias === alias) return;

    const order = currentAccounts.map((a) => a.alias);
    const fromIdx = order.indexOf(draggedAlias);
    const toIdx = order.indexOf(alias);
    if (fromIdx === -1 || toIdx === -1) return;

    order.splice(fromIdx, 1);
    order.splice(toIdx, 0, draggedAlias);

    try {
      await invoke("set_account_order", { order });
      await loadAccounts();
    } catch (err) {
      showToast(String(err), { duration: 4000, isWarning: true });
    }
  });

  return card;
}

function renderState(state, { force = false } = {}) {
  applyTheme(state.theme || "system");
  unsavedBanner.classList.toggle("hidden", !state.hasUnsavedSession);

  const signature = JSON.stringify({
    accounts: state.accounts || [],
    hasUnsavedSession: !!state.hasUnsavedSession,
  });

  if (!force && signature === lastStateSignature) {
    // Update relative timestamps in place without rebuilding the DOM
    const subtitleEls = listEl.querySelectorAll(".account-card .tag");
    currentAccounts.forEach((account, idx) => {
      if (subtitleEls[idx]) {
        subtitleEls[idx].textContent = buildSubtitle(account);
      }
    });
    return;
  }

  lastStateSignature = signature;
  currentAccounts = state.accounts || [];
  listEl.innerHTML = "";

  if (currentAccounts.length === 0) {
    const empty = document.createElement("p");
    empty.className = "empty-state";
    empty.textContent = "No saved accounts yet.";
    listEl.appendChild(empty);
    return;
  }

  const fragment = document.createDocumentFragment();
  currentAccounts.forEach((account, index) => {
    fragment.appendChild(createAccountCard(account, index));
  });
  listEl.appendChild(fragment);
}

async function loadAccounts() {
  try {
    let state = await invoke("get_state");
    if (await migrateLegacyLocalStorage(state)) {
      state = await invoke("get_state");
    }
    renderState(state);
  } catch {
    showToast("Failed to load accounts", { duration: 4000, isWarning: true });
  }
}

// --- Event Wiring & Init ---

themeBtn.addEventListener("click", async () => {
  const nextIdx = (THEME_CYCLE.indexOf(currentThemePref) + 1) % THEME_CYCLE.length;
  const nextTheme = THEME_CYCLE[nextIdx];
  applyTheme(nextTheme);
  try {
    await invoke("set_theme", { theme: nextTheme });
  } catch {
    // Keep visual change even if persistence fails
  }
});

folderBtn.addEventListener("click", async () => {
  try {
    await invoke("open_profiles_folder");
  } catch (err) {
    showToast(String(err), { duration: 4000, isWarning: true });
  }
});

addBtn.addEventListener("click", promptSaveSession);
unsavedSaveBtn.addEventListener("click", promptSaveSession);

newLoginBtn.addEventListener("click", async () => {
  if (isBusy) return;
  setBusy(true);
  try {
    showToast("Opening fresh Riot login...", { duration: 10000 });
    let res = await invoke("new_login", { force: false });
    if (res.status === "game_running") {
      setBusy(false);
      const games = (res.games || []).join(", ");
      const confirmed = await openModal({
        title: "Game Currently Running",
        description: `${games} is running. Starting a new login will force-close it and could cause an AFK or dodge penalty.`,
        confirmText: "Close & Continue",
        showInput: false,
        destructive: true,
      });
      if (!confirmed) {
        showToast("New login cancelled");
        return;
      }
      setBusy(true);
      showToast("Closing game & opening fresh login...", { duration: 10000 });
      res = await invoke("new_login", { force: true });
    }
    showToast(res.message || "Ready for new login");
    await loadAccounts();
  } catch (err) {
    showToast(String(err), { duration: 5000, isWarning: true });
  } finally {
    setBusy(false);
  }
});

// Popup-level keyboard shortcuts: Escape closes popup, 1-9 quick-switch
document.addEventListener("keydown", (e) => {
  if (isModalOpen()) return;

  if (e.key === "Escape") {
    e.preventDefault();
    invoke("close_popup");
    return;
  }

  const tag = document.activeElement?.tagName;
  if (tag === "INPUT" || tag === "SELECT" || tag === "TEXTAREA") return;
  if (e.ctrlKey || e.altKey || e.metaKey) return;

  if (e.key >= "1" && e.key <= "9") {
    const idx = Number(e.key) - 1;
    if (idx < currentAccounts.length) {
      e.preventDefault();
      triggerSwitch(currentAccounts[idx].alias);
    }
  }
});

// Sync instantly when the pre-warmed window is shown again
listen("popup-shown", (event) => {
  if (!isBusy) {
    hideToast();
    if (activeModalCancel) activeModalCancel();
  }
  if (event.payload) {
    renderState(event.payload);
  } else {
    loadAccounts();
  }
  replayPopupAnimation();
});

// Hydrate from pre-injected state on initial load (avoids an extra startup IPC call)
if (window.__INITIAL_STATE__) {
  const initialState = window.__INITIAL_STATE__;
  delete window.__INITIAL_STATE__;
  renderState(initialState, { force: true });
  migrateLegacyLocalStorage(initialState).then((changed) => {
    if (changed) loadAccounts();
  });
} else {
  applyTheme("system");
  loadAccounts();
}
