<script lang="ts">
  import { openPath, openUrl } from "@tauri-apps/plugin-opener";
  import { listen } from "@tauri-apps/api/event";
  import { Bot, Copy, Database, ExternalLink, FolderOpen, Hammer, LoaderCircle, SquareTerminal, TriangleAlert } from "@lucide/svelte";
  import {
    api,
    appPort,
    desktop,
    formatBytes,
    isAutoPort,
    formatDuration,
    formatTime,
    isActive,
    lanUrls,
    localOnly,
    mainPort,
    taskFailed,
    type AppUpdate,
    type AppView,
    type GitStatus,
  } from "./api";
  import { codeState } from "./codeState";
  import { fixPrompt, hasProblems } from "./fixPrompt";
  import { shownUpdate } from "./updateState";
  import { t } from "./i18n/index.svelte";
  import type { Key } from "./i18n/en";
  import { canDismiss, isDismissed, setDismissed } from "./prefs.svelte";
  import EventsList from "./EventsList.svelte";
  import GitInfo from "./GitInfo.svelte";
  import SourceText from "./SourceText.svelte";

  let {
    app,
    now,
    agentWorking = false,
    onshowevents,
    onshowtasks,
    onrestart,
    restarting = false,
  }: {
    app: AppView;
    now: number;
    /** A coding agent still works in the app's folder: errors wait until it finishes. */
    agentWorking?: boolean;
    onshowevents: () => void;
    onshowtasks: () => void;
    /** Restart the app, as the header's button does. */
    onrestart: () => void;
    restarting?: boolean;
  } = $props();

  const running = $derived(app.state === "running");
  const urls = $derived(
    running && mainPort(app)
      ? [`http://localhost:${mainPort(app)}`]
      : appPort(app)
        ? [`http://localhost:${appPort(app)}`]
        : [],
  );
  const networkUrls = $derived(lanUrls(app));
  /** The ports besides the app's own: a database it starts, a dev server's internals. Not URLs. */
  const otherPorts = $derived(running ? (app.stats?.uses ?? []).filter((u) => u.kind !== "app") : []);
  const portKind: Record<string, Key> = {
    database: "overview.portDatabase",
    internal: "overview.portInternal",
    other: "overview.portOther",
  };
  const onlyHere = $derived(localOnly(app));
  let copied = $state("");
  let openError = $state("");

  // A refused or failed open must say so, not do nothing.
  async function open(fn: () => Promise<void>, what: string) {
    openError = "";
    try {
      await fn();
    } catch (e) {
      openError = t("overview.cannotOpen", { what, error: String(e) });
    }
  }

  // A terminal in the app's folder: Windows Terminal when installed, else Command Prompt.
  function openTerminal() {
    open(async () => {
      try {
        await desktop.openTerminal(app.cwd);
      } catch (e) {
        throw e === "not-found" ? t("overview.folderGone") : e;
      }
    }, t("overview.aTerminal"));
  }

  function copy(text: string) {
    navigator.clipboard.writeText(text);
    copied = text;
    setTimeout(() => (copied = ""), 1200);
  }

  // Anything wrong: copy one ready prompt for a coding agent with all of it. An error can also be dismissed.
  let issueError = $state("");
  let switchingPort = $state(false);
  const reservedPort = $derived(app.issue?.hint === "reserved-port" && !isAutoPort(app.env.PORT));

  // The port is in a Windows excluded range: PORT=auto gets a free one on every start.
  async function useFreePort() {
    issueError = "";
    switchingPort = true;
    try {
      await api.update(app.id, { env: { ...app.env, PORT: "auto" } });
      await api.restart(app.id);
    } catch (e) {
      issueError = (e as Error).message;
    } finally {
      switchingPort = false;
    }
  }
  let promptCopied = $state(false);
  let promptError = $state("");
  async function copyPrompt() {
    promptError = "";
    try {
      const prompt = fixPrompt(app, await api.issue(app.id), notices);
      if (!prompt) return;
      await navigator.clipboard.writeText(prompt);
      promptCopied = true;
      setTimeout(() => (promptCopied = false), 2000);
    } catch (e) {
      promptError = (e as Error).message;
    }
  }
  // The app ignores the port Keeprun gives it, or listens only on this computer: a prompt
  // that has a coding agent fix it in the project.
  let portPromptCopied = $state(false);
  let portError = $state("");
  async function copyPortPrompt() {
    portError = "";
    try {
      const r = await api.issue(app.id);
      if (!r.port_prompt) return;
      await navigator.clipboard.writeText(r.port_prompt);
      portPromptCopied = true;
      setTimeout(() => (portPromptCopied = false), 2000);
    } catch (e) {
      portError = (e as Error).message;
    }
  }
  async function dismissIssue() {
    issueError = "";
    try {
      await api.clearIssue(app.id);
    } catch (e) {
      issueError = (e as Error).message;
    }
  }

  // The linked env file changed while the app runs: offer the restart that applies it.
  const envFile = $derived(app.env_file_status);
  let envRestarting = $state(false);
  let envError = $state("");
  async function restartForEnv() {
    envError = "";
    envRestarting = true;
    try {
      await api.restart(app.id);
    } catch (e) {
      envError = (e as Error).message;
    } finally {
      envRestarting = false;
    }
  }

  // A copy started outside Keeprun, e.g. by a coding agent: offer to end it, and to tell
  // coding agents to use Keeprun so they do not start another one.
  let ending = $state(false);
  let outsideError = $state("");
  let noteFile = $state<string | null>(null);
  let noting = $state(false);
  // Each status poll is a new object: ask again only when the folder or the notice changes.
  const noteFolder = $derived(app.outside?.length ? app.cwd : null);
  $effect(() => {
    const cwd = noteFolder;
    if (!cwd) return;
    let live = true;
    desktop.agentNoteFile(cwd).then(
      (f) => live && (noteFile = f),
      () => {},
    );
    return () => (live = false);
  });
  async function endOutside() {
    outsideError = "";
    ending = true;
    try {
      await api.endOutside(app.id);
    } catch (e) {
      outsideError = (e as Error).message;
    } finally {
      ending = false;
    }
  }
  async function tellAgents() {
    outsideError = "";
    noting = true;
    try {
      noteFile = await desktop.addAgentNote(app.cwd, app.id);
    } catch (e) {
      outsideError = String(e);
    } finally {
      noting = false;
    }
  }

  // The database needs migrating: run the migrate task, and the agent restarts the app when
  // it succeeds, or starts it when it failed on the missing migration.
  let migrateFor = $state({ id: "", since: 0, task: "" });
  let migrationError = $state("");
  // From the agent's record of the last task, not from this click: the line is still there
  // after a look at the Tasks tab or at another app.
  const lastFailed = $derived(taskFailed(app) ? app.task : null);
  const migrateFailed = $derived(!!lastFailed && lastFailed.name === app.migration?.task);
  async function migrate(task: string) {
    migrationError = "";
    migrateFor = { id: app.id, since: Date.now() - 1000, task };
    try {
      await api.runTask(app.id, { name: task, restart: true });
    } catch (e) {
      migrateFor = { id: "", since: 0, task: "" };
      migrationError = (e as Error).message;
    }
  }
  async function dismissMigration() {
    migrationError = "";
    try {
      await api.dismissMigration(app.id);
    } catch (e) {
      migrationError = (e as Error).message;
    }
  }
  // The code moved on since the last build: run the build task, or the project's own update
  // command, and the agent restarts the app when it succeeds, unless that command does.
  const ownUpdate = $derived(!!app.update_task && app.update_task === app.build?.task);
  let buildFor = $state({ id: "", since: 0, task: "" });
  let buildError = $state("");
  const buildFailed = $derived(!!lastFailed && lastFailed.name === app.build?.task);
  const short = (hash: string | null) => (hash ?? "").slice(0, 7);
  async function build(task: string) {
    buildError = "";
    buildFor = { id: app.id, since: Date.now() - 1000, task };
    try {
      await api.runTask(app.id, { name: task, restart: !(ownUpdate && app.update_self_restart) });
    } catch (e) {
      buildFor = { id: "", since: 0, task: "" };
      buildError = (e as Error).message;
    }
  }
  async function dismissBuild() {
    buildError = "";
    try {
      await api.dismissBuild(app.id);
    } catch (e) {
      buildError = (e as Error).message;
    }
  }
  // The Git state, read by the Git row, and the shell's last update of this app.
  let git = $state<GitStatus | null>(null);
  let progress = $state<AppUpdate | null>(null);
  // Each status poll is a new app object: follow the id only, or every poll would reset this.
  const appId = $derived(app.id);
  $effect(() => {
    const id = appId;
    let live = true;
    progress = null;
    desktop.appUpdate(id).then((p) => live && (progress = p), () => {});
    let unlisten: (() => void) | undefined;
    listen<AppUpdate>("app-update", (e) => live && e.payload.id === id && (progress = e.payload)).then((un) =>
      live ? (unlisten = un) : un(),
    );
    return () => {
      live = false;
      unlisten?.();
    };
  });

  /** A task started from a notice, until the agent reports it. Given up after a while, in case it never does. */
  const pending = $derived.by(() => {
    for (const f of [buildFor, migrateFor]) {
      const seen = app.task && app.task.started_at >= f.since;
      if (f.id === app.id && !seen && now - f.since < 15_000) return { task: f.task, since: f.since };
    }
    return null;
  });
  /** The one state every build and update label reads: busy, behind, build behind, or up to date. */
  /** The update to show: this window's, or one the agent runs for the command line. */
  const update = $derived(shownUpdate(app, progress, git?.sync === "in_sync"));
  const code = $derived(codeState({ app, git, progress: update, pending, now }));
  const notices = $derived((app.notices ?? []).filter((n) => !isDismissed(app.id, n)));

  // Starting, and the task set to run before start is still running.
  const prestart = $derived(
    app.state === "starting" && !app.pid && app.before_start && app.task?.running ? app.before_start : null,
  );

  const policy = $derived({
    never: t("overview.policyNever"),
    "on-failure": t("overview.policyOnFailure"),
    always: t("overview.policyAlways"),
  });
  /** The process list, opened from a usage card, by what it is sorted. */
  let processes = $state<"cpu" | "memory" | null>(null);
  const tree = $derived(
    [...((running && app.stats?.tree) || [])].sort((a, b) =>
      processes === "memory" ? b.memory_bytes - a.memory_bytes : b.cpu_percent - a.cpu_percent || b.memory_bytes - a.memory_bytes,
    ),
  );
  const seconds = $derived(app.next_restart_at ? Math.max(0, Math.ceil((app.next_restart_at - now) / 1000)) : 0);
