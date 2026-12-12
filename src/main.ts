import { invoke } from "@tauri-apps/api/core";

interface Settings {
  remote: string;
  mount_point: string;
  cache_max_size: string;
  bwlimit: string;
  auto_mount: boolean;
  offline_paths: string[];
}

interface PinStatus {
  running: boolean;
  current: string | null;
  files: number;
  bytes: number;
  last_completed: number | null;
}

const $ = (id: string) => document.getElementById(id)!;

let mounted = false;

function fmtBytes(n: number): string {
  if (!n || n < 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1024 && i < units.length - 1) { n /= 1024; i++; }
  return `${n.toFixed(n >= 100 || i === 0 ? 0 : 1)} ${units[i]}`;
}

function setStatus(cls: string, title: string, sub = "") {
  const icon = $("status-icon");
  icon.className = `status-icon ${cls}`;
  $("status-title").textContent = title;
  $("status-sub").textContent = sub;
}

async function refreshStatus() {
  const status = await invoke<{ mounted: boolean; mountPoint: string | null }>("get_status");
  mounted = status.mounted;
  const btn = $("btn-toggle-mount");
  btn.textContent = mounted ? "Disconnect" : "Connect";

  if (!mounted) {
    setStatus("off", "Not connected", "Google Drive is not mounted");
    renderActivity([]);
    return;
  }

  try {
    const stats = await invoke<any>("get_stats");
    const pin = await invoke<PinStatus>("get_pin_status").catch(() => null);
    const transferring: any[] = stats.transferring ?? [];
    if (transferring.length > 0) {
      setStatus("busy", "Syncing…", `${transferring.length} file(s) · ${fmtBytes(stats.speed ?? 0)}/s`);
    } else if (pin?.running) {
      const cur = pin.current ? pin.current.split("/").pop() : "";
      setStatus("busy", "Making files available offline…", `${pin.files} files · ${fmtBytes(pin.bytes)} · ${cur}`);
    } else {
      setStatus("ok", "Everything is up to date", status.mountPoint ?? "");
    }
    renderActivity(transferring);
  } catch {
    setStatus("err", "Connected (stats unavailable)", status.mountPoint ?? "");
  }
}

function renderActivity(transferring: any[]) {
  const list = $("activity-list");
  if (transferring.length === 0) {
    list.innerHTML = `<li class="muted empty">No recent activity</li>`;
    return;
  }
  list.innerHTML = transferring
    .map((t) => {
      const pct = t.percentage != null ? `${t.percentage}%` : "";
      return `<li><span class="name">${escapeHtml(t.name ?? "?")}</span><span class="pct">${pct}</span></li>`;
    })
    .join("");
}

function escapeHtml(s: string): string {
  return s.replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);
}

async function refreshStorage() {
  try {
    const about = await invoke<any>("get_about");
    const used = about.used ?? 0;
    const total = about.total ?? 0;
    if (total > 0) {
      ($("storage-fill") as HTMLElement).style.width = `${Math.min(100, (used / total) * 100)}%`;
      $("storage-text").textContent = `${fmtBytes(used)} of ${fmtBytes(total)} used`;
    } else {
      $("storage-text").textContent = `${fmtBytes(used)} used`;
    }
  } catch {
    $("storage-text").textContent = "Storage info unavailable";
  }
}

async function toggleMount() {
  const btn = $("btn-toggle-mount") as HTMLButtonElement;
  btn.disabled = true;
  btn.textContent = "…";
  try {
    if (mounted) {
      await invoke("unmount");
    } else {
      setStatus("busy", "Connecting…");
      await invoke("mount");
    }
  } catch (e) {
    setStatus("err", "Error", String(e));
  } finally {
    btn.disabled = false;
    await refreshStatus();
  }
}

// --- Offline folder tree ---

let offlinePaths = new Set<string>();

function hasCheckedAncestor(path: string): boolean {
  let p = path;
  while (p.includes("/")) {
    p = p.substring(0, p.lastIndexOf("/"));
    if (offlinePaths.has(p)) return true;
  }
  return false;
}

