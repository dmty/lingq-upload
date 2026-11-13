<script lang="ts">
  import "../app.css";
  import "@fontsource-variable/literata";
  import "@fontsource-variable/nunito/wght.css";
  import { onMount } from "svelte";
  import { page } from "$app/state";
  import { afterNavigate, goto } from "$app/navigation";
  import { check } from "@tauri-apps/plugin-updater";
  import { relaunch } from "@tauri-apps/plugin-process";
  import Button from "$lib/components/Button.svelte";
  import { commands } from "$lib/ipc/bindings";
  import { library } from "$lib/stores/library.svelte";
  import { libraryUrl } from "$lib/library-url";
  import { joinKey } from "$lib/identity";
  import { languagesStore } from "$lib/stores/languages.svelte";
  import { sidebar } from "$lib/stores/sidebar.svelte";
  import { toolbarTitle } from "$lib/stores/toolbar.svelte";
  import { navigationHistory } from "$lib/stores/navigation.svelte";
  import { SETTINGS_WINDOW_LABEL, openSettings } from "$lib/settings-window";

  let { children } = $props();

  const isActive = (path: string) => page.url.pathname.startsWith(path);

  // Library routes load on mount; anywhere else the shell has to, or the
  // sidebar would have no languages to offer until Library is visited.
  onMount(() => {
    if (library.status === "idle") void library.load();
  });

  const languageDisplay = new Intl.DisplayNames(["en"], { type: "language" });
  const languageCollator = new Intl.Collator("en");

  function languageLabel(code: string): string {
    try {
      return languageDisplay.of(code) ?? code;
    } catch {
      return code;
    }
  }

  const languages = $derived.by(() =>
    [...new Set((library.index?.entries ?? []).map((e) => e.language))]
      .map((code) => ({ code, label: languageLabel(code) }))
      .sort(
        (a, b) =>
          languageCollator.compare(a.label, b.label) ||
          a.code.localeCompare(b.code),
      ),
  );

  const onLibrary = $derived(page.url.pathname === "/library");
  const currentLanguage = $derived(
    onLibrary ? (page.url.searchParams.get("language") ?? "") : "",
  );
  const currentQuery = $derived(
    onLibrary ? (page.url.searchParams.get("q") ?? "") : "",
  );

  // Quick upload starts blank unless the current route already names a
  // destination: a project route pins both language and collection, the
  // Library's language filter pins only the language.
  const uploadHref = $derived.by(() => {
    const projectKey = page.params.projectId ?? "";
    const entry = projectKey
      ? (library.index?.entries.find((e) => joinKey(e.id) === projectKey) ??
        null)
      : null;
    const params = new URLSearchParams();
    const language = entry?.language ?? currentLanguage;
    if (language) params.set("language", language);
    if (entry?.lingq_collection_id != null) {
      params.set("collection", String(entry.lingq_collection_id));
    }
    const suffix = params.toString();
    return suffix ? `/upload?${suffix}` : "/upload";
  });

  // Every sidebar row leads with a symbol, as Finder's and Mail's do.
  const allIcon =
    "M3 3.5h2.6v9H3z M6.6 3.5h2.6v9H6.6z" + " M10.5 4.1l2.4-.5 1.6 8.3-2.4.5z";
  const languageIcon =
    "M3 3.2h7.4a1.4 1.4 0 011.4 1.4v8.2H4.4A1.4 1.4 0 013 11.4z" +
    " M5.2 6h4.2 M5.2 8.2h3";

  const gearIcon =
    "M6.81 3.25L6.97 1.48L9.03 1.48L9.19 3.25A4.9 4.9 0 0 1 10.52 3.80" +
    "L11.88 2.66L13.34 4.12L12.20 5.48A4.9 4.9 0 0 1 12.75 6.81" +
    "L14.52 6.97L14.52 9.03L12.75 9.19A4.9 4.9 0 0 1 12.20 10.52" +
    "L13.34 11.88L11.88 13.34L10.52 12.20A4.9 4.9 0 0 1 9.19 12.75" +
    "L9.03 14.52L6.97 14.52L6.81 12.75A4.9 4.9 0 0 1 5.48 12.20" +
    "L4.12 13.34L2.66 11.88L3.80 10.52A4.9 4.9 0 0 1 3.25 9.19" +
    "L1.48 9.03L1.48 6.97L3.25 6.81A4.9 4.9 0 0 1 3.80 5.48" +
    "L2.66 4.12L4.12 2.66L5.48 3.80A4.9 4.9 0 0 1 6.81 3.25z" +
    " M8 5.8a2.2 2.2 0 100 4.4 2.2 2.2 0 000-4.4z";

  // Keyed on the URL so a fresh avatar retries without an effect.
  let failedAvatar = $state<string | null>(null);

  // Static per-route fallback until a route publishes its own title via
  // toolbarTitle.set — routes with no fallback (course/match/run) render an
  // empty toolbar title until they do.
  const staticTitles: Record<string, string> = {
    "/library": "Library",
    "/add": "Add project",
    "/upload": "Quick upload",
    "/settings": "Settings",
  };

  const resolvedTitle = $derived(
    toolbarTitle.forPath(page.url.pathname) ??
      staticTitles[page.url.pathname] ??
      "",
  );

  afterNavigate(({ to }) => {
    if (!to) return;
    navigationHistory.record(to.url.pathname + to.url.search + to.url.hash);
  });

  let searchEl = $state<HTMLInputElement | null>(null);

  function setQuery(next: string) {
    void navigationHistory.replace(libraryUrl(currentLanguage, next));
  }

  function handleGlobalKeydown(event: KeyboardEvent) {
    const target = event.target;
    const editable =
      target instanceof HTMLElement &&
      (target.matches("input, textarea, select") || target.isContentEditable);
    const modalOpen = document.querySelector("dialog[open]") !== null;
    if (
      editable ||
      modalOpen ||
      event.repeat ||
      !event.metaKey ||
      event.ctrlKey ||
      event.altKey
    )
      return;

    const key = event.key.toLowerCase();
    if (event.key === ",") {
      event.preventDefault();
      void openSettings();
    } else if (key === "f" && onLibrary) {
      event.preventDefault();
      searchEl?.focus();
    } else if (key === "[" && navigationHistory.canGoBack) {
      event.preventDefault();
      void navigationHistory.goBack();
    } else if (key === "]" && navigationHistory.canGoForward) {
      event.preventDefault();
      void navigationHistory.goForward();
    } else if (key === "n" && !event.shiftKey) {
      event.preventDefault();
      void goto("/add");
    } else if (key === "u" && event.shiftKey) {
      event.preventDefault();
      void goto(uploadHref);
    }
  }

  // The settings window carries no sidebar and no toolbar — it is its own
  // window with its own title bar, the way a Mac settings window is.
  let standalone = $state(false);

  let dialog = $state<HTMLDialogElement | null>(null);
  let pending = $state<Awaited<ReturnType<typeof check>>>(null);
  let installing = $state(false);
  let error = $state<string | null>(null);
  let scrolled = $state(false);

  $effect(() => {
    if (!import.meta.env.PROD) return;
    void (async () => {
      try {
        pending = await check();
      } catch (err) {
        console.error("updater check failed", err);
      }
    })();
  });

  $effect(() => {
    if (pending && dialog && !dialog.open) dialog.showModal();
  });

  // The user's accent lives in NSColor, not in CSS — see app.css for why
  // `AccentColor` can't be used. Refreshed on every focus gain because that is
  // when a change made in System Settings becomes visible to us; AppKit has no
  // web-facing notification for it.
  async function pullSystemAccent() {
    const result = await commands.cmdSystemAccent();
    if (result.status !== "ok" || !result.data) return;
    const root = document.documentElement;
    root.style.setProperty("--color-accent", result.data.accent);
    root.style.setProperty("--color-accent-fg", result.data.accent_fg);
  }

  // AppKit dims accent-filled controls while the window is in the background.
  // Outside Tauri (browser, e2e) the window is always treated as active.
  $effect(() => {
    const root = document.documentElement;
    let stop: (() => void) | undefined;
    const apply = (focused: boolean) =>
      root.toggleAttribute("data-window-inactive", !focused);
    void (async () => {
      try {
        const { getCurrentWindow } = await import("@tauri-apps/api/window");
        const win = getCurrentWindow();
        standalone = win.label === SETTINGS_WINDOW_LABEL;
        if (!standalone) void languagesStore.ensureLoaded();
        apply(await win.isFocused());
        await pullSystemAccent();
        stop = await win.onFocusChanged(({ payload }) => {
          apply(payload);
          if (payload) void pullSystemAccent();
        });
      } catch {
        apply(true);
        void languagesStore.ensureLoaded();
      }
    })();
    return () => {
      stop?.();
      apply(true);
    };
  });

  function later() {
    if (installing) return;
    pending = null;
    error = null;
    dialog?.close();
  }

  async function install() {
    if (!pending || installing) return;
    installing = true;
    error = null;
    try {
      await pending.downloadAndInstall();
      await relaunch();
    } catch (err) {
      error = err instanceof Error ? err.message : "Update failed.";
      installing = false;
    }
  }

  const effectiveWidth = $derived(sidebar.collapsed ? 0 : sidebar.width);
  let isDragging = $state(false);

  function startResize(event: PointerEvent) {
    event.preventDefault();
    isDragging = true;
    const move = (ev: PointerEvent) => sidebar.setWidth(ev.clientX);
    const stop = () => {
      isDragging = false;
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", stop);
      window.removeEventListener("pointercancel", stop);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", stop);
    window.addEventListener("pointercancel", stop);
  }
</script>

<svelte:window onkeydown={handleGlobalKeydown} />

{#snippet toggleIcon()}
  <svg
    width="16"
    height="16"
    viewBox="0 0 16 16"
    fill="none"
    stroke="currentColor"
    stroke-width="1.3"
    stroke-linecap="round"
    stroke-linejoin="round"
    aria-hidden="true"
  >
    <rect x="2" y="3" width="12" height="10" rx="1.5" />
    <line x1="6" y1="3" x2="6" y2="13" />
  </svg>
{/snippet}

{#snippet icon(d: string, linejoin?: "round")}
  <svg
    width="16"
    height="16"
    viewBox="0 0 16 16"
    fill="none"
    stroke="currentColor"
    stroke-width="1.3"
    stroke-linecap="round"
    stroke-linejoin={linejoin}
    aria-hidden="true"
  >
    <path {d} />
  </svg>
{/snippet}

{#if standalone}
  <main class="standalone-window">
    {@render children?.()}
  </main>
{:else}
  <div
    class="app-shell"
    class:dragging={isDragging}
    data-sidebar-collapsed={sidebar.collapsed}
    style="grid-template-columns: {effectiveWidth}px 1fr; --sidebar-width: {effectiveWidth}px"
  >
    <div
      id="app-sidebar"
      class="app-sidebar flex flex-col gap-[4px] px-[8px] pb-[8px]"
    >
      <div class="flex h-[52px] flex-none items-center px-[8px] pb-[6px]">
        <div
          data-tauri-drag-region="deep"
          class="flex self-stretch flex-1 items-center"
        >
          <span class="pl-[64px] text-sm text-fg-muted">
            <span class="brand-wordmark">LingQ</span> Importer
          </span>
        </div>
        <button
          type="button"
          class="sidebar-toggle"
          data-testid="sidebar-toggle"
          aria-label={sidebar.collapsed ? "Expand sidebar" : "Collapse sidebar"}
          aria-expanded={!sidebar.collapsed}
          aria-controls="app-sidebar"
          onclick={() => sidebar.toggle()}
        >
          {@render toggleIcon()}
        </button>
      </div>
      <nav aria-label="Sections" class="flex min-h-0 flex-1 flex-col">
        <div id="library-heading" class="source-heading">Library</div>
        <div
          class="source-destinations flex flex-col gap-[2px]"
          role="group"
          aria-labelledby="library-heading"
        >
          <a
            href={libraryUrl("", currentQuery)}
            class="source-row"
            aria-current={onLibrary && !currentLanguage ? "page" : undefined}
          >
            {@render icon(allIcon)}
            <span class="source-label">All</span>
          </a>
          {#each languages as language (language.code)}
            <a
              href={libraryUrl(language.code, currentQuery)}
              class="source-row"
              aria-current={currentLanguage === language.code
                ? "page"
                : undefined}
              title={language.label}
            >
              {@render icon(languageIcon, "round")}
              <span class="source-label">{language.label}</span>
            </a>
          {/each}
        </div>
      </nav>
      {#if languagesStore.username}
        <div class="sidebar-account" data-testid="sidebar-account">
          {#if languagesStore.avatarUrl && languagesStore.avatarUrl !== failedAvatar}
            <img
              class="account-avatar"
              src={languagesStore.avatarUrl}
              alt=""
              data-testid="account-avatar"
              onerror={() => (failedAvatar = languagesStore.avatarUrl)}
            />
          {:else}
            <span
              class="account-avatar"
              data-testid="account-initial"
              aria-hidden="true"
            >
              {languagesStore.username.charAt(0).toUpperCase()}
            </span>
          {/if}
          <span
            class="min-w-0 truncate text-sm text-fg-muted"
            title={languagesStore.username}>{languagesStore.username}</span
          >
          <button
            type="button"
            class="toolbar-action ms-auto"
            aria-label="Settings"
            title="Settings (⌘,)"
            onclick={() => void openSettings()}
          >
            {@render icon(gearIcon, "round")}
          </button>
        </div>
      {/if}
    </div>

    <div
      class="sidebar-resize-handle"
      data-testid="sidebar-resize-handle"
      role="separator"
      aria-orientation="vertical"
      aria-label="Resize sidebar"
      hidden={sidebar.collapsed}
      onpointerdown={startResize}
    ></div>

    <div class="content-column">
      <div
        class="app-toolbar"
        class:scrolled
        data-testid="app-toolbar"
        data-tauri-drag-region="deep"
      >
        <div class="toolbar-cluster toolbar-history">
          <button
            type="button"
            class="toolbar-action toolbar-history-btn"
            aria-label="Back"
            title="Back (⌘[)"
            disabled={!navigationHistory.canGoBack}
            onclick={() => navigationHistory.goBack()}
          >
            {@render icon("M10 3L6 8l4 5", "round")}
          </button>
          <button
            type="button"
            class="toolbar-action toolbar-history-btn"
            aria-label="Forward"
            title="Forward (⌘])"
            disabled={!navigationHistory.canGoForward}
            onclick={() => navigationHistory.goForward()}
          >
            {@render icon("M6 3l4 5-4 5", "round")}
          </button>
        </div>
        <!-- Not a heading: each route body owns its single semantic h1. Also
           kept non-interactive so it stays part of the window drag region. -->
        <div
          class="toolbar-title"
          data-testid="toolbar-title"
          title={resolvedTitle}
        >
          {resolvedTitle}
        </div>
        {#if onLibrary}
          <div class="toolbar-search">
            <svg
              width="13"
              height="13"
              viewBox="0 0 13 13"
              fill="none"
              stroke="currentColor"
              stroke-width="1.4"
              stroke-linecap="round"
              aria-hidden="true"
            >
              <circle cx="5.4" cy="5.4" r="3.9" />
              <path d="M8.4 8.4 11.6 11.6" />
            </svg>
            <input
              type="search"
              bind:this={searchEl}
              value={currentQuery}
              placeholder="Search"
              aria-label="Search library"
              data-testid="library-search"
              oninput={(event) => setQuery(event.currentTarget.value)}
              onkeydown={(event) => {
                if (event.key !== "Escape") return;
                event.preventDefault();
                setQuery("");
                event.currentTarget.blur();
              }}
            />
            {#if currentQuery}
              <button
                type="button"
                class="toolbar-search-clear"
                aria-label="Clear search"
                onclick={() => {
                  setQuery("");
                  searchEl?.focus();
                }}
              >
                <svg
                  width="12"
                  height="12"
                  viewBox="0 0 14 14"
                  aria-hidden="true"
                >
                  <circle cx="7" cy="7" r="5.8" fill="currentColor" />
                  <path
                    d="M5.2 5.2 8.8 8.8 M8.8 5.2 5.2 8.8"
                    class="stroke-surface"
                    stroke-width="1.4"
                    stroke-linecap="round"
                  />
                </svg>
              </button>
            {/if}
          </div>
        {/if}
        <div class="toolbar-cluster" data-testid="toolbar-actions">
          <a
            href="/add"
            class="toolbar-action"
            aria-label="Add project"
            aria-current={isActive("/add") ? "page" : undefined}
            title="Add project (⌘N)"
          >
            {@render icon("M8 3v10 M3 8h10")}
          </a>
          <a
            href={uploadHref}
            class="toolbar-action"
            aria-label="Quick upload"
            aria-current={isActive("/upload") ? "page" : undefined}
            title="Quick upload (⌘⇧U)"
          >
            {@render icon("M8 12V4 M5 7l3-3 3 3 M3 11.5L8 13L13 11.5")}
          </a>
        </div>
      </div>

      <main
        class="px-8 pt-6 pb-8"
        onscroll={(event) => (scrolled = event.currentTarget.scrollTop > 0)}
      >
        {@render children?.()}
      </main>
    </div>

    {#if sidebar.collapsed}
      <button
        type="button"
        class="sidebar-floating-toggle"
        data-testid="sidebar-floating-toggle"
        aria-label="Expand sidebar"
        aria-expanded="false"
        aria-controls="app-sidebar"
        onclick={() => sidebar.toggle()}
      >
        {@render toggleIcon()}
      </button>
    {/if}
  </div>
{/if}

<dialog
  bind:this={dialog}
  aria-labelledby="update-title"
  aria-describedby="update-copy"
  aria-modal="true"
  oncancel={(event) => {
    event.preventDefault();
    later();
  }}
>
  <div class="modal-card sheet-card">
    <h2 id="update-title" class="text-lg font-semibold text-fg">
      Update available
    </h2>
    <p id="update-copy" class="text-sm text-fg-muted">
      Version {pending?.version} is ready. Install and restart now?
    </p>
    {#if error}
      <p class="text-sm text-error" role="alert" aria-live="assertive">
        {error}
      </p>
    {/if}
    <div class="actions">
      <Button variant="secondary" disabled={installing} onclick={later}>
        Later
      </Button>
      <Button disabled={installing} onclick={install}>
        {installing ? "Installing…" : "Install and restart"}
      </Button>
    </div>
  </div>
</dialog>

<style>
  /* px, not rem: exact pixel sizing, literal so it can't drift with the
     type scale — see src/app.css. */
  dialog {
    width: min(384px, calc(100vw - 32px));
  }

  .modal-card {
    display: flex;
    flex-direction: column;
    gap: 16px;
  }

  .actions {
    display: flex;
    justify-content: flex-end;
    gap: 8px;
  }
</style>
