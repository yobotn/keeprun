<script lang="ts">
  import { LoaderCircle, Pencil, Play, Plus, Square, Trash2, TriangleAlert } from "@lucide/svelte";
  import { api, desktop, formatDuration, formatTime, taskCommand, type AppView, type Suggestion, type TaskSpec } from "./api";
  import { t } from "./i18n/index.svelte";
  import LogPanel from "./LogPanel.svelte";

  let {
    app,
    now,
    onchanged,
    ondirty,
  }: { app: AppView; now: number; onchanged: () => void; /** Edits not saved yet: leaving the tab asks first. */ ondirty?: (dirty: boolean) => void } = $props();

  let error = $state("");
  let busy = $state(false);
  let oneOff = $state("");
  // Row being edited: index into app.tasks, or -1 for a new task.
  let editing = $state<number | null>(null);
  let draft = $state<TaskSpec>({ name: "", command: "" });

  /** The task as it was when its editor opened. */
  let before = $state<TaskSpec>({ name: "", command: "" });
  const dirty = $derived(editing !== null && (draft.name !== before.name || draft.command !== before.command));
  $effect(() => {
    ondirty?.(dirty);
    return () => ondirty?.(false);
  });

  // Job scripts found in the app folder (build, test, migrate, install), so nobody has to guess.
  // With a keeprun.json, its tasks come first and the scripts it replaced (package.json) follow.
  let found = $state<Suggestion[]>([]);
  /** What the scan says about the project file, e.g. a keeprun.json that is not valid and was ignored. */
  let foundNotes = $state<string[]>([]);
  /** The task whose remove button was clicked once: the second click removes it. */
  let removing = $state<number | null>(null);
  // The app list is polled and each poll is a new object. Rescan only when the folder changes.
  const folder = $derived(app.cwd);
  $effect(() => {
    const cwd = folder;
    let stale = false;
    desktop
      .detect(cwd)
      .then((d) => {
        // Only one-off jobs. Server scripts (start, dev, serve) are the app's own command.
        if (stale) return;
        found = [...d.tasks, ...(d.found_tasks ?? [])];
        foundNotes = d.warnings ?? [];
      })
      .catch((e) => {
        if (stale) return;
        found = [];
        // The list below is empty because the scan failed, not because the project has no tasks.
        foundNotes = [String((e as Error)?.message ?? e)];
      });
    return () => {
      stale = true;
    };
  });
  const available = $derived(found.filter((s) => !app.tasks.some((task) => task.command === s.command)));

  // An update with the project's own command runs that one, and the other steps on demand only.
  const ORDER = ["install", "build", "migrate", "update"] as const;
  const stepOf = (name: string) => ORDER.find((s) => app.steps?.[s] === name && (s === "update" || !app.steps?.update));
  /** When Keeprun runs a task by itself. Empty: only on demand. */
  function when(name: string): string {
    const step = stepOf(name);
    const inUpdate = step && t(step === "install" ? "tasks.whenInstall" : step === "migrate" ? "tasks.whenMigrate" : "tasks.whenUpdate");
    return [app.before_start === name && t("tasks.whenBeforeStart"), inUpdate].filter(Boolean).join(" · ");
  }
  // Rows are indexes into app.tasks, which the editor saves by.
  const rows = $derived(app.tasks.map((_, i) => i));
  const place = (i: number) => ORDER.findIndex((s) => s === stepOf(app.tasks[i].name));
  const steps = $derived(rows.filter((i) => when(app.tasks[i].name)).sort((a, b) => place(a) - place(b)));
  const others = $derived(rows.filter((i) => !when(app.tasks[i].name)));

  const run = $derived(app.task);
  const running = $derived(run?.running ?? false);
  const appStopped = $derived(app.state === "stopped" || app.state === "exited" || app.state === "failed");

  async function act(fn: () => Promise<unknown>) {
    busy = true;
    error = "";
    try {
      await fn();
    } catch (e) {
      error = (e as Error).message;
    } finally {
      busy = false;
      onchanged();
    }
  }

  const runSaved = (name: string) => act(() => api.runTask(app.id, { name }));
  const stopTask = () => act(() => api.stopTask(app.id));

  function runOneOff(e: SubmitEvent) {
    e.preventDefault();
    const command = oneOff.trim();
    if (!command) return;
    act(async () => {
      await api.runTask(app.id, { command });
      oneOff = "";
    });
  }

  function edit(i: number) {
    editing = i;
    draft = i >= 0 ? { ...app.tasks[i] } : { name: "", command: oneOff.trim() };
    before = { ...draft };
    error = "";
  }

  function saveTask(e: SubmitEvent) {
    e.preventDefault();
    const tasks = [...app.tasks];
    if (editing === -1) tasks.push({ ...draft });
    else if (editing !== null) tasks[editing] = { ...draft };
    act(async () => {
      await api.update(app.id, { tasks });
      editing = null;
    });
  }

  const runFound = (s: Suggestion) => act(() => api.runTask(app.id, { command: s.command }));

  function saveFound(s: Suggestion) {
    let name = s.name;
    for (let n = 2; app.tasks.some((task) => task.name === name); n++) name = `${s.name} ${n}`;
    act(() => api.update(app.id, { tasks: [...app.tasks, { name, command: s.command }] }));
  }

  function removeTask(i: number) {
    removing = null;
    act(() => api.update(app.id, { tasks: app.tasks.filter((_, j) => j !== i) }));
  }

  const status = $derived.by(() => {
    if (!run) return "";
    if (run.running) return t("tasks.runningFor", { duration: formatDuration(now - run.started_at) });
    const duration = run.finished_at ? formatDuration(run.finished_at - run.started_at) : null;
    if (run.exit_code === 0) return duration ? t("tasks.finishedIn", { duration }) : t("tasks.finished");
    if (run.exit_code === null) return duration ? t("tasks.stoppedIn", { duration }) : t("tasks.stopped");
    const code = run.exit_code;
    return duration ? t("tasks.failedIn", { code, duration }) : t("tasks.failed", { code });
  });
