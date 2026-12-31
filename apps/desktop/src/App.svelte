<script lang="ts">
  import { listen } from "@tauri-apps/api/event";
  import { openPath, openUrl } from "@tauri-apps/plugin-opener";
  import {
    ArrowUpCircle,
    Ban,
    ChevronDown,
    CircleAlert,
    Download,
    CirclePower,
    LoaderCircle,
    CircleStop,
    Monitor,
    Moon,
    Play,
    Plus,
    RotateCw,
    Search,
    Server,
    Settings2,
    Sun,
    TriangleAlert,
  } from "@lucide/svelte";
  import { api, appUrl, busyPhase, config, connection, desktop, formatDuration, isActive, mainPort, samePath, stateText, taskFailed, type AppUpdate, type AppView, type Connection } from "./lib/api";
  import { cycleTheme, applyTheme, theme } from "./lib/theme.svelte";
  import { languages, locale, setLocale, t, type Key } from "./lib/i18n/index.svelte";
  import { prefs, rememberSelection, setTray, syncGitWatch, syncTrayText, toggleSection } from "./lib/prefs.svelte";
  import { codeState, stepKeys } from "./lib/codeState";
  import { shownUpdate } from "./lib/updateState";
  import StatusDot from "./lib/StatusDot.svelte";
  import Overview from "./lib/Overview.svelte";
  import LogPanel from "./lib/LogPanel.svelte";
  import EnvEditor from "./lib/EnvEditor.svelte";
  import SettingsTab from "./lib/SettingsTab.svelte";
  import AddAppDialog from "./lib/AddAppDialog.svelte";
  import AgentDialog from "./lib/AgentDialog.svelte";
  import PreferencesDialog from "./lib/PreferencesDialog.svelte";
  import TasksTab from "./lib/TasksTab.svelte";
  import UpdateDialog from "./lib/UpdateDialog.svelte";
  import { checkForUpdates, scheduleUpdateChecks, updates } from "./lib/updates.svelte";
  import { keyOf } from "./lib/keys";
  import EventsTab from "./lib/EventsTab.svelte";
  import CommandPalette, { type Command } from "./lib/CommandPalette.svelte";

  type Tab = "overview" | "logs" | "tasks" | "environment" | "settings" | "events";
  const tabs: Tab[] = ["overview", "logs", "tasks", "environment", "settings", "events"];
  const tabLabel = (tab: Tab) => t(`tab.${tab}`);

  let conn = $state<Connection | null>(null);
  let apps = $state<AppView[]>([]);
  /** Apps printing errors while a coding agent still works in their folder. Their errors wait. */
  let waiting = $state<string[]>([]);
  const showsIssue = (a: AppView) => !!a.issue && !waiting.includes(a.id);
  /** Commits to pull per app folder, from the last Git fetch. */
  let behind = $state<Record<string, number>>({});
  // While a task runs (a build, an update step), the app is busy, not behind.
  const behindOf = (a: AppView) => (a.task?.running ? 0 : (behind[a.cwd] ?? 0));
  /** The shell's last update per app. Between two steps of an update the agent reports no task. */
  let updating = $state<Record<string, AppUpdate>>({});
  /** Work beside the app: a task, or an update. Shown next to its state, so a running app that is being built says both. */
  function workOf(a: AppView): { text: string; since: number } | null {
    const c = codeState({ app: a, git: null, progress: shownUpdate(a, updating[a.id] ?? null, true), now });
    // Starting, stopping and restarting are the app's state already.
    if (a.disabled || c.kind !== "busy" || ["stop", "start", "restart"].includes(c.step)) return null;
    return { text: stepKeys[c.step] ? t(stepKeys[c.step]) : t("overview.runningTask", { task: c.task ?? "" }), since: c.since };
  }
  $effect(() => {
    let live = true;
    let stop: (() => void) | undefined;
    listen<AppUpdate>("app-update", (e) => live && (updating[e.payload.id] = e.payload)).then((un) => (live ? (stop = un) : un()));
    return () => {
      live = false;
      stop?.();
    };
  });
  let selectedId = $state<string | null>(null);
  let tab = $state<Tab>(tabs.includes(prefs.lastTab as Tab) ? (prefs.lastTab as Tab) : "overview");
  let agentError = $state("");
  /** Something about the agent itself to tell: another version than this window, or saved apps it could not load. */
  let agentNote = $state("");
  /** The last failed action, and the app it was for: shown under that app only. */
  let actionError = $state<{ id: string; text: string } | null>(null);
  /** The action in flight per app: "start", "stop", "restart" or another change. Other apps stay usable. */
  let acting = $state<Record<string, string>>({});
  let adding = $state(false);
  /** Folder to add, from the Explorer menu. */
  let addFolder = $state<string | undefined>();
  let palette = $state(false);
  let agentOpen = $state(false);
  let prefsOpen = $state(false);
  let updateOpen = $state(false);

  $effect(() => scheduleUpdateChecks());
  let loaded = $state(false);
  let now = $state(Date.now());

  const selected = $derived(apps.find((a) => a.id === selectedId) ?? null);
  const busy = $derived(!!selected && !!acting[selected.id]);
  const selectedWork = $derived(selected && workOf(selected));

  // The Environment, Settings and Tasks tabs hold edits until saved. Leaving them with edits asks first.
  let dirty = $state(false);
  /** A move away from unsaved edits, held until the user decides. */
  let leaving = $state<(() => void) | null>(null);
  function leave(go: () => void) {
    if (dirty) leaving = go;
    else go();
  }
  function discardAndLeave() {
    const go = leaving;
    leaving = null;
    dirty = false;
    go?.();
  }
  $effect(() => {
    // Saved or discarded in the tab itself: nothing is left to ask about.
    if (!dirty) leaving = null;
  });

  // A failed task is news until its app's Tasks tab was opened. Remembered, so tasks that
  // failed days ago are not news again every time the window opens.
  const SEEN_KEY = "keeprun.taskSeen";
  let taskSeen = $state<Record<string, number>>(readSeen());
  function readSeen(): Record<string, number> {
    try {
      return JSON.parse(localStorage.getItem(SEEN_KEY) ?? "{}") ?? {};
    } catch {
      return {};
    }
  }
  const taskNews = (a: AppView) => taskFailed(a) && taskSeen[a.id] !== a.task?.started_at;
  const taskName = (a: AppView) => a.task?.name ?? a.task?.command ?? "";
  $effect(() => {
    const run = tab === "tasks" ? selected?.task : null;
    if (!run || !selected || run.running || taskSeen[selected.id] === run.started_at) return;
    taskSeen[selected.id] = run.started_at;
    try {
      localStorage.setItem(SEEN_KEY, JSON.stringify(taskSeen));
    } catch {
      // Storage is full or off: the mark comes back on the next open.
    }
  });

  // Sidebar: running, off and disabled apps in separate sections. Inside a section, apps are
  // grouped by first tag (untagged first), then sorted by name.
  type SectionId = "running" | "off" | "disabled";
  const sectionOf = (a: AppView): SectionId => (a.disabled ? "disabled" : isActive(a.state) ? "running" : "off");

  function byTag(list: AppView[]): [string, AppView[]][] {
    const map = new Map<string, AppView[]>();
    for (const a of [...list].sort((x, y) => x.name.localeCompare(y.name, locale.lang.code))) {
      const g = a.tags[0] ?? "";
      if (!map.has(g)) map.set(g, []);
      map.get(g)!.push(a);
    }
    return [...map.entries()].sort(([a], [b]) => (a === "" ? -1 : b === "" ? 1 : a.localeCompare(b, locale.lang.code)));
  }

  const sections = $derived(
    (["running", "off", "disabled"] as SectionId[])
      .map((id) => {
        const list = apps.filter((a) => sectionOf(a) === id);
        return { id, count: list.length, groups: byTag(list) };
      })
      // An empty Disabled section is noise. Running and Off always show, so apps have a place to move to.
      .filter((s) => s.id !== "disabled" || s.count > 0),
  );
  const ordered = $derived(
    sections.flatMap((s) => (prefs.collapsed.includes(s.id) ? [] : s.groups.flatMap(([, list]) => list))),
  );
  const sectionLabel: Record<SectionId, Key> = { running: "sidebar.running", off: "sidebar.off", disabled: "sidebar.disabled" };
  const sectionEmpty: Partial<Record<SectionId, Key>> = { running: "sidebar.noneRunning", off: "sidebar.noneOff" };

  /** Polls failed in a row. One failure keeps the last state on screen; the next one says so. */
  let failures = 0;
  async function refresh() {
    try {
      conn = await connection();
      apps = await api.list();
      failures = 0;
      agentError = "";
      if (!selectedId || !apps.some((a) => a.id === selectedId)) {
        // Open the app the user looked at last, as long as it still exists.
        const last = prefs.lastApp && apps.some((a) => a.id === prefs.lastApp) ? prefs.lastApp : null;
        selectedId = last ?? ordered[0]?.id ?? apps[0]?.id ?? null;
      }
    } catch (e) {
      failures += 1;
      if (!loaded || failures > 1) agentError = (e as Error).message;
    } finally {
      loaded = true;
    }
  }

  /** Things the app list cannot say: the agent is another version, or it could not load a saved app. */
  async function checkAgent() {
    try {
      const [health, c] = [await api.health(), await connection()];
      const notes: string[] = [];
      if (health.version !== c.version) notes.push(t("error.agentVersion", { agent: health.version, desktop: c.version }));
      // Older agents have no such list.
      const ids = await api.unreadable().catch(() => [] as string[]);
      if (ids.length) notes.push(t("error.unreadableApps", { ids: ids.join(", ") }));
      agentNote = notes.join(" ");
    } catch {
      // Not reachable: the banner above says so.
    }
  }
  $effect(() => {
    locale.lang;
    checkAgent();
    const every = setInterval(checkAgent, 60_000);
    return () => clearInterval(every);
  });

  $effect(() => {
    const pollWaiting = () => {
      desktop
        .agentWaiting()
        .then((ids) => (waiting = ids))
        .catch(() => {});
      desktop
        .gitBehind()
        .then((b) => (behind = b))
        .catch(() => {});
    };
    refresh();
    pollWaiting();
    const poll = setInterval(() => {
      refresh();
      pollWaiting();
    }, config.pollMs);
    const tick = setInterval(() => (now = Date.now()), 1000);
    return () => {
      clearInterval(poll);
      clearInterval(tick);
    };
  });

  // Explorer "Open with Keeprun": run the app in that folder, or add it if it is new.
  async function openFolder(path: string) {
    await refresh();
    const app = apps.find((a) => samePath(a.cwd, path));
    if (!app) {
      palette = agentOpen = updateOpen = prefsOpen = false;
      addFolder = path;
      adding = true;
      return;
    }
    select(app.id, "logs");
    // A disabled app shows its notice instead. A running one is already where it should be.
    if (!app.disabled && !isActive(app.state)) await start(app.id);
  }

  $effect(() => {
    let stop: (() => void) | undefined;
    let closed = false;
    listen<string>("open-folder", (e) => openFolder(e.payload)).then((un) => (closed ? un() : (stop = un)));
    desktop
      .takeLaunchFolder()
      .then((path) => {
        if (path) openFolder(path);
      })
      .catch(() => {});
    return () => {
      closed = true;
      stop?.();
    };
  });

  // Remember the selection once apps loaded, so a failed first load does not forget it.
  $effect(() => {
    if (loaded && selectedId) rememberSelection(selectedId, tab);
  });

  // The shell draws the notification area icon. Give it the setting and translated text.
  $effect(() => setTray(prefs.tray));
  $effect(() => {
    locale.lang;
    syncTrayText(apps.length);
  });
  // Background Git checks run in the shell, also while the window is closed.
  $effect(() => {
    locale.lang;
    prefs.gitFetchMinutes;
    prefs.gitNotify;
    syncGitWatch();
  });

  /** One action per app at a time. A slow stop of one app leaves the others usable. */
  async function run(id: string, what: string, fn: () => Promise<unknown>) {
    if (acting[id]) return;
    acting[id] = what;
    if (actionError?.id === id) actionError = null;
    try {
      await fn();
    } catch (e) {
      actionError = { id, text: (e as Error).message };
    } finally {
      delete acting[id];
      await refresh();
    }
  }

  const start = (id: string) => run(id, "start", () => api.start(id));
  const stop = (id: string) => run(id, "stop", () => api.stop(id));
  const restart = (id: string) => run(id, "restart", () => api.restart(id));
  const disable = (a: AppView) =>
    run(a.id, "disable", async () => {
      if (isActive(a.state)) await api.stop(a.id);
      await api.update(a.id, { disabled: true });
    });
  const enable = (id: string) => run(id, "enable", () => api.update(id, { disabled: false }));

  function select(id: string, to?: Tab) {
    if (id === selectedId && (!to || to === tab)) return;
    leave(() => {
      selectedId = id;
      if (to) tab = to;
    });
  }
  const openTab = (to: Tab) => to !== tab && leave(() => (tab = to));

  function onKey(e: KeyboardEvent) {
    const k = keyOf(e);
    // The window is a web page: a reload would drop unsaved edits and start the view over.
    if (k === "f5" || (e.ctrlKey && k === "r")) e.preventDefault();
    if (adding || palette || agentOpen || updateOpen || prefsOpen) return;
    if (e.ctrlKey && k === "k") {
      e.preventDefault();
      palette = true;
      return;
    }
    if (e.ctrlKey && k === "n") {
      e.preventDefault();
      adding = true;
      return;
    }
    if (e.ctrlKey && k >= "1" && k <= String(tabs.length)) {
      e.preventDefault();
      openTab(tabs[Number(k) - 1]);
      return;
    }
    if (e.altKey && (e.key === "ArrowDown" || e.key === "ArrowUp")) {
      e.preventDefault();
      const i = ordered.findIndex((a) => a.id === selectedId);
      const next = ordered[Math.max(0, Math.min(ordered.length - 1, i + (e.key === "ArrowDown" ? 1 : -1)))];
      if (next) select(next.id);
      return;
    }
    if (!selected || busy || selected.disabled) return;
    // While typing, Ctrl+Enter means "run this" or a new line to most people, never "stop the app".
    const el = e.target as HTMLElement | null;
    if (el && (el.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(el.tagName))) return;
    if (e.ctrlKey && e.key === "Enter") {
      e.preventDefault();
      isActive(selected.state) ? stop(selected.id) : start(selected.id);
    } else if (e.ctrlKey && e.shiftKey && k === "r") {
      e.preventDefault();
      if (isActive(selected.state)) restart(selected.id);
    }
  }

  const commands = $derived.by<Command[]>(() => {
    const out: Command[] = [];
    if (selected) {
      const s = selected;
      const name = s.name;
      if (s.disabled) {
        out.push({ id: "enable", group: name, label: t("cmd.enable", { name }), run: () => enable(s.id) });
      } else if (isActive(s.state)) {
        out.push({ id: "stop", group: name, label: t("cmd.stop", { name }), hint: "Ctrl+Enter", run: () => stop(s.id) });
        out.push({ id: "restart", group: name, label: t("cmd.restart", { name }), hint: "Ctrl+Shift+R", run: () => restart(s.id) });
      } else {
        out.push({ id: "start", group: name, label: t("cmd.start", { name }), hint: "Ctrl+Enter", run: () => start(s.id) });
      }
      if (!s.disabled) out.push({ id: "disable", group: name, label: t("cmd.disable", { name }), run: () => disable(s) });
      tabs.forEach((tb, i) =>
        out.push({ id: `tab-${tb}`, group: name, label: t("cmd.openTab", { tab: tabLabel(tb) }), hint: `Ctrl+${i + 1}`, run: () => openTab(tb) }),
      );
      if (!s.task?.running) {
        for (const task of s.tasks) {
          out.push({
            id: `task-${task.name}`,
            group: name,
            label: t("cmd.runTask", { name: task.name }),
            run: () => run(s.id, "task", () => api.runTask(s.id, { name: task.name })).then(() => openTab("tasks")),
          });
        }
      }
      const url = appUrl(s);
      if (url) out.push({ id: "url", group: name, label: t("cmd.openUrl", { url }), run: () => openUrl(url) });
      out.push({ id: "folder", group: name, label: t("cmd.openFolder"), run: () => openPath(s.cwd) });
    }
    const appsGroup = t("palette.groupApps");
    for (const a of ordered) {
      const state = a.disabled ? t("state.disabled") : stateText(a.state);
      out.push({ id: `go-${a.id}`, group: appsGroup, label: `${a.name}  (${state})`, run: () => select(a.id) });
      out.push({ id: `logs-${a.id}`, group: appsGroup, label: t("cmd.appLogs", { name: a.name }), run: () => select(a.id, "logs") });
    }
    const general = t("palette.groupGeneral");
    out.push({ id: "add", group: general, label: t("cmd.add"), hint: "Ctrl+N", run: () => (adding = true) });
    out.push({ id: "prefs", group: general, label: t("cmd.preferences"), run: () => (prefsOpen = true) });
    out.push({ id: "agent", group: general, label: t("cmd.agent"), run: () => (agentOpen = true) });
    if (updates.available) {
      const version = updates.available.version;
      out.push({ id: "update", group: general, label: t("cmd.update", { version }), run: () => (updateOpen = true) });
    } else if (updates.policy?.enabled !== false) {
      out.push({ id: "check-update", group: general, label: t("cmd.checkUpdate"), run: () => ((agentOpen = true), checkForUpdates(true)) });
    }
    out.push({ id: "theme-system", group: general, label: t("cmd.themeSystem"), run: () => applyTheme("system") });
    out.push({ id: "theme-light", group: general, label: t("cmd.themeLight"), run: () => applyTheme("light") });
    out.push({ id: "theme-dark", group: general, label: t("cmd.themeDark"), run: () => applyTheme("dark") });
    for (const l of languages) {
      out.push({ id: `lang-${l.code}`, group: general, label: t("cmd.language", { language: l.name }), run: () => setLocale(l.code) });
    }
    return out;
  });

  const restartCountdown = $derived(
    selected?.state === "restarting" && selected.next_restart_at
      ? Math.max(0, Math.ceil((selected.next_restart_at - now) / 1000))
      : null,
  );
