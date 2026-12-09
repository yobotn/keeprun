<script lang="ts">
  import { FolderOpen, X } from "@lucide/svelte";
  import { open } from "@tauri-apps/plugin-dialog";
  import { languages, locale, setLocale, systemLang, t } from "./i18n/index.svelte";
  import { applyTheme, theme, type Theme } from "./theme.svelte";
  import { fetchIntervals, prefs, setEditor, setFetchMinutes, setGitNotify, setTray, type Editor } from "./prefs.svelte";
  import { desktop, formatMinutes } from "./api";

  let { onclose }: { onclose: () => void } = $props();
  let dialog: HTMLDialogElement;

  /** Parent folder for apps cloned from Git. Saved in a file the CLI reads too. */
  let cloneDir = $state("");
  let cloneError = $state("");

  $effect(() => {
    dialog.showModal();
    desktop.cloneDir().then((d) => (cloneDir = d)).catch(() => {});
  });

  async function saveCloneDir(dir: string) {
    cloneError = "";
    try {
      cloneDir = await desktop.setCloneDir(dir);
    } catch (e) {
      cloneError = String(e);
    }
  }

  async function pickCloneDir() {
    const dir = await open({ directory: true, multiple: false, defaultPath: cloneDir || undefined, title: t("common.chooseFolder") });
    if (typeof dir === "string") await saveCloneDir(dir);
  }

  const themes: [Theme, "prefs.themeSystem" | "prefs.themeLight" | "prefs.themeDark"][] = [
    ["system", "prefs.themeSystem"],
    ["light", "prefs.themeLight"],
    ["dark", "prefs.themeDark"],
  ];
</script>

<dialog bind:this={dialog} {onclose} class="dialog w-[520px] max-w-[calc(100vw-32px)]">
  <div class="flex flex-col gap-5 p-5">
    <div class="flex items-center justify-between">
      <h2 class="text-base font-semibold">{t("prefs.title")}</h2>
      <button type="button" class="btn-icon" onclick={() => dialog.close()} title={t("common.close")}><X size={16} /></button>
    </div>

    <div>
      <label class="label" for="p-lang">{t("prefs.language")}</label>
      <select id="p-lang" class="input" value={locale.choice} onchange={(e) => setLocale(e.currentTarget.value)}>
        <option value="system">{t("prefs.languageSystem", { language: systemLang.name })}</option>
        {#each languages as l (l.code)}
          <option value={l.code} lang={l.code} dir={l.rtl ? "rtl" : "ltr"}>{l.name}</option>
        {/each}
      </select>
    </div>

    <fieldset>
      <legend class="label">{t("prefs.theme")}</legend>
      <div class="inline-flex rounded-md border border-border p-0.5" role="radiogroup">
        {#each themes as [value, key] (value)}
          <button
            type="button"
            role="radio"
            aria-checked={theme.value === value}
            class="h-7 rounded px-3 text-[13px] {theme.value === value ? 'bg-bg-active font-medium' : 'text-fg-muted hover:text-fg'}"
            onclick={() => applyTheme(value)}>{t(key)}</button
          >
        {/each}
      </div>
    </fieldset>

    <div>
      <label class="label" for="p-editor">{t("prefs.editor")}</label>
      <select id="p-editor" class="input" value={prefs.editor} onchange={(e) => setEditor(e.currentTarget.value as Editor)}>
        <option value="auto">{t("prefs.editorAuto")}</option>
        <option value="vscode">Visual Studio Code</option>
        <option value="cursor">Cursor</option>
        <option value="windsurf">Windsurf</option>
        <option value="default">{t("prefs.editorDefault")}</option>
      </select>
      <p class="hint mt-1">{t("prefs.editorHint")}</p>
    </div>

    <div>
      <label class="label" for="p-clone">{t("prefs.cloneDir")}</label>
      <div class="flex gap-2">
        <input
          id="p-clone"
          class="input font-mono"
          bind:value={cloneDir}
          spellcheck="false"
          onchange={(e) => saveCloneDir(e.currentTarget.value)}
        />
        <button type="button" class="btn" onclick={pickCloneDir}><FolderOpen size={14} /> {t("common.browse")}</button>
      </div>
      {#if cloneError}<p class="alert mt-1" role="alert">{cloneError}</p>{/if}
      <p class="hint mt-1">{t("prefs.cloneDirHint")}</p>
    </div>

    <div>
      <label class="label" for="p-fetch">{t("prefs.gitFetch")}</label>
      <select
        id="p-fetch"
        class="input"
        value={prefs.gitFetchMinutes}
        onchange={(e) => setFetchMinutes(Number(e.currentTarget.value))}
      >
        {#each fetchIntervals as m (m)}
          <option value={m}>{m ? t("prefs.gitFetchEvery", { interval: formatMinutes(m) }) : t("prefs.gitFetchOff")}</option>
        {/each}
      </select>
      <p class="hint mt-1">{t("prefs.gitFetchHint")}</p>
    </div>

    {#if prefs.gitFetchMinutes}
      <label class="flex items-start gap-3">
        <span class="switch mt-0.5">
          <input type="checkbox" role="switch" checked={prefs.gitNotify} onchange={(e) => setGitNotify(e.currentTarget.checked)} />
          <span aria-hidden="true"></span>
        </span>
        <span>
          <span class="text-[13px] font-medium">{t("prefs.gitNotify")}</span>
          <span class="hint block">{t("prefs.gitNotifyHint")}</span>
        </span>
      </label>
    {/if}

    <label class="flex items-start gap-3">
      <span class="switch mt-0.5">
        <input type="checkbox" role="switch" checked={prefs.tray} onchange={(e) => setTray(e.currentTarget.checked)} />
        <span aria-hidden="true"></span>
      </span>
      <span>
        <span class="text-[13px] font-medium">{t("prefs.tray")}</span>
        <span class="hint block">{t(prefs.tray ? "prefs.trayHint" : "prefs.trayOffHint")}</span>
      </span>
    </label>
  </div>
</dialog>
