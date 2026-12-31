<script lang="ts">
  import { ArrowDown, Copy, Eraser, History, Pause, Play, Search } from "@lucide/svelte";
  import { api, config, formatTime, isErrorLine, type LogLine, type LogFeed } from "./api";
  import { locale, t } from "./i18n/index.svelte";
  import { keyOf } from "./keys";
  import { addLines, currentRun } from "./logLines";
  import SourceText from "./SourceText.svelte";

  // `taskSince` shows only task output from that time on (used by the Tasks tab).
  // `cwd` is the app folder, which relative file paths in the output start from.
  let { appId, cwd, taskSince }: { appId: string; cwd: string; taskSince?: number } = $props();

  // `seq` keys the rows, so dropping old lines does not redraw every row.
  type Row = LogLine & { seq: number };
  let lines = $state<Row[]>([]);
  /** The run before the current one, while it is shown in place of the live output. */
  let previous = $state<Row[] | null>(null);
  let paused = $state(false);
  let query = $state("");
  let errorsOnly = $state(false);
  let connected = $state(false);
  let atBottom = $state(true);
  let copied = $state(false);
  /** A file path in the output could not be opened. */
  let fileError = $state("");
  let fileErrorTimer: ReturnType<typeof setTimeout> | undefined;
  function showFileError(message: string) {
    fileError = message;
    clearTimeout(fileErrorTimer);
    fileErrorTimer = setTimeout(() => (fileError = ""), 8000);
  }
  let scroller: HTMLDivElement | undefined = $state();
  let searchInput: HTMLInputElement | undefined = $state();
  let pending: Row[] = [];
  let seq = 0;
  /** Lines held while paused or scrolled up, shown on the Latest button. */
  let held = $state(0);
  /** On connect the agent replays its buffer. It is collected until it stops arriving, then
   * only the lines not shown yet are added, so a reconnect never redraws the pane. */
  let replay = false;
  /** The first replay has arrived. Until then the pane stays empty, without a placeholder. */
  let ready = $state(false);
  /** Shown as offline only after a moment, so a quick reconnect does not flash. */
  let offline = $state(false);
  /** The stream was live and broke. Before the first connect it is only "connecting". */
  let lost = $state(false);
  /** Time of the last line when the pane was cleared: a replay does not bring those back. */
  let clearedAt = -1;

  const same = (a: LogLine, b: LogLine) =>
    a.ts === b.ts && a.text === b.text && a.stream === b.stream && a.task === b.task;

  /** The replayed lines that are not shown yet. The replay ends with the newest lines, so
   * everything after the last shown line is new. Without it (the agent restarted and its
   * buffer started over), every replayed line is new. */
  function unseen(replayed: Row[]): Row[] {
    const fresh = replayed.filter((l) => l.ts > clearedAt);
    const last = lines[lines.length - 1];
    if (!last) return fresh;
    for (let i = fresh.length - 1; i >= 0; i--) if (same(fresh[i], last)) return fresh.slice(i + 1);
    return fresh;
  }

  // Scrolled up, new lines wait: the text being read stays put until you scroll down.
  const holding = $derived(paused || !atBottom);

  const visible = $derived.by(() => {
    const q = query.toLowerCase();
    return (previous ?? (taskSince === undefined ? currentRun(lines) : lines)).filter(
      (l) =>
        (taskSince === undefined || (l.task && l.ts >= taskSince)) &&
        (!errorsOnly || isErrorLine(l)) &&
        (!q || l.text.toLowerCase().includes(q)),
    );
  });

  function flush() {
    if (pending.length === 0 || replay) return;
    // Scrolled up in the output of a run that is over: the new run shows, or the page would
    // go on showing the old one. Paused, it stays until the user resumes.
    const begins = pending.some((l) => l.new_run && !!l.task === (taskSince !== undefined));
    if (paused || (!atBottom && !begins)) return;
    if (begins) atBottom = true;
    const next = addLines(lines, pending);
    pending = [];
    held = 0;
    lines = next.length > config.logMaxLines ? next.slice(next.length - config.logMaxLines) : next;
  }

  // The app list is polled and each poll is a new object. Reconnect only when the app changes,
  // not every second: that cleared the pane, flashed "Connecting" and replayed the buffer.
  const currentId = $derived(appId);

  $effect(() => {
    const id = currentId;
    lines = [];
    previous = null;
    pending = [];
    let ws: LogFeed | null = null;
    let closed = false;
    held = 0;
    replay = false;
    ready = false;
    offline = false;
    lost = false;
    clearedAt = -1;
    let retry: ReturnType<typeof setTimeout>;
    // "Connecting" shows only when it takes a while, never for a normal connect.
    let offlineTimer: ReturnType<typeof setTimeout> | undefined = setTimeout(() => (offline = true), 3000);
    let settle: ReturnType<typeof setTimeout> | undefined;
    let frame = 0;

    const schedule = () => {
      // Batch per animation frame so busy apps do not freeze the UI.
      if (!frame)
        frame = requestAnimationFrame(() => {
          frame = 0;
          flush();
          held = pending.length;
        });
    };
    // The replay is over once lines stop arriving for a moment, or right away when it is empty.
    const endReplay = () => {
      if (!replay) return;
      replay = false;
      ready = true;
      pending = unseen(pending);
      schedule();
    };

    const open = async () => {
      ws = await api.logSocket(id);
      ws.onopen = () => {
        connected = true;
        clearTimeout(offlineTimer);
        offline = false;
        lost = false;
        // The agent replays its buffer on connect, which repeats anything still pending.
        pending = [];
        replay = true;
        clearTimeout(settle);
        settle = setTimeout(endReplay, 300);
      };
      ws.onmessage = (e) => {
        pending.push({ ...JSON.parse(e.data), seq: seq++ });
        if (pending.length > config.logMaxLines) pending.splice(0, pending.length - config.logMaxLines);
        if (replay) {
          clearTimeout(settle);
          settle = setTimeout(endReplay, 100);
        } else schedule();
      };
      ws.onclose = () => {
        if (connected) {
          // It was live and is not any more: what shows below may be missing lines.
          lost = true;
          offlineTimer = setTimeout(() => (offline = true), 3000);
        }
        connected = false;
        if (!closed) retry = setTimeout(open, 2000);
      };
    };
    open();

    return () => {
      closed = true;
      clearTimeout(retry);
      clearTimeout(offlineTimer);
      clearTimeout(settle);
      if (frame) cancelAnimationFrame(frame);
      ws?.close();
    };
  });

  $effect(() => {
    if (!holding) flush();
  });

  $effect(() => {
    visible.length;
    if (scroller && atBottom) queueMicrotask(() => scroller && (scroller.scrollTop = scroller.scrollHeight));
  });

  function onScroll() {
    if (!scroller) return;
    atBottom = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 24;
  }

  function toBottom() {
    atBottom = true;
    if (scroller) scroller.scrollTop = scroller.scrollHeight;
  }

  async function togglePrevious() {
    if (previous) {
      previous = null;
      atBottom = true;
      return;
    }
    const id = appId;
    try {
      const rows = (await api.previousLogs(id)).map((l) => ({ ...l, seq: seq++ }));
      if (id !== appId) return;
      previous = rows;
      atBottom = true;
    } catch (e) {
      showFileError(String(e));
    }
  }

  function copy() {
    navigator.clipboard.writeText(visible.map((l) => l.text).join("\n"));
    copied = true;
    setTimeout(() => (copied = false), 1200);
  }

  function onkeydown(e: KeyboardEvent) {
    const typing = (e.target as HTMLElement)?.closest("input,textarea,select");
    if (e.key === "/" && !typing) {
      e.preventDefault();
      searchInput?.focus();
    } else if (e.key === "Escape" && e.target === searchInput) {
      query = "";
      searchInput?.blur();
    } else if (e.ctrlKey && keyOf(e) === "f") {
      e.preventDefault();
      searchInput?.focus();
      searchInput?.select();
    } else if (!typing && !e.ctrlKey && !e.altKey) {
      if (keyOf(e) === "p") paused = !paused;
      else if (keyOf(e) === "e") errorsOnly = !errorsOnly;
      else if (e.shiftKey && keyOf(e) === "g") toBottom();
    }
  }
</script>

<svelte:window {onkeydown} />

<div class="flex min-h-0 flex-1 flex-col">
  <div class="flex items-center gap-1.5 border-b border-border px-6 py-2">
    <label class="flex h-8 flex-1 items-center gap-2 rounded-md bg-bg-subtle px-2.5">
      <Search size={14} class="text-fg-muted" />
      <input
        bind:this={searchInput}
        bind:value={query}
        placeholder={t(taskSince === undefined ? "logs.search" : "logs.searchTask")}
        class="w-full bg-transparent text-[13px] outline-none placeholder:text-fg-muted"
      />
      {#if query}<span class="shrink-0 text-xs tabular-nums text-fg-muted">{t("logs.lines", { count: visible.length })}</span>{:else}<span class="kbd">/</span>{/if}
    </label>
    <button
      class="btn !h-8 {errorsOnly ? '!border-danger !text-danger' : ''}"
      onclick={() => (errorsOnly = !errorsOnly)}
      title={t("logs.errorsHint")}>{t("logs.errors")}</button
    >
    {#if taskSince === undefined}
      <button
        class="btn !h-8 {previous ? '!border-accent !text-accent' : ''}"
        aria-pressed={!!previous}
        onclick={togglePrevious}
        title={t("logs.previousHint")}><History size={14} aria-hidden="true" /> {t("logs.previous")}</button
      >
    {/if}
    <button class="btn-icon" disabled={!!previous} onclick={() => (paused = !paused)} title={t(paused ? "logs.resume" : "logs.pause")}>
      {#if paused}<Play size={15} class="flip-rtl" />{:else}<Pause size={15} />{/if}
    </button>
    <button class="btn-icon" onclick={copy} title={t("logs.copy")}><Copy size={15} /></button>
    <button
      class="btn-icon"
      disabled={!!previous}
      onclick={() => {
        clearedAt = Math.max(clearedAt, ...lines.map((l) => l.ts), ...pending.map((l) => l.ts));
        lines = [];
        pending = [];
        held = 0;
      }}
      title={t("logs.clear")}><Eraser size={15} /></button>
    <span class="min-w-20 text-end text-xs {offline ? 'text-warn' : 'text-fg-muted'}" role="status">
      {#if copied}{t("common.copied")}{:else if offline}{t(lost ? "logs.disconnected" : "logs.connecting")}{:else if previous}{t("logs.previous")}{:else if paused}{t("logs.paused")}{#if held}<span class="tabular-nums" dir="ltr"> +{held}</span>{/if}{:else if connected}{t("logs.live")}{/if}
    </span>
  </div>
  {#if fileError}
    <p class="selectable alert mx-6 mt-2" role="alert">{fileError}</p>
  {/if}
  <div class="relative min-h-0 flex-1">
    <div
      bind:this={scroller}
      onscroll={onScroll}
      class="selectable absolute inset-0 overflow-auto bg-log-bg px-6 py-2 font-mono text-[12.5px] leading-5"
      role="log"
      dir="ltr"
      aria-live="off"
    >
      {#if previous && previous.length === 0}
        <p class="text-fg-muted" dir={locale.lang.rtl ? "rtl" : "ltr"}>{t("logs.noPrevious")}</p>
      {:else if offline && visible.length === 0}
        <!-- Not "no output": nothing can arrive while the agent does not answer. -->
        <p class="text-warn" dir={locale.lang.rtl ? "rtl" : "ltr"}>{t(lost ? "logs.disconnected" : "logs.connecting")}</p>
      {:else if ready && visible.length === 0}
        <p class="text-fg-muted" dir={locale.lang.rtl ? "rtl" : "ltr"}>
          {t(query || errorsOnly ? "logs.noMatch" : taskSince === undefined ? "logs.noOutput" : "logs.noTaskOutput")}
        </p>
      {/if}
      {#each visible as l (l.seq)}
        <div class="flex gap-3">
          <span class="shrink-0 tabular-nums text-fg-muted/70">{formatTime(l.ts)}</span>
          {#if l.task && taskSince === undefined}
            <span class="shrink-0 select-none text-accent" title={t("logs.taskBadgeHint")}>{t("logs.taskBadge")}</span>
          {/if}
          <span
            class="min-w-0 whitespace-pre-wrap break-all {isErrorLine(l)
              ? 'text-danger'
              : l.level === 'warn'
                ? 'text-warn'
                : l.stream === 'system'
                  ? 'text-fg-muted'
                  : ''}"><SourceText text={l.text} {cwd} onerror={showFileError} /></span
          >
        </div>
      {/each}
    </div>
    {#if !atBottom}
      <button class="btn absolute bottom-4 end-6 shadow-md" onclick={toBottom}><ArrowDown size={14} /> {t("logs.latest")}{#if held}<span class="tabular-nums text-fg-muted">+{held}</span>{/if}</button>
    {/if}
  </div>
</div>