</script>

<div class="flex min-h-0 flex-1 flex-col">
  <div class="max-h-[50%] shrink-0 overflow-auto border-b border-border px-6 py-4">
    <h3 class="mb-2 text-xs font-medium text-fg-muted">{t("tasks.saved")}</h3>
    <ul class="mb-2 flex flex-col overflow-hidden rounded-md border border-border">
      <!-- The app's own command first: with the steps of an update, all that makes the app run. -->
      <li class="flex items-center gap-3 border-b border-border px-3 py-1.5 last:border-0 hover:bg-bg-hover">
        {@render what("kr start", t("tasks.whenStart"), app.command)}
        <button class="btn !h-7" onclick={() => act(() => api.start(app.id))} disabled={busy || running || !appStopped} title={t("tasks.runName", { name: "kr start" })}>
          <Play size={12} class="flip-rtl" /> {t("common.run")}
        </button>
      </li>
      {#each steps as i (app.tasks[i].name)}{@render row(i)}{/each}
    </ul>
    {#if app.project}<p class="hint !mt-0">{t("tasks.followsFile", { file: "keeprun.json" })}</p>{/if}

    <h3 class="mt-4 mb-2 text-xs font-medium text-fg-muted">{t("tasks.other")}</h3>
    <p class="hint !mt-0 mb-2">{t("tasks.intro")}</p>
    {#if others.length || editing === -1}
      <ul class="flex flex-col overflow-hidden rounded-md border border-border">
        {#each others as i (app.tasks[i].name)}{@render row(i)}{/each}
        {#if editing === -1}{@render editor()}{/if}
      </ul>
    {/if}

    {#each foundNotes as note (note)}
      <p class="alert alert-warn mt-3 flex items-start gap-2" role="status">
        <TriangleAlert size={15} class="mt-0.5 shrink-0" aria-hidden="true" />
        <span class="selectable" dir="ltr">{note}</span>
      </p>
    {/each}

    {#if available.length}
      <h3 class="mt-4 mb-2 text-xs font-medium text-fg-muted">{t("tasks.available")}</h3>
      <ul class="flex flex-col overflow-hidden rounded-md border border-border">
        {#each available as s (s.command)}
          <li class="flex items-center gap-3 border-b border-border px-3 py-1.5 last:border-0 hover:bg-bg-hover">
            <span class="w-40 shrink-0 truncate font-mono text-[13px]" title={s.label}>{s.name}</span>
            <span class="selectable min-w-0 flex-1 truncate font-mono text-xs text-fg-muted" title={s.detail ?? s.label}>{s.detail ?? s.label}</span>
            <button class="btn-icon" onclick={() => saveFound(s)} title={t("tasks.saveName", { name: s.name })} disabled={busy}><Plus size={14} /></button>
            <button class="btn !h-7" onclick={() => runFound(s)} disabled={busy || running} title={running ? t("tasks.aTaskRunning") : t("tasks.runName", { name: s.label })}>
              <Play size={12} class="flip-rtl" /> {t("common.run")}
            </button>
          </li>
        {/each}
      </ul>
    {/if}

    <div class="mt-3 flex items-center gap-2">
      {#if editing === null}
        <button class="btn" onclick={() => edit(-1)} disabled={busy}><Plus size={14} /> {t("tasks.add")}</button>
      {/if}
      <form class="flex flex-1 gap-2" onsubmit={runOneOff}>
        <input
          class="input font-mono"
          bind:value={oneOff}
          placeholder={t("tasks.oneOffPlaceholder")}
          spellcheck="false"
          aria-label={t("tasks.oneOffLabel")}
        />
        <button class="btn" type="submit" disabled={busy || running || !oneOff.trim()}><Play size={12} class="flip-rtl" /> {t("common.run")}</button>
      </form>
    </div>

    {#if error}<p class="selectable alert mt-3" role="alert">{error}</p>{/if}
  </div>

  {#if run}
    <div class="flex items-center gap-3 border-b border-border px-6 py-2 text-[13px]">
      <span class="min-w-0 truncate font-medium" title={run.command}>{run.name ?? run.command}</span>
      <span
        class="inline-flex shrink-0 items-center gap-1.5 {running ? 'text-accent' : run.exit_code === 0 ? 'text-fg-muted' : 'text-danger'}"
        title={t("tasks.started", { time: formatTime(run.started_at, true) })}
        role={running ? undefined : "status"}
      >
        <!-- Its time ticks every second, which a screen reader would read out each time: only
             the end is announced. A build can print nothing for minutes: the spinner says it is alive. -->
        {#if running}<LoaderCircle size={13} class="animate-spin motion-reduce:animate-none" aria-hidden="true" />{/if}
        {status}
      </span>
      <div class="flex-1"></div>
      {#if running}
        <button class="btn !h-7" onclick={stopTask} disabled={busy}><Square size={12} /> {t("tasks.stop")}</button>
      {/if}
    </div>
    {#key run.started_at}
      <LogPanel appId={app.id} cwd={app.cwd} taskSince={run.started_at} />
    {/key}
  {:else}
    <p class="px-6 py-4 text-[13px] text-fg-muted">{t("tasks.outputHere")}</p>
  {/if}
</div>

{#snippet what(name: string, note: string, command: string)}
  <span class="w-32 shrink-0 truncate font-mono text-[13px]" dir="ltr" title={name}>{name}</span>
  <span class="min-w-0 flex-1">
    {#if note}<span class="block truncate text-xs" title={note} dir="auto">{note}</span>{/if}
    <span class="selectable block truncate font-mono text-xs text-fg-muted" title={command}>{command}</span>
  </span>
{/snippet}

{#snippet row(i: number)}
  {@const task = app.tasks[i]}
  {#if editing === i}
    {@render editor()}
  {:else}
    <li class="flex items-center gap-3 border-b border-border px-3 py-1.5 last:border-0 hover:bg-bg-hover">
      {@render what(taskCommand(task.name), when(task.name) || (task.about ?? ""), task.command)}
      <button class="btn-icon" onclick={() => edit(i)} title={t("tasks.edit", { name: task.name })} disabled={busy}><Pencil size={14} /></button>
      {#if removing === i}
        <!-- A saved task cannot be brought back: one more click, and a way out. -->
        <button class="btn btn-danger !h-7" onclick={() => removeTask(i)} disabled={busy}>{t("tasks.remove", { name: task.name })}</button>
        <button class="btn !h-7" onclick={() => (removing = null)}>{t("common.cancel")}</button>
      {:else}
        <button class="btn-icon" onclick={() => (removing = i)} title={t("tasks.remove", { name: task.name })} disabled={busy}><Trash2 size={14} /></button>
      {/if}
      <button class="btn !h-7" onclick={() => runSaved(task.name)} disabled={busy || running} title={running ? t("tasks.aTaskRunning") : t("tasks.runName", { name: task.name })}>
        <Play size={12} class="flip-rtl" /> {t("common.run")}
      </button>
    </li>
  {/if}
{/snippet}

{#snippet editor()}
  <li class="border-b border-border bg-bg-subtle px-3 py-2 last:border-0">
    <form class="flex items-center gap-2" onsubmit={saveTask}>
      <!-- svelte-ignore a11y_autofocus -->
      <input class="input w-40 shrink-0" bind:value={draft.name} placeholder="migrate" required aria-label={t("tasks.nameLabel")} autofocus />
      <input
        class="input flex-1 font-mono"
        bind:value={draft.command}
        placeholder="npm run db:migrate"
        required
        spellcheck="false"
        aria-label={t("tasks.commandLabel")}
      />
      <button type="button" class="btn" onclick={() => (editing = null)}>{t("common.cancel")}</button>
      <button type="submit" class="btn btn-primary" disabled={busy}>{t("common.save")}</button>
    </form>
  </li>
{/snippet}