</script>

<div class="flex-1 overflow-auto px-6 py-5">
  <!-- One prompt for everything below. Not while work runs, or while a coding agent is on it already. -->
  {#if code.kind !== "busy" && !agentWorking && hasProblems(app, notices)}
    <div class="mb-4 flex items-center justify-end gap-3">
      {#if promptError}<p class="selectable min-w-0 text-xs text-danger" role="alert">{promptError}</p>{/if}
      <button class="btn btn-primary shrink-0" onclick={copyPrompt} title={t("overview.copyPromptHint")}>
        <Copy size={13} aria-hidden="true" />
        {promptCopied ? t("common.copied") : t("overview.copyPrompt")}
      </button>
    </div>
  {/if}
  {#if app.state === "restarting" && app.failure}
    <!-- Not up since the agent started: the agent says why, and keeps trying. -->
    <p class="selectable alert mb-4" role="alert" dir="ltr">{app.failure}</p>
  {:else if app.state === "restarting" && app.next_restart_at}
    <!-- Counts down every second: not a live region, which would read each one out. -->
    <p class="alert alert-warn mb-4">
      {t(app.max_restarts ? "overview.restartingOf" : "overview.restarting", {
        code: app.exit_code ?? t("overview.unknownCode"),
        seconds,
        attempt: app.restarts,
        max: app.max_restarts,
      })}
    </p>
  {:else if app.state === "failed"}
    <!-- The start itself failed, or the task before it: the agent says why. Else it crashed its way here. -->
    <p class="selectable alert mb-4" role="alert" dir={app.failure ? "ltr" : undefined}>
      {app.failure ?? t("overview.failed", { max: app.max_restarts })}
    </p>
  {:else if prestart}
    <p class="mb-4 flex items-center gap-2 text-xs text-fg-muted" role="status">
      <LoaderCircle size={13} class="shrink-0 animate-spin motion-reduce:animate-none" aria-hidden="true" />
      {t("overview.prestart", { task: prestart })}
    </p>
  {/if}

  <!-- While work runs, the header says so and nothing else does. The notices come back when it ends. -->
  {#if app.migration && code.kind !== "busy"}
    {@const m = app.migration}
    <div class="alert alert-warn mb-4 flex items-start gap-3" role="status">
      <Database size={15} class="mt-0.5 shrink-0" aria-hidden="true" />
      <div class="min-w-0 flex-1">
        <p class="font-medium">{t("overview.migration")}</p>
        {#if m.error}
          <p class="selectable mt-1 truncate font-mono text-[12px]" dir="ltr" title={m.error}>{m.error}</p>
        {/if}
        {#if m.new_files.length}
          <p class="mt-1 text-xs opacity-80">{t("overview.migrationFiles")}</p>
          <p class="selectable mt-0.5 truncate font-mono text-[12px]" dir="ltr" title={m.new_files.join("\n")}>{m.new_files.join(", ")}</p>
        {/if}
        {#if !m.task}<p class="mt-1 text-xs opacity-80">{t("overview.migrationNoTask")}</p>{/if}
        {#if migrateFailed}
          <p class="mt-2 text-xs text-danger" role="alert">
            <button class="text-start hover:underline" onclick={onshowtasks}>{t("overview.migrateFailed", { task: lastFailed?.name ?? "" })}</button>
          </p>
        {/if}
        {#if migrationError}<p class="selectable mt-2 text-xs text-danger" role="alert">{migrationError}</p>{/if}
      </div>
      <div class="flex shrink-0 flex-col items-end gap-1.5">
        {#if m.task}
          {@const task = m.task}
          <button class="btn btn-primary" onclick={() => migrate(task)} title={t("overview.migrateHint", { task })}>
            {t("overview.migrate")}
          </button>
        {/if}
        <button class="text-xs hover:underline" onclick={dismissMigration} title={t("overview.migrationDismissHint")}>{t("overview.dismiss")}</button>
      </div>
    </div>
  {/if}

  {#if app.build?.stale && code.kind === "build-stale"}
    {@const b = app.build}
    <div class="alert alert-warn mb-4 flex items-start gap-3" role="status">
      <Hammer size={15} class="mt-0.5 shrink-0" aria-hidden="true" />
      <div class="min-w-0 flex-1">
        <p class="font-medium">{t(b.built_commit ? "overview.build" : "overview.neverBuilt")}</p>
        {#if b.built_commit}
          <p class="mt-1 text-xs opacity-80" dir="ltr">{t("overview.buildCommits", { built: short(b.built_commit), commit: short(b.commit) })}</p>
        {/if}
        {#if buildFailed}
          <p class="mt-2 text-xs text-danger" role="alert">
            <button class="text-start hover:underline" onclick={onshowtasks}>{t("overview.buildFailed", { task: lastFailed?.name ?? "" })}</button>
          </p>
        {/if}
        {#if buildError}<p class="selectable mt-2 text-xs text-danger" role="alert">{buildError}</p>{/if}
      </div>
      <div class="flex shrink-0 flex-col items-end gap-1.5">
        <button class="btn btn-primary" onclick={() => build(b.task)} title={ownUpdate ? t("add.updateCommand", { task: b.task }) : t("overview.buildRunHint", { task: b.task })}>
          {t(ownUpdate ? "overview.updateRun" : "overview.buildRun")}
        </button>
        <button class="text-xs hover:underline" onclick={dismissBuild} title={t("overview.buildDismissHint")}>{t("overview.dismiss")}</button>
      </div>
    </div>
  {/if}

  {#each notices as n (n.kind + n.text)}
    <div class="alert alert-warn mb-4 flex items-start gap-3" role="status">
      <TriangleAlert size={15} class="mt-0.5 shrink-0" aria-hidden="true" />
      <div class="min-w-0 flex-1" dir="ltr">
        <p class="selectable">{n.text}</p>
        {#if n.fix}<p class="selectable mt-1 break-all font-mono text-[12px]">{n.fix}</p>{/if}
      </div>
      {#if n.fix}
        {@const fix = n.fix}
        <button class="btn shrink-0" onclick={() => copy(fix)}>
          <Copy size={13} aria-hidden="true" />
          {copied === fix ? t("common.copied") : t("overview.copyCommand")}
        </button>
      {/if}
      {#if canDismiss(n)}
        <button class="shrink-0 text-xs hover:underline" onclick={() => setDismissed(app.id, n, true)}>{t("overview.dismiss")}</button>
      {/if}
    </div>
  {/each}

  {#if app.restart_needed}
    <div class="alert alert-warn mb-4 flex items-center gap-3" role="status">
      <TriangleAlert size={15} class="shrink-0" aria-hidden="true" />
      <p class="min-w-0 flex-1">{t("overview.settingsChanged")}</p>
      <button class="btn btn-primary shrink-0" onclick={onrestart} disabled={restarting}>{t("overview.restart")}</button>
    </div>
  {/if}

  {#if app.env_file && envFile?.error}
    <p class="alert alert-warn mb-4 flex items-start gap-2" role="status">
      <TriangleAlert size={15} class="mt-0.5 shrink-0" aria-hidden="true" />
      <span class="selectable">{t("overview.envFileError", { error: envFile.error })}</span>
    </p>
  {:else if app.env_file && envFile?.changed.length}
    <div class="alert alert-warn mb-4 flex items-start gap-3" role="status">
      <TriangleAlert size={15} class="mt-0.5 shrink-0" aria-hidden="true" />
      <div class="min-w-0 flex-1">
        <p class="font-medium">{t("overview.envFileChanged", { file: app.env_file })}</p>
        <p class="selectable mt-1 truncate font-mono text-[12px]" dir="ltr">{envFile.changed.join(", ")}</p>
        {#if envError}<p class="mt-2 text-xs text-danger" role="alert">{envError}</p>{/if}
      </div>
      <button class="btn btn-primary shrink-0" onclick={restartForEnv} disabled={envRestarting}>{t("overview.restart")}</button>
    </div>
  {/if}

  {#if running && app.health && !app.health.ok}
    <p class="alert alert-warn mb-4 flex items-start gap-2" role="status">
      <TriangleAlert size={15} class="mt-0.5 shrink-0" aria-hidden="true" />
      <span>
        <span class="font-medium">{t("overview.unhealthy")}</span>
        <span class="selectable block text-xs opacity-80" dir="ltr">{app.health.detail}</span>
        <span class="block text-xs opacity-80">
          {t(app.health_restart ? "overview.unhealthyRestart" : "overview.unhealthyHint", { count: app.health.failures })}
        </span>
      </span>
    </p>
  {/if}

  {#if app.outside?.length}
    <div class="alert alert-warn mb-4 flex items-start gap-3" role="status">
      <TriangleAlert size={15} class="mt-0.5 shrink-0" aria-hidden="true" />
      <div class="min-w-0 flex-1">
        <p class="font-medium">{t("overview.outside")}</p>
        {#each app.outside as c (c.pid)}
          <p class="selectable mt-1 font-mono text-[12px]" dir="ltr">
            {[c.name, `PID ${c.pid}`, ...c.ports.map((port) => t("overview.outsidePort", { port }))].join(" · ")}
          </p>
        {/each}
        <p class="mt-1 text-xs opacity-80">{t("overview.outsideHint")}</p>
        <p class="mt-2 flex items-center gap-1.5 text-xs">
          <Bot size={13} class="shrink-0" aria-hidden="true" />
          {#if noteFile}
            {t("overview.agentsTold", { file: noteFile })}
          {:else}
            <button class="hover:underline" onclick={tellAgents} disabled={noting} title={t("overview.tellAgentsHint")}>{t("overview.tellAgents")}</button>
          {/if}
        </p>
        {#if outsideError}<p class="selectable mt-2 text-xs text-danger" role="alert">{outsideError}</p>{/if}
      </div>
      <button class="btn btn-primary shrink-0" onclick={endOutside} disabled={ending} title={t("overview.endOutsideHint")}>{t("overview.endOutside")}</button>
    </div>
  {/if}

  {#if running && app.port_mismatch}
    {@const pm = app.port_mismatch}
    <div class="alert alert-warn mb-4 flex items-start gap-3" role="status">
      <TriangleAlert size={15} class="mt-0.5 shrink-0" aria-hidden="true" />
      <div class="min-w-0 flex-1">
        <p class="font-medium">{t("overview.portMismatch", { wanted: pm.wanted, listening: pm.listening.join(", ") })}</p>
        {#if pm.pinned_by}
          <p class="mt-1 text-xs opacity-80">
            {pm.pinned_by.script ? t("overview.portScript", { script: pm.pinned_by.script }) : t("overview.portCommand")}
          </p>
          <p class="selectable mt-0.5 truncate font-mono text-[12px]" dir="ltr" title={pm.pinned_by.text}>{pm.pinned_by.text}</p>
        {/if}
        <p class="mt-1 text-xs opacity-80">{t("overview.portMismatchHint")}</p>
      </div>
    </div>
  {/if}

  {#if app.issue && agentWorking}
    <p class="mb-4 flex items-center gap-2 text-xs text-fg-muted" role="status">
      <LoaderCircle size={13} class="shrink-0 animate-spin motion-reduce:animate-none" aria-hidden="true" />
      {t("overview.agentWorking")}
    </p>
  {:else if app.issue}
    <div class="alert alert-warn mb-4" role="status">
      <div class="flex items-start gap-3">
        <TriangleAlert size={15} class="mt-0.5 shrink-0" aria-hidden="true" />
        <div class="min-w-0 flex-1">
          <p class="font-medium">{t("overview.issue")}</p>
          <p class="selectable mt-1 truncate font-mono text-[12px]" dir="ltr" title={app.issue.summary}>{app.issue.summary}</p>
          {#if app.issue.hint === "reserved-port"}
            <p class="mt-1 text-xs">{t("overview.reservedPort")}</p>
          {/if}
          <p class="mt-1 text-xs opacity-80">{t("overview.issueSeen", { count: app.issue.count, time: formatTime(app.issue.last_at, true) })}</p>
          {#if app.issue.excerpt.length}
            <details class="mt-2">
              <summary class="cursor-pointer text-xs">{t("overview.issueOutput")}</summary>
              <pre class="selectable mt-1 max-h-64 overflow-auto rounded border border-border bg-bg p-2 font-mono text-[11.5px] leading-[1.45] text-fg" dir="ltr">{#each app.issue.excerpt as line, i}{#if i}{"\n"}{/if}<SourceText text={line} cwd={app.cwd} onerror={(m) => (openError = m)} />{/each}</pre>
            </details>
          {/if}
          {#if issueError}<p class="mt-2 text-xs text-danger" role="alert">{issueError}</p>{/if}
        </div>
        <div class="flex shrink-0 flex-col items-end gap-1.5">
          {#if reservedPort}
            <button class="btn btn-primary" onclick={useFreePort} disabled={switchingPort} title={t("overview.useFreePortHint")}>
              {t("overview.useFreePort")}
            </button>
          {/if}
          <button class="text-xs hover:underline" onclick={dismissIssue}>{t("overview.dismiss")}</button>
        </div>
      </div>
    </div>
  {/if}

  <div class="grid grid-cols-4 gap-3">
    {@render usage("cpu", t("overview.cpu"), running && app.stats ? `${app.stats.cpu_percent.toFixed(0)}%` : "-")}
    {@render usage("memory", t("overview.memory"), running && app.stats ? formatBytes(app.stats.memory_bytes) : "-")}
    <div class="rounded-lg border border-border px-4 py-3">
      <div class="text-xs text-fg-muted">{t("overview.uptime")}</div>
      <div class="mt-1 text-lg font-semibold tabular-nums">{isActive(app.state) && app.started_at ? formatDuration(now - app.started_at) : "-"}</div>
    </div>
    {@render usage("cpu", t("overview.processes"), running && app.stats ? String(app.stats.processes) : "-")}
  </div>

  {#if processes && tree.length}
    <div id="processes" class="mt-3 rounded-lg border border-border px-4 py-2 text-[13px]">
      <table class="w-full tabular-nums">
        <thead>
          <tr class="text-xs text-fg-muted">
            <th class="pb-1 text-start font-normal">PID</th>
            <th class="pb-1 text-start font-normal"></th>
            {@render sortable("cpu", t("overview.cpu"))}
            {@render sortable("memory", t("overview.memory"))}
          </tr>
        </thead>
        <tbody>
          {#each tree as p (p.pid)}
            <tr>
              <td class="selectable py-0.5 pe-4 text-fg-muted">{p.pid}</td>
              <td class="selectable w-full py-0.5 font-mono text-[12px]" dir="ltr">{p.name || "-"}</td>
              <td class="py-0.5 ps-4 text-end">{p.cpu_percent.toFixed(0)}%</td>
              <td class="whitespace-nowrap py-0.5 ps-4 text-end">{formatBytes(p.memory_bytes)}</td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}

  {#if openError}<p class="selectable alert mt-4" role="alert">{openError}</p>{/if}

  <dl class="mt-6 grid grid-cols-[minmax(110px,auto)_1fr] items-center gap-x-4 gap-y-3 text-[13px]">
    {#if urls.length}
      <dt class="text-fg-muted">{t("overview.url")}</dt>
      <dd class="flex flex-wrap items-center gap-3">
        {#each urls as url}
          <span class="inline-flex items-center gap-1">
            <button class="font-medium text-accent hover:underline" dir="ltr" onclick={() => open(() => openUrl(url), url)} title={t("overview.openBrowser")}>
              {url}
            </button>
            <button class="btn-icon !size-6" onclick={() => open(() => openUrl(url), url)} title={t("overview.openBrowser")}><ExternalLink size={13} /></button>
            <button class="btn-icon !size-6" onclick={() => copy(url)} title={t("overview.copyUrl")}><Copy size={13} /></button>
            {#if copied === url}<span class="text-xs text-fg-muted">{t("common.copied")}</span>{/if}
          </span>
        {/each}
        {#if !running}<span class="text-xs text-fg-muted">{t("overview.notListening")}</span>{/if}
      </dd>
    {/if}
    {#if networkUrls.length}
      <dt class="text-fg-muted">{t("overview.network")}</dt>
      <dd class="flex flex-wrap items-center gap-3">
        {#each networkUrls as url}
          <span class="inline-flex items-center gap-1" title={t("overview.networkHint")}>
            <button class="font-medium text-accent hover:underline" dir="ltr" onclick={() => open(() => openUrl(url), url)}>
              {url}
            </button>
            <button class="btn-icon !size-6" onclick={() => copy(url)} title={t("overview.copyUrl")}><Copy size={13} /></button>
            {#if copied === url}<span class="text-xs text-fg-muted">{t("common.copied")}</span>{/if}
          </span>
        {/each}
      </dd>
    {:else if onlyHere}
      <dt class="text-fg-muted">{t("overview.network")}</dt>
      <dd class="flex flex-wrap items-center gap-x-3 gap-y-1 text-[13px]">
        <span class="text-fg-muted">{t("overview.localOnly")}</span>
        {#if !app.port_mismatch}
          <button class="text-xs text-accent hover:underline" onclick={copyPortPrompt} title={t("overview.portPromptHint")}>
            {portPromptCopied ? t("common.copied") : t("overview.copyPrompt")}
          </button>
          {#if portError}<span class="selectable text-xs text-danger" role="alert">{portError}</span>{/if}
        {/if}
      </dd>
    {/if}
    {#if otherPorts.length}
      <dt class="text-fg-muted" title={t("overview.otherPortsHint")}>{t("overview.otherPorts")}</dt>
      <dd class="flex min-w-0 flex-col gap-0.5 text-[12.5px] text-fg-muted">
        {#each otherPorts as u (u.port)}
          <span class="selectable" dir="ltr">
            <span class="tabular-nums text-fg">{u.port}</span>
            · {t(portKind[u.kind])}
            · <span class="font-mono">{u.process || "?"}</span>
            <span class="tabular-nums">(PID {u.pid})</span>
          </span>
        {/each}
      </dd>
    {/if}
    <dt class="text-fg-muted">{t("overview.folder")}</dt>
    <dd class="flex min-w-0 items-center gap-2">
      <span class="selectable truncate font-mono text-[12.5px]">{app.cwd}</span>
      <button class="btn-icon !size-6" onclick={() => open(() => openPath(app.cwd), t("overview.theFolder"))} title={t("overview.openFolder")}><FolderOpen size={13} /></button>
      <button class="btn-icon !size-6" onclick={openTerminal} title={t("overview.openTerminal")} aria-label={t("overview.openTerminal")}>
        <SquareTerminal size={13} aria-hidden="true" />
      </button>
    </dd>
    <GitInfo {app} {code} {update} bind:git bind:progress />
    {#if app.health_check}
      <dt class="text-fg-muted">{t("overview.health")}</dt>
      <dd class="flex min-w-0 flex-wrap items-center gap-x-2 text-[13px]">
        <span class="selectable font-mono text-[12.5px]" dir="ltr">{app.health_check}</span>
        {#if running && app.health}
          <span class={app.health.ok ? "text-accent" : "text-danger"} dir="ltr">· {app.health.detail}</span>
          <span class="text-xs text-fg-muted">{formatTime(app.health.checked_at)}</span>
        {:else}
          <span class="text-xs text-fg-muted">{t(running ? "overview.healthSoon" : "overview.healthWhenRunning")}</span>
        {/if}
      </dd>
    {/if}
    <dt class="text-fg-muted">{t("overview.command")}</dt>
    <dd class="selectable break-all font-mono text-[12.5px]">{app.command}</dd>
    <dt class="text-fg-muted">{t("overview.pid")}</dt>
    <dd class="tabular-nums">{app.pid ?? "-"}</dd>
    <dt class="text-fg-muted">{t("overview.restart")}</dt>
    <dd>
      {app.restart === "never"
        ? policy.never
        : app.max_restarts
          ? t("overview.upTo", { policy: policy[app.restart], count: app.max_restarts })
          : t("overview.upToUnlimited", { policy: policy[app.restart] })}
    </dd>
    <dt class="text-fg-muted">{t("overview.autostart")}</dt>
    <dd>{app.autostart ? t("overview.autostartYes") : t("common.no")}</dd>
    {#if app.tags.length}
      <dt class="text-fg-muted">{t("overview.tags")}</dt>
      <dd class="flex gap-1.5">
        {#each app.tags as t}<span class="rounded bg-bg-hover px-1.5 py-0.5 text-xs">{t}</span>{/each}
      </dd>
    {/if}
  </dl>

  <div class="mt-8 flex items-center justify-between">
    <h2 class="text-sm font-semibold">{t("overview.recentEvents")}</h2>
    <button class="text-xs text-accent hover:underline" onclick={onshowevents}>{t("overview.allEvents")}</button>
  </div>
  <div class="mt-2">
    <EventsList appId={app.id} limit={6} compact />
  </div>
</div>

{#snippet usage(sort: "cpu" | "memory", label: string, value: string)}
  <button
    class="rounded-lg border border-border px-4 py-3 text-start enabled:hover:bg-bg-hover"
    disabled={!tree.length}
    aria-expanded={!!processes && tree.length > 0}
    aria-controls="processes"
    title={tree.length ? t("overview.processesHint") : undefined}
    onclick={() => (processes = processes === sort ? null : sort)}
  >
    <span class="block text-xs text-fg-muted">{label}</span>
    <span class="mt-1 block text-lg font-semibold tabular-nums">{value}</span>
  </button>
{/snippet}

{#snippet sortable(by: "cpu" | "memory", label: string)}
  <th class="whitespace-nowrap pb-1 ps-4 text-end font-normal" aria-sort={processes === by ? "descending" : undefined}>
    <button class="hover:text-fg {processes === by ? 'font-medium text-fg' : ''}" onclick={() => (processes = by)}>{label}</button>
  </th>
{/snippet}
