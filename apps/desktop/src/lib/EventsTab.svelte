<script lang="ts">
  import type { AppView } from "./api";
  import EventsList from "./EventsList.svelte";
  import { t } from "./i18n/index.svelte";
  import { isDismissed, setDismissed } from "./prefs.svelte";

  let { app }: { app: AppView } = $props();

  const dismissed = $derived((app.notices ?? []).filter((n) => isDismissed(app.id, n)));
</script>

<div class="flex-1 overflow-auto px-6 py-4">
  {#if dismissed.length}
    <h2 class="mb-2 text-xs font-medium text-fg-muted">{t("overview.dismissed", { count: dismissed.length })}</h2>
    <ul class="mb-5 rounded-md border border-border text-[13px]">
      {#each dismissed as n (n.kind + n.text)}
        <li class="flex items-start gap-3 border-b border-border px-3 py-2 last:border-0">
          <p class="selectable min-w-0 flex-1 text-fg-muted" dir="ltr">{n.text}</p>
          <button class="shrink-0 text-xs hover:underline" onclick={() => setDismissed(app.id, n, false)}>{t("overview.showAgain")}</button>
        </li>
      {/each}
    </ul>
  {/if}
  <EventsList appId={app.id} limit={300} />
</div>
