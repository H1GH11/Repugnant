const { invoke } = window.__TAURI__.core;

const appEl = document.querySelector(".app");
const listEl = document.getElementById("account-list");
const addBtn = document.getElementById("add-btn");
const newLoginBtn = document.getElementById("new-login-btn");
const themeBtn = document.getElementById("theme-toggle");
const toastEl = document.getElementById("toast");

const modalOverlay = document.getElementById("modal-overlay");
const modalTitle = document.getElementById("modal-title");
const modalInput = document.getElementById("modal-input");
const modalCancel = document.getElementById("modal-cancel");
const modalConfirm = document.getElementById("modal-confirm");

let toastTimer;
let draggedAlias = null;

// --- UI Helpers ---

function showToast(msg, { duration = 2500, isWarning = false } = {}) {
  toastEl.textContent = msg;
  toastEl.classList.toggle("warning", isWarning);
  toastEl.classList.remove("hidden");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => toastEl.classList.add("hidden"), duration);
}

function applyTheme(theme) {
  const isLight = theme === "light";
  appEl.classList.toggle("light", isLight);
  themeBtn.textContent = isLight ? "☾" : "☀";
  localStorage.setItem("theme", theme);
}

function openModal({
  title,
  defaultValue = "",
  confirmText = "Save",
  showInput = true,
  destructive = false,
}) {
  return new Promise((resolve) => {
    modalTitle.textContent = title;
    modalConfirm.textContent = confirmText;
    modalConfirm.classList.toggle("danger", destructive);
    modalInput.value = defaultValue;
    modalInput.classList.toggle("hidden", !showInput);
    modalOverlay.classList.remove("hidden");

    if (showInput) {
      modalInput.focus();
      modalInput.select();
    } else if (destructive) {
      modalCancel.focus();
    } else {
      modalConfirm.focus();
    }

    const onKeyDown = (e) => {
      if (e.key === "Escape") {
        e.preventDefault();
        cleanup(null);
      } else if (e.key === "Enter") {
        if (showInput && e.target === modalInput) {
          e.preventDefault();
          cleanup(modalInput.value.trim());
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
      modalOverlay.classList.add("hidden");
      modalConfirm.classList.remove("danger");
      modalConfirm.onclick = null;
      modalCancel.onclick = null;
      modalOverlay.removeEventListener("click", onOverlayClick);
      document.removeEventListener("keydown", onKeyDown);
      resolve(result);
    };

    document.addEventListener("keydown", onKeyDown);
    modalOverlay.addEventListener("click", onOverlayClick);
    modalConfirm.onclick = () => cleanup(showInput ? modalInput.value.trim() : true);
    modalCancel.onclick = () => cleanup(null);
  });
}

// --- Card Order Persistence ---

function getSavedOrder() {
  try {
    return JSON.parse(localStorage.getItem("accountOrder") || "[]");
  } catch {
    return [];
  }
}

function saveOrder(order) {
  localStorage.setItem("accountOrder", JSON.stringify(order));
}

// --- Account List Rendering ---

function createAccountCard(alias, isActive) {
  const card = document.createElement("div");
  card.className = `account-card${isActive ? " active" : ""}`;
  card.draggable = true;
  card.dataset.alias = alias;

  card.innerHTML = `
    <span class="drag-handle" title="Drag to reorder">⋮⋮</span>
    <div class="avatar"></div>
    <div class="info">
      <span class="name"></span>
      <span class="tag"></span>
    </div>
    <div class="card-actions">
      <button class="icon-btn rename" title="Rename">✎</button>
      <button class="icon-btn delete" title="Delete">✕</button>
    </div>
  `;

  card.querySelector(".avatar").textContent = alias[0].toUpperCase();
  card.querySelector(".name").textContent = alias;
  card.querySelector(".tag").textContent = isActive ? "Active session" : "Click to switch";

  card.addEventListener("click", async () => {
    try {
      showToast(`Switching to ${alias}...`);
      await invoke("switch_account", { alias });
      await loadAccounts();
    } catch (err) {
      showToast(String(err));
    }
  });

  card.querySelector(".rename").addEventListener("click", async (e) => {
    e.stopPropagation();
    const newAlias = await openModal({
      title: `Rename "${alias}"`,
      defaultValue: alias,
      confirmText: "Rename",
    });
    if (!newAlias || newAlias === alias) return;

    try {
      const res = await invoke("rename_account", { oldAlias: alias, newAlias });
      const savedAlias = res.alias || newAlias;
      saveOrder(getSavedOrder().map((item) => (item === alias ? savedAlias : item)));
      await loadAccounts();
    } catch (err) {
      showToast(String(err));
    }
  });

  card.querySelector(".delete").addEventListener("click", async (e) => {
    e.stopPropagation();
    const confirmed = await openModal({
      title: `Delete "${alias}"?`,
      confirmText: "Delete",
      showInput: false,
      destructive: true,
    });
    if (!confirmed) return;

    try {
      await invoke("delete_account", { alias });
      await loadAccounts();
    } catch (err) {
      showToast(String(err));
    }
  });

  // Drag-and-drop reordering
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

  card.addEventListener("drop", (e) => {
    e.preventDefault();
    card.classList.remove("drag-over");
    if (!draggedAlias || draggedAlias === alias) return;

    const order = getSavedOrder();
    const fromIdx = order.indexOf(draggedAlias);
    const toIdx = order.indexOf(alias);
    if (fromIdx === -1 || toIdx === -1) return;

    order.splice(fromIdx, 1);
    order.splice(toIdx, 0, draggedAlias);
    saveOrder(order);
    loadAccounts();
  });

  return card;
}

async function loadAccounts() {
  try {
    const [accounts, activeAccount] = await Promise.all([
      invoke("list_accounts"),
      invoke("get_active_account"),
    ]);

    const savedOrder = getSavedOrder();
    accounts.sort((a, b) => {
      const idxA = savedOrder.indexOf(a);
      const idxB = savedOrder.indexOf(b);
      if (idxA === -1 && idxB === -1) return a.localeCompare(b);
      if (idxA === -1) return 1;
      if (idxB === -1) return -1;
      return idxA - idxB;
    });

    saveOrder(accounts);
    listEl.innerHTML = "";

    if (accounts.length === 0) {
      listEl.innerHTML = `<p style="color:var(--text-muted);font-size:13px;text-align:center;margin-top:20px;">No saved accounts yet.</p>`;
      return;
    }

    const fragment = document.createDocumentFragment();
    accounts.forEach((alias) => {
      fragment.appendChild(createAccountCard(alias, alias === activeAccount));
    });
    listEl.appendChild(fragment);
  } catch {
    showToast("Failed to load accounts");
  }
}

// --- Event Wiring & Init ---

applyTheme(localStorage.getItem("theme") || "dark");

themeBtn.addEventListener("click", () => {
  applyTheme(appEl.classList.contains("light") ? "dark" : "light");
});

addBtn.addEventListener("click", async () => {
  const alias = await openModal({ title: "Save Current Session", confirmText: "Save" });
  if (!alias) return;

  try {
    let res = await invoke("save_account", { alias, overwrite: false });
    if (res.status === "exists") {
      const existing = res.existingAlias || res.alias || alias;
      const confirmed = await openModal({
        title: `Overwrite "${existing}"?`,
        confirmText: "Overwrite",
        showInput: false,
        destructive: true,
      });
      if (!confirmed) return;
      res = await invoke("save_account", { alias: res.alias || alias, overwrite: true });
      if (existing !== res.alias) {
        saveOrder(getSavedOrder().map((item) => (item === existing ? res.alias : item)));
      }
    }

    if (res.warning) {
      showToast(`Saved '${res.alias}' — ${res.warning}`, { duration: 5000, isWarning: true });
    } else {
      showToast(`Saved '${res.alias}'`);
    }
    await loadAccounts();
  } catch (err) {
    showToast(String(err));
  }
});

newLoginBtn.addEventListener("click", async () => {
  try {
    showToast("Opening fresh Riot login...");
    await invoke("new_login");
    await loadAccounts();
  } catch (err) {
    showToast(String(err));
  }
});

loadAccounts();