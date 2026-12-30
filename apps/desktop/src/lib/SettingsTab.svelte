<script lang="ts">
  import { untrack } from "svelte";
  import { open } from "@tauri-apps/plugin-dialog";
  import { FolderOpen } from "@lucide/svelte";
  import { api, desktop, isActive, isAutoPort, splitTags, type AppView, type RestartPolicy, type Suggestion } from "./api";
  import { t } from "./i18n/index.svelte";

  let {
    app,
    onsaved,
    onremoved,
    ondirty,
  }: { app: AppView; onsaved: () => void; onremoved: () => void; /** Edits not saved yet: leaving the tab asks first. */ ondirty?: (dirty: boolean) => void } = $props();

  let form = $state(fresh(untrack(() => app)));
  let loadedFor = "";
  let baseline = "";
  $effect(() => {
    if (app.id !== loadedFor) {
      loadedFor = app.id;
      form = fresh(app);
      baseline = JSON.stringify(form);
      suggestions = [];
    }
  });

  const BUILT_IN = ["NT AUTHORITY\\NetworkService", "NT AUTHORITY\\LocalService"];

  function fresh(a: AppView) {
    const account = a.run_as ?? "";
    const managed = account !== "" && !BUILT_IN.includes(account);
    return {
      run_as: managed ? "managed" : account,
      managed_account: managed ? account : "",
      name: a.name,
      cwd: a.cwd,
      command: a.command,
      restart: a.restart as RestartPolicy,
      max_restarts: a.max_restarts,
      autostart: a.autostart,
      watch_errors: a.watch_errors,
      health_check: a.health_check ?? "",
      health_restart: a.health_restart ?? false,
      before_start: a.before_start ?? "",
      auto_mode: !a.auto_update ? "off" : a.auto_update === "now" ? "now" : "at",
      auto_time: a.auto_update && a.auto_update !== "now" ? a.auto_update : "03:00",
      stop_to_build: a.stop_to_build ?? false,
      update_task: a.update_task ?? "",
      update_self_restart: a.update_self_restart ?? false,
      tags: a.tags.join(", "),
      port: a.env.PORT ?? "",
    };
  }

  const portValid = $derived(
    form.port.trim() === "" || isAutoPort(form.port) || (/^\d{1,5}$/.test(form.port.trim()) && +form.port >= 1 && +form.port <= 65535),
  );

  const dirty = $derived(JSON.stringify(form) !== baseline);
  $effect(() => {
    ondirty?.(dirty);
    return () => ondirty?.(false);
  });
  let error = $state("");
  let removingApp = $state(false);
  let saved = $state(false);
  let saving = $state(false);
  let confirmRemove = $state(false);
  let suggestions = $state<Suggestion[]>([]);

  async function browse() {
    const dir = await open({ directory: true, multiple: false, defaultPath: form.cwd, title: t("common.chooseFolder") });
    if (typeof dir === "string") form.cwd = dir;
  }

  async function detect() {
    error = "";
    try {
      suggestions = (await desktop.detect(form.cwd)).suggestions;
      if (!suggestions.length) error = t("settings.nothingDetected");
    } catch (e) {
      error = String(e);
    }
  }

  async function save(e: SubmitEvent) {
    e.preventDefault();
    error = "";
    if (!portValid) {
      error = t("settings.portInvalid");
      return;
    }
    saving = true;
    // Only send env when the port changed, so this form never overwrites Environment edits.
    const port = form.port.trim();
    let env: Record<string, string> | undefined;
    if (port !== (app.env.PORT ?? "")) {
      env = { ...app.env };
      if (port) env.PORT = port;
      else delete env.PORT;
    }
    // Sent only when changed: an older agent does not know it.
    const run_as = form.run_as === "managed" ? form.managed_account.trim() : form.run_as;
    try {
      const v = await api.update(app.id, {
        ...(env ? { env } : {}),
        ...(run_as !== (app.run_as ?? "") ? { run_as } : {}),
        name: form.name,
        cwd: form.cwd,
        command: form.command,
        restart: form.restart,
        max_restarts: Number(form.max_restarts) || 0,
        autostart: form.autostart,
        watch_errors: form.watch_errors,
        health_check: form.health_check.trim(),
        health_restart: form.health_restart,
        before_start: form.before_start,
        auto_update: form.auto_mode === "off" ? "" : form.auto_mode === "now" ? "now" : form.auto_time,
        stop_to_build: form.stop_to_build,
        update_task: form.update_task,
        update_self_restart: form.update_task !== "" && form.update_self_restart,
        tags: splitTags(form.tags),
      });
      form = fresh(v);
      baseline = JSON.stringify(form);
      saved = true;
      setTimeout(() => (saved = false), 2500);
      onsaved();
    } catch (err) {
      error = (err as Error).message;
    } finally {
      saving = false;
    }
  }

  async function remove() {
    if (removingApp) return;
    error = "";
    removingApp = true;
    try {
      await api.remove(app.id);
      onremoved();
    } catch (e) {
      error = (e as Error).message;
      confirmRemove = false;
    } finally {
      removingApp = false;
    }
  }