async function loadTreeLevel(path: string, container: HTMLElement) {
  container.innerHTML = `<span class="muted">Loading…</span>`;
  let dirs: { name: string; path: string }[];
  try {
    dirs = await invoke<{ name: string; path: string }[]>("list_dirs", { path });
  } catch (e) {
    container.innerHTML = `<span class="muted">Error: ${escapeHtml(String(e))}</span>`;
    return;
  }
  if (dirs.length === 0) {
    container.innerHTML = `<span class="muted small">No subfolders</span>`;
    return;
  }
  const ul = document.createElement("ul");
  for (const d of dirs) {
    const li = document.createElement("li");
    const row = document.createElement("div");
    row.className = "folder-row";

    const twisty = document.createElement("span");
    twisty.className = "twisty";
    twisty.textContent = "▸";
    let childBox: HTMLElement | null = null;
    twisty.addEventListener("click", async () => {
      if (childBox) {
        const open = childBox.style.display !== "none";
        childBox.style.display = open ? "none" : "";
        twisty.textContent = open ? "▸" : "▾";
        return;
      }
      twisty.textContent = "▾";
      childBox = document.createElement("div");
      li.appendChild(childBox);
      await loadTreeLevel(d.path, childBox);
    });

    const cb = document.createElement("input");
    cb.type = "checkbox";
    const inherited = hasCheckedAncestor(d.path);
    cb.checked = offlinePaths.has(d.path) || inherited;
    cb.disabled = inherited;
    cb.title = inherited ? "Included via a parent folder" : "";
    cb.addEventListener("change", () => {
      if (cb.checked) {
        // Drop now-redundant descendants of the newly checked folder.
        for (const p of [...offlinePaths]) {
          if (p.startsWith(d.path + "/")) offlinePaths.delete(p);
        }
        offlinePaths.add(d.path);
      } else {
        offlinePaths.delete(d.path);
      }
      // Re-render checkboxes below this node to reflect inheritance.
      if (childBox) loadTreeLevel(d.path, childBox);
    });

    const name = document.createElement("span");
    name.className = "fname";
    name.textContent = d.name;

    row.append(twisty, cb, name);
    li.prepend(row);
    ul.appendChild(li);
  }
  container.innerHTML = "";
  container.appendChild(ul);
}

// --- Add Google account ---

interface AuthStatus {
  running: boolean;
  url: string | null;
  done: boolean;
  error: string | null;
  remote: string | null;
}

let authPoll: number | null = null;

function stopAuthPoll() {
  if (authPoll !== null) {
    clearInterval(authPoll);
    authPoll = null;
  }
}

async function startAddAccount() {
  const name = ($("new-account-name") as HTMLInputElement).value.trim();
  const msg = $("auth-msg");
  if (!name) {
    msg.textContent = "Pick a name for the account first.";
    return;
  }
  try {
    await invoke("start_add_account", { name });
  } catch (e) {
    msg.textContent = String(e);
    return;
  }
  msg.textContent = "Opening your browser — sign in to Google there…";
  authPoll = window.setInterval(async () => {
    const st = await invoke<AuthStatus>("get_auth_status");
    if (st.running) {
      if (st.url) {
        msg.innerHTML =
          `Waiting for you to finish signing in in your browser. ` +
          `If it didn't open, <a href="#" id="auth-link">click here</a>.`;
        document.getElementById("auth-link")?.addEventListener("click", (ev) => {
          ev.preventDefault();
          invoke("open_url", { url: st.url });
        });
      }
      return;
    }
    stopAuthPoll();
    if (st.done && st.remote) {
      msg.textContent = "Account added!";
      await refreshRemoteSelect(st.remote);
      window.setTimeout(() => $("add-account-box").classList.add("hidden"), 1200);
    } else {
      msg.textContent = st.error ?? "Sign-in failed.";
    }
  }, 1000);
}

async function refreshRemoteSelect(selected?: string) {
  const remotes = await invoke<string[]>("list_remotes").catch(() => [] as string[]);
  const sel = $("set-remote") as HTMLSelectElement;
  const prev = selected ?? sel.value;
  sel.innerHTML = remotes.map((r) => `<option value="${r}">${r.replace(/:$/, "")}</option>`).join("");
  if (remotes.includes(prev)) sel.value = prev;
}

// --- Settings view ---

