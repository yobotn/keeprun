<script lang="ts">
  import { api, formatTime, type AppEvent, type EventKind } from "./api";
  import { t } from "./i18n/index.svelte";

  let { appId, limit = 100, compact = false }: { appId: string; limit?: number; compact?: boolean } = $props();

  let events = $state<AppEvent[]>([]);
  let error = $state("");

  // The app list is polled and each poll is a new object. Reload only when the app changes.
  const currentId = $derived(appId);

  $effect(() => {
    const id = currentId;
    let alive = true;
    const load = () =>
      api
        .events(id, limit)
        .then((e) => {
          if (alive) {
            events = e;
            error = "";
          }
        })
        .catch((e) => alive && (error = (e as Error).message));
    load();
    const t = setInterval(load, 2000);
    return () => {
      alive = false;
      clearInterval(t);
    };
  });

  const tone: Partial<Record<EventKind, string>> = {
    crashed: "text-danger",
    failed: "text-danger",
    "start-failed": "text-danger",
    "task-failed": "text-danger",
    "update-failed": "text-danger",
    restarted: "text-warn",
    started: "text-accent",
  };
</script>

<!-- A failed reload keeps the events already shown: only a list that never loaded shows the error alone. -->
{#if error}
  <p class="alert {events.length ? 'mb-2' : ''}" role="alert">{error}</p>
{/if}
{#if events.length === 0}
  {#if !error}<p class="text-sm text-fg-muted">{t("events.none")}</p>{/if}
{:else}
  <ol class="selectable flex flex-col">
    {#each events as e (e.id)}
      <li class="flex gap-4 py-1.5 text-[13px] {compact ? '' : 'border-b border-border last:border-0'}">
        <time class="w-28 shrink-0 tabular-nums text-fg-muted">{formatTime(e.ts, true)}</time>
        <span class={tone[e.kind] ?? ""} dir="auto">{e.message}</span>
        {#if e.user}
          <!-- The account name alone; the domain is in the tooltip. -->
          <span class="ms-auto shrink-0 text-fg-muted" title={e.user} dir="ltr">{e.user.split("\\").pop()}</span>
        {/if}
      </li>
    {/each}
  </ol>
{/if}