</script>

<form onsubmit={save} class="flex min-h-0 flex-1 flex-col">
  <div class="flex-1 overflow-auto px-6 py-5">
    <div class="flex max-w-2xl flex-col gap-5">
      <div>
        <label class="label" for="s-name">{t("settings.name")}</label>
        <input id="s-name" class="input" bind:value={form.name} required />
        <p class="hint">{@render withCode(t("settings.idHint", { id: "\u0000id\u0000" }), { id: app.id })}</p>
      </div>

      <div>
        <label class="label" for="s-cwd">{t("settings.folder")}</label>
        <div class="flex gap-2">
          <input id="s-cwd" class="input font-mono" bind:value={form.cwd} required />
          <button type="button" class="btn" onclick={browse}><FolderOpen size={14} /> {t("common.browse")}</button>
        </div>
      </div>

      <div>
        <label class="label" for="s-cmd">{t("settings.command")}</label>
        <div class="flex gap-2">
          <input id="s-cmd" class="input font-mono" bind:value={form.command} required spellcheck="false" />
          <button type="button" class="btn" onclick={detect}>{t("settings.detect")}</button>
        </div>
        {#if suggestions.length}
          <div class="mt-2 flex flex-col overflow-hidden rounded-md border border-border">
            {#each suggestions as s}
              <button
                type="button"
                class="flex items-baseline gap-3 px-3 py-1.5 text-start text-[13px] hover:bg-bg-hover"
                onclick={() => {
                  form.command = s.command;
                  suggestions = [];
                }}
              >
                <span class="font-medium">{s.label}</span>
                {#if s.detail}<span class="truncate font-mono text-xs text-fg-muted">{s.detail}</span>{/if}
              </button>
            {/each}
          </div>
        {/if}
        <p class="hint">{t("settings.commandHint")}</p>
      </div>

      <div>
        <label class="label" for="s-port">{t("settings.port")}</label>
        <div class="flex items-center gap-3">
          <input
            id="s-port"
            class="input w-32 tabular-nums {portValid ? '' : '!border-danger'}"
            bind:value={form.port}
            maxlength="5"
            placeholder={t("common.none")}
          />
          {#if !isAutoPort(form.port)}
            <button type="button" class="text-xs text-fg-muted hover:text-fg hover:underline" onclick={() => (form.port = "auto")}>
              {t("settings.autoPort")}
            </button>
          {/if}
        </div>
        <p class="hint">
          {@render withCode(t("settings.portHint", { port: "\u0000port\u0000", urls: "\u0000urls\u0000" }), {
            port: "%PORT%",
            urls: "ASPNETCORE_URLS",
          })}
        </p>
      </div>

      <div class="grid grid-cols-2 gap-4">
        <div>
          <label class="label" for="s-restart">{t("settings.restart")}</label>
          <select id="s-restart" class="input" bind:value={form.restart}>
            <option value="on-failure">{t("settings.restartOnFailure")}</option>
            <option value="always">{t("settings.restartAlways")}</option>
            <option value="never">{t("settings.restartNever")}</option>
          </select>
        </div>
        <div>
          <label class="label" for="s-max">{t("settings.maxRestarts")}</label>
          <input id="s-max" class="input" type="number" min="0" bind:value={form.max_restarts} disabled={form.restart === "never"} />
          <p class="hint">{t("settings.maxRestartsHint")}</p>
        </div>
      </div>

      <label class="flex items-start gap-3">
        <input type="checkbox" class="mt-0.5 size-4 accent-[var(--accent)]" bind:checked={form.autostart} />
        <span>
          <span class="text-[13px] font-medium">{t("settings.autostart")}</span>
          <span class="hint block">{t("settings.autostartHint")}</span>
        </span>
      </label>

      <label class="flex items-start gap-3">
        <input type="checkbox" class="mt-0.5 size-4 accent-[var(--accent)]" bind:checked={form.watch_errors} />
        <span>
          <span class="text-[13px] font-medium">{t("settings.watchErrors")}</span>
          <span class="hint block">{t("settings.watchErrorsHint")}</span>
        </span>
      </label>

      <div>
        <label class="label" for="s-health">{t("settings.health")}</label>
        <input id="s-health" class="input font-mono" bind:value={form.health_check} placeholder="/health" dir="ltr" spellcheck="false" />
        <p class="hint">{t("settings.healthHint")}</p>
        <label class="mt-2 flex items-start gap-3">
          <input
            type="checkbox"
            class="mt-0.5 size-4 accent-[var(--accent)]"
            bind:checked={form.health_restart}
            disabled={!form.health_check.trim()}
          />
          <span>
            <span class="text-[13px] font-medium">{t("settings.healthRestart")}</span>
            <span class="hint block">{t("settings.healthRestartHint")}</span>
          </span>
        </label>
      </div>

      {#if app.tasks.length}
        <div>
          <label class="label" for="s-before">{t("settings.beforeStart")}</label>
          <select id="s-before" class="input w-64" bind:value={form.before_start}>
            <option value="">{t("common.none")}</option>
            {#each app.tasks as task (task.name)}
              <option value={task.name}>{task.name}</option>
            {/each}
          </select>
          <p class="hint">{t("settings.beforeStartHint")}</p>
        </div>
      {/if}

      <div>
        <label class="label" for="s-auto">{t("settings.autoUpdate")}</label>
        <div class="flex gap-2">
          <select id="s-auto" class="input w-72" bind:value={form.auto_mode}>
            <option value="off">{t("settings.autoUpdateOff")}</option>
            <option value="now">{t("settings.autoUpdateNow")}</option>
            <option value="at">{t("settings.autoUpdateAt")}</option>
          </select>
          {#if form.auto_mode === "at"}
            <input class="input w-28 tabular-nums" type="time" bind:value={form.auto_time} required aria-label={t("settings.autoUpdateTime")} />
          {/if}
        </div>
        <p class="hint">{t("settings.autoUpdateHint")}</p>
        {#if app.tasks.length}
          <div class="mt-3">
            <label class="label" for="s-update">{t("settings.updateHow")}</label>
            <select id="s-update" class="input w-72" bind:value={form.update_task}>
              <option value="">{t("settings.updateHowSteps")}</option>
              {#each app.tasks as task (task.name)}
                <option value={task.name}>{t("settings.updateHowTask", { task: task.name })}</option>
              {/each}
            </select>
            <p class="hint">{t("settings.updateHowHint")}</p>
          </div>
          {#if form.update_task}
            <label class="mt-2 flex items-start gap-3">
              <input type="checkbox" class="mt-0.5 size-4 accent-[var(--accent)]" bind:checked={form.update_self_restart} />
              <span>
                <span class="text-[13px] font-medium">{t("settings.updateSelf")}</span>
                <span class="hint block">{t("settings.updateSelfHint")}</span>
              </span>
            </label>
          {/if}
        {/if}
        <label class="mt-2 flex items-start gap-3">
          <input type="checkbox" class="mt-0.5 size-4 accent-[var(--accent)]" bind:checked={form.stop_to_build} />
          <span>
            <span class="text-[13px] font-medium">{t("settings.stopToBuild")}</span>
            <span class="hint block">{t("settings.stopToBuildHint")}</span>
          </span>
        </label>
      </div>

      <div>
        <label class="label" for="s-run-as">{t("settings.runAs")}</label>
        <div class="flex gap-2">
          <select id="s-run-as" class="input w-72" bind:value={form.run_as}>
            <option value="">LocalSystem</option>
            <option value={BUILT_IN[0]}>NetworkService</option>
            <option value={BUILT_IN[1]}>LocalService</option>
            <option value="managed">{t("settings.runAsManaged")}</option>
          </select>
          {#if form.run_as === "managed"}
            <input
              class="input flex-1 font-mono"
              bind:value={form.managed_account}
              placeholder="CONTOSO\web-app$"
              dir="ltr"
              spellcheck="false"
              required
              aria-label={t("settings.runAsManaged")}
            />
          {/if}
        </div>
        <p class="hint">{t("settings.runAsHint")}</p>
      </div>

      <div>
        <label class="label" for="s-tags">{t("settings.tags")}</label>
        <input id="s-tags" class="input" bind:value={form.tags} placeholder={t("settings.tagsPlaceholder")} />
        <p class="hint">{t("settings.tagsHint")}</p>
      </div>

      <div class="mt-4 rounded-lg border border-border p-4">
        <h3 class="text-[13px] font-semibold">{t("settings.removeTitle")}</h3>
        <p class="hint">{t("settings.removeHint")}</p>
        <div class="mt-3 flex gap-2">
          {#if confirmRemove}
            <button type="button" class="btn btn-danger" onclick={remove} disabled={removingApp}>{t("settings.removeName", { name: app.name })}</button>
            <button type="button" class="btn" onclick={() => (confirmRemove = false)}>{t("common.cancel")}</button>
          {:else}
            <button
              type="button"
              class="btn btn-danger"
              disabled={isActive(app.state)}
              title={isActive(app.state) ? t("settings.stopFirst") : ""}
              onclick={() => (confirmRemove = true)}>{t("common.remove")}</button
            >
            <!-- A disabled button cannot be reached with the keyboard, so its reason is said here too. -->
            {#if isActive(app.state)}<span class="self-center text-xs text-fg-muted">{t("settings.stopFirst")}</span>{/if}
          {/if}
        </div>
      </div>
    </div>
  </div>

  {#if error || dirty || saved}
    <div class="flex items-center gap-3 border-t border-border px-6 py-3">
      {#if error}
        <p class="alert flex-1" role="alert">{error}</p>
      {:else if saved}
        <p class="flex-1 text-sm text-fg-muted">{t("common.saved")}{isActive(app.state) ? ` ${t("settings.restartToApply")}` : ""}</p>
      {:else}
        <p class="flex-1 text-sm text-fg-muted">{t("common.unsaved")}</p>
      {/if}
      {#if dirty}
        <button type="button" class="btn" onclick={() => (form = fresh(app), baseline = JSON.stringify(form))}>{t("common.discard")}</button>
        <button type="submit" class="btn btn-primary" disabled={saving}>{t(saving ? "common.saving" : "common.save")}</button>
      {/if}
    </div>
  {/if}
</form>

{#snippet withCode(text: string, codes: Record<string, string>)}
  {#each text.split("\u0000") as part, i}{#if i % 2 === 1}<span class="font-mono">{codes[part] ?? part}</span>{:else}{part}{/if}{/each}
{/snippet}