async function openSettings() {
  const settings = await invoke<Settings>("get_settings");
  await refreshRemoteSelect(settings.remote || undefined);
  ($("set-mount-point") as HTMLInputElement).value = settings.mount_point;
  ($("set-cache") as HTMLInputElement).value = settings.cache_max_size;
  ($("set-bwlimit") as HTMLInputElement).value = settings.bwlimit;
  ($("set-automount") as HTMLInputElement).checked = settings.auto_mount;
  $("settings-msg").textContent = "";
  $("add-account-box").classList.add("hidden");
  $("del-account-box").classList.add("hidden");
  $("view-home").classList.add("hidden");
  $("view-settings").classList.remove("hidden");
  offlinePaths = new Set(settings.offline_paths ?? []);
  loadTreeLevel("", $("folder-tree"));
}

function closeSettings() {
  $("view-settings").classList.add("hidden");
  $("view-home").classList.remove("hidden");
}

async function saveSettings() {
  const settings: Settings = {
    remote: ($("set-remote") as HTMLSelectElement).value,
    mount_point: ($("set-mount-point") as HTMLInputElement).value.trim(),
    cache_max_size: ($("set-cache") as HTMLInputElement).value.trim() || "10G",
    bwlimit: ($("set-bwlimit") as HTMLInputElement).value.trim(),
    auto_mount: ($("set-automount") as HTMLInputElement).checked,
    offline_paths: [...offlinePaths].sort(),
  };
  try {
    await invoke("save_settings", { settings });
    $("settings-msg").textContent = mounted
      ? "Saved. Reconnect to apply mount changes."
      : "Saved.";
    refreshStorage();
  } catch (e) {
    $("settings-msg").textContent = `Error: ${e}`;
  }
}

window.addEventListener("DOMContentLoaded", async () => {
  invoke("check_rclone").catch(() => $("rclone-warning").classList.remove("hidden"));
  $("btn-toggle-mount").addEventListener("click", toggleMount);
  $("btn-folder").addEventListener("click", () => invoke("open_folder"));
  $("btn-settings").addEventListener("click", openSettings);
  $("btn-back").addEventListener("click", closeSettings);
  $("btn-save").addEventListener("click", saveSettings);
  $("btn-add-account").addEventListener("click", () => {
    $("del-account-box").classList.add("hidden");
    $("add-account-box").classList.toggle("hidden");
    $("auth-msg").textContent = "";
  });
  $("btn-auth-start").addEventListener("click", startAddAccount);
  $("btn-del-account").addEventListener("click", () => {
    const remote = ($("set-remote") as HTMLSelectElement).value;
    if (!remote) return;
    $("add-account-box").classList.add("hidden");
    if (!$("del-account-box").classList.contains("hidden")) {
      $("del-account-box").classList.add("hidden");
      return;
    }
    $("del-msg").textContent =
      `Remove "${remote.replace(/:$/, "")}" from this computer? ` +
      `Your files in Google Drive are NOT deleted — this only signs this computer out ` +
      `and removes the local offline copies.`;
    $("del-account-box").classList.remove("hidden");
  });
  $("btn-del-cancel").addEventListener("click", () => $("del-account-box").classList.add("hidden"));
  $("btn-del-confirm").addEventListener("click", async () => {
    const remote = ($("set-remote") as HTMLSelectElement).value;
    const btn = $("btn-del-confirm") as HTMLButtonElement;
    btn.disabled = true;
    try {
      await invoke("delete_account", { remote });
      $("del-account-box").classList.add("hidden");
      await refreshRemoteSelect();
      await refreshStatus();
      $("settings-msg").textContent = "Account removed.";
    } catch (e) {
      $("del-msg").textContent = `Error: ${e}`;
    } finally {
      btn.disabled = false;
    }
  });
  $("btn-auth-cancel").addEventListener("click", async () => {
    stopAuthPoll();
    await invoke("cancel_add_account");
    $("add-account-box").classList.add("hidden");
  });

  // First run: no remote chosen yet → send the user to settings.
  const settings = await invoke<Settings>("get_settings");
  if (!settings.remote) {
    const remotes = await invoke<string[]>("list_remotes").catch(() => []);
    if (remotes.length === 1) {
      await invoke("save_settings", { settings: { ...settings, remote: remotes[0] } });
    } else {
      openSettings();
    }
  }

  await refreshStatus();
  refreshStorage();
  setInterval(refreshStatus, 2000);
  setInterval(refreshStorage, 60000);
});