</script>

<svelte:window onkeydown={onKey} />

<div class="flex h-full flex-col">
  <header class="flex h-12 shrink-0 items-center gap-3 border-b border-border px-4">
    <span class="font-semibold tracking-tight">Keeprun</span>
    {#if conn?.env === "dev"}
      <span
        class="rounded bg-warn/15 px-1.5 py-0.5 text-[11px] font-semibold uppercase tracking-wide text-warn"
        title={t("header.devBadgeHint", { url: conn.pipe, dir: conn.dataDir })}>dev</span
      >
    {/if}
    <button
      class="mx-auto flex h-8 w-80 max-w-[40vw] items-center gap-2 rounded-md border border-border bg-bg-subtle px-3 text-[13px] text-fg-muted hover:bg-bg-hover"
      onclick={() => (palette = true)}
    >
      <Search size={14} />
      <span class="flex-1 text-start">{t("header.search")}</span>
      <span class="kbd" dir="ltr">Ctrl K</span>
    </button>
    {#if updates.available}
      <button
        class="btn !border-accent !text-accent"
        onclick={() => (updateOpen = true)}
        title={t("header.updateAvailable", { version: updates.available.version })}
      >
        <ArrowUpCircle size={15} />
        {t("header.update")}
      </button>
    {/if}
    <button
      class="btn-icon"
      onclick={() => (agentOpen = true)}
      title={t("header.agent", { url: conn?.baseUrl ?? t("header.agentNotConnected") })}
    >
      <Server size={16} />
    </button>
    <button
      class="btn-icon"
      onclick={cycleTheme}
      title={t("theme.title", { theme: t(`theme.${theme.value}`) })}
    >
      {#if theme.value === "light"}<Sun size={16} />{:else if theme.value === "dark"}<Moon size={16} />{:else}<Monitor size={16} />{/if}
    </button>
    <button class="btn-icon" onclick={() => (prefsOpen = true)} title={t("header.preferences")}>
      <Settings2 size={16} />
    </button>
    <button class="btn btn-primary" onclick={() => (adding = true)} title={t("header.addAppHint")}>
      <Plus size={15} />
      {t("header.addApp")}
    </button>
  </header>

  {#if agentError}
    <div class="flex items-start gap-2 border-b border-border px-4 py-2 text-[13px] alert !rounded-none" role="alert">
      <TriangleAlert size={16} class="mt-0.5 shrink-0" />
      <span class="selectable">{agentError}</span>
    </div>
  {:else if agentNote}
    <div class="flex items-start gap-2 border-b border-border px-4 py-2 text-[13px] alert alert-warn !rounded-none" role="status">
      <TriangleAlert size={16} class="mt-0.5 shrink-0" />
      <span class="selectable">{agentNote}</span>
    </div>
  {/if}

  <div class="flex min-h-0 flex-1">
    <nav class="flex w-64 shrink-0 flex-col overflow-auto border-e border-border bg-bg-subtle py-2" aria-label={t("sidebar.label")}>
      {#if loaded && apps.length === 0 && !agentError}
        <p class="px-4 pt-3 text-xs text-fg-muted">{t("sidebar.noApps")}</p>
      {:else if apps.length}
        {#each sections as section (section.id)}
          {@const collapsed = prefs.collapsed.includes(section.id)}
          {@const label = t(sectionLabel[section.id])}
          <button
            class="mx-2 mt-2 flex items-center gap-1.5 rounded-md px-2 py-1 text-[11px] font-semibold uppercase tracking-wider text-fg-muted hover:bg-bg-hover hover:text-fg"
            onclick={() => toggleSection(section.id)}
            aria-expanded={!collapsed}
            title={t(collapsed ? "sidebar.expand" : "sidebar.collapse", { section: label })}
          >
            <ChevronDown size={13} class="shrink-0 transition-transform {collapsed ? 'chevron-collapsed' : ''}" />
            <span class="flex-1 text-start">{label}</span>
            <span class="tabular-nums font-normal">{section.count}</span>
          </button>
          {#if !collapsed}
            {#if section.count === 0 && sectionEmpty[section.id]}
              <p class="px-4 pb-1 pt-0.5 text-xs text-fg-muted">{t(sectionEmpty[section.id]!)}</p>
            {/if}
            {#each section.groups as [group, list] (group)}
              {#if group}
                <p class="truncate px-5 pb-0.5 pt-1.5 text-[11px] text-fg-muted">{group}</p>
              {/if}
              {#each list as app (app.id)}
                {@const busy = busyPhase(app)}
                {@const work = workOf(app)}
                {@const taskBad = !app.disabled && taskNews(app)}
                {@const state = [
                  app.disabled ? t("state.disabled") : busy ? `${stateText(app.state)} · ${t(`phase.${busy}`)}` : stateText(app.state),
                  work?.text ?? "",
                  taskBad ? `${taskName(app)}: ${t("tasks.failed", { code: app.task?.exit_code ?? "" })}` : "",
                ]
                  .filter(Boolean)
                  .join(" · ")}
                <button
                  class="mx-2 flex items-center gap-2.5 rounded-md px-2.5 py-1.5 text-start text-[13px] hover:bg-bg-hover {app.id ===
                  selectedId
                    ? '!bg-bg-active font-medium'
                    : ''} {app.disabled ? 'text-fg-muted' : ''}"
                  onclick={() => select(app.id)}
                  title="{app.name}: {state}"
                  aria-current={app.id === selectedId}
                >
                  {#if app.disabled}
                    <Ban size={10} class="shrink-0 text-fg-muted" aria-hidden="true" />
                  {:else}
                    <StatusDot state={app.state} issue={showsIssue(app)} />
                  {/if}
                  <span class="flex-1 truncate">{app.name}</span>
                  {#if busy || work || acting[app.id]}
                    <LoaderCircle
                      size={11}
                      class="shrink-0 animate-spin text-fg-muted motion-reduce:animate-none"
                      aria-label={work ? work.text : busy ? t(`phase.${busy}`) : stateText(app.state)}
                    />
                  {/if}
                  {#if !app.disabled && app.state === "failed"}
                    <CircleAlert size={11} class="shrink-0 text-danger" aria-label={t("state.failed")} />
                  {:else if taskBad}
                    <CircleAlert size={11} class="shrink-0 text-danger" aria-label={`${taskName(app)}: ${t("tasks.failed", { code: app.task?.exit_code ?? "" })}`} />
                  {/if}
                  {#if showsIssue(app) && app.state === "running"}
                    <TriangleAlert size={11} class="shrink-0 text-warn" aria-label={t("app.printingErrors")} />
                  {/if}
                  {#if behindOf(app)}
                    <span
                      class="inline-flex items-center gap-0.5 text-[11px] tabular-nums text-warn"
                      title={t("sidebar.behind", { count: behindOf(app) })}
                    >
                      <Download size={11} aria-hidden="true" />{behindOf(app)}
                    </span>
                  {/if}
                  {#if mainPort(app)}
                    <span class="text-[11px] tabular-nums text-fg-muted" dir="ltr">:{mainPort(app)}</span>
                  {/if}
                </button>
              {/each}
            {/each}
          {/if}
        {/each}
      {/if}
      <div class="mt-auto px-4 pt-4 text-[11px] text-fg-muted">
        <span dir="ltr"><span class="kbd">Alt</span> + <span class="kbd">Up</span>/<span class="kbd">Down</span></span>
        {t("sidebar.switchHint")}
      </div>
    </nav>

    <main class="flex min-w-0 flex-1 flex-col">
      {#if selected}
        <section class="border-b border-border px-6 pt-4">
          <div class="flex items-center gap-3">
            <h1 class="truncate text-lg font-semibold">{selected.name}</h1>
            <span class="inline-flex items-center gap-1.5 text-[13px] text-fg-muted">
              {#if selected.disabled}
                <Ban size={12} />
                {t("state.disabled")}
              {:else}
                <StatusDot state={selected.state} issue={showsIssue(selected)} />
                {stateText(selected.state)}
                <!-- One word about what it does now: work on it says more than "ready", and an app that
                     does not answer is not ready. -->
                {#if selected.state === "running" && selected.phase && !selectedWork && !(selected.health && !selected.health.ok)}
                  <span
                    class="inline-flex items-center gap-1 {selected.phase === 'ready' ? 'text-accent' : ''}"
                    title={t(`phase.${selected.phase}Hint`)}
                  >
                    · {#if selected.phase !== "ready"}<LoaderCircle size={11} class="animate-spin motion-reduce:animate-none" aria-hidden="true" />{/if}{t(`phase.${selected.phase}`)}
                  </span>
                {/if}
                {#if selectedWork}
                  <span class="inline-flex items-center gap-1 text-fg" role="status">
                    · <LoaderCircle size={11} class="animate-spin motion-reduce:animate-none" aria-hidden="true" />{selectedWork.text}
                    <span class="tabular-nums text-fg-muted" aria-hidden="true">{formatDuration(now - selectedWork.since)}</span>
                  </span>
                {/if}
                {#if selected.state === "running" && selected.health && !selected.health.ok}<span class="text-warn">· {t("app.notResponding")}</span>{:else if showsIssue(selected) && selected.state === "running"}<span class="text-warn">· {t("app.printingErrors")}</span>{/if}
                {#if selected.state === "exited" && selected.exit_code !== null}{t("app.exitCode", { code: selected.exit_code })}{/if}
                {#if restartCountdown !== null}{t("app.restartIn", { seconds: restartCountdown })}{/if}
                {#if isActive(selected.state) && selected.restarts > 0}<span class="text-warn">· {t("app.restartedTimes", { count: selected.restarts })}</span>{/if}
              {/if}
            </span>
            <div class="flex-1"></div>
            {#if selected.disabled}
              <button class="btn btn-primary" disabled={busy} onclick={() => enable(selected!.id)} title={t("app.enableHint")}>
                <CirclePower size={13} />
                {t("app.enable")}
              </button>
            {:else}
              {#if isActive(selected.state)}
                <button class="btn btn-danger" disabled={busy} onclick={() => stop(selected!.id)} title={t("app.stopHint")} aria-busy={acting[selected.id] === "stop"}>
                  {#if acting[selected.id] === "stop"}<LoaderCircle size={13} class="animate-spin motion-reduce:animate-none" aria-hidden="true" />{:else}<CircleStop size={13} />{/if}
                  {t("app.stop")}
                </button>
                <button
                  class="btn btn-warn"
                  disabled={busy || selected.state === "restarting"}
                  onclick={() => restart(selected!.id)}
                  title={t("app.restartHint")}
                  aria-busy={acting[selected.id] === "restart"}
                >
                  {#if acting[selected.id] === "restart"}<LoaderCircle size={13} class="animate-spin motion-reduce:animate-none" aria-hidden="true" />{:else}<RotateCw size={13} />{/if}
                  {t("app.restart")}
                </button>
              {:else}
                <button class="btn btn-primary" disabled={busy} onclick={() => start(selected!.id)} title={t("app.startHint")} aria-busy={acting[selected.id] === "start"}>
                  {#if acting[selected.id] === "start"}<LoaderCircle size={13} class="animate-spin motion-reduce:animate-none" aria-hidden="true" />{:else}<Play size={13} class="flip-rtl" />{/if}
                  {t("app.start")}
                </button>
              {/if}
              <button class="btn" disabled={busy} onclick={() => disable(selected!)} title={t("app.disableHint")} aria-busy={acting[selected.id] === "disable"}>
                {#if acting[selected.id] === "disable"}<LoaderCircle size={13} class="animate-spin motion-reduce:animate-none" aria-hidden="true" />{:else}<Ban size={13} />{/if}
                {t("app.disable")}
              </button>
            {/if}
          </div>
          {#if actionError && actionError.id === selected.id}
            <p class="selectable alert mt-3" role="alert">{actionError.text}</p>
          {/if}
          {#if selected.disabled}
            <p class="alert alert-warn mt-3" role="status">{t("app.disabledNotice")}</p>
          {/if}
          {#if leaving}
            <div class="alert alert-warn mt-3 flex items-center gap-3" role="alert">
              <span class="flex-1">{t("common.unsaved")}</span>
              <button class="btn" onclick={discardAndLeave}>{t("common.discard")}</button>
              <button class="btn btn-primary" onclick={() => (leaving = null)}>{t("common.cancel")}</button>
            </div>
          {/if}
          <div class="mt-3 flex gap-1" role="tablist">
            {#each tabs as tb, i}
              <button
                role="tab"
                aria-selected={tab === tb}
                class="-mb-px border-b-2 px-3 py-2 text-[13px] {tab === tb
                  ? 'border-accent font-medium text-fg'
                  : 'border-transparent text-fg-muted hover:text-fg'}"
                onclick={() => openTab(tb)}
                title="Ctrl+{i + 1}"
                >{tabLabel(tb)}{#if tb === "logs" && selected && showsIssue(selected) && isActive(selected.state)}<span
                    class="ms-1.5 inline-block size-1.5 rounded-full bg-warn align-middle"
                    title={t("app.printingErrors")}
                  ></span>{:else if tb === "tasks" && selected?.task?.running}<LoaderCircle
                    size={11}
                    class="ms-1.5 inline-block animate-spin align-middle text-accent motion-reduce:animate-none"
                    aria-label={t("tasks.aTaskRunning")}
                  />{:else if tb === "tasks" && selected && taskNews(selected)}<span
                    class="ms-1.5 inline-block size-1.5 rounded-full bg-danger align-middle"
                    title={t("tasks.failed", { code: selected.task?.exit_code ?? "" })}
                  ></span>{/if}</button
              >
            {/each}
          </div>
        </section>

        {#key selected.id}
          {#if tab === "overview"}
            <Overview
              app={selected}
              {now}
              agentWorking={waiting.includes(selected.id)}
              onshowevents={() => (tab = "events")}
              onshowtasks={() => (tab = "tasks")}
              onrestart={() => restart(selected!.id)}
              restarting={acting[selected.id] === "restart"}
            />
          {:else if tab === "logs"}
            <LogPanel appId={selected.id} cwd={selected.cwd} />
          {:else if tab === "tasks"}
            <TasksTab app={selected} {now} onchanged={refresh} ondirty={(d) => (dirty = d)} />
          {:else if tab === "environment"}
            <EnvEditor app={selected} onsaved={refresh} ondirty={(d) => (dirty = d)} />
          {:else if tab === "settings"}
            <SettingsTab app={selected} onsaved={refresh} ondirty={(d) => (dirty = d)} onremoved={() => ((selectedId = null), (tab = "overview"), refresh())} />
          {:else}
            <EventsTab app={selected} />
          {/if}
        {/key}
      {:else if loaded && !agentError}
        <div class="m-auto flex flex-col items-center gap-3 text-center">
          <p class="text-base font-semibold">{t("app.emptyTitle")}</p>
          <p class="max-w-xs text-[13px] text-fg-muted">{t("app.emptyBody")}</p>
          <button class="btn btn-primary mt-1" onclick={() => (adding = true)}><Plus size={15} /> {t("app.emptyAction")}</button>
          <p class="mt-2 text-xs text-fg-muted">
            {t("app.emptyKeys", { addKey: "Ctrl N", searchKey: "Ctrl K" })}
          </p>
        </div>
      {/if}
    </main>
  </div>
</div>

{#if adding}
  <AddAppDialog
    folder={addFolder}
    onclose={() => ((adding = false), (addFolder = undefined))}
    onadded={(app, to, failed) => {
      adding = false;
      addFolder = undefined;
      select(app.id, to ?? "logs");
      // Saved, but the start or the install did not begin: say why, where the app shows.
      if (failed) actionError = { id: app.id, text: failed };
      refresh();
    }}
  />
{/if}

{#if agentOpen}
  <AgentDialog {conn} onclose={() => (agentOpen = false)} onchanged={refresh} onupdate={() => ((agentOpen = false), (updateOpen = true))} />
{/if}

{#if prefsOpen}
  <PreferencesDialog onclose={() => (prefsOpen = false)} />
{/if}

{#if updateOpen}
  <UpdateDialog onclose={() => (updateOpen = false)} />
{/if}

{#if palette}
  <CommandPalette {commands} onclose={() => (palette = false)} />
{/if}
