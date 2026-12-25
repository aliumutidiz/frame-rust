(() => {
  "use strict";

  const DEFAULT_LANGUAGE = "en";
  const SUPPORTED_LANGUAGES = new Set(["en", "zh-CN", "tr", "es", "ar"]);
  const i18n = {
    language: DEFAULT_LANGUAGE,
    requested: DEFAULT_LANGUAGE,
    translations: null,
    catalogs: Object.create(null),
    loading: Object.create(null),
    defaults: new WeakMap(),
    captured: false,
  };

  function normalizeLanguage(language) {
    return SUPPORTED_LANGUAGES.has(language) ? language : DEFAULT_LANGUAGE;
  }

  const TYPE_KEYS = {
    Scene: "type.scene",
    Video: "type.video",
    Web: "type.web",
    Application: "type.application",
    Live2D: "type.live2d",
    Image: "type.image",
    Media: "type.media",
  };
  const SOURCE_KEYS = {
    Workshop: "source.workshop",
    "WE Preset": "source.wePreset",
    Custom: "source.custom",
    Imported: "source.imported",
  };
  const RATING_KEYS = {
    Everyone: "rating.everyone",
    Questionable: "rating.questionable",
    Mature: "rating.mature",
    All: "rating.all",
  };
  const GENRE_KEYS = {
    Abstract: "genre.abstract",
    Animal: "genre.animal",
    Anime: "genre.anime",
    Cartoon: "genre.cartoon",
    CGI: "genre.cgi",
    Cyberpunk: "genre.cyberpunk",
    Fantasy: "genre.fantasy",
    Game: "genre.game",
    Landscape: "genre.landscape",
    Medieval: "genre.medieval",
    Meme: "genre.meme",
    Music: "genre.music",
    Nature: "genre.nature",
    "Pixel art": "genre.pixelArt",
    Relaxing: "genre.relaxing",
    Retro: "genre.retro",
    "Sci-Fi": "genre.sciFi",
    Space: "genre.space",
    Technology: "genre.technology",
    Vehicle: "genre.vehicle",
  };
  const PRESET_KEYS = {
    low: "preset.low",
    medium: "preset.medium",
    high: "preset.high",
    ultra: "preset.ultra",
    custom: "preset.custom",
  };

  function t(key, fallback, vars) {
    const dict = i18n.translations;
    let raw = dict && Object.prototype.hasOwnProperty.call(dict, key)
      ? dict[key]
      : (fallback != null ? fallback : key);
    if (document.documentElement.dataset.platform === "linux") {
      const linux = dict
        ? dict[`linux.${key}`]
        : (Object.prototype.hasOwnProperty.call(LINUX_TEXT_EN, key) ? LINUX_TEXT_EN[key] : undefined);
      if (linux !== undefined) raw = linux;
    }
    let out = raw != null ? String(raw) : "";
    if (vars) {
      out = out.replace(/\{(\w+)\}/g, (match, name) => (
        vars[name] != null ? String(vars[name]) : match
      ));
    }
    return out;
  }

  window.__frameT = t;

  // English wording that differs on Linux. Other languages use `linux.<key>` catalog entries.
  const LINUX_TEXT_EN = {
    "drop.subtitle": "Supports MP4, MKV, WebM, GIF, PNG, JPG, HTML, and wallpaper project folders",
    "header.importTitle": "Add local video, image, web, scene, or Live2D (.model3.json) wallpapers",
    "inspector.openFolderTitle": "Open in File Manager",
    "settings.startWindows": "Start at login",
    "ob.startWindows": "Start at login",
    "settings.pauseBatterySaver": "Pause in power saver mode",
    "ob.pauseBatterySaver": "Pause in power saver mode",
    "settings.appRulePlaceholder": "e.g. firefox, obs, vlc",
    "settings.quickChrome": "chrome · Keep Running",
    "settings.quickObs": "obs · Pause",
    "settings.quickVlc": "vlc · Mute",
    "settings.quickDiscord": "discord · Keep Running",
    "yt.libmpvMissing": "libmpv not found (Download works; Direct Stream needs libmpv).",
    "yt.libmpvNote": "Direct streaming requires <code>libmpv.so.2</code> (not found). Install your distribution's libmpv package, or use <strong>Download &amp; Save</strong> for shorter videos.",
    "yt.toolMissingDetail": "Install yt-dlp with your package manager or pipx, put it on PATH or in ~/.local/bin, or set FRAME_YTDLP_PATH, then click Recheck Tools. frame-rust does not bundle yt-dlp.",
    "yt.toolOutdatedDetail": "YouTube changes often and an old yt-dlp stops working. Update it with pipx or your package manager, then click Recheck Tools.",
    "yt.downloadFromGithubTitle": "Open the official yt-dlp GitHub Releases page",
    "music.subtitle": "Wallpaper showing what Spotify or another media player on this computer is playing, with its album art. No web view.",
    "music.vizToggleHint": "When off, the system sound is not captured or analysed, for the lowest CPU use.",
    "music.showArtHint": "Shows the cover the player names: a local file, or downloaded from its https address.",
    "music.disclaimer": "Track details come from the media player on this computer over MPRIS. Album art is read from the file or https address the player names. No account, API key or lyrics lookup.",
  };

  /** Applies Linux wording and defaults once the backend reports `platform: "linux"`. */
  function applyPlatform(platform) {
    const root = document.documentElement;
    if (platform !== "linux" || root.dataset.platform === "linux") return;
    root.dataset.platform = "linux";
    for (const chip of document.querySelectorAll("#app-rule-chips .quick-chip")) {
      // OBS is `obs64.exe` on Windows but `obs` here.
      chip.dataset.quickExe = chip.dataset.quickExe.replace(/\.exe$/i, "").toLowerCase()
        .replace(/^obs64$/, "obs");
    }
    for (const el of document.querySelectorAll("[data-linux-only]")) el.hidden = false;
    for (const el of document.querySelectorAll("[data-windows-only]")) el.hidden = true;
    // Spanning one wallpaper across monitors is not supported on Linux yet.
    for (const el of document.querySelectorAll('[data-display-mode="span"]')) el.hidden = true;
    const cmd = document.querySelector(".yt-cmd-chip");
    if (cmd) cmd.textContent = "pipx install yt-dlp";
    captureI18nDefaults();
    applyTranslations();
  }

  function typeLabel(value) {
    const key = TYPE_KEYS[value];
    return key ? t(key, value) : (value || "");
  }

  // Labels of the properties written into generated project.json files.
  const PROP_LABEL_KEYS = {
    "Background Color": "prop.backgroundColor",
    "Background Image": "prop.backgroundImage",
  };

  function propLabel(value) {
    const key = PROP_LABEL_KEYS[value];
    return key ? t(key, value) : (value || "");
  }

  function sourceLabel(value) {
    const key = SOURCE_KEYS[value];
    return key ? t(key, value) : (value || "");
  }

  function ratingLabel(value) {
    const key = RATING_KEYS[value];
    return key ? t(key, value) : (value || "");
  }

  function genreLabel(value) {
    const key = GENRE_KEYS[value];
    return key ? t(key, value) : (value || "");
  }

  const EXTRA_TAG_KEYS = {
    Customizable: "filter.customizable", Approved: "filter.approved",
    "Audio responsive": "filter.audioResponsive", "Media Integration": "filter.mediaIntegration",
    Everyone: "rating.everyone", Questionable: "rating.questionable", Mature: "rating.mature",
    Scene: "type.scene", Video: "type.video", Web: "type.web", Application: "type.application",
    "Video Texture": "tag.videoTexture",
  };

  function tagLabel(value) {
    const key = EXTRA_TAG_KEYS[value];
    return key ? t(key, value) : genreLabel(value);
  }

  function resolutionLabel(value) {
    // Portrait tags carry their size; only the word is translated.
    const text = value || "";
    if (!text.startsWith("Portrait ")) return text;
    return `${t("resolution.portrait", "Portrait")} ${text.slice("Portrait ".length)}`;
  }

  function captureI18nDefaults() {
    if (i18n.captured) return;
    i18n.captured = true;
    for (const el of document.querySelectorAll("[data-i18n]")) {
      const saved = i18n.defaults.get(el) || {};
      saved.text = el.textContent;
      i18n.defaults.set(el, saved);
    }
    for (const el of document.querySelectorAll("[data-i18n-html]")) {
      const saved = i18n.defaults.get(el) || {};
      saved.html = el.innerHTML;
      i18n.defaults.set(el, saved);
    }
    for (const el of document.querySelectorAll("[data-i18n-placeholder]")) {
      const saved = i18n.defaults.get(el) || {};
      saved.placeholder = el.getAttribute("placeholder") || "";
      i18n.defaults.set(el, saved);
    }
    for (const el of document.querySelectorAll("[data-i18n-title]")) {
      const saved = i18n.defaults.get(el) || {};
      saved.title = el.getAttribute("title") || "";
      i18n.defaults.set(el, saved);
    }
    for (const el of document.querySelectorAll("[data-i18n-aria-label]")) {
      const saved = i18n.defaults.get(el) || {};
      saved.ariaLabel = el.getAttribute("aria-label") || "";
      i18n.defaults.set(el, saved);
    }
  }

  function applyTranslations() {
    for (const el of document.querySelectorAll("[data-i18n]")) {
      const saved = i18n.defaults.get(el) || {};
      el.textContent = t(el.dataset.i18n, saved.text != null ? saved.text : el.textContent);
    }
    for (const el of document.querySelectorAll("[data-i18n-html]")) {
      const saved = i18n.defaults.get(el) || {};
      el.innerHTML = t(el.dataset.i18nHtml, saved.html != null ? saved.html : el.innerHTML);
    }
    for (const el of document.querySelectorAll("[data-i18n-placeholder]")) {
      const saved = i18n.defaults.get(el) || {};
      el.setAttribute(
        "placeholder",
        t(el.dataset.i18nPlaceholder, saved.placeholder != null ? saved.placeholder : (el.getAttribute("placeholder") || ""))
      );
    }
    for (const el of document.querySelectorAll("[data-i18n-title]")) {
      const saved = i18n.defaults.get(el) || {};
      el.setAttribute(
        "title",
        t(el.dataset.i18nTitle, saved.title != null ? saved.title : (el.getAttribute("title") || ""))
      );
    }
    for (const el of document.querySelectorAll("[data-i18n-aria-label]")) {
      const saved = i18n.defaults.get(el) || {};
      el.setAttribute(
        "aria-label",
        t(el.dataset.i18nAriaLabel, saved.ariaLabel != null ? saved.ariaLabel : (el.getAttribute("aria-label") || ""))
      );
    }
    renderSetupNotice();
    if (typeof window.__frameYouTubeLanguageChanged === "function") {
      window.__frameYouTubeLanguageChanged();
    }
    if (typeof window.__frameMusicLanguageChanged === "function") {
      window.__frameMusicLanguageChanged();
    }
  }

  function loadCatalog(language) {
    if (i18n.catalogs[language]) {
      return Promise.resolve(i18n.catalogs[language]);
    }
    if (!i18n.loading[language]) {
      i18n.loading[language] = fetch(`i18n/${language}.json`)
        .then((res) => {
          if (!res.ok) throw new Error(`HTTP ${res.status}`);
          return res.json();
        })
        .then((data) => {
          const catalog = data && typeof data === "object" ? data : {};
          i18n.catalogs[language] = catalog;
          return catalog;
        })
        .catch(() => ({}))
        .finally(() => {
          delete i18n.loading[language];
        });
    }
    return i18n.loading[language];
  }

  async function applyLanguage(language) {
    const target = normalizeLanguage(language);
    i18n.requested = target;
    if (target === DEFAULT_LANGUAGE) {
      i18n.language = DEFAULT_LANGUAGE;
      i18n.translations = null;
      document.documentElement.lang = DEFAULT_LANGUAGE;
      document.documentElement.dir = DEFAULT_LANGUAGE === "ar" ? "rtl" : "ltr";
      applyTranslations();
      // The filter checkboxes are built from script, so data-i18n does not reach them.
      buildFilterDrawers();
      if (state.settings) renderAll();
      return;
    }
    document.documentElement.lang = target;
    document.documentElement.dir = target === "ar" ? "rtl" : "ltr";
    const catalog = await loadCatalog(target);
    if (i18n.requested !== target) return;
    i18n.language = target;
    i18n.translations = catalog;
    applyTranslations();
    // The filter checkboxes are built from script, so data-i18n does not reach them.
    buildFilterDrawers();
    if (state.settings) renderAll();
  }

  function syncLanguageFromSettings() {
    const desired = normalizeLanguage(state.settings && state.settings.language);
    if (desired === i18n.requested) return;
    applyLanguage(desired);
  }

  const WE_TYPES = ["Scene", "Video", "Web", "Application"];
  // Still images and loose GIF files are library types of their own; without them they are counted
  // but filtered out.
  const LIB_TYPES = ["Scene", "Video", "Web", "Application", "Live2D", "GIF", "Image"];
  const WE_RATINGS = ["Everyone", "Questionable", "Mature"];
  // Steam's own tag names: a search for anything else finds nothing.
  const WE_RESOLUTIONS = [
    "1920 x 1080",
    "2560 x 1440",
    "3840 x 2160",
    "Ultrawide 2560 x 1080",
    "Ultrawide 3440 x 1440",
    "Dual 3840 x 1080",
    "Dual 5120 x 1440",
    "Dual 7680 x 2160",
    "Triple 5760 x 1080",
    "Portrait 1080 x 1920",
    "Portrait 1440 x 2560",
  ];
  const WE_GENRES = [
    "Abstract",
    "Animal",
    "Anime",
    "Cartoon",
    "CGI",
    "Cyberpunk",
    "Fantasy",
    "Game",
    "Landscape",
    "Medieval",
    "Meme",
    "Music",
    "Nature",
    "Pixel art",
    "Relaxing",
    "Retro",
    "Sci-Fi",
    "Space",
    "Technology",
    "Vehicle",
  ];

  const QUALITY_PRESETS = {
    low: {
      targetFps: 15,
      renderScalePercent: 75,
      particleDensityPercent: 50,
      bloomEnabled: false,
      shadowQuality: "off",
      reflectionsEnabled: false,
      ssaoEnabled: false,
    },
    medium: {
      targetFps: 24,
      renderScalePercent: 75,
      particleDensityPercent: 75,
      bloomEnabled: true,
      shadowQuality: "medium",
      reflectionsEnabled: false,
      ssaoEnabled: false,
    },
    high: {
      targetFps: 30,
      renderScalePercent: 100,
      particleDensityPercent: 100,
      bloomEnabled: true,
      shadowQuality: "high",
      reflectionsEnabled: true,
      ssaoEnabled: true,
    },
    ultra: {
      targetFps: 60,
      renderScalePercent: 100,
      particleDensityPercent: 100,
      bloomEnabled: true,
      shadowQuality: "high",
      reflectionsEnabled: true,
      ssaoEnabled: true,
    },
  };

  const EXTERNAL_SOURCE_KEYS = ["wallhaven", "nasa", "wikimedia", "motionbgs", "wallsflow"];

  const EXTERNAL_SOURCE_META = {
    wallhaven: {
      label: "Wallhaven (4K)",
      placeholderKey: "discover.wallhaven.placeholder",
      placeholder: "Search Wallhaven 4K wallpapers (e.g. cyberpunk, mountain, minimal)…",
      loadingKey: "discover.wallhaven.loading",
      loadingText: "Loading Wallhaven 4K catalog…",
      emptyTitleKey: "discover.wallhaven.emptyTitle",
      emptyTitle: "No Wallhaven wallpapers found",
      emptySubKey: "discover.wallhaven.emptySub",
      emptySub: "Try another keyword or clear the resolution filter.",
    },
    nasa: {
      label: "NASA Live",
      placeholderKey: "discover.nasa.placeholder",
      placeholder: "Search NASA HD space & Earth videos (e.g. aurora, earth, nebula)…",
      loadingKey: "discover.nasa.loading",
      loadingText: "Loading NASA Public Domain video loops…",
      emptyTitleKey: "discover.nasa.emptyTitle",
      emptyTitle: "No NASA videos found",
      emptySubKey: "discover.nasa.emptySub",
      emptySub: "Try searching for earth, aurora, mars, nebula, or iss.",
    },
    wikimedia: {
      label: "Wikimedia Loops",
      placeholderKey: "discover.wikimedia.placeholder",
      placeholder: "Search CC0 / Public Domain timelapses (e.g. clouds, ocean, forest)…",
      loadingKey: "discover.wikimedia.loading",
      loadingText: "Loading Wikimedia Commons open-license videos…",
      emptyTitleKey: "discover.wikimedia.emptyTitle",
      emptyTitle: "No Wikimedia open-license videos found",
      emptySubKey: "discover.wikimedia.emptySub",
      emptySub: "Try searching for timelapse, nature, clouds, night sky, or ocean.",
    },
    motionbgs: {
      label: "MotionBGs",
      noteKey: "discover.motionbgs.note",
      note: "Animated live wallpaper from MotionBGs. It belongs to its creator and may not be free to reuse.",
      placeholderKey: "discover.motionbgs.placeholder",
      placeholder: "Search free 4K live wallpapers on MotionBGs (e.g. anime, nature, cyberpunk)…",
      loadingKey: "discover.motionbgs.loading",
      loadingText: "Loading MotionBGs live wallpapers…",
      emptyTitleKey: "discover.motionbgs.emptyTitle",
      emptyTitle: "No MotionBGs wallpapers found",
      emptySubKey: "discover.motionbgs.emptySub",
      emptySub: "Try another keyword or clear the search to browse the latest wallpapers.",
    },
    wallsflow: {
      label: "Wallsflow",
      noteKey: "discover.wallsflow.note",
      note: "Live wallpaper from Wallsflow. It belongs to its creator and may not be free to reuse.",
      loadingKey: "discover.wallsflow.loading",
      loadingText: "Loading Wallsflow live wallpapers…",
      emptyTitleKey: "discover.wallsflow.emptyTitle",
      emptyTitle: "No Wallsflow wallpapers found",
      emptySubKey: "discover.wallsflow.emptySub",
      emptySub: "Retry, or browse the latest wallpapers on wallsflow.com.",
    },
  };

  function makeExternalSourceState() {
    return {
      loaded: false,
      loading: false,
      page: 1,
      totalPages: 1,
      totalCount: 0,
      items: [],
      selectedId: null,
      error: null,
      search: "",
    };
  }

  const state = {
    view: "installed",
    library: [],
    scannedRoots: [],
    monitors: [],
    inspectorMonitorOverridden: false,
    settings: null,
    status: {
      state: "stopped",
      activePath: null,
      activeTitle: null,
      workerCount: 0,
      pid: null,
      memoryMb: null,
      paused: false,
      muted: false,
      lastError: null,
    },
    configPath: "",
    selectedKey: null,
    ctxTargetKey: null,
    sortBy: "title",
    density: "medium",
    search: "",
    draftProps: {},
    extraDirsDraft: [],
    // What the Settings form was last filled with, to tell unsaved edits from saved values.
    shownSettings: {},
    settingsTab: "quality",
    appRulesDraft: [],
    playlistsDraft: [],
    activePlaylistIdDraft: null,
    toastTimer: null,
    appVersion: "1.0.0",
    weInstalled: false,
    isPortableInstall: false,
    catalog: [],
    catalogSelectedId: null,
    discoverSource: "workshop",
    workshopGuideForceShow: false,
    updateInfo: null,
    updateModalOpen: false,
    updateAutoPromptedVersion: null,
    updateProgress: null,

    // Active quality draft in Settings (so segmented buttons stay crisp before Save)
    qualityDraft: {
      preset: "high",
      renderScalePercent: 100,
      particleDensityPercent: 100,
    },

    // First-run onboarding wizard state
    onboarding: {
      open: false,
      step: 1,
      autoPrompted: false,
      preset: "high",
      fps: 30,
      pauseFs: true,
      pauseMax: true,
      pauseBat: true,
      closeTray: true,
      startWindows: false,
      syncWindowsWallpaper: true,
      syncWindowsLockscreen: false,
    },

    // Keyless external free Discover sources
    external: {
      wallhaven: makeExternalSourceState(),
      nasa: makeExternalSourceState(),
      wikimedia: makeExternalSourceState(),
      motionbgs: makeExternalSourceState(),
      wallsflow: makeExternalSourceState(),
    },
    downloadingExternalIds: new Set(),
    externalDownloadProgress: new Map(),

    // Installed / Favorites Filter Results drawer state
    folders: [],
    activeFolderId: null,
    /** The folder whose name is being typed: its id, "" for a new one, or null. */
    editingFolderId: null,
    /** Wallpaper that goes into the folder being created. */
    newFolderItem: null,
    libFilters: {
      audioOnly: false,
      mediaOnly: false,
      customizableOnly: false,
      hideAnime: false,
      types: new Set(LIB_TYPES),
      ratings: new Set(WE_RATINGS),
      tags: new Set(), // empty = all tags allowed
    },

    // Steam Workshop Discover state + Filter Results drawer state
    workshop: {
      loaded: false,
      loading: false,
      page: 1,
      totalPages: 1,
      totalCount: 0,
      items: [],
      selectedId: null,
      error: null,
      filters: {
        approved: false,
        audio: false,
        customizable: false,
        hideAnime: false,
        types: new Set(),
        rating: "Everyone",
        resolution: "",
        genres: new Set(),
      },
    },
  };

  function post(payload) {
    if (window.ipc && typeof window.ipc.postMessage === "function") {
      window.ipc.postMessage(JSON.stringify(payload));
    }
  }

  function normPath(p) {
    if (!p) return "";
    // Linux paths are case-sensitive and may contain a backslash: match `normalize_wallpaper_key`.
    if (document.documentElement.dataset.platform === "linux") return p.replace(/\/+$/, "") || "/";
    return p.trim().replace(/[\\/]+$/, "").replace(/\\/g, "/").toLowerCase();
  }

  function applyWindowsAccent(accent) {
    if (!accent) return;
    const root = document.documentElement.style;
    if (accent.base) root.setProperty("--accent", accent.base);
    if (accent.hover) root.setProperty("--accent-hover", accent.hover);
    if (accent.subtle) root.setProperty("--accent-subtle", accent.subtle);
    if (accent.textOnAccent) root.setProperty("--text-on-accent", accent.textOnAccent);
  }

  function updateSliderFill(inp) {
    const min = Number(inp.min || 0);
    const max = Number(inp.max || 100);
    const val = Number(inp.value || 0);
    const pct = max > min ? ((val - min) / (max - min)) * 100 : 0;
    inp.style.setProperty("--pct", `${Math.max(0, Math.min(100, pct))}%`);
  }

  function formatBytes(bytes) {
    if (!bytes) return t("common.unknownSize", "Unknown size");
    if (bytes >= 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
    if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
    return `${Math.max(1, Math.round(bytes / 1024))} KB`;
  }

  function formatCount(n) {
    if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`;
    if (n >= 1_000) return `${(n / 1_000).toFixed(1)}K`;
    return String(n || 0);
  }

  function weColorToHex(raw) {
    if (typeof raw !== "string") return "#ffffff";
    const parts = raw.trim().split(/[\s,]+/).map(Number).filter((n) => !Number.isNaN(n));
    if (parts.length < 3) return "#ffffff";
    const scale = parts.slice(0, 3).some((v) => v > 1.01) ? 1 : 255;
    const hex = parts.slice(0, 3)
      .map((v) => Math.max(0, Math.min(255, Math.round(v * scale))).toString(16).padStart(2, "0"))
      .join("");
    return "#" + hex;
  }

  function hexToWeColor(hex) {
    const clean = (hex || "#ffffff").replace(/^#/, "");
    if (clean.length !== 6) return "1 1 1";
    const r = (parseInt(clean.slice(0, 2), 16) / 255).toFixed(5);
    const g = (parseInt(clean.slice(2, 4), 16) / 255).toFixed(5);
    const b = (parseInt(clean.slice(4, 6), 16) / 255).toFixed(5);
    return `${r} ${g} ${b}`;
  }

  function showToast(kind, message) {
    const el = document.getElementById("toast");
    if (!el) return;
    el.hidden = false;
    // "setup": an error about the GNOME extension, removed when its state changes.
    el.dataset.setup = kind === "setup" ? "1" : "";
    if (kind === "setup") kind = "error";
    el.className = `toast is-${kind || "info"}`;
    el.textContent = message;
    if (state.toastTimer) clearTimeout(state.toastTimer);
    // A worker's failure reason is long; on Linux it stays up long enough to read.
    const linuxError = kind === "error" && document.documentElement.dataset.platform === "linux";
    state.toastTimer = setTimeout(() => { el.hidden = true; }, linuxError ? 15000 : 3600);
  }

  // GNOME Shell extension setup (Linux only; Rust never sends it elsewhere).
  const SETUP_TEXT = {
    notInstalled: ["setup.notInstalled", "Wallpapers need the frame-rust GNOME extension. Install the frame-rust package (or the extension files), then log out and back in."],
    needsRelogin: ["setup.needsRelogin", "Log out and back in to finish setup."],
    outdated: ["setup.outdated", "frame-rust was updated. Log out and back in to load its new GNOME extension. Until then, windows and the lock screen do not pause wallpapers."],
    disabled: ["setup.disabled", "The frame-rust GNOME extension is turned off."],
    allDisabled: ["setup.allDisabled", "All GNOME extensions are switched off. Turn them on in the Extensions app to show wallpapers."],
    unsupported: ["setup.unsupported", "The frame-rust GNOME extension does not support this GNOME version."],
    error: ["setup.error", "GNOME could not load the frame-rust extension. Check the Extensions app for details."],
  };
  let setupNotice = null;

  function renderSetupNotice() {
    const text = setupNotice && SETUP_TEXT[setupNotice.state];
    for (const el of document.querySelectorAll("[data-setup-notice]")) {
      el.hidden = !text;
      if (!text) continue;
      let message = t(text[0], text[1]);
      if (setupNotice.enableFailed) {
        message += " " + t("setup.enableFailed", "Enabling it did not work.");
      }
      el.querySelector("span").textContent = message;
      el.querySelector("[data-setup-enable]").hidden = setupNotice.state !== "disabled";
    }
  }

  window.__frameReceiveSetup = function (notice) {
    const toast = document.getElementById("toast");
    if (toast && toast.dataset.setup && setupNotice && setupNotice.state !== notice.state) {
      toast.hidden = true;
    }
    setupNotice = notice;
    renderSetupNotice();
  };

  document.addEventListener("click", (ev) => {
    if (ev.target.closest("#btn-quit-app")) post({ cmd: "quitApp" });
    if (ev.target.closest("[data-setup-enable]")) post({ cmd: "enableGnomeExtension" });
  });

  window.__frameReceiveState = function (snapshot) {
    applyPlatform(snapshot.settings && snapshot.settings.platform);
    if (snapshot.accent) applyWindowsAccent(snapshot.accent);
    state.library = snapshot.library || [];
    state.scannedRoots = snapshot.scannedRoots || [];
    state.monitors = snapshot.monitors || [];
    state.settings = snapshot.settings || state.settings;
    state.status = snapshot.status || state.status;
    state.configPath = snapshot.configPath || state.configPath;
    state.appVersion = snapshot.appVersion || state.appVersion;
    state.weInstalled = Boolean(snapshot.weInstalled);
    state.isPortableInstall = Boolean(snapshot.isPortableInstall);
    state.catalog = snapshot.catalog || [];
    if (!state.catalog.some((c) => c.id === state.catalogSelectedId)) {
      state.catalogSelectedId = state.catalog[0] ? state.catalog[0].id : null;
    }
    if (snapshot.updateInfo !== undefined) {
      const prevVer = state.updateInfo && state.updateInfo.latestVersion;
      state.updateInfo = snapshot.updateInfo;
      if (
        state.updateInfo
        && state.updateInfo.updateAvailable
        && state.updateInfo.latestVersion
        && state.updateAutoPromptedVersion !== state.updateInfo.latestVersion
      ) {
        state.updateAutoPromptedVersion = state.updateInfo.latestVersion;
        state.updateModalOpen = true;
      } else if (
        prevVer
        && state.updateInfo
        && !state.updateInfo.updateAvailable
      ) {
        state.updateModalOpen = false;
      }
    }

    if (state.settings) {
      const savedDirs = JSON.stringify(state.settings.extraLibraryDirs || []);
      if (savedDirs !== state.shownSettings.extraDirs) {
        state.shownSettings.extraDirs = savedDirs;
        state.extraDirsDraft = JSON.parse(savedDirs);
      }
      state.appRulesDraft = (state.settings.appRules || []).map((r) => ({ ...r }));
      state.playlistsDraft = (state.settings.playlists || []).map((p) => ({
        id: p.id,
        name: p.name,
        items: [...(p.items || [])],
      }));
      state.activePlaylistIdDraft = state.settings.activePlaylistId || null;
      state.folders = (state.settings.libraryFolders || []).map((f) => ({
        id: f.id,
        name: f.name,
        items: [...(f.items || [])],
      }));
      if (!state.folders.some((f) => f.id === state.activeFolderId)) state.activeFolderId = null;
      renderFolderBar();
      if (!state.settings.onboardingCompleted && !state.onboarding.autoPrompted) {
        state.onboarding.autoPrompted = true;
        openOnboardingFromSettings(state.settings);
      }
    }
    if (window.__frameMusicReceiveState) {
      window.__frameMusicReceiveState(snapshot);
    }

    const ids = new Set(state.library.map((w) => w.id));
    if (state.workshop.items.length > 0) {
      state.workshop.items.forEach((it) => { it.installed = ids.has(it.id); });
    }
    for (const srcKey of EXTERNAL_SOURCE_KEYS) {
      const ext = state.external[srcKey];
      if (ext && ext.items.length > 0) {
        ext.items.forEach((it) => { it.installed = ids.has(it.id); });
      }
    }

    const exists = state.library.some((w) => w.key === state.selectedKey);
    if (!exists) {
      const activeNorm = normPath(state.status.activePath);
      const activeMatch = activeNorm
        ? state.library.find((w) => w.normKey === activeNorm)
        : null;
      state.selectedKey = activeMatch
        ? activeMatch.key
        : (state.library[0] ? state.library[0].key : null);
    }
    resetDraftFromSelected();

    if (snapshot.toast && snapshot.toast.message) {
      showToast(snapshot.toast.kind, snapshot.toast.message);
    }

    syncLanguageFromSettings();
    renderAll();
  };

  window.__frameReceiveStatus = function (status) {
    const pills = () => JSON.stringify([state.status.playingPaths, state.status.paused]);
    const before = pills();
    state.status = status || state.status;
    // A worker that died takes "Playing" off its card.
    if (pills() !== before) renderGrid();
    renderTopLiveStatus();
    renderStatusbar();
    recordStreamNetworkTelemetry(state.status);
    if (window.__frameMusicReceiveStatus) {
      window.__frameMusicReceiveStatus(state.status);
    }
  };

  window.__frameDragState = function (active) {
    const el = document.getElementById("drop-overlay");
    if (el) el.hidden = !active;
  };

  window.__frameReceiveWorkshop = function (res) {
    receivePage(state.workshop, res, res.query && res.query.request, renderWorkshop);
  };

  window.__frameReceiveExternal = function (res) {
    const list = res && state.external[res.source];
    if (!list) return;
    // If an HTML-scraped source returns empty/fails on an unfiltered page-1 browse (e.g. upstream
    // markup changed), auto-hide its tab and jump shortcuts for this session and fall back cleanly.
    const src = res.source;
    const isScrapedSource = src === "motionbgs" || src === "wallsflow";
    const isFirstPage = res.request === list.expect && !list.more;
    if (isScrapedSource && isFirstPage && !list.search && (res.error || !(res.items || []).length)) {
      sentPages.delete(res.request);
      list.expect = 0;
      takePage(list, res);
      document
        .querySelectorAll(`[data-discover-src="${src}"], [data-jump-src="${src}"]`)
        .forEach((btn) => {
          btn.hidden = true;
        });
      showToast("info", t("toast.sourceUnavailable", "{source} is currently unavailable", {
        source: EXTERNAL_SOURCE_META[src].label,
      }));
      if (state.discoverSource === src) {
        setDiscoverSource("wallhaven");
      }
      return;
    }
    receivePage(list, res, res.request, () => renderExternalSource(src));
  };

  // "Try on desktop": Rust owns the countdown; the page only shows it.
  let trying = null;
  let tryDeadline = 0;
  let tryTimer = null;

  window.__frameReceiveTrial = function (view) {
    const started = view && !view.downloading && (!trying || trying.id !== view.id);
    trying = view || null;
    if (trying) tryDeadline = Date.now() + trying.secondsLeft * 1000;
    if (trying && !tryTimer) tryTimer = setInterval(renderTryBar, 500);
    if (!trying && tryTimer) {
      clearInterval(tryTimer);
      tryTimer = null;
    }
    renderTryBar();
    renderDiscoverTryButton();
    // Tab then reaches Keep and Go back; no button is focused, so no key press can pick one.
    if (started && document.activeElement && document.activeElement.matches(".btn-try")) {
      document.getElementById("try-bar").focus();
    }
  };

  function renderTryBar() {
    const bar = document.getElementById("try-bar");
    bar.hidden = !trying;
    if (!trying) return;
    const loading = Boolean(trying.downloading);
    const title = loading
      ? t("try.downloading", "Downloading {title}…", { title: trying.title })
      : t("try.trying", "Trying {title}", { title: trying.title });
    const titleEl = document.getElementById("try-title");
    // Only a change is announced to screen readers.
    if (titleEl.textContent !== title) titleEl.textContent = title;
    const prog = loading && state.externalDownloadProgress.get(trying.downloading);
    document.getElementById("try-sub").textContent = loading
      ? (prog && prog.percent > 0 ? `${prog.percent}%` : "")
      : t("try.countdown", "Going back in {seconds} s", {
        seconds: Math.max(0, Math.ceil((tryDeadline - Date.now()) / 1000)),
      });
    document.getElementById("try-keep").hidden = loading;
    document.getElementById("try-back").textContent = loading
      ? t("try.cancel", "Cancel")
      : t("try.goBack", "Go back");
  }

  // The selected Discover item, if it can be tried: not Wallsflow (apps only get a short clip)
  // and not a Workshop item that is not installed.
  function discoverTryItem() {
    const src = state.discoverSource;
    if (src === "free") return state.catalog.find((c) => c.id === state.catalogSelectedId);
    if (src === "wallsflow") return null;
    const list = isExternalDiscoverSource(src) ? state.external[src] : state.workshop;
    const item = list && list.items.find((i) => i.id === list.selectedId);
    return item && (isExternalDiscoverSource(src) || item.installed) ? item : null;
  }

  function renderDiscoverTryButton() {
    const btn = document.getElementById("ws-btn-try");
    const item = discoverTryItem();
    btn.hidden = !item;
    if (!item) return;
    // Off while the item downloads; the bar below has Cancel. A button that turned into Cancel
    // would cancel on a double click.
    btn.disabled = state.downloadingExternalIds.has(item.id)
      || Boolean(trying && trying.downloading === item.id);
  }

  function tryDiscoverItem() {
    const item = discoverTryItem();
    if (!item) return;
    if (state.discoverSource === "free") {
      post({ cmd: "tryCatalogItem", id: item.id });
      return;
    }
    const local = item.installed && state.library.find((w) => w.id === item.id);
    if (local) {
      post({ cmd: "tryWallpaper", path: local.path, title: local.title });
    } else if (isExternalDiscoverSource(state.discoverSource)) {
      post({ cmd: "tryExternalWallpaper", item });
    }
  }

  window.__frameExternalDownloadProgress = function (prog) {
    if (!prog || !prog.id) return;
    trackTransfer(`ext:${prog.id}`, prog.downloadedBytes);
    state.downloadingExternalIds.add(prog.id);
    state.externalDownloadProgress.set(prog.id, prog);
    renderTryBar();
    if (isExternalDiscoverSource(state.discoverSource)) {
      renderExternalDownloadProgress(state.discoverSource);
    }
  };

  window.__frameExternalDownloadDone = function (id, ok) {
    if (id) {
      endTransfer(`ext:${id}`);
      state.downloadingExternalIds.delete(id);
      state.externalDownloadProgress.delete(id);
    }
    if (ok && id) {
      for (const srcKey of EXTERNAL_SOURCE_KEYS) {
        const it = state.external[srcKey].items.find((x) => x.id === id);
        if (it) it.installed = true;
      }
    }
    if (isExternalDiscoverSource(state.discoverSource)) {
      renderExternalSource(state.discoverSource);
    }
  };

  function isExternalDiscoverSource(src) {
    return EXTERNAL_SOURCE_KEYS.includes(src);
  }

  window.__frameUpdateProgress = function (prog) {
    state.updateProgress = prog || null;
    if (prog && prog.stage === "downloading") trackTransfer("update", prog.downloadedBytes);
    else endTransfer("update");
    if (prog && prog.stage && prog.stage !== "idle") {
      state.updateModalOpen = true;
    }
    renderUpdateBanner();
  };

  function buildFilterDrawers() {
    // 1. Installed Filter Drawer checkboxes
    const libTypesEl = document.getElementById("lib-f-types");
    libTypesEl.innerHTML = "";
    for (const type of LIB_TYPES) {
      libTypesEl.appendChild(makeCheckbox(typeLabel(type), state.libFilters.types.has(type), (checked) => {
        if (checked) state.libFilters.types.add(type); else state.libFilters.types.delete(type);
        updateFilterBadges();
        renderGrid();
      }));
    }

    const libRatingsEl = document.getElementById("lib-f-ratings");
    libRatingsEl.innerHTML = "";
    for (const r of WE_RATINGS) {
      libRatingsEl.appendChild(makeCheckbox(ratingLabel(r), state.libFilters.ratings.has(r), (checked) => {
        if (checked) state.libFilters.ratings.add(r); else state.libFilters.ratings.delete(r);
        updateFilterBadges();
        renderGrid();
      }));
    }

    const libTagsEl = document.getElementById("lib-f-tags");
    libTagsEl.innerHTML = "";
    for (const g of WE_GENRES) {
      libTagsEl.appendChild(makeCheckbox(genreLabel(g), state.libFilters.tags.has(g), (checked) => {
        if (checked) state.libFilters.tags.add(g); else state.libFilters.tags.delete(g);
        updateFilterBadges();
        renderGrid();
      }));
    }

    // 2. Steam Workshop Filter Drawer checkboxes
    const wsTypesEl = document.getElementById("ws-f-types");
    wsTypesEl.innerHTML = "";
    for (const type of WE_TYPES) {
      wsTypesEl.appendChild(makeCheckbox(typeLabel(type), state.workshop.filters.types.has(type), (checked) => {
        if (checked) state.workshop.filters.types.add(type); else state.workshop.filters.types.delete(type);
        updateFilterBadges();
        fetchWorkshop();
      }));
    }

    const wsRatingsEl = document.getElementById("ws-f-ratings");
    wsRatingsEl.innerHTML = "";
    for (const r of ["Everyone", "Questionable", "Mature", "All"]) {
      const lbl = document.createElement("label");
      lbl.className = "we-check";
      const inp = document.createElement("input");
      inp.type = "radio";
      inp.name = "ws-rating-radio";
      inp.value = r;
      inp.checked = state.workshop.filters.rating === r;
      inp.addEventListener("change", () => {
        state.workshop.filters.rating = r;
        updateFilterBadges();
        fetchWorkshop();
      });
      const sp = document.createElement("span");
      sp.textContent = ratingLabel(r);
      lbl.appendChild(inp);
      lbl.appendChild(sp);
      wsRatingsEl.appendChild(lbl);
    }

    const wsResEl = document.getElementById("ws-f-resolutions");
    wsResEl.innerHTML = "";
    for (const res of WE_RESOLUTIONS) {
      wsResEl.appendChild(makeCheckbox(resolutionLabel(res), state.workshop.filters.resolution === res, (checked) => {
        state.workshop.filters.resolution = checked ? res : "";
        // Single-select resolution for clean Steam tag query
        wsResEl.querySelectorAll("input").forEach((box) => {
          if (box.dataset.val !== res) box.checked = false;
        });
        updateFilterBadges();
        fetchWorkshop();
      }, res));
    }

    const wsGenresEl = document.getElementById("ws-f-genres");
    wsGenresEl.innerHTML = "";
    for (const g of WE_GENRES) {
      wsGenresEl.appendChild(makeCheckbox(genreLabel(g), state.workshop.filters.genres.has(g), (checked) => {
        if (checked) state.workshop.filters.genres.add(g); else state.workshop.filters.genres.delete(g);
        updateFilterBadges();
        fetchWorkshop();
      }));
    }
  }

  function makeCheckbox(labelText, initialChecked, onChange, rawValue) {
    const lbl = document.createElement("label");
    lbl.className = "we-check";
    const inp = document.createElement("input");
    inp.type = "checkbox";
    inp.checked = initialChecked;
    inp.dataset.val = rawValue != null ? rawValue : labelText;
    inp.addEventListener("change", () => onChange(inp.checked));
    const sp = document.createElement("span");
    sp.textContent = labelText;
    lbl.appendChild(inp);
    lbl.appendChild(sp);
    return lbl;
  }

  function isLibFiltered() {
    const f = state.libFilters;
    return (
      f.audioOnly ||
      f.mediaOnly ||
      f.customizableOnly ||
      f.hideAnime ||
      f.types.size < LIB_TYPES.length ||
      f.ratings.size < WE_RATINGS.length ||
      f.tags.size > 0
    );
  }

  function isWsFiltered() {
    const f = state.workshop.filters;
    return (
      f.approved ||
      f.audio ||
      f.customizable ||
      f.hideAnime ||
      f.types.size > 0 ||
      f.rating !== "Everyone" ||
      Boolean(f.resolution) ||
      f.genres.size > 0
    );
  }

  function updateFilterBadges() {
    const libBtn = document.getElementById("btn-lib-filters");
    const libLbl = document.getElementById("lib-filter-label");
    const lf = isLibFiltered();
    libBtn.classList.toggle("is-filtered", lf);
    libLbl.textContent = lf
      ? t("filter.resultsFiltered", "Filter Results (Filtered)")
      : t("filter.results", "Filter Results");

    const wsBtn = document.getElementById("btn-ws-filters");
    const wsLbl = document.getElementById("ws-filter-label");
    const wf = isWsFiltered();
    wsBtn.classList.toggle("is-filtered", wf);
    wsLbl.textContent = wf
      ? t("filter.resultsFiltered", "Filter Results (Filtered)")
      : t("filter.results", "Filter Results");
  }

  /** Result pages already seen, so that paging back asks the site nothing. */
  const PAGE_CACHE_MS = 10 * 60 * 1000;
  const PAGE_CACHE_MAX = 20;
  const pageCache = new Map();

  /** Requests on their way, by the number their answer will carry. */
  const sentPages = new Map();
  let pageRequest = 0;
  /** Pages one view may ask for by itself, without the user scrolling. */
  const AUTO_PAGES = 8;

  /** The list behind the Discover grid, or `null` (Free Catalog). */
  function currentList() {
    if (state.discoverSource === "workshop") return state.workshop;
    return state.external[state.discoverSource] || null;
  }

  /**
   * Asks for one page of `list`, or takes it from the cache (`fresh`, for Search and Retry, asks
   * the site again). Only the answer to the latest request of a list is shown.
   */
  function requestPage(list, payload, receive, fresh) {
    const key = JSON.stringify(payload);
    const number = ++pageRequest;
    list.expect = number;
    const hit = pageCache.get(key);
    if (!fresh && hit && Date.now() - hit.at < PAGE_CACHE_MS) {
      const ids = new Set(state.library.map((w) => w.id));
      hit.res.items.forEach((item) => { item.installed = ids.has(item.id); });
      list.expect = 0;
      takePage(list, hit.res);
      receive();
      return;
    }
    sentPages.set(number, { key, receive });
    post({ cmd: payload.cmd, query: { ...payload.query, request: number } });
  }

  function receivePage(list, res, number, render) {
    const sent = sentPages.get(number);
    sentPages.delete(number);
    if (sent && !res.error && (res.items || []).length) {
      pageCache.delete(sent.key);
      pageCache.set(sent.key, { at: Date.now(), res });
      if (pageCache.size > PAGE_CACHE_MAX) pageCache.delete(pageCache.keys().next().value);
    }
    // An answer to an earlier search of this source: the list has moved on.
    if (number !== list.expect) return;
    list.expect = 0;
    takePage(list, res);
    if (currentList() === list) render();
  }

  /** Puts an answer into `list`: a new list's first page, or more for the one shown. */
  function takePage(list, res) {
    if (list.more) {
      list.more = false;
      if (res.error) {
        list.moreError = res.error;
        return;
      }
      // Sites shift items between pages while the user reads.
      const seen = new Set(list.items.map((item) => item.id));
      for (const item of res.items || []) {
        if (!seen.has(item.id)) {
          seen.add(item.id);
          list.items.push(item);
        }
      }
      list.page = list.asked;
      list.totalPages = res.totalPages || 1;
      return;
    }
    list.loading = false;
    list.loaded = !res.error;
    list.page = res.page || 1;
    list.totalPages = res.totalPages || 1;
    list.items = (res.items || []).slice();
    list.error = res.error || null;
    if (!list.items.some((i) => i.id === list.selectedId)) {
      list.selectedId = list.items[0] ? list.items[0].id : null;
    }
  }

  /** Empties `list` for a new search. */
  function startList(list, payload) {
    forgetCards(list);
    list.payload = payload;
    list.items = [];
    list.page = 0;
    list.totalPages = 1;
    list.loading = true;
    list.loaded = false;
    list.error = null;
    list.more = false;
    list.moreError = null;
    list.auto = 0;
    list.scrollTop = 0;
  }

  /** Asks for the page after the last one of `list`. */
  function loadMore(list, fresh) {
    if (list.loading || list.more || !list.payload || list.page >= list.totalPages) return;
    list.more = true;
    list.moreError = null;
    list.asked = list.page + 1;
    const render = list === state.workshop ? renderWorkshop : () => renderExternalSource(list.payload.query.source);
    const redraw = () => { if (currentList() === list) render(); };
    redraw();
    requestPage(list, { cmd: list.payload.cmd, query: { ...list.payload.query, page: list.asked } }, redraw, fresh);
  }

  /**
   * Loads the next page when the cards do not fill the view, or when the user has scrolled to
   * within a screen of their end.
   */
  function fillGrid() {
    const scroller = document.getElementById("ws-grid-scroll");
    const list = currentList();
    if (!list || !scroller.clientHeight || list.loading || list.more || list.error || list.moreError) return;
    if (list.page >= list.totalPages) return;
    const below = document.getElementById("ws-grid").getBoundingClientRect().bottom
      - scroller.getBoundingClientRect().bottom;
    const near = scroller.scrollTop > 0 ? below < scroller.clientHeight : below < 0;
    if (!near) return;
    if (list.auto >= AUTO_PAGES) {
      renderMore(list);
      return;
    }
    list.auto += 1;
    loadMore(list);
  }

  let fillQueued = false;
  function scheduleFill() {
    if (fillQueued) return;
    fillQueued = true;
    requestAnimationFrame(() => {
      fillQueued = false;
      fillGrid();
    });
  }

  /** The line under the grid: a failed page, the end of the list, or a button to go on. */
  function renderMore(list) {
    const box = document.getElementById("ws-more");
    const text = document.getElementById("ws-more-text");
    const button = document.getElementById("ws-more-btn");
    const shown = list && !list.loading && !list.error && !list.more && list.items.length > 0;
    const failed = shown && Boolean(list.moreError);
    const ended = shown && !failed && list.page >= list.totalPages;
    const scroller = document.getElementById("ws-grid-scroll");
    // The view asked for all it may by itself and still cannot be scrolled.
    const stuck = shown && !failed && !ended && list.auto >= AUTO_PAGES && scroller.scrollHeight <= scroller.clientHeight;
    box.hidden = !(failed || ended || stuck);
    text.textContent = failed
      ? t("discover.loadMoreError", "Couldn't load more")
      : ended ? t("discover.thatsAll", "That's all") : "";
    text.title = failed ? list.moreError : "";
    button.hidden = !(failed || stuck);
    button.textContent = failed ? t("common.retry", "Retry") : t("discover.loadMore", "Load more");
  }

  /** "36 shown", where Prev and Next used to be. */
  function renderShownCount(list) {
    document.getElementById("ws-page-label").textContent = list.items.length
      ? t("discover.shownCount", "{count} shown", { count: list.items.length })
      : "";
  }

  function wireEndlessGrid() {
    const scroller = document.getElementById("ws-grid-scroll");
    const atList = () => {
      const list = currentList();
      return list && list.items === shownItems ? list : null;
    };
    scroller.addEventListener("scroll", () => {
      const list = atList();
      if (!list || !scroller.clientHeight) return;
      // Going further down is the user asking for more.
      if (scroller.scrollTop > (list.scrollTop || 0)) list.auto = 0;
      list.scrollTop = scroller.scrollTop;
      scheduleFill();
    }, { passive: true });
    // Shown again, or another size: go back to the same place and see whether it is filled.
    new ResizeObserver(() => {
      const list = atList();
      if (!list || !scroller.clientHeight) return;
      scroller.scrollTop = list.scrollTop || 0;
      list.auto = 0;
      scheduleFill();
    }).observe(scroller);
    document.getElementById("ws-more-btn").addEventListener("click", () => {
      const list = currentList();
      if (!list) return;
      list.auto = 0;
      if (list.moreError) {
        list.moreError = null;
        loadMore(list, true);
      } else {
        loadMore(list);
      }
    });
  }

  function fetchWorkshop(fresh) {
    const f = state.workshop.filters;
    const extraTags = [];
    if (f.approved) extraTags.push("Approved");
    if (f.audio) extraTags.push("Audio Responsive");
    if (f.customizable) extraTags.push("Customizable");
    if (f.resolution) extraTags.push(f.resolution);
    for (const g of f.genres) {
      if (!(f.hideAnime && g.toLowerCase() === "anime")) extraTags.push(g);
    }

    const typeArr = [...f.types];
    const primaryType = typeArr.length === 1 ? typeArr[0] : "";
    if (typeArr.length > 1) {
      for (const type of typeArr) extraTags.push(type);
    }

    const payload = {
      cmd: "fetchWorkshop",
      query: {
        sort: document.getElementById("ws-sort").value || "trend",
        search: document.getElementById("ws-search-input").value.trim(),
        wallpaperType: primaryType,
        ageRating: f.rating || "Everyone",
        requiredTags: extraTags,
        hideAnime: Boolean(f.hideAnime),
        page: 1,
      },
    };
    startList(state.workshop, payload);
    renderWorkshop();
    requestPage(state.workshop, payload, renderWorkshop, fresh);
  }

  function selectedWallpaper() {
    return state.library.find((w) => w.key === state.selectedKey) || null;
  }

  function resetDraftFromSelected() {
    const wp = selectedWallpaper();
    state.draftProps = wp ? { ...(wp.overrides || {}) } : {};
  }

  function renderAll() {
    renderUpdateBanner();
    renderOnboarding();
    renderNavCounts();
    renderTopLiveStatus();
    renderGrid();
    renderInspector();
    renderDiscover();
    renderDisplays();
    renderSettings();
    renderStatusbar();
    updateFilterBadges();
  }

  function renderUpdateNotesHtml(rawNotes) {
    const lines = String(rawNotes || "")
      .split(/\r?\n/)
      .map((l) => l.trim())
      .filter((l) => l.length > 0 && !l.startsWith("**Full Changelog**"));
    if (lines.length === 0) {
      return `<ul><li>${t("update.defaultNotes", "Performance improvements, compatibility fixes, and visual parity updates.")}</li></ul>`;
    }
    const items = [];
    for (const raw of lines) {
      const cleaned = raw
        .replace(/^#+\s*/, "")
        .replace(/^[-*•]\s*/, "")
        .replace(/\*\*([^*]+)\*\*/g, "$1")
        .replace(/`([^`]+)`/g, "$1")
        .trim();
      if (!cleaned) continue;
      items.push(cleaned);
    }
    const ul = document.createElement("ul");
    for (const item of items.slice(0, 10)) {
      const li = document.createElement("li");
      li.textContent = item;
      ul.appendChild(li);
    }
    return ul;
  }

  function updateStageText(prog) {
    switch (prog && prog.stage) {
      case "connecting":
        return t("update.stage.connecting", "Connecting to GitHub Releases…");
      case "downloading":
        return t("update.stage.downloading", "Downloading Windows installer…");
      case "verifying":
        return t("update.stage.verifying", "Verifying Windows Installer package…");
      case "launching":
        return t("update.stage.launching", "Closing frame-rust to install update…");
      default:
        return (prog && prog.message) || t("update.downloading", "Downloading…");
    }
  }

  function renderUpdateBanner() {
    const headerBtn = document.getElementById("btn-header-update");
    const headerLabel = document.getElementById("header-update-label");
    const modal = document.getElementById("update-modal");
    const upd = state.updateInfo;
    const prog = state.updateProgress;
    const hasUpdate = Boolean(upd && upd.updateAvailable);

    if (!hasUpdate) {
      headerBtn.hidden = true;
      modal.hidden = true;
      return;
    }

    const latestVer = upd.latestVersion || t("update.newVersion", "New Version");
    const isBusy = Boolean(
      prog && (prog.stage === "connecting" || prog.stage === "downloading" || prog.stage === "verifying")
    );
    const isDone = Boolean(prog && prog.stage === "launching");
    const isErr = Boolean(prog && prog.stage === "error");

    headerBtn.hidden = false;
    if (isBusy) {
      headerLabel.textContent = prog.percent > 0
        ? t("update.downloadingPct", "Downloading {pct}%", { pct: prog.percent })
        : t("update.updating", "Updating…");
    } else if (isDone) {
      headerLabel.textContent = t("update.installerReady", "Installer Ready");
    } else {
      headerLabel.textContent = t("update.updateVersion", "Update {version}", { version: latestVer });
    }

    modal.hidden = !state.updateModalOpen;
    if (!state.updateModalOpen) return;

    document.getElementById("upd-cur-ver").textContent = `v${state.appVersion}`;
    document.getElementById("upd-new-ver").textContent = latestVer;
    const sizeEl = document.getElementById("upd-size-pill");
    if (upd.msiSizeBytes && upd.msiSizeBytes > 0) {
      sizeEl.hidden = false;
      sizeEl.textContent = formatBytes(upd.msiSizeBytes);
    } else {
      sizeEl.hidden = true;
    }

    const notesBox = document.getElementById("upd-notes-box");
    notesBox.innerHTML = "";
    const rendered = renderUpdateNotesHtml(upd.releaseNotes);
    if (typeof rendered === "string") {
      notesBox.innerHTML = rendered;
    } else {
      notesBox.appendChild(rendered);
    }

    const progCard = document.getElementById("upd-progress-card");
    const errBox = document.getElementById("upd-error-box");
    const installBtn = document.getElementById("btn-update-install");
    const dismissBtn = document.getElementById("btn-update-dismiss");

    if (isErr) {
      progCard.hidden = true;
      errBox.hidden = false;
      errBox.textContent = prog.message || t("update.downloadFailed", "Failed to download the update installer.");
      installBtn.disabled = false;
      installBtn.textContent = t("update.retryDownload", "Retry Download");
      dismissBtn.textContent = t("update.later", "Later");
    } else if (isBusy || isDone) {
      errBox.hidden = true;
      progCard.hidden = false;
      const pct = Math.max(0, Math.min(100, Number(prog.percent || 0)));
      const fill = document.getElementById("upd-progress-fill");
      const isIndet = prog.stage === "connecting" || (prog.stage === "downloading" && !prog.totalBytes);
      fill.classList.toggle("is-indeterminate", isIndet);
      fill.style.width = `${pct}%`;

      document.getElementById("upd-progress-stage").textContent = updateStageText(prog);
      document.getElementById("upd-progress-pct").textContent = isIndet ? "…" : `${pct}%`;
      const downloadedSize = formatBytes(prog.downloadedBytes);
      const bytesText = prog.totalBytes > 0
        ? `${downloadedSize} / ${formatBytes(prog.totalBytes)}`
        : (prog.downloadedBytes > 0
          ? t("update.downloaded", "{size} downloaded", { size: downloadedSize })
          : t("update.connecting", "Connecting…"));
      document.getElementById("upd-progress-bytes").textContent = bytesText;
      document.getElementById("upd-progress-hint").textContent = isDone
        ? t("update.setupLaunched", "Setup Wizard launched")
        : (upd.msiName || t("update.verifiedMsi", "Verified MSI installer"));

      installBtn.disabled = true;
      installBtn.textContent = isDone
        ? t("update.installerLaunched", "Installer Launched")
        : t("update.downloadingPctEllipsis", "Downloading {pct}%…", { pct });
      dismissBtn.textContent = isDone ? t("update.close", "Close") : t("update.hide", "Hide");
    } else {
      errBox.hidden = true;
      progCard.hidden = true;
      installBtn.disabled = false;
      installBtn.textContent = (upd.msiUrl && !state.isPortableInstall)
        ? t("update.downloadInstall", "Download & Install")
        : t("update.openDownloadPage", "Open Download Page");
      dismissBtn.textContent = t("update.later", "Later");
    }
  }

  function fetchExternalSource(src, fresh) {
    const ext = state.external[src];
    if (!ext) return;
    ext.search = src === "wallsflow" ? "" : document.getElementById("ws-search-input").value.trim();
    const payload = {
      cmd: "fetchExternalSource",
      query: {
        source: src,
        search: ext.search,
        sort: src === "wallhaven" ? (document.getElementById("ext-sort").value || "toplist") : "",
        resolution: src === "wallhaven" ? (document.getElementById("ext-res").value || "") : "",
        hideAnime: src === "wallhaven" ? Boolean(document.getElementById("ext-hide-anime").checked) : false,
        page: 1,
      },
    };
    const render = () => { if (state.discoverSource === src) renderExternalSource(src); };
    startList(ext, payload);
    render();
    requestPage(ext, payload, render, fresh);
  }

  function renderWorkshopGuideBanner() {
    const banner = document.getElementById("ws-guide-banner");
    const text = document.getElementById("ws-guide-text");
    const isWs = state.discoverSource === "workshop";
    const dismissed = Boolean(state.settings && state.settings.workshopNoticeDismissed);
    const shouldShow = isWs && (state.workshopGuideForceShow || !dismissed);
    banner.hidden = !shouldShow;
    if (!shouldShow) return;

    if (state.weInstalled) {
      text.innerHTML = t(
        "discover.guide.weDetected",
        "<strong>Wallpaper Engine detected on Steam.</strong> Click <strong>Subscribe in Steam</strong> on any item below and Steam will download it — frame-rust watches your Workshop folder and adds it to <strong>Installed</strong> automatically. You can also browse our 100% free built-in sources without Steam:"
      );
    } else {
      text.innerHTML = t(
        "discover.guide.weMissing",
        "<strong>Steam Workshop downloads require Wallpaper Engine on Steam</strong> (not detected on this PC). You can still browse here, or use the free sources below:"
      );
    }
  }

  function setDiscoverSource(src) {
    const valid = ["workshop", ...EXTERNAL_SOURCE_KEYS, "free"];
    const next = valid.includes(src) ? src : "workshop";
    const prev = state.discoverSource;
    const searchInp = document.getElementById("ws-search-input");
    const searchClear = document.getElementById("ws-search-clear");

    if (isExternalDiscoverSource(prev)) {
      state.external[prev].search = searchInp.value;
    }

    state.discoverSource = next;
    document.querySelectorAll("#discover-source-pivot .win-seg").forEach((b) => {
      b.classList.toggle("is-active", b.dataset.discoverSrc === next);
    });

    const isWs = next === "workshop";
    const isFree = next === "free";
    const isExt = isExternalDiscoverSource(next);
    const isWh = next === "wallhaven";

    document.getElementById("ws-search-wrap").hidden = isFree || next === "wallsflow";
    document.getElementById("ws-btn-search").hidden = isFree || next === "wallsflow";
    document.getElementById("btn-ws-filters").hidden = !isWs;
    document.getElementById("btn-ws-guide-help").hidden = !isWs;
    document.getElementById("ws-sort").hidden = !isWs;
    document.getElementById("ext-sort").hidden = !isWh;
    document.getElementById("ext-res").hidden = !isWh;
    document.getElementById("ext-hide-anime-wrap").hidden = !isWh;
    document.getElementById("ws-pager").hidden = isFree;
    document.getElementById("discover-free-note").hidden = !isFree;

    if (isExt) {
      searchInp.placeholder = t(EXTERNAL_SOURCE_META[next].placeholderKey, EXTERNAL_SOURCE_META[next].placeholder);
      if (prev !== next) {
        searchInp.value = state.external[next].search || "";
        searchClear.hidden = searchInp.value.length === 0;
      }
    } else if (isWs) {
      searchInp.placeholder = t("discover.searchWorkshopPlaceholder", "Search Steam Workshop or paste ID…");
      if (prev !== next && isExternalDiscoverSource(prev)) {
        searchInp.value = "";
        searchClear.hidden = true;
      }
    }

    renderWorkshopGuideBanner();

    const drawer = document.getElementById("ws-filter-drawer");
    if (!isWs) {
      drawer.hidden = true;
    } else {
      const btn = document.getElementById("btn-ws-filters");
      drawer.hidden = !btn.classList.contains("is-open");
      if (!state.workshop.loaded && !state.workshop.loading) {
        fetchWorkshop();
      }
    }

    if (isExt && !state.external[next].loaded && !state.external[next].loading) {
      fetchExternalSource(next);
    }

    renderDiscover();
  }

  function renderDiscover() {
    renderWorkshopGuideBanner();
    const searchInp = document.getElementById("ws-search-input");
    if (searchInp) {
      if (isExternalDiscoverSource(state.discoverSource)) {
        const meta = EXTERNAL_SOURCE_META[state.discoverSource];
        searchInp.placeholder = t(meta.placeholderKey, meta.placeholder);
      } else if (state.discoverSource === "workshop") {
        searchInp.placeholder = t("discover.searchWorkshopPlaceholder", "Search Steam Workshop or paste ID…");
      }
    }
    if (state.discoverSource === "free") {
      renderFreeCatalog();
    } else if (isExternalDiscoverSource(state.discoverSource)) {
      renderExternalSource(state.discoverSource);
    } else {
      renderWorkshop();
    }
  }

  function renderExternalSource(src) {
    const ext = state.external[src];
    const meta = EXTERNAL_SOURCE_META[src];
    if (!ext || !meta) return;

    const loading = document.getElementById("ws-loading");
    const grid = document.getElementById("ws-grid");
    const empty = document.getElementById("ws-empty");
    const emptyTitle = document.getElementById("ws-empty-title");
    const emptySub = document.getElementById("ws-empty-sub");
    const retryBtn = document.getElementById("ws-btn-retry");

    loading.textContent = t(meta.loadingKey, meta.loadingText);
    loading.hidden = !ext.loading;
    renderShownCount(ext);

    grid.setAttribute("aria-busy", String(ext.loading));
    if (ext.loading) {
      showSkeletonCards(grid);
      renderMore(ext);
      empty.hidden = true;
      if (retryBtn) retryBtn.hidden = true;
      renderExternalInspector(src);
      return;
    }

    if (ext.error) {
      clearGrid(grid);
      renderMore(ext);
      empty.hidden = false;
      emptyTitle.textContent = t("discover.errorLoad", "Could not load {source}", { source: meta.label });
      emptySub.textContent = ext.error;
      if (retryBtn) retryBtn.hidden = false;
      renderExternalInspector(src);
      return;
    }

    if (retryBtn) retryBtn.hidden = true;
    empty.hidden = ext.items.length > 0 || ext.more || (ext.page < ext.totalPages && ext.auto < AUTO_PAGES);
    if (ext.items.length === 0) {
      emptyTitle.textContent = t(meta.emptyTitleKey, meta.emptyTitle);
      emptySub.textContent = t(meta.emptySubKey, meta.emptySub);
    }

    showDiscoverCards(grid, ext, (item) => {
      const card = document.createElement("div");
      card.className = "wp-card";
      card.tabIndex = 0;

      if (item.previewUrl) {
        const img = document.createElement("img");
        img.className = "wp-card-img";
        img.decoding = "async";
        img.referrerPolicy = "no-referrer";
        img.alt = item.title;
        card.appendChild(img);
        window.FramePreviews.add(card, img, item.previewUrl, () => {});
      } else {
        const ph = document.createElement("div");
        ph.className = "wp-card-placeholder";
        ph.textContent = item.wallpaperType ? typeLabel(item.wallpaperType) : t("type.media", "Media");
        card.appendChild(ph);
      }

      finishDiscoverCard(card, item, t("discover.downloadedInInstalled", "Downloaded in Installed"));

      card.addEventListener("click", () => {
        window.FramePreviews.retry(card);
        if (ext.selectedId !== item.id) {
          ext.selectedId = item.id;
          for (const el of grid.children) {
            el.classList.toggle("is-selected", el === card);
          }
          renderExternalInspector(src);
        }
      });

      card.addEventListener("dblclick", () => {
        ext.selectedId = item.id;
        triggerExternalPrimaryAction(item);
      });

      return card;
    });
    renderMore(ext);
    renderExternalInspector(src);
    scheduleFill();
  }

  function renderExternalInspector(src) {
    const ext = state.external[src];
    const meta = EXTERNAL_SOURCE_META[src];
    const empty = document.getElementById("ws-insp-empty");
    const body = document.getElementById("ws-insp-body");
    const item = ext && ext.items.find((i) => i.id === ext.selectedId);

    if (!item) {
      empty.hidden = false;
      body.hidden = true;
      empty.querySelector(".inspector-empty-title").textContent = meta ? meta.label : t("discover.discover", "Discover");
      empty.querySelector("p").textContent = t("discover.selectToDownload", "Select any wallpaper to inspect details and download with 1 click.");
      return;
    }

    empty.hidden = true;
    body.hidden = false;

    const img = document.getElementById("ws-insp-preview");
    img.referrerPolicy = "no-referrer";
    img.alt = item.title;
    stillPreview(img.parentElement, img, item.previewUrl);
    document.getElementById("ws-insp-title").textContent = item.title;
    document.getElementById("ws-insp-type").textContent = item.wallpaperType ? typeLabel(item.wallpaperType) : typeLabel("Video");

    const resEl = document.getElementById("ws-insp-res");
    if (item.resolution) {
      resEl.hidden = false;
      resEl.textContent = item.resolution;
    } else {
      resEl.hidden = true;
    }

    // Without a size, the licence chip next to it says all there is.
    const sizeEl = document.getElementById("ws-insp-size");
    sizeEl.hidden = !(item.fileSizeBytes > 0) && !item.installed;
    sizeEl.textContent =
      item.fileSizeBytes > 0 ? formatBytes(item.fileSizeBytes) : (item.license || t("common.free", "Free"));
    document.getElementById("ws-insp-subs").textContent =
      item.installed ? t("common.downloaded", "Downloaded") : (item.license || t("common.free", "Free"));
    document.getElementById("ws-insp-desc").textContent = meta.noteKey
      ? t(meta.noteKey, meta.note)
      : item.description || "";
    document.getElementById("ws-insp-id").textContent =
      `${item.author || meta.label} · ${item.license || t("common.open", "Open")} · ${t("common.idValue", "ID: {id}", { id: item.id })}`;

    const tagsEl = document.getElementById("ws-insp-tags");
    tagsEl.innerHTML = "";
    for (const tag of item.tags || []) {
      const chip = document.createElement("span");
      chip.className = "meta-chip";
      chip.textContent = tagLabel(tag);
      tagsEl.appendChild(chip);
    }

    const subBtn = document.getElementById("ws-btn-subscribe");
    const browserBtn = document.getElementById("ws-btn-browser");
    const dlBtn = document.getElementById("ws-btn-steam-downloads");
    const hint = document.getElementById("ws-insp-hint");
    const isDownloading = state.downloadingExternalIds.has(item.id);
    renderDiscoverTryButton();

    browserBtn.hidden = !item.sourceUrl;
    browserBtn.textContent = t("discover.source", "Source");
    if (dlBtn) dlBtn.hidden = true;

    subBtn.disabled = isDownloading;
    if (isDownloading) {
      const prog = state.externalDownloadProgress.get(item.id);
      subBtn.textContent = prog && prog.percent > 0 && prog.stage === "downloading"
        ? t("common.downloadingPctEllipsis", "Downloading {pct}%…", { pct: prog.percent })
        : t("common.downloading", "Downloading…");
      hint.textContent = trying && trying.downloading === item.id
        ? t("try.hintDownloading", "Downloading to try it. It is saved only if you keep it.")
        : t("discover.hintSaving", "Saving to your local library — it will apply on your desktop automatically once ready.");
    } else if (item.installed) {
      subBtn.textContent = t("discover.applyInstalled", "Apply Installed Wallpaper");
      hint.textContent = t("discover.hintSavedLocally", "Saved locally in your Installed library — works offline with zero re-downloading.");
    } else if (item.source === "wallsflow") {
      browserBtn.hidden = true;
      subBtn.textContent = t("discover.wallsflow.open", "Open on Wallsflow");
      hint.textContent = t("discover.wallsflow.hint", "Wallsflow offers the full video only on its own page. Download it there, then add it with Import.");
    } else {
      subBtn.textContent = t("discover.downloadApply", "Download & Apply");
      hint.textContent = t("discover.hintDownloadsFrom", "Downloads from {source} ({license}).", {
        source: meta.label,
        license: item.license || t("common.openLicense", "Open License"),
      });
    }
    renderExternalDownloadProgress(src);
  }

  function externalStageText(prog, item) {
    switch (prog && prog.stage) {
      case "connecting":
        return item && item.source === "nasa"
          ? t("download.stage.resolvingNasa", "Resolving NASA HD video stream…")
          : t("download.stage.connecting", "Connecting to media server…");
      case "downloading":
        return t("download.stage.downloading", "Downloading wallpaper…");
      case "saving":
        return t("download.stage.saving", "Finalizing & launching wallpaper…");
      default:
        return (prog && prog.message) || t("common.downloading", "Downloading…");
    }
  }

  function renderExternalDownloadProgress(src) {
    const box = document.getElementById("ws-dl-progress");
    if (!box) return;
    const ext = state.external[src];
    const item = ext && ext.items.find((i) => i.id === ext.selectedId);
    const active = Boolean(item && state.downloadingExternalIds.has(item.id));
    box.hidden = !active;
    if (!active) return;

    const prog = state.externalDownloadProgress.get(item.id) || {
      stage: "connecting",
      percent: 0,
      downloadedBytes: 0,
      totalBytes: item.fileSizeBytes || 0,
      message: t("common.connecting", "Connecting…"),
    };
    const isIndet = prog.stage === "connecting" || (prog.stage === "downloading" && !prog.totalBytes);
    const pct = Math.max(0, Math.min(100, Number(prog.percent || 0)));

    document.getElementById("ws-dl-stage").textContent = externalStageText(prog, item);
    document.getElementById("ws-dl-pct").textContent = isIndet ? "…" : `${pct}%`;
    const fill = document.getElementById("ws-dl-fill");
    fill.classList.toggle("is-indeterminate", isIndet);
    fill.style.width = `${pct}%`;

    const downloadedSize = formatBytes(prog.downloadedBytes);
    const bytesText = prog.stage === "saving"
      ? t("download.writing", "Writing project metadata & launching…")
      : prog.totalBytes > 0
        ? `${downloadedSize} / ${formatBytes(prog.totalBytes)}`
        : (prog.downloadedBytes > 0
          ? t("update.downloaded", "{size} downloaded", { size: downloadedSize })
          : t("download.establishing", "Establishing secure connection…"));
    document.getElementById("ws-dl-bytes").textContent = bytesText;

    const subBtn = document.getElementById("ws-btn-subscribe");
    if (subBtn && subBtn.disabled) {
      subBtn.textContent = prog.stage === "saving"
        ? t("common.applying", "Applying…")
        : (!isIndet && pct > 0
          ? t("common.downloadingPctEllipsis", "Downloading {pct}%…", { pct })
          : t("common.downloading", "Downloading…"));
    }
  }

  function triggerExternalPrimaryAction(item) {
    if (!item || state.downloadingExternalIds.has(item.id)) return;
    if (item.installed) {
      const local = state.library.find((w) => w.id === item.id);
      if (local) {
        state.selectedKey = local.key;
        post({
          cmd: "applyWallpaper",
          path: local.path,
          title: local.title,
          save_default: true,
        });
        return;
      }
    }
    // Wallsflow has no download for apps to use; its own page has the button.
    if (item.source === "wallsflow") {
      post({ cmd: "openExternalUrl", url: item.sourceUrl });
      return;
    }
    state.downloadingExternalIds.add(item.id);
    state.externalDownloadProgress.set(item.id, {
      id: item.id,
      stage: "connecting",
      percent: 0,
      downloadedBytes: 0,
      totalBytes: item.fileSizeBytes || 0,
      message: item.source === "nasa"
        ? t("download.stage.resolvingNasa", "Resolving NASA HD video stream…")
        : t("download.stage.connecting", "Connecting to media server…"),
    });
    if (isExternalDiscoverSource(state.discoverSource)) {
      renderExternalInspector(state.discoverSource);
    }
    post({ cmd: "downloadExternalWallpaper", item, apply: true });
  }

  function renderFreeCatalog() {
    const grid = document.getElementById("ws-grid");
    const loading = document.getElementById("ws-loading");
    const empty = document.getElementById("ws-empty");
    const retryBtn = document.getElementById("ws-btn-retry");
    if (retryBtn) retryBtn.hidden = true;
    loading.hidden = true;
    clearGrid(grid);
    renderMore(null);
    empty.hidden = state.catalog.length > 0;

    const frag = document.createDocumentFragment();
    for (const item of state.catalog) {
      const card = document.createElement("div");
      card.className = "wp-card";
      if (item.id === state.catalogSelectedId) card.classList.add("is-selected");
      card.tabIndex = 0;

      const img = document.createElement("img");
      img.className = "wp-card-img";
      img.src = item.previewDataUri;
      img.alt = item.title;
      card.appendChild(img);

      const footer = document.createElement("div");
      footer.className = "wp-card-footer";
      if (item.installed) {
        const dot = document.createElement("span");
        dot.className = "card-live-dot";
        dot.title = t("common.installedInLibrary", "Installed in library");
        footer.appendChild(dot);
      }
      const titleEl = document.createElement("div");
      titleEl.className = "wp-card-title";
      titleEl.textContent = item.title;
      footer.appendChild(titleEl);
      card.appendChild(footer);

      card.addEventListener("click", () => {
        state.catalogSelectedId = item.id;
        renderFreeCatalog();
      });
      card.addEventListener("dblclick", () => {
        state.catalogSelectedId = item.id;
        post({ cmd: "installCatalogItem", id: item.id, apply: true });
      });

      frag.appendChild(card);
    }
    grid.appendChild(frag);
    renderFreeCatalogInspector();
  }

  function renderFreeCatalogInspector() {
    const empty = document.getElementById("ws-insp-empty");
    const body = document.getElementById("ws-insp-body");
    const item = state.catalog.find((c) => c.id === state.catalogSelectedId);
    if (!item) {
      empty.hidden = false;
      body.hidden = true;
      empty.querySelector(".inspector-empty-title").textContent = t("workshop.title", "Steam Workshop");
      empty.querySelector("p").textContent = t("workshop.emptyHint", "Select any wallpaper to inspect details and subscribe via your Steam client.");
      return;
    }
    empty.hidden = true;
    body.hidden = false;

    const img = document.getElementById("ws-insp-preview");
    plainPreview(img, item.previewDataUri);
    img.alt = item.title;
    document.getElementById("ws-insp-title").textContent = item.title;
    document.getElementById("ws-insp-type").textContent = typeLabel(item.wallpaperType);
    const resEl = document.getElementById("ws-insp-res");
    resEl.hidden = false;
    resEl.textContent = t("discover.freeMit", "Free · MIT");
    document.getElementById("ws-insp-size").hidden = false;
    document.getElementById("ws-insp-size").textContent = item.audioReactive
      ? t("filter.audioResponsive", "Audio Reactive")
      : t("discover.interactive", "Interactive");
    document.getElementById("ws-insp-subs").textContent = item.installed
      ? t("common.installed", "Installed")
      : t("common.ready", "Ready");
    document.getElementById("ws-insp-desc").textContent = item.description || "";
    document.getElementById("ws-insp-id").textContent = t("discover.catalogId", "Catalog ID: {id}", { id: item.id });

    const tagsEl = document.getElementById("ws-insp-tags");
    tagsEl.innerHTML = "";
    for (const tag of item.tags || []) {
      const chip = document.createElement("span");
      chip.className = "meta-chip";
      chip.textContent = tagLabel(tag);
      tagsEl.appendChild(chip);
    }

    const subBtn = document.getElementById("ws-btn-subscribe");
    const browserBtn = document.getElementById("ws-btn-browser");
    const dlBtn = document.getElementById("ws-btn-steam-downloads");
    const hint = document.getElementById("ws-insp-hint");
    const dlProg = document.getElementById("ws-dl-progress");
    if (dlProg) dlProg.hidden = true;
    renderDiscoverTryButton();
    subBtn.disabled = false;
    browserBtn.hidden = true;
    if (dlBtn) dlBtn.hidden = true;
    if (item.installed) {
      subBtn.textContent = t("inspector.applyWallpaper", "Apply Wallpaper");
      hint.textContent = t("discover.hintCatalogInstalled", "Installed locally — customizable colors & controls are available in Installed.");
    } else {
      subBtn.textContent = t("discover.installApply", "Install & Apply");
      hint.textContent = t("discover.hintCatalogInstall", "Installs instantly into your library with 1 click — no Steam or Wallpaper Engine required.");
    }
  }

  function renderNavCounts() {
    document.getElementById("nav-count").textContent = String(state.library.length);
    const favCount = state.library.filter((w) => w.isFavorite).length;
    document.getElementById("nav-fav-count").textContent = String(favCount);
  }

  /** Cross-fades the window backdrop to a blurred still of the running wallpaper. */
  function renderBackdrop() {
    const active = normPath(state.status.activePath);
    const wp = (active && state.library.find((w) => w.normKey === active))
      || state.library.find((w) => w.key === state.selectedKey);
    const url = (wp && (wp.previewThumbUrl || wp.previewUrl)) || "";
    const layers = document.querySelectorAll("#app-backdrop i");
    if (layers.length !== 2 || state.backdropUrl === url) return;
    state.backdropUrl = url;
    const next = layers[0].classList.contains("is-on") ? 1 : 0;
    if (url) layers[next].style.backgroundImage = `url("${url}")`;
    layers[next].classList.toggle("is-on", Boolean(url));
    layers[1 - next].classList.remove("is-on");
  }

  function renderTopLiveStatus() {
    renderBackdrop();
    const dot = document.getElementById("status-dot");
    const title = document.getElementById("live-title");
    const meta = document.getElementById("live-meta");
    const btnPause = document.getElementById("btn-pause");
    const btnMute = document.getElementById("btn-mute");
    const btnReload = document.getElementById("btn-reload");
    const iconPause = document.getElementById("icon-pause");

    dot.className = `status-dot is-${state.status.state || "stopped"}`;
    const hasActive = Boolean(state.status.activePath);
    const ramText = state.status.memoryMb != null ? `${state.status.memoryMb.toFixed(1)} MB` : "0 MB";

    if (state.status.state === "running") {
      title.textContent = state.status.activeTitle || t("status.activeWallpaper", "Active Wallpaper");
      meta.textContent = ramText;
    } else if (state.status.state === "paused") {
      title.textContent = state.status.activeTitle || t("status.wallpaper", "Wallpaper");
      meta.textContent = t("status.paused", "Paused");
    } else if (state.status.state === "error") {
      title.textContent = t("status.workerError", "Worker error");
      meta.textContent = t("status.err", "ERR");
      if (document.documentElement.dataset.platform === "linux" && state.status.lastError) {
        meta.textContent = state.status.lastError;
      }
    } else {
      title.textContent = t("status.noWallpaper", "No wallpaper");
      meta.textContent = t("status.idle", "Idle");
    }

    if (document.documentElement.dataset.platform === "linux") {
      const failure = state.status.state === "error" ? state.status.lastError || "" : "";
      meta.classList.toggle("is-error", Boolean(failure));
      document.getElementById("live-pill").title = failure;
    }

    btnPause.disabled = !hasActive;
    btnReload.disabled = !hasActive;
    btnPause.classList.toggle("is-active", Boolean(state.status.paused));
    btnMute.classList.toggle("is-active", Boolean(state.status.muted));

    if (state.status.paused) {
      iconPause.innerHTML = '<path d="M3.5 2L12 7L3.5 12V2Z"/>';
    } else {
      iconPause.innerHTML = '<rect x="3" y="2.2" width="2.8" height="9.6" rx="0.8"/><rect x="8.2" y="2.2" width="2.8" height="9.6" rx="0.8"/>';
    }
  }

  function extractSearchWorkshopId(raw) {
    const s = String(raw || "").trim();
    if (/^\d{6,15}$/.test(s)) return s;
    const m = s.match(/(?:[?&]id=|communityfilepage\/)(\d{6,15})/i);
    return m ? m[1] : null;
  }

  /** The type checkbox an item belongs to; project files do not agree on the letter case. */
  function filterType(type) {
    const wanted = String(type).toLowerCase();
    return LIB_TYPES.find((known) => known.toLowerCase() === wanted) || type;
  }

  function getFilteredLibrary() {
    const rawQ = state.search.trim();
    const q = rawQ.toLowerCase();
    const idQ = extractSearchWorkshopId(rawQ);
    const f = state.libFilters;
    const favoritesOnly = state.view === "favorites";
    const folder = state.folders.find((entry) => entry.id === state.activeFolderId);
    const inFolder = folder ? new Set(folder.items) : null;
    const list = state.library.filter((w) => {
      if (inFolder && !inFolder.has(w.normKey)) return false;
      if (favoritesOnly && !w.isFavorite) return false;
      // Direct Workshop ID / Steam URL search matches by ID or folder path regardless of tag/type filters.
      if (idQ) {
        const hayId = `${w.id || ""} ${w.workshopId || ""} ${w.path || ""} ${w.title || ""}`.toLowerCase();
        return hayId.includes(idQ);
      }
      if (f.audioOnly && !w.audioReactive) return false;
      if (f.mediaOnly && !w.mediaIntegration) return false;
      if (f.customizableOnly && (!w.properties || w.properties.length === 0)) return false;
      if (f.hideAnime && (w.tags || []).some((t) => String(t).toLowerCase() === "anime")) return false;
      if (f.types.size > 0 && !f.types.has(filterType(w.wallpaperType))) return false;
      if (f.ratings.size < WE_RATINGS.length) {
        const rating = w.contentRating || "Everyone";
        if (!f.ratings.has(rating)) return false;
      }
      if (f.tags.size > 0) {
        const wtags = (w.tags || []).map((t) => t.toLowerCase());
        const hit = [...f.tags].some((t) => wtags.includes(t.toLowerCase()));
        if (!hit) return false;
      }
      if (q) {
        const hay = `${w.title} ${w.id} ${w.workshopId || ""} ${w.path || ""} ${w.wallpaperType} ${w.source} ${(w.tags || []).join(" ")}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });

    list.sort((a, b) => {
      if (state.sortBy === "type") return a.wallpaperType.localeCompare(b.wallpaperType) || a.title.localeCompare(b.title);
      if (state.sortBy === "source") return a.source.localeCompare(b.source) || a.title.localeCompare(b.title);
      return a.title.localeCompare(b.title);
    });
    return list;
  }

  // Persistent DOM cache keyed by stable wallpaper key (`wp_<16-hex>`) so adding/updating
  // wallpapers while the app is open NEVER tears down, reloads, or scrambles existing thumbnails.
  const libraryCardCache = new Map();
  let hoveredAnimCard = null;
  let hoverAnimTimer = null;

  /**
   * An animated picture repaints the window on every frame, and Workshop previews are mostly
   * GIFs. This shows the first frame on a canvas, and puts `url` into `img` only while the
   * pointer is on `host` and the window has focus. The first frame comes from a picture outside
   * the document: WebKitGTK keeps advancing one that is in it, even while it is hidden.
   */
  function stillPreview(host, img, url, queued) {
    let still = img._still;
    if (!still) {
      still = document.createElement("canvas");
      still.className = `${img.className} still-preview`;
      still.setAttribute("role", "img");
      still._img = img;
      img._still = still;
      img.after(still);
      host.addEventListener("mouseenter", () => playPreview(img, true));
      host.addEventListener("mouseleave", () => playPreview(img, false));
    }
    still.setAttribute("aria-label", img.alt);
    if (img._url === url) return;
    img._url = url;
    still.width = 0;
    const first = new Image();
    first.referrerPolicy = "no-referrer";
    const paint = (source, width, height) => {
      if (img._url !== url || !width) return;
      // No larger than it is shown: a long list keeps hundreds of these.
      const shown = (host.clientWidth || 384) * (window.devicePixelRatio || 1);
      const scale = Math.min(1, shown / width);
      still.width = Math.round(width * scale);
      still.height = Math.round(height * scale);
      // WebKitGTK shows a GPU canvas as blank once its page was hidden and shown again.
      const software = document.documentElement.dataset.platform === "linux";
      still.getContext("2d", { willReadFrequently: software })
        .drawImage(source, 0, 0, still.width, still.height);
    };
    const draw = () => paint(first, first.naturalWidth, first.naturalHeight);
    // A grid card (`host`) waits its turn; the inspector's one picture loads at once. Until it is
    // there, and if it cannot be had, the inspector shows what the grid card already has.
    if (queued) {
      window.FramePreviews.add(host, first, url, draw, () => { still.width = 0; });
    } else {
      const card = loadedCardPicture(url);
      if (card) paint(card, card.naturalWidth || card.width, card.naturalHeight || card.height);
      let tries = 1;
      first.onload = draw;
      first.onerror = () => {
        if (img._url !== url || tries >= INSPECTOR_TRIES) return;
        tries += 1;
        setTimeout(() => {
          if (img._url !== url) return;
          first.removeAttribute("src");
          first.src = url;
        }, 1000);
      };
      first.src = url;
    }
    playPreview(img, host.matches(":hover") && document.hasFocus());
  }

  /** How often the inspector asks for its large picture. */
  const INSPECTOR_TRIES = 3;

  /** The picture of `url` that a Discover card shows already, as an `img` or a drawn canvas. */
  function loadedCardPicture(url) {
    for (const el of document.querySelectorAll(".wp-card-img")) {
      if (el._url === url && el._still && el._still.width > 0) return el._still;
      if (el.getAttribute("src") === url && el.complete && el.naturalWidth > 0) return el;
    }
    return null;
  }

  /** Shows a picture that does not move in an `img` that `stillPreview` may have used before. */
  function plainPreview(img, url) {
    if (img._still) {
      img._url = null;
      img.onload = null;
      img._still.hidden = true;
      img.hidden = false;
    }
    if (img.src !== url) img.src = url;
  }

  function playPreview(img, on) {
    if (!img._url) return;
    const show = (moving) => {
      img.hidden = !moving;
      img._still.hidden = moving;
    };
    // The still frame stays until the moving picture is there, so nothing flashes empty.
    img.onload = on ? () => show(true) : null;
    show(false);
    if (on) img.src = img._url;
    else img.removeAttribute("src");
  }

  /** Stops every preview that is moving under the pointer; a window in the background gets no `mouseleave`. */
  function stopMovingPreviews() {
    stopHoverAnimation();
    document.querySelectorAll(".still-preview").forEach((still) => playPreview(still._img, false));
    const insp = document.getElementById("insp-preview");
    if (insp.dataset.animSrc && insp.src === insp.dataset.animSrc) insp.src = insp.dataset.staticSrc;
  }
  window.addEventListener("blur", () => {
    document.documentElement.classList.add("is-inactive");
    stopMovingPreviews();
  });
  window.addEventListener("focus", () => document.documentElement.classList.remove("is-inactive"));

  function stopHoverAnimation(card) {
    if (hoverAnimTimer) {
      clearTimeout(hoverAnimTimer);
      hoverAnimTimer = null;
    }
    const target = card || hoveredAnimCard;
    if (!target) return;
    const refs = target._refs;
    if (refs && refs.img && refs.thumbUrl && refs.img.src !== refs.thumbUrl) {
      refs.img.src = refs.thumbUrl;
    }
    if (hoveredAnimCard === target) hoveredAnimCard = null;
  }

  function updateCardSelection(prevKey, nextKey) {
    if (prevKey && prevKey !== nextKey) {
      const oldCard = libraryCardCache.get(prevKey);
      if (oldCard) oldCard.classList.remove("is-selected");
    }
    if (nextKey) {
      const newCard = libraryCardCache.get(nextKey);
      if (newCard) newCard.classList.add("is-selected");
    }
  }

  function createWallpaperCard(wp) {
    const card = document.createElement("div");
    card.className = "wp-card";
    card.dataset.wpKey = wp.key;
    card.tabIndex = 0;

    const mediaSlot = document.createElement("div");
    mediaSlot.className = "wp-card-media-slot";
    card.appendChild(mediaSlot);

    const favBtn = document.createElement("button");
    favBtn.className = "card-fav-btn";
    favBtn.innerHTML = '<svg width="13" height="13" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4"><path d="M8 2.2L9.75 5.75L13.7 6.32L10.85 9.1L11.52 13.02L8 11.17L4.48 13.02L5.15 9.1L2.3 6.32L6.25 5.75L8 2.2Z" stroke-linejoin="round"/></svg>';
    favBtn.addEventListener("click", (e) => {
      e.stopPropagation();
      const cur = card._wpData;
      if (cur) post({ cmd: "toggleFavorite", path: cur.path });
    });
    card.appendChild(favBtn);

    const footer = document.createElement("div");
    footer.className = "wp-card-footer";
    const livePill = document.createElement("div");
    livePill.className = "wp-card-live";
    livePill.hidden = true;
    const liveDot = document.createElement("span");
    liveDot.hidden = true;
    livePill.append(liveDot, document.createElement("span"));
    card.appendChild(livePill);
    const titleEl = document.createElement("div");
    titleEl.className = "wp-card-title";
    footer.appendChild(titleEl);
    card.appendChild(footer);

    // Animate GIF previews ONLY on the single card currently hovered (after 140ms debounce
    // so rapid scrolling across 100+ cards never triggers unnecessary GIF decodes).
    card.addEventListener("mouseenter", () => {
      const cur = card._wpData;
      const refs = card._refs;
      if (!cur || !cur.previewIsAnimated || !cur.previewUrl || !refs || !refs.img) return;
      stopHoverAnimation();
      hoverAnimTimer = setTimeout(() => {
        hoverAnimTimer = null;
        if (card.matches(":hover") && card._refs && card._refs.img && cur.previewUrl) {
          hoveredAnimCard = card;
          card._refs.img.src = cur.previewUrl;
        }
      }, 140);
    });
    card.addEventListener("mouseleave", () => {
      if (hoverAnimTimer) {
        clearTimeout(hoverAnimTimer);
        hoverAnimTimer = null;
      }
      if (hoveredAnimCard === card) {
        stopHoverAnimation(card);
      }
    });

    card.addEventListener("click", () => {
      const cur = card._wpData;
      if (cur && state.selectedKey !== cur.key) {
        const prevKey = state.selectedKey;
        state.selectedKey = cur.key;
        resetDraftFromSelected();
        updateCardSelection(prevKey, cur.key);
        renderInspector();
      }
    });

    card.addEventListener("dblclick", () => {
      const cur = card._wpData;
      if (cur) {
        const prevKey = state.selectedKey;
        state.selectedKey = cur.key;
        updateCardSelection(prevKey, cur.key);
        applySelectedWallpaper(true);
      }
    });

    card.addEventListener("contextmenu", (e) => {
      const cur = card._wpData;
      if (!cur) return;
      e.preventDefault();
      e.stopPropagation();
      const prevKey = state.selectedKey;
      state.selectedKey = cur.key;
      state.ctxTargetKey = cur.key;
      resetDraftFromSelected();
      updateCardSelection(prevKey, cur.key);
      renderInspector();
      openContextMenu(e.clientX, e.clientY, cur);
    });

    card._refs = {
      mediaSlot,
      favBtn,
      liveDot,
      titleEl,
      img: null,
      thumbUrl: null,
      previewUrl: null,
      placeholderType: null,
    };
    return card;
  }

  // Line icons for tiles whose wallpaper has no preview picture.
  const TYPE_ICONS = Object.fromEntries(Object.entries({
    Scene: '<path d="M8 1.8L14 5L8 8.2L2 5L8 1.8Z"/><path d="M2 8L8 11.2L14 8"/><path d="M2 11L8 14.2L14 11"/>',
    Web: '<circle cx="8" cy="8" r="6"/><path d="M2 8H14M8 2C10.4 4.4 10.4 11.6 8 14C5.6 11.6 5.6 4.4 8 2Z"/>',
    Live2D: '<circle cx="8" cy="5.4" r="2.9"/><path d="M2.8 14C3.4 11 5.4 9.8 8 9.8C10.6 9.8 12.6 11 13.2 14"/>',
  }).map(([type, body]) => [type, `<svg width="26" height="26" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.1" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${body}</svg>`]));

  function typePlaceholder(type) {
    const ph = document.createElement("div");
    ph.className = "wp-card-placeholder";
    ph.innerHTML = TYPE_ICONS[type] || TYPE_ICONS.Scene;
    ph.append(typeLabel(type));
    return ph;
  }

  function syncWallpaperCard(card, wp) {
    card._wpData = wp;
    const { mediaSlot, favBtn, liveDot, titleEl } = card._refs;
    card.classList.toggle("is-selected", wp.key === state.selectedKey);

    const staticUrl = wp.previewThumbUrl || wp.previewUrl || null;
    if (staticUrl) {
      if (card._refs.thumbUrl !== staticUrl) {
        if (hoveredAnimCard === card) stopHoverAnimation(card);
        mediaSlot.innerHTML = "";
        const img = document.createElement("img");
        img.className = "wp-card-img";
        img.loading = "lazy";
        img.decoding = "async";
        img.alt = wp.title;
        img.addEventListener("error", () => {
          if (!img.dataset.retried) {
            img.dataset.retried = "1";
            setTimeout(() => {
              if (card._refs.thumbUrl === staticUrl) {
                const sep = staticUrl.includes("?") ? "&" : "?";
                img.src = `${staticUrl}${sep}r=${Date.now()}`;
              }
            }, 1200);
          } else if (card._refs.img === img) {
            // No picture can be made of it: show the tile of its type, not a broken image.
            mediaSlot.replaceChildren(typePlaceholder(card._wpData.wallpaperType));
            card._refs.img = null;
          }
        });
        img.src = staticUrl;
        mediaSlot.appendChild(img);
        card._refs.img = img;
        card._refs.thumbUrl = staticUrl;
        card._refs.previewUrl = wp.previewUrl || null;
        card._refs.placeholderType = null;
      } else {
        card._refs.previewUrl = wp.previewUrl || null;
      }
    } else if (card._refs.placeholderType !== wp.wallpaperType || card._refs.thumbUrl !== null) {
      if (hoveredAnimCard === card) stopHoverAnimation(card);
      mediaSlot.innerHTML = "";
      mediaSlot.appendChild(typePlaceholder(wp.wallpaperType));
      card._refs.img = null;
      card._refs.thumbUrl = null;
      card._refs.previewUrl = null;
      card._refs.placeholderType = wp.wallpaperType;
    }

    favBtn.classList.toggle("is-fav", Boolean(wp.isFavorite));
    favBtn.title = wp.isFavorite
      ? t("inspector.removeFavorite", "Remove from Favorites")
      : t("inspector.addFavorite", "Add to Favorites");

    // Each display can run its own wallpaper; `activePath` names only one of them.
    // Only a wallpaper with a live worker plays: an assigned one may have failed.
    const isLive = Boolean(wp.normKey) && (state.status.playingPaths || []).some((p) => normPath(p) === wp.normKey);
    liveDot.parentElement.hidden = !isLive;
    liveDot.parentElement.parentElement.classList.toggle("is-playing", isLive);
    liveDot.parentElement.parentElement.classList.toggle("is-paused", isLive && Boolean(state.status.paused));
    liveDot.nextElementSibling.textContent = state.status.paused
      ? t("status.paused", "Paused")
      : t("library.playing", "Playing");
    if (titleEl.textContent !== wp.title) {
      titleEl.textContent = wp.title;
    }
  }

  function saveFolders() {
    post({ cmd: "saveFolders", folders: state.folders });
    renderFolderBar();
    renderGrid();
  }

  function toggleWallpaperInFolder(folderId, wp) {
    const folder = state.folders.find((f) => f.id === folderId);
    if (!folder || !wp) return;
    const at = folder.items.indexOf(wp.normKey);
    if (at >= 0) folder.items.splice(at, 1);
    else folder.items.push(wp.normKey);
    saveFolders();
  }

  function startFolderName(folderId, item) {
    state.editingFolderId = folderId;
    state.newFolderItem = item || null;
    renderFolderBar();
  }

  /** Ends the typing of a folder name; an empty one changes nothing. */
  function finishFolderName(name) {
    const id = state.editingFolderId;
    if (id === null) return;
    const item = state.newFolderItem;
    state.editingFolderId = null;
    state.newFolderItem = null;
    const trimmed = (name || "").trim().slice(0, 60);
    if (!trimmed) {
      renderFolderBar();
      return;
    }
    if (id) {
      const folder = state.folders.find((f) => f.id === id);
      if (folder) folder.name = trimmed;
    } else {
      const created = { id: `folder-${Date.now().toString(36)}`, name: trimmed, items: item ? [item] : [] };
      state.folders.push(created);
      // An empty folder is opened so that it can be seen; one made for a wallpaper stays out of the way.
      if (!item) state.activeFolderId = created.id;
    }
    saveFolders();
  }

  function renderFolderBar() {
    const bar = document.getElementById("folder-bar");
    if (!bar) return;
    // State arrives while a name is being typed; drawing again would lose what is in the field.
    const typing = bar.querySelector(".folder-input");
    if (typing && typing.dataset.folder === state.editingFolderId) return;
    bar.hidden = state.folders.length === 0 && state.editingFolderId === null;
    bar.replaceChildren();
    if (bar.hidden) return;

    const chip = (label, active, onClick) => {
      const button = document.createElement("button");
      button.type = "button";
      button.className = `folder-chip${active ? " is-active" : ""}`;
      button.textContent = label;
      button.addEventListener("click", onClick);
      bar.appendChild(button);
      return button;
    };
    const show = (id) => {
      state.activeFolderId = id;
      renderFolderBar();
      renderGrid();
    };
    const input = (value) => {
      const field = document.createElement("input");
      field.type = "text";
      field.className = "folder-input";
      field.dataset.folder = state.editingFolderId;
      field.maxLength = 60;
      field.value = value;
      field.placeholder = t("folders.name", "Folder name");
      field.addEventListener("keydown", (e) => {
        e.stopPropagation();
        if (e.key === "Enter") finishFolderName(field.value);
        else if (e.key === "Escape") finishFolderName("");
      });
      field.addEventListener("blur", () => finishFolderName(field.value));
      bar.appendChild(field);
      requestAnimationFrame(() => field.focus());
    };

    chip(t("folders.all", "All"), state.activeFolderId === null, () => show(null));
    const inLibrary = new Set(state.library.map((w) => w.normKey));
    for (const folder of state.folders) {
      if (state.editingFolderId === folder.id) {
        input(folder.name);
        continue;
      }
      const active = state.activeFolderId === folder.id;
      const count = folder.items.filter((key) => inLibrary.has(key)).length;
      chip(`${folder.name}  ${count}`, active, () => show(folder.id));
      if (!active) continue;
      const rename = chip("\u270E", false, () => startFolderName(folder.id));
      rename.classList.add("folder-tool");
      rename.title = t("folders.rename", "Rename folder");
      const remove = chip("\u00D7", false, () => {
        const message = t("folders.deleteConfirm", "Delete the folder \"{name}\"? Its wallpapers stay in your library.", { name: folder.name });
        confirmDelete(message, () => {
          state.folders = state.folders.filter((f) => f.id !== folder.id);
          state.activeFolderId = null;
          saveFolders();
        }, t("folders.delete", "Delete folder"));
      });
      remove.classList.add("folder-tool");
      remove.title = t("folders.delete", "Delete folder");
    }
    if (state.editingFolderId === "") input("");
    else chip(`+ ${t("folders.new", "New folder")}`, false, () => startFolderName(""));
  }

  function renderGrid() {
    const grid = document.getElementById("wallpaper-grid");
    const empty = document.getElementById("empty-state");
    const emptyTitle = document.getElementById("empty-title");
    const emptySub = document.getElementById("empty-sub");
    const items = getFilteredLibrary();

    grid.className = `wallpaper-grid is-${state.density}`;
    empty.hidden = items.length > 0;
    // A library with nothing in it offers the folder picker instead of filter advice.
    document.getElementById("btn-empty-add").hidden = state.library.length > 0;
    if (items.length === 0) {
      if (state.library.length === 0) {
        emptyTitle.textContent = t("library.firstTitle", "Your library is empty");
        emptySub.textContent = t("library.firstSub", "Pick a folder, look through it, and add the wallpapers you like. Your files stay where they are.");
      } else if (state.activeFolderId) {
        emptyTitle.textContent = t("library.emptyFolderTitle", "Nothing to show in this folder");
        emptySub.textContent = t("library.emptyFolderSub", "Right-click a wallpaper to add it here.");
      } else if (state.view === "favorites") {
        emptyTitle.textContent = t("library.noFavoritesTitle", "No favorite wallpapers yet");
        emptySub.textContent = t("library.noFavoritesSub", "Hover any wallpaper tile and click the star icon to pin favorites.");
      } else {
        emptyTitle.textContent = t("library.noMatchTitle", "No wallpapers match this filter");
        emptySub.textContent = t("library.noMatchSub", "Adjust your search or Filter Results settings.");
      }
    }

    // Prune cache entries for wallpapers removed from the library entirely.
    const allLibraryKeys = new Set(state.library.map((w) => w.key));
    for (const cachedKey of [...libraryCardCache.keys()]) {
      if (!allLibraryKeys.has(cachedKey)) {
        const el = libraryCardCache.get(cachedKey);
        if (el && el.parentNode === grid) grid.removeChild(el);
        libraryCardCache.delete(cachedKey);
      }
    }

    // Reconcile visible cards in exact sorted order without recreating existing <img> nodes.
    const visibleKeys = new Set(items.map((w) => w.key));
    for (let child = grid.firstElementChild; child; ) {
      const next = child.nextElementSibling;
      if (!visibleKeys.has(child.dataset.wpKey)) {
        grid.removeChild(child);
      }
      child = next;
    }

    let cursor = grid.firstElementChild;
    for (const wp of items) {
      let card = libraryCardCache.get(wp.key);
      if (!card) {
        card = createWallpaperCard(wp);
        libraryCardCache.set(wp.key, card);
      }
      syncWallpaperCard(card, wp);
      if (card === cursor) {
        cursor = cursor.nextElementSibling;
      } else {
        grid.insertBefore(card, cursor);
      }
    }
  }

  /** Cards already built for a list of results, so that coming back to it keeps its pictures. */
  const discoverCards = new WeakMap();
  /** The items array whose cards are in the grid. */
  let shownItems = null;

  function showDiscoverCards(grid, list, create) {
    const lang = state.settings && state.settings.language;
    const scroller = document.getElementById("ws-grid-scroll");
    let built = discoverCards.get(list.items);
    if (built && built.lang !== lang) {
      window.FramePreviews.forget(built.cards);
      built = null;
    }
    if (!built) {
      built = { lang, cards: [] };
      discoverCards.set(list.items, built);
    }
    if (built.cards.length < list.items.length) {
      window.FramePreviews.newPage(scroller);
      for (let i = built.cards.length; i < list.items.length; i += 1) built.cards.push(create(list.items[i]));
    }
    built.cards.forEach((card, i) => {
      const item = list.items[i];
      card.classList.toggle("is-selected", item.id === list.selectedId);
      card._installed.hidden = !item.installed;
    });
    // Cards already in place stay there, with the keyboard focus and the scroll position.
    grid.querySelectorAll(".is-skeleton").forEach((card) => card.remove());
    const kept = grid.childElementCount;
    if (kept <= built.cards.length && built.cards.slice(0, kept).every((card, i) => grid.children[i] === card)) {
      grid.append(...built.cards.slice(kept));
    } else {
      grid.replaceChildren(...built.cards);
    }
    if (list.more) {
      const columns = getComputedStyle(grid).gridTemplateColumns.split(" ").length;
      const count = columns * 2 - (built.cards.length % columns || columns);
      grid.append(...Array.from({ length: count }, skeletonCard));
    }
    if (shownItems !== list.items) {
      shownItems = list.items;
      scroller.scrollTop = list.scrollTop || 0;
    }
  }

  function forgetCards(list) {
    const built = list.items && discoverCards.get(list.items);
    if (built) window.FramePreviews.forget(built.cards);
  }

  function clearGrid(grid) {
    shownItems = null;
    grid.replaceChildren();
  }

  function skeletonCard() {
    const card = document.createElement("div");
    card.className = "wp-card is-loading is-skeleton";
    card.setAttribute("aria-hidden", "true");
    return card;
  }

  /** Placeholders the size of real cards, shown while a list's first page is on its way. */
  function showSkeletonCards(grid) {
    shownItems = null;
    document.getElementById("ws-grid-scroll").scrollTop = 0;
    grid.replaceChildren(...Array.from({ length: 12 }, skeletonCard));
  }

  /** The parts every Discover card has besides its picture. */
  function finishDiscoverCard(card, item, installedTitle) {
    const broken = document.createElement("div");
    broken.className = "wp-card-broken";
    broken.textContent = t("discover.previewUnavailable", "Preview unavailable");
    card.appendChild(broken);

    const footer = document.createElement("div");
    footer.className = "wp-card-footer";
    const dot = document.createElement("span");
    dot.className = "card-live-dot";
    dot.title = installedTitle;
    card._installed = dot;
    footer.appendChild(dot);
    const titleEl = document.createElement("div");
    titleEl.className = "wp-card-title";
    titleEl.textContent = item.title;
    footer.appendChild(titleEl);
    card.appendChild(footer);
  }

  function renderWorkshop() {
    const loading = document.getElementById("ws-loading");
    const grid = document.getElementById("ws-grid");
    const empty = document.getElementById("ws-empty");
    const emptyTitle = document.getElementById("ws-empty-title");
    const emptySub = document.getElementById("ws-empty-sub");
    const retryBtn = document.getElementById("ws-btn-retry");
    const ws = state.workshop;

    loading.textContent = t("workshop.loading", "Loading Steam Workshop catalog…");
    loading.hidden = !ws.loading;
    renderShownCount(ws);

    grid.setAttribute("aria-busy", String(ws.loading));
    if (ws.loading) {
      showSkeletonCards(grid);
      renderMore(ws);
      empty.hidden = true;
      if (retryBtn) retryBtn.hidden = true;
      renderWorkshopInspector();
      return;
    }

    if (ws.error) {
      clearGrid(grid);
      renderMore(ws);
      empty.hidden = false;
      emptyTitle.textContent = t("workshop.errorLoad", "Could not load Steam Workshop");
      emptySub.textContent = ws.error;
      if (retryBtn) retryBtn.hidden = false;
      renderWorkshopInspector();
      return;
    }

    if (retryBtn) retryBtn.hidden = true;
    empty.hidden = ws.items.length > 0 || ws.more || (ws.page < ws.totalPages && ws.auto < AUTO_PAGES);
    if (ws.items.length === 0) {
      emptyTitle.textContent = t("workshop.emptyTitle", "No matching Workshop wallpapers");
      emptySub.textContent = t("workshop.emptySub", "Try broadening your search keyword or resetting filters.");
    }

    showDiscoverCards(grid, ws, (item) => {
      const card = document.createElement("div");
      card.className = "wp-card";
      card.tabIndex = 0;

      if (item.previewUrl) {
        const img = document.createElement("img");
        img.className = "wp-card-img";
        img.decoding = "async";
        img.referrerPolicy = "no-referrer";
        img.alt = item.title;
        card.appendChild(img);
        stillPreview(card, img, item.previewUrl, true);
      } else {
        const ph = document.createElement("div");
        ph.className = "wp-card-placeholder";
        ph.textContent = typeLabel(item.wallpaperType);
        card.appendChild(ph);
      }

      finishDiscoverCard(card, item, t("common.installedInLibrary", "Installed in library"));

      card.addEventListener("click", () => {
        window.FramePreviews.retry(card);
        if (ws.selectedId !== item.id) {
          ws.selectedId = item.id;
          for (const el of grid.children) {
            el.classList.toggle("is-selected", el === card);
          }
          renderWorkshopInspector();
        }
      });

      card.addEventListener("dblclick", () => {
        ws.selectedId = item.id;
        triggerWorkshopPrimaryAction(item);
      });

      return card;
    });
    renderMore(ws);
    renderWorkshopInspector();
    scheduleFill();
  }

  function renderWorkshopInspector() {
    const empty = document.getElementById("ws-insp-empty");
    const body = document.getElementById("ws-insp-body");
    const item = state.workshop.items.find((i) => i.id === state.workshop.selectedId);

    if (!item) {
      empty.hidden = false;
      body.hidden = true;
      empty.querySelector(".inspector-empty-title").textContent = t("workshop.title", "Steam Workshop");
      empty.querySelector("p").textContent = t("workshop.emptyHint", "Select any wallpaper to inspect details and subscribe via your Steam client.");
      return;
    }

    empty.hidden = true;
    body.hidden = false;

    const img = document.getElementById("ws-insp-preview");
    img.referrerPolicy = "no-referrer";
    img.alt = item.title;
    stillPreview(img.parentElement, img, item.previewUrl);
    document.getElementById("ws-insp-title").textContent = item.title;
    document.getElementById("ws-insp-type").textContent = tagLabel(item.wallpaperType);
    const resEl = document.getElementById("ws-insp-res");
    if (item.resolution) {
      resEl.hidden = false;
      resEl.textContent = item.resolution;
    } else {
      resEl.hidden = true;
    }
    document.getElementById("ws-insp-size").hidden = false;
    document.getElementById("ws-insp-size").textContent = formatBytes(item.fileSizeBytes);
    document.getElementById("ws-insp-subs").textContent = t("workshop.subscribers", "{count} subs", {
      count: formatCount(item.subscriptions),
    });
    document.getElementById("ws-insp-desc").textContent = item.description || "";
    document.getElementById("ws-insp-id").textContent = t("workshop.id", "Workshop ID: {id}", { id: item.id });

    const tagsEl = document.getElementById("ws-insp-tags");
    tagsEl.innerHTML = "";
    for (const tag of item.tags || []) {
      const chip = document.createElement("span");
      chip.className = "meta-chip";
      chip.textContent = tagLabel(tag);
      tagsEl.appendChild(chip);
    }

    const subBtn = document.getElementById("ws-btn-subscribe");
    const browserBtn = document.getElementById("ws-btn-browser");
    const dlBtn = document.getElementById("ws-btn-steam-downloads");
    const hint = document.getElementById("ws-insp-hint");
    const dlProg = document.getElementById("ws-dl-progress");
    if (dlProg) dlProg.hidden = true;
    renderDiscoverTryButton();
    subBtn.disabled = false;
    browserBtn.hidden = false;
    browserBtn.textContent = t("workshop.browser", "Browser");
    if (dlBtn) dlBtn.hidden = !state.weInstalled;
    if (item.installed) {
      subBtn.textContent = t("workshop.applyInstalled", "Apply Installed Wallpaper");
      hint.textContent = t("workshop.hintInstalled", "Already downloaded in your local Steam Workshop library.");
    } else if (!state.weInstalled) {
      subBtn.textContent = t("workshop.openInSteam", "Open in Steam");
      hint.textContent = t("workshop.hintNeedWe", "Requires Wallpaper Engine on Steam to subscribe. Use the other tabs for free downloads.");
    } else {
      subBtn.textContent = t("workshop.subscribe", "Subscribe in Steam");
      hint.textContent = t("workshop.hintSubscribe", "Opens in your Steam client (or use Browser). Once subscribed, frame-rust detects the Steam download and adds it to Installed automatically.");
    }
  }

  function triggerWorkshopPrimaryAction(item) {
    if (!item) return;
    if (item.installed) {
      const local = state.library.find((w) => w.id === item.id);
      if (local) {
        state.selectedKey = local.key;
        post({
          cmd: "applyWallpaper",
          path: local.path,
          title: local.title,
          save_default: true,
        });
        return;
      }
    }
    post({ cmd: "openSteamWorkshop", id: item.id });
  }

  function wallpaperDeleteActionMeta(wp) {
    if (wp.isDeletable) {
      return {
        action: "deleteFromDisk",
        label: t("ctx.deleteFromDisk", "Delete from Disk"),
      };
    }
    if (wp.isImported) {
      return {
        action: "removeImported",
        label: t("ctx.removeFromLibrary", "Remove from Library"),
      };
    }
    return {
      action: "hideFromLibrary",
      label: t("ctx.hideFromLibrary", "Hide from Library"),
    };
  }

  function triggerWallpaperDeleteOrRemove(wp) {
    if (!wp) return;
    const meta = wallpaperDeleteActionMeta(wp);
    if (meta.action === "deleteFromDisk") {
      confirmDelete(
        t("ctx.confirmDelete", "Permanently delete \"{title}\" from disk?", { title: wp.title }),
        () => post({ cmd: "deleteDownloadedWallpaper", path: wp.path })
      );
    } else if (meta.action === "removeImported") {
      post({ cmd: "removeImported", path: wp.path });
    } else {
      post({ cmd: "hideWallpaper", path: wp.path });
    }
  }

  function openContextMenu(x, y, wp) {
    closeImportMenu();
    const menu = document.getElementById("ctx-menu");
    document.getElementById("ctx-fav-label").textContent = wp.isFavorite
      ? t("inspector.removeFavorite", "Remove from Favorites")
      : t("inspector.addFavorite", "Add to Favorites");
    document.getElementById("ctx-remove-btn").hidden = !wp.isImported;
    const delBtn = document.getElementById("ctx-delete-btn");
    if (delBtn) delBtn.hidden = !wp.isDeletable;
    const hideBtn = document.getElementById("ctx-hide-btn");
    if (hideBtn) hideBtn.hidden = Boolean(wp.isDeletable || wp.isImported);

    const plWrap = document.getElementById("ctx-playlists-wrap");
    if (plWrap) {
      plWrap.innerHTML = "";
      if (state.playlistsDraft.length > 0) {
        plWrap.hidden = false;
        const hdr = document.createElement("div");
        hdr.className = "ctx-playlists-label";
        hdr.textContent = t("ctx.playlists", "Playlists");
        plWrap.appendChild(hdr);
        for (const pl of state.playlistsDraft) {
          const inPl = (pl.items || []).includes(wp.normKey);
          const itemBtn = document.createElement("button");
          itemBtn.className = "ctx-item";
          itemBtn.dataset.action = "togglePlaylist";
          itemBtn.dataset.playlistId = pl.id;
          itemBtn.textContent = `${inPl ? "✓ " : "+ "}${pl.name}`;
          plWrap.appendChild(itemBtn);
        }
      } else {
        plWrap.hidden = true;
      }
    }

    const folderWrap = document.getElementById("ctx-folders-wrap");
    if (folderWrap) {
      folderWrap.replaceChildren();
      const hdr = document.createElement("div");
      hdr.className = "ctx-playlists-label";
      hdr.textContent = t("ctx.folders", "Folders");
      folderWrap.appendChild(hdr);
      const entry = (label, action, id) => {
        const itemBtn = document.createElement("button");
        itemBtn.className = "ctx-item";
        itemBtn.dataset.action = action;
        if (id) itemBtn.dataset.folderId = id;
        itemBtn.textContent = label;
        folderWrap.appendChild(itemBtn);
      };
      for (const folder of state.folders) {
        entry(`${folder.items.includes(wp.normKey) ? "\u2713 " : "+ "}${folder.name}`, "toggleFolder", folder.id);
      }
      entry(`+ ${t("folders.new", "New folder")}\u2026`, "newFolder");
    }

    menu.hidden = false;
    const mw = menu.offsetWidth || 210;
    const mh = menu.offsetHeight || 220;
    menu.style.left = `${Math.max(6, Math.min(x, window.innerWidth - mw - 8))}px`;
    menu.style.top = `${Math.max(6, Math.min(y, window.innerHeight - mh - 8))}px`;
  }

  function closeContextMenu() {
    document.getElementById("ctx-menu").hidden = true;
    state.ctxTargetKey = null;
  }

  function closeImportMenu() {
    document.getElementById("import-menu").hidden = true;
    const btn = document.getElementById("btn-import");
    if (btn) {
      btn.classList.remove("is-open", "is-active");
      btn.setAttribute("aria-expanded", "false");
    }
  }

  function populateMonitorScopeSelect(sel, desiredValue, globalDefault, markDefault) {
    if (!sel) return;
    sel.innerHTML = "";
    const defKey = globalDefault || "default";
    const allOpt = document.createElement("option");
    allOpt.value = "default";
    allOpt.textContent = markDefault && defKey === "default"
      ? t("displays.allDisplaysDefault", "All Displays (Default)")
      : t("displays.allDisplays", "All Displays");
    sel.appendChild(allOpt);
    for (const m of state.monitors) {
      const opt = document.createElement("option");
      opt.value = m.deviceName;
      const isDef = markDefault && defKey === m.deviceName;
      opt.textContent = `${m.label}${m.isPrimary ? ` (${t("displays.primary", "Primary")})` : ""}${isDef ? ` (${t("displays.default", "Default")})` : ""} · ${m.width}×${m.height}`;
      sel.appendChild(opt);
    }
    const hasDesired = [...sel.options].some((o) => o.value === desiredValue);
    const hasDef = [...sel.options].some((o) => o.value === defKey);
    sel.value = hasDesired ? desiredValue : (hasDef ? defKey : "default");
  }

  function renderInspector() {
    const empty = document.getElementById("inspector-empty");
    const body = document.getElementById("inspector-body");
    const wp = selectedWallpaper();

    if (!wp) {
      empty.hidden = false;
      body.hidden = true;
      return;
    }

    empty.hidden = true;
    body.hidden = false;

    const img = document.getElementById("insp-preview");
    const fb = document.getElementById("insp-preview-fallback");
    const staticSrc = wp.previewThumbUrl || wp.previewUrl || null;
    if (staticSrc) {
      img.hidden = false;
      fb.hidden = true;
      img.dataset.staticSrc = staticSrc;
      img.dataset.animSrc = wp.previewIsAnimated && wp.previewUrl ? wp.previewUrl : "";
      const wantSrc = img.matches(":hover") && img.dataset.animSrc ? img.dataset.animSrc : staticSrc;
      if (img.src !== wantSrc) img.src = wantSrc;
      img.alt = wp.title;
      if (!img.dataset.hoverBound) {
        img.dataset.hoverBound = "1";
        img.addEventListener("mouseenter", () => {
          if (img.dataset.animSrc && img.src !== img.dataset.animSrc) img.src = img.dataset.animSrc;
        });
        img.addEventListener("mouseleave", () => {
          if (img.dataset.staticSrc && img.src !== img.dataset.staticSrc) img.src = img.dataset.staticSrc;
        });
      }
    } else {
      img.hidden = true;
      fb.hidden = false;
    }

    document.getElementById("btn-insp-fav").classList.toggle("is-fav", Boolean(wp.isFavorite));
    document.getElementById("insp-title").textContent = wp.title;
    document.getElementById("insp-type").textContent = typeLabel(wp.wallpaperType);
    document.getElementById("insp-source").textContent = sourceLabel(wp.source);
    document.getElementById("insp-id").textContent = wp.id;
    const weWarn = document.getElementById("wp-we-assets-warn");
    if (weWarn) {
      weWarn.hidden = !(wp.wallpaperType === "Scene" && !state.weInstalled);
    }
    document.getElementById("insp-audio-badge").hidden = !wp.audioReactive;
    document.getElementById("insp-media-badge").hidden = !wp.mediaIntegration;

    const monSel = document.getElementById("insp-monitor");
    const globalDef = (state.settings && state.settings.defaultMonitor) || "default";
    const desiredMon = state.inspectorMonitorOverridden && monSel.value ? monSel.value : globalDef;
    populateMonitorScopeSelect(monSel, desiredMon, globalDef, true);

    const activeNorm = normPath(state.status.activePath);
    const isRunningThis = activeNorm && activeNorm === wp.normKey && state.status.state !== "stopped";
    document.getElementById("btn-apply").textContent = isRunningThis
      ? t("inspector.reapplyWallpaper", "Re-apply Wallpaper")
      : t("inspector.applyWallpaper", "Apply Wallpaper");
    document.getElementById("btn-stop").disabled = state.status.state === "stopped";
    const inspDelBtn = document.getElementById("btn-insp-delete");
    if (inspDelBtn) {
      const delMeta = wallpaperDeleteActionMeta(wp);
      inspDelBtn.title = delMeta.label;
      inspDelBtn.setAttribute("aria-label", delMeta.label);
    }

    renderWallpaperAudioControl(wp);
    renderWallpaperDisplayControl(wp);
    renderWallpaperPlaylistControl(wp);
    renderPropertiesEditor(wp);
  }

  function renderWallpaperDisplayControl(wp) {
    const card = document.getElementById("wp-display-card");
    if (card) {
      const supportsDisplay =
        wp.wallpaperType === "Scene" ||
        wp.wallpaperType === "Video" ||
        wp.wallpaperType === "Web" ||
        wp.wallpaperType === "Live2D" ||
        wp.wallpaperType === "Preset";
      card.hidden = !supportsDisplay;
      if (supportsDisplay) {
        const alignSel = document.getElementById("wp-alignment");
        const speedInp = document.getElementById("wp-speed");
        const speedVal = document.getElementById("wp-speed-val");
        const flipXInp = document.getElementById("wp-flip-x");
        const flipYInp = document.getElementById("wp-flip-y");
        const flipRow = document.getElementById("wp-flip-row");
        const align = wp.alignment || (wp.wallpaperType === "Live2D" ? "contain" : "cover");
        const speed = Number(wp.playbackSpeed != null ? wp.playbackSpeed : 1.0);

        alignSel.value = align;
        speedInp.value = String(Math.max(0.25, Math.min(2.0, speed)));
        speedVal.textContent = `${Number(speedInp.value).toFixed(2)}×`;
        updateSliderFill(speedInp);
        if (flipRow) flipRow.hidden = wp.wallpaperType === "Live2D";
        // Only a picture that Cover cuts has a part to choose; web pages lay themselves out.
        const canPosition = align === "cover" && wp.wallpaperType !== "Web" && wp.wallpaperType !== "Live2D";
        for (const axis of ["x", "y"]) {
          const row = document.getElementById(`wp-position-${axis}-row`);
          const inp = document.getElementById(`wp-position-${axis}`);
          const out = document.getElementById(`wp-position-${axis}-val`);
          if (!row || !inp || !out) continue;
          row.hidden = !canPosition;
          const at = Number(axis === "x" ? wp.positionX : wp.positionY);
          inp.value = String(Math.round((Number.isFinite(at) ? at : 0.5) * 100));
          out.textContent = `${inp.value}%`;
          updateSliderFill(inp);
        }
        const stopRow = document.getElementById("wp-stop-row");
        const stopSel = document.getElementById("wp-stop-after");
        if (stopRow && stopSel) {
          // Pictures and GIFs are listed as videos, but on Windows libmpv does not show them.
          const isPicture = /\.(gif|png|jpe?g|webp|bmp)$/i.test(wp.path || "") &&
            document.documentElement.dataset.platform !== "linux";
          stopRow.hidden = wp.wallpaperType !== "Video" || isPicture;
          const limit = Number.isFinite(Number(wp.stopAfter)) ? Number(wp.stopAfter) : -1;
          // A number set by hand in the settings file still shows.
          if (![...stopSel.options].some((o) => Number(o.value) === limit)) {
            stopSel.add(new Option(`${limit} s`, String(limit)));
          }
          stopSel.value = String(limit);
          // Linux has no shortcut for playing again yet.
          document.getElementById("wp-stop-hint").hidden =
            limit < 0 || document.documentElement.dataset.platform === "linux";
        }
        if (flipXInp) flipXInp.checked = Boolean(wp.flipX);
        if (flipYInp) flipYInp.checked = Boolean(wp.flipY);
      }
    }

    const colorCard = document.getElementById("wp-color-card");
    if (!colorCard) return;
    const supportsColor =
      wp.wallpaperType === "Scene" ||
      wp.wallpaperType === "Video" ||
      wp.wallpaperType === "Web" ||
      wp.wallpaperType === "Preset";
    colorCard.hidden = !supportsColor;
    if (!supportsColor) return;

    const sat = Number(wp.saturation != null ? wp.saturation : 1.0);
    const hue = Number(wp.hue != null ? wp.hue : 0.0);
    const bri = Number(wp.brightness != null ? wp.brightness : 1.0);
    const con = Number(wp.contrast != null ? wp.contrast : 1.0);
    const gam = Number(wp.gamma != null ? wp.gamma : 1.0);

    const setRange = (id, valId, value, fmt) => {
      const el = document.getElementById(id);
      const out = document.getElementById(valId);
      if (!el || !out) return;
      el.value = String(value);
      out.textContent = fmt(value);
      updateSliderFill(el);
    };
    setRange("wp-saturation", "wp-saturation-val", sat, (v) => `${Math.round(v * 100)}%`);
    setRange("wp-hue", "wp-hue-val", hue, (v) => `${Math.round(v)}°`);
    setRange("wp-brightness", "wp-brightness-val", bri, (v) => `${Math.round(v * 100)}%`);
    setRange("wp-contrast", "wp-contrast-val", con, (v) => `${Math.round(v * 100)}%`);
    setRange("wp-gamma", "wp-gamma-val", gam, (v) => v.toFixed(2));

    const modified =
      Math.abs(sat - 1.0) > 0.005 ||
      Math.abs(hue) > 0.5 ||
      Math.abs(bri - 1.0) > 0.005 ||
      Math.abs(con - 1.0) > 0.005 ||
      Math.abs(gam - 1.0) > 0.005;
    if (modified) colorCard.open = true;
    const resetBtn = document.getElementById("btn-wp-color-reset");
    if (resetBtn) resetBtn.disabled = !modified;
  }

  function renderWallpaperPlaylistControl(wp) {
    const card = document.getElementById("wp-playlist-card");
    if (!card) return;
    if (!state.playlistsDraft || state.playlistsDraft.length === 0) {
      card.hidden = true;
      return;
    }
    card.hidden = false;
    const sel = document.getElementById("wp-playlist-select");
    const btn = document.getElementById("btn-wp-playlist-toggle");
    const prevId = sel.value;
    sel.innerHTML = "";
    for (const pl of state.playlistsDraft) {
      const opt = document.createElement("option");
      opt.value = pl.id;
      opt.textContent = pl.name;
      sel.appendChild(opt);
    }
    if (state.playlistsDraft.some((p) => p.id === prevId)) {
      sel.value = prevId;
    } else if (state.activePlaylistIdDraft && state.playlistsDraft.some((p) => p.id === state.activePlaylistIdDraft)) {
      sel.value = state.activePlaylistIdDraft;
    }
    syncInspectorPlaylistButton(wp);
  }

  function syncInspectorPlaylistButton(wp) {
    const sel = document.getElementById("wp-playlist-select");
    const btn = document.getElementById("btn-wp-playlist-toggle");
    if (!sel || !btn || !wp) return;
    const pl = state.playlistsDraft.find((p) => p.id === sel.value);
    const inPl = pl ? (pl.items || []).includes(wp.normKey) : false;
    btn.textContent = inPl ? t("common.remove", "Remove") : t("common.add", "Add");
  }

  function toggleWallpaperInPlaylist(playlistId, wp) {
    const pl = state.playlistsDraft.find((p) => p.id === playlistId);
    if (!pl || !wp) return;
    const idx = pl.items.indexOf(wp.normKey);
    if (idx >= 0) {
      pl.items.splice(idx, 1);
    } else {
      pl.items.push(wp.normKey);
    }
    post({
      cmd: "savePlaylists",
      playlists: state.playlistsDraft,
      active_playlist_id: state.activePlaylistIdDraft,
    });
  }

  function renderWallpaperAudioControl(wp) {
    const card = document.getElementById("wp-audio-card");
    const supportsAudio = wp.wallpaperType === "Scene" || wp.wallpaperType === "Video" || wp.wallpaperType === "Web";
    card.hidden = !supportsAudio && !wp.canAddMusic;
    if (card.hidden) return;
    // A picture has no sound of its own: switch and volume appear once music is added.
    const hasSound = supportsAudio || Boolean(wp.musicName);
    document.getElementById("wp-audio-row").hidden = !hasSound;
    document.getElementById("wp-audio-vol-row").hidden = !hasSound;
    document.getElementById("wp-music-row").hidden = !wp.canAddMusic;

    const enabledInp = document.getElementById("wp-audio-enabled");
    const subEl = document.getElementById("wp-audio-sub");
    const volRow = document.getElementById("wp-audio-vol-row");
    const volInp = document.getElementById("wp-audio-vol");
    const volVal = document.getElementById("wp-audio-vol-val");

    const globalMuted = Boolean(state.settings && state.settings.muted);
    const isEnabled = !wp.audioMuted;
    const effectiveVol = wp.audioVolume != null
      ? Number(wp.audioVolume)
      : Number((state.settings && state.settings.masterVolume != null) ? state.settings.masterVolume : 100);

    const nameEl = document.getElementById("wp-music-name");
    nameEl.textContent = wp.musicName || t("inspector.ownMusicSub", "Plays instead of the wallpaper's sound");
    nameEl.title = wp.musicName || "";
    document.getElementById("wp-music-remove").hidden = !wp.musicName;

    enabledInp.checked = isEnabled;
    volInp.value = String(effectiveVol);
    volVal.textContent = `${effectiveVol}%`;
    updateSliderFill(volInp);
    volRow.classList.toggle("is-muted-row", !isEnabled);

    if (wp.audioMuted) {
      subEl.textContent = t("inspector.audioMuted", "Muted for this wallpaper");
    } else if (globalMuted) {
      subEl.textContent = t("inspector.audioGlobalMuted", "Global audio is muted in toolbar");
    } else if (wp.audioVolume != null) {
      subEl.textContent = t("inspector.audioCustomVolume", "Custom wallpaper volume ({volume}%)", {
        volume: effectiveVol,
      });
    } else {
      subEl.textContent = t("inspector.audioSub", "Enable music & sound effects");
    }
  }

  // Apply property edits as soon as a control is committed, like Wallpaper Engine does. Waiting for
  // "Apply Changes" lost them: any state push in between resets the draft.
  function commitProps(wp) {
    const overrides = { ...state.draftProps };
    clearTimeout(state.propsCommitTimer);
    state.propsCommitTimer = setTimeout(() => {
      post({ cmd: "saveWallpaperProperties", path: wp.path, overrides, apply_now: true });
    }, 120);
  }

  function renderPropertiesEditor(wp) {
    const list = document.getElementById("props-list");
    const countEl = document.getElementById("props-count");
    const footer = document.getElementById("props-footer");
    // Every commit redraws the list; a keyboard user stays on the control they changed.
    const focused = list.contains(document.activeElement) ? document.activeElement.dataset.propKey : null;
    list.innerHTML = "";

    const editableProps = wp.properties.filter((p) => p.propType !== "text");
    countEl.textContent = editableProps.length > 0
      ? t("inspector.itemsCount", "{count} items", { count: editableProps.length })
      : "";

    if (wp.properties.length === 0) {
      const msg = document.createElement("div");
      msg.className = "prop-empty";
      msg.textContent = t("inspector.noProperties", "No user-configurable properties for this wallpaper.");
      list.appendChild(msg);
      footer.hidden = true;
      return;
    }

    footer.hidden = editableProps.length === 0;

    for (const prop of wp.properties) {
      if (prop.propType === "text") {
        const h = document.createElement("div");
        h.className = "prop-heading";
        h.textContent = propLabel(prop.label);
        list.appendChild(h);
        continue;
      }

      const currentVal = Object.prototype.hasOwnProperty.call(state.draftProps, prop.key)
        ? state.draftProps[prop.key]
        : prop.defaultValue;

      const row = document.createElement("div");
      row.className = "prop-row";

      const lbl = document.createElement("div");
      lbl.className = "prop-label";
      lbl.textContent = propLabel(prop.label);
      lbl.title = prop.key;
      row.appendChild(lbl);

      if (prop.propType === "bool") {
        const sw = document.createElement("label");
        sw.className = "win-toggle";
        const inp = document.createElement("input");
        inp.type = "checkbox";
        inp.checked = Boolean(currentVal);
        inp.addEventListener("change", () => {
          state.draftProps[prop.key] = inp.checked;
          commitProps(wp);
        });
        const sl = document.createElement("span");
        sl.className = "win-toggle-track";
        sw.appendChild(inp);
        sw.appendChild(sl);
        row.appendChild(sw);
      } else if (prop.propType === "slider") {
        row.classList.add("is-stacked");
        const wrap = document.createElement("div");
        wrap.className = "prop-slider-wrap";
        const inp = document.createElement("input");
        inp.type = "range";
        inp.className = "win-slider";
        inp.min = prop.min != null ? String(prop.min) : "0";
        inp.max = prop.max != null ? String(prop.max) : "100";
        inp.step = prop.step != null ? String(prop.step) : "1";
        const num = Number(currentVal != null ? currentVal : (prop.min || 0));
        inp.value = String(Number.isNaN(num) ? 0 : num);
        updateSliderFill(inp);

        const readout = document.createElement("span");
        readout.className = "mono-val";
        readout.textContent = formatNum(Number(inp.value));

        inp.addEventListener("input", () => {
          const v = Number(inp.value);
          state.draftProps[prop.key] = v;
          readout.textContent = formatNum(v);
          updateSliderFill(inp);
        });
        inp.addEventListener("change", () => commitProps(wp));
        wrap.appendChild(inp);
        wrap.appendChild(readout);
        row.appendChild(wrap);
      } else if (prop.propType === "color") {
        const wrap = document.createElement("div");
        wrap.className = "color-ctrl";
        const hex = weColorToHex(String(currentVal || "1 1 1"));
        const inp = document.createElement("input");
        inp.type = "color";
        inp.value = hex;
        const code = document.createElement("span");
        code.className = "mono-val";
        code.textContent = hex.toUpperCase();
        inp.addEventListener("input", () => {
          code.textContent = inp.value.toUpperCase();
          state.draftProps[prop.key] = hexToWeColor(inp.value);
        });
        inp.addEventListener("change", () => commitProps(wp));
        wrap.appendChild(inp);
        wrap.appendChild(code);
        row.appendChild(wrap);
      } else if (prop.propType === "combo") {
        row.classList.add("is-stacked");
        const sel = document.createElement("select");
        sel.className = "win-select";
        for (const opt of prop.options) {
          const el = document.createElement("option");
          el.value = JSON.stringify(opt.value);
          el.textContent = opt.label;
          if (String(opt.value) === String(currentVal)) el.selected = true;
          sel.appendChild(el);
        }
        sel.addEventListener("change", () => {
          try { state.draftProps[prop.key] = JSON.parse(sel.value); }
          catch { state.draftProps[prop.key] = sel.value; }
          commitProps(wp);
        });
        row.appendChild(sel);
      } else {
        row.classList.add("is-stacked");
        const inp = document.createElement("input");
        inp.type = "text";
        inp.className = "win-input";
        inp.value = currentVal != null ? String(currentVal) : "";
        inp.addEventListener("input", () => { state.draftProps[prop.key] = inp.value; });
        inp.addEventListener("change", () => commitProps(wp));
        row.appendChild(inp);
      }

      list.appendChild(row);
      const control = row.querySelector("input, select");
      if (control) {
        control.dataset.propKey = prop.key;
        if (prop.key === focused) control.focus();
      }
    }
  }

  function formatNum(v) { return Number.isInteger(v) ? String(v) : v.toFixed(2); }

  function renderDisplays() {
    const curMode = (state.settings && state.settings.displayMode) || "per_monitor";
    document.querySelectorAll("#display-mode-pivot .win-seg").forEach((b) => {
      b.classList.toggle("is-active", b.dataset.displayMode === curMode);
    });
    const globalDef = (state.settings && state.settings.defaultMonitor) || "default";
    populateMonitorScopeSelect(
      document.getElementById("displays-default-monitor"),
      globalDef,
      globalDef,
      false
    );
    const canvas = document.getElementById("monitor-canvas");
    const list = document.getElementById("displays-list");
    canvas.innerHTML = "";
    list.innerHTML = "";
    if (state.monitors.length === 0) return;

    let minX = Infinity, minY = Infinity, maxX = -Infinity, maxY = -Infinity;
    for (const m of state.monitors) {
      minX = Math.min(minX, m.x);
      minY = Math.min(minY, m.y);
      maxX = Math.max(maxX, m.x + m.mapWidth);
      maxY = Math.max(maxY, m.y + m.mapHeight);
    }
    const spanW = Math.max(1, maxX - minX);
    const spanH = Math.max(1, maxY - minY);
    const pad = 28;
    const cw = Math.max(300, canvas.clientWidth || 720) - pad * 2;
    const ch = Math.max(180, canvas.clientHeight || 290) - pad * 2;
    const scale = Math.min(cw / spanW, ch / spanH);
    const offsetX = pad + (cw - spanW * scale) * 0.5;
    const offsetY = pad + (ch - spanH * scale) * 0.5;

    for (const m of state.monitors) {
      const assignedNorm = normPath(m.assignedPath);
      const wp = assignedNorm ? state.library.find((w) => w.normKey === assignedNorm) : null;

      const rect = document.createElement("div");
      rect.className = "monitor-rect" + (m.isPrimary ? " is-primary" : "");
      // Both edges are rounded, not the size, so that neighbouring monitors stay edge to edge.
      // No minimum size: a tile wider than its monitor would cover the next one.
      const left = Math.round(offsetX + (m.x - minX) * scale);
      const top = Math.round(offsetY + (m.y - minY) * scale);
      rect.style.left = `${left}px`;
      rect.style.top = `${top}px`;
      rect.style.width = `${Math.round(offsetX + (m.x + m.mapWidth - minX) * scale) - left}px`;
      rect.style.height = `${Math.round(offsetY + (m.y + m.mapHeight - minY) * scale) - top}px`;

      if (wp && (wp.previewThumbUrl || wp.previewUrl)) {
        const img = document.createElement("img");
        img.src = wp.previewThumbUrl || wp.previewUrl;
        img.alt = "";
        rect.appendChild(img);
      }

      const info = document.createElement("div");
      info.className = "monitor-rect-info";
      info.innerHTML = `<div class="monitor-rect-label">${m.label}${m.isPrimary ? ` · ${t("displays.primary", "Primary")}` : ""}</div>
        <div class="monitor-rect-res">${m.width}×${m.height} · ${m.dpiPercent}%</div>`;
      rect.appendChild(info);

      rect.tabIndex = 0;
      rect.setAttribute("role", "button");
      rect.title = t("displays.tileTooltip", "Choose the wallpaper for this display");
      rect.setAttribute("aria-label", `${info.textContent.replace(/\s+/g, " ").trim()}. ${rect.title}`);
      rect.addEventListener("keydown", (e) => {
        if (e.key !== "Enter" && e.key !== " ") return;
        e.preventDefault();
        rect.click();
      });
      rect.addEventListener("click", () => {
        state.inspectorMonitorOverridden = true;
        switchView("installed");
        const sel = document.getElementById("insp-monitor");
        if (sel) sel.value = m.deviceName;
      });
      canvas.appendChild(rect);

      const card = document.createElement("div");
      card.className = "display-info-card";
      const head = document.createElement("div");
      head.className = "display-info-head";
      const titleEl = document.createElement("strong");
      titleEl.textContent = `${m.label}${m.isPrimary ? ` · ${t("displays.primary", "Primary")}` : ""}`;
      const devEl = document.createElement("span");
      devEl.className = "meta-mono";
      devEl.textContent = m.deviceName || "";
      head.append(titleEl, devEl);
      card.appendChild(head);
      const rows = [
        [t("displays.resolution", "Resolution"), `${m.width} × ${m.height}`],
        [t("displays.origin", "Origin"), `(${m.x}, ${m.y})`],
        [t("displays.dpiScale", "DPI Scale"), `${m.dpiPercent}%`],
        [
          t("displays.wallpaper", "Wallpaper"),
          wp ? wp.title : (m.assignedPath || t("common.none", "None")),
        ],
      ];
      for (const [k, v] of rows) {
        const kv = document.createElement("div");
        kv.className = "display-kv";
        const sp = document.createElement("span");
        sp.textContent = k;
        const code = document.createElement("code");
        code.textContent = v;
        kv.append(sp, code);
        card.appendChild(kv);
      }

      const plBar = document.createElement("div");
      plBar.className = "display-playlist-bar";
      const plLbl = document.createElement("div");
      plLbl.className = "display-playlist-label";
      plLbl.textContent = t("displays.playlist", "Display Playlist");
      plBar.appendChild(plLbl);
      plBar.appendChild(buildPerDisplayPlaylistControls(m, "display-playlist-controls"));
      card.appendChild(plBar);

      list.appendChild(card);
    }
  }

  function buildPerDisplayPlaylistControls(m, className) {
    const wrap = document.createElement("div");
    wrap.className = className;

    const monMap = (state.settings && state.settings.monitorPlaylists) || {};
    const cfg = monMap[m.deviceName] || {};
    const curPlaylist = cfg.playlistId || "";
    const curInterval = cfg.intervalMinutes != null ? String(cfg.intervalMinutes) : "";

    const plSel = document.createElement("select");
    plSel.className = "win-select win-select-sm";
    plSel.setAttribute("aria-label", t("displays.playlist", "Display Playlist"));

    const optInherit = document.createElement("option");
    optInherit.value = "";
    optInherit.textContent = t("displays.playlistInherit", "Global Playlist");
    plSel.appendChild(optInherit);

    const optOff = document.createElement("option");
    optOff.value = "__off__";
    optOff.textContent = t("displays.playlistOff", "Off (Manual)");
    plSel.appendChild(optOff);

    const optAll = document.createElement("option");
    optAll.value = "__all__";
    optAll.textContent = t("settings.playlists.allWallpapers", "All Wallpapers (or Favorites fallback)");
    plSel.appendChild(optAll);

    for (const pl of state.playlistsDraft) {
      const opt = document.createElement("option");
      opt.value = pl.id;
      opt.textContent = `${pl.name} (${(pl.items || []).length})`;
      plSel.appendChild(opt);
    }
    plSel.value = curPlaylist;

    const intSel = document.createElement("select");
    intSel.className = "win-select win-select-sm";
    intSel.setAttribute("aria-label", t("displays.playlistInterval", "Rotation interval"));
    const intOpts = [
      ["", t("displays.intervalInherit", "Global Timer")],
      ["0", t("settings.rotate.off", "Off")],
      ["5", t("settings.rotate.5", "Every 5 minutes")],
      ["15", t("settings.rotate.15", "Every 15 minutes")],
      ["30", t("settings.rotate.30", "Every 30 minutes")],
      ["60", t("settings.rotate.60", "Every 1 hour")],
    ];
    for (const [val, lbl] of intOpts) {
      const opt = document.createElement("option");
      opt.value = val;
      opt.textContent = lbl;
      intSel.appendChild(opt);
    }
    intSel.value = curInterval;
    intSel.disabled = curPlaylist === "__off__";

    const commit = () => {
      const pid = plSel.value || null;
      const mins = intSel.value === "" ? null : Number(intSel.value);
      intSel.disabled = pid === "__off__";
      post({
        cmd: "setMonitorPlaylist",
        monitorKey: m.deviceName,
        playlistId: pid,
        intervalMinutes: mins,
      });
    };
    plSel.addEventListener("change", commit);
    intSel.addEventListener("change", commit);

    const nextBtn = document.createElement("button");
    nextBtn.type = "button";
    nextBtn.className = "win-btn btn-sm";
    nextBtn.textContent = t("displays.nextWallpaper", "Next");
    nextBtn.title = t("displays.nextWallpaperTitle", "Switch this display to the next wallpaper");
    nextBtn.disabled = curPlaylist === "__off__";
    nextBtn.addEventListener("click", () => {
      post({ cmd: "nextWallpaperForMonitor", monitorKey: m.deviceName });
    });

    wrap.append(plSel, intSel, nextBtn);
    return wrap;
  }

  function renderPerDisplayPlaylists() {
    const card = document.getElementById("per-display-playlists-card");
    const list = document.getElementById("per-display-playlists-list");
    if (!card || !list) return;
    if (!state.monitors || state.monitors.length === 0) {
      card.hidden = true;
      return;
    }
    card.hidden = false;
    list.innerHTML = "";
    for (const m of state.monitors) {
      const row = document.createElement("div");
      row.className = "per-display-playlist-row";
      const info = document.createElement("div");
      info.className = "per-display-playlist-info";
      const name = document.createElement("strong");
      name.textContent = `${m.label}${m.isPrimary ? ` · ${t("displays.primary", "Primary")}` : ""}`;
      const dev = document.createElement("span");
      dev.textContent = `${m.width}×${m.height} · ${m.deviceName}`;
      info.append(name, dev);
      row.append(info, buildPerDisplayPlaylistControls(m, "per-display-playlist-controls"));
      list.appendChild(row);
    }
  }

  // These controls save as soon as they change, so they always show the saved value.
  const INSTANT_SETTINGS = ["set-start-windows", "set-active-playlist"];

  function settingsFields() {
    return [...document.querySelectorAll('input[id^="set-"], select[id^="set-"]')]
      .filter((el) => !INSTANT_SETTINGS.includes(el.id));
  }

  /** The cache only speeds up the return from a pause that freed the memory. */
  function syncWallpaperCacheCard() {
    const off = !document.getElementById("set-pause-free-mem").checked;
    const card = document.getElementById("card-wallpaper-cache");
    card.classList.toggle("needs-other", off);
    card.title = off
      ? t("settings.wallpaperCacheNeeds", "Turn on \"Free GPU memory when paused\" to use this option.")
      : "";
    document.getElementById("set-wallpaper-cache").disabled = off;
  }

  /**
   * Fills the Settings form without reverting unsaved edits: a state push (an app rule added,
   * a wallpaper applied) only overwrites a control whose saved value changed.
   */
  function renderSettings() {
    if (!state.settings) return;
    const value = (el) => (el.type === "checkbox" ? el.checked : el.value);
    const shown = state.shownSettings.fields || {};
    const edited = settingsFields().filter((el) => el.id in shown && value(el) !== shown[el.id])
      .map((el) => [el, value(el)]);
    const draft = { ...state.qualityDraft };

    fillSettingsForm();

    const saved = Object.fromEntries(settingsFields().map((el) => [el.id, value(el)]));
    for (const [el, unsaved] of edited) {
      if (saved[el.id] !== shown[el.id]) continue;
      if (el.type === "checkbox") el.checked = unsaved; else el.value = unsaved;
    }
    state.shownSettings.fields = saved;

    const savedQuality = JSON.stringify(state.qualityDraft);
    if (savedQuality === state.shownSettings.quality) state.qualityDraft = draft;
    state.shownSettings.quality = savedQuality;

    const volume = document.getElementById("set-volume");
    updateSliderFill(volume);
    document.getElementById("set-volume-val").textContent = `${volume.value}%`;
    syncFpsPresetButtons(Number(document.getElementById("set-fps").value));
    syncQualityPresetButtons();
    syncWallpaperCacheCard();
  }

  function fillSettingsForm() {
    document.getElementById("settings-config-path").textContent = state.configPath;
    state.qualityDraft.preset = state.settings.qualityPreset || "high";
    state.qualityDraft.renderScalePercent = Number(state.settings.renderScalePercent || 100);
    state.qualityDraft.particleDensityPercent = Number(state.settings.particleDensityPercent || 100);

    document.getElementById("set-fps").value = String(state.settings.targetFps);
    syncFpsPresetButtons(state.settings.targetFps);
    syncQualityPresetButtons();
    document.getElementById("set-bloom").checked = state.settings.bloomEnabled !== false;
    document.getElementById("set-shadow-quality").value = state.settings.shadowQuality || "high";
    document.getElementById("set-reflections").checked = state.settings.reflectionsEnabled !== false;
    document.getElementById("set-ssao").checked = state.settings.ssaoEnabled !== false;
    document.getElementById("set-gpu").value = state.settings.highPerfGpu ? "high" : "low";
    const defMonVal = state.settings.defaultMonitor || "default";
    populateMonitorScopeSelect(
      document.getElementById("set-default-monitor"),
      defMonVal,
      defMonVal,
      false
    );
    document.getElementById("set-pause-fs").checked = Boolean(state.settings.pauseOnFullscreen);
    document.getElementById("set-pause-max").checked = Boolean(state.settings.pauseOnMaximized);
    document.getElementById("set-pause-bat").checked = Boolean(state.settings.pauseOnBatterySaver);
    const pauseBatteryEl = document.getElementById("set-pause-battery");
    if (pauseBatteryEl) pauseBatteryEl.checked = Boolean(state.settings.pauseOnBattery);
    const pauseFreeMemEl = document.getElementById("set-pause-free-mem");
    if (pauseFreeMemEl) pauseFreeMemEl.checked = Boolean(state.settings.pauseFreeMemory);
    document.getElementById("set-wallpaper-cache").checked = Boolean(state.settings.wallpaperCache);
    const muteOtherEl = document.getElementById("set-mute-other-audio");
    if (muteOtherEl) muteOtherEl.checked = Boolean(state.settings.muteOnOtherAudio);
    const hotkeysEl = document.getElementById("set-global-hotkeys");
    if (hotkeysEl) hotkeysEl.checked = state.settings.globalHotkeysEnabled !== false;
    document.getElementById("set-playlist-interval").value = String(state.settings.playlistIntervalMinutes || 0);
    document.getElementById("set-playlist-fav").checked = Boolean(state.settings.playlistFavoritesOnly);
    document.getElementById("set-playlist-shuffle").checked = Boolean(state.settings.playlistShuffle);
    const volInp = document.getElementById("set-volume");
    volInp.value = String(state.settings.masterVolume);
    updateSliderFill(volInp);
    document.getElementById("set-volume-val").textContent = `${state.settings.masterVolume}%`;
    document.getElementById("set-muted").checked = Boolean(state.settings.muted);
    document.getElementById("set-allow-web-redirects").checked = Boolean(state.settings.allowWebRedirects);
    document.getElementById("set-allow-web-pointer-input").checked = Boolean(state.settings.allowWebPointerInput);
    document.getElementById("set-close-tray").checked = Boolean(state.settings.closeToTray);
    document.getElementById("set-single-decode").checked = Boolean(state.settings.singleDecodeClone);
    document.getElementById("set-hide-icons").value = String(state.settings.hideDesktopIconsMinutes || 0);
    document.getElementById("set-start-windows").checked = Boolean(state.settings.startWithWindows);
    const syncDesktopEl = document.getElementById("set-sync-win-wallpaper");
    if (syncDesktopEl) syncDesktopEl.checked = Boolean(state.settings.syncWindowsWallpaper);
    const syncLockEl = document.getElementById("set-sync-win-lockscreen");
    if (syncLockEl) syncLockEl.checked = Boolean(state.settings.syncWindowsLockscreen);
    document.getElementById("set-check-updates").checked = state.settings.checkForUpdates !== false;
    document.getElementById("set-auto-install-updates").checked = Boolean(state.settings.autoInstallUpdates);
    const langSel = document.getElementById("set-language");
    if (langSel) {
      langSel.value = normalizeLanguage(state.settings.language);
    }
    document.getElementById("set-we-assets").value = state.settings.weAssetsOverride || "";
    const updDesc = document.getElementById("update-status-desc");
    if (state.updateInfo && !state.updateInfo.error) {
      if (state.updateInfo.updateAvailable) {
        updDesc.textContent = t("settings.update.currentAvailable", "Current v{current} · Update {latest} available", {
          current: state.appVersion,
          latest: state.updateInfo.latestVersion,
        });
      } else {
        updDesc.textContent = t("settings.update.upToDate", "frame-rust v{version} · Up to date", {
          version: state.appVersion,
        });
      }
    } else if (state.updateInfo && state.updateInfo.error) {
      updDesc.textContent = t("settings.update.checkFailed", "frame-rust v{version} · Check failed (offline or rate-limited)", {
        version: state.appVersion,
      });
    } else {
      updDesc.textContent = `frame-rust v${state.appVersion}`;
    }
    const hiddenCard = document.getElementById("hidden-wallpapers-card");
    const hiddenDesc = document.getElementById("hidden-wallpapers-desc");
    if (hiddenCard && hiddenDesc) {
      const hc = Number(state.settings.hiddenCount || 0);
      hiddenCard.hidden = hc <= 0;
      hiddenDesc.textContent = hc === 1
        ? t("settings.hiddenCountOne", "{count} hidden wallpaper", { count: hc })
        : t("settings.hiddenCountMany", "{count} hidden wallpapers", { count: hc });
    }
    renderExtraDirs();
    renderSettingsTab();
    renderAppRules();
    renderPlaylistsManager();
  }

  function renderSettingsTab() {
    const activeTab = state.settingsTab || "quality";
    document.querySelectorAll("#settings-subnav .settings-subtab").forEach((btn) => {
      const active = btn.dataset.settingsTab === activeTab;
      btn.classList.toggle("is-active", active);
      btn.setAttribute("aria-selected", active ? "true" : "false");
    });
    document.querySelectorAll("[data-settings-pane]").forEach((pane) => {
      pane.hidden = pane.dataset.settingsPane !== activeTab;
    });
  }

  // WebKitGTK titles `window.confirm` "JavaScript - frameui://…", so Linux draws its own.
  function confirmDelete(message, onConfirm, label) {
    if (document.documentElement.dataset.platform !== "linux") {
      if (window.confirm(message)) onConfirm();
      return;
    }
    const dialog = document.createElement("dialog");
    dialog.className = "confirm-dialog";
    const text = document.createElement("p");
    text.textContent = message;
    const form = document.createElement("form");
    form.method = "dialog";
    for (const [value, label] of [
      ["cancel", t("yt.cancel", "Cancel")],
      ["delete", label || t("ctx.deleteFromDisk", "Delete from Disk")],
    ]) {
      const button = document.createElement("button");
      button.className = value === "delete" ? "win-btn is-danger" : "win-btn";
      button.value = value;
      button.textContent = label;
      form.appendChild(button);
    }
    dialog.append(text, form);
    // Keep Space and Enter on the buttons; the page's shortcuts must not see them.
    dialog.addEventListener("keydown", (e) => e.stopPropagation());
    dialog.addEventListener("close", () => {
      if (dialog.returnValue === "delete") onConfirm();
      dialog.remove();
    });
    document.body.appendChild(dialog);
    dialog.showModal();
  }

  function renderAppRules() {
    const list = document.getElementById("app-rules-list");
    if (!list) return;
    list.innerHTML = "";
    if (!state.appRulesDraft || state.appRulesDraft.length === 0) {
      const li = document.createElement("li");
      li.className = "dir-empty";
      li.textContent = t("settings.rules.empty", "No application rules configured yet.");
      list.appendChild(li);
      return;
    }
    const actionMeta = {
      pause: { label: t("settings.appRule.pause", "Pause"), cls: "is-pause" },
      keep_running: { label: t("settings.appRule.keepRunning", "Keep Running"), cls: "is-keep" },
      mute: { label: t("settings.appRule.muteAudio", "Mute Audio"), cls: "is-mute" },
    };
    state.appRulesDraft.forEach((rule, idx) => {
      const li = document.createElement("li");
      li.className = "dir-item";
      const main = document.createElement("div");
      main.className = "rule-item-main";
      const code = document.createElement("code");
      code.textContent = rule.exe_name;
      const badge = document.createElement("span");
      const meta = actionMeta[rule.action] || actionMeta.pause;
      badge.className = `rule-badge ${meta.cls}`;
      badge.textContent = meta.label;
      main.appendChild(code);
      main.appendChild(badge);
      const rm = document.createElement("button");
      rm.className = "win-btn btn-sm";
      rm.textContent = t("common.remove", "Remove");
      rm.addEventListener("click", () => {
        state.appRulesDraft.splice(idx, 1);
        post({ cmd: "saveAppRules", rules: state.appRulesDraft });
      });
      li.appendChild(main);
      li.appendChild(rm);
      list.appendChild(li);
    });
  }

  function addOrUpdateAppRule(exeRaw, action) {
    let exe = String(exeRaw || "").trim();
    if (!exe) return;
    exe = exe.split(/[\\/]/).pop().trim().toLowerCase();
    if (!exe) return;
    if (document.documentElement.dataset.platform === "linux") exe = exe.replace(/\.exe$/, "");
    else if (!exe.endsWith(".exe")) exe += ".exe";
    if (!exe) return;
    const existing = state.appRulesDraft.find((r) => r.exe_name.toLowerCase() === exe);
    if (existing) {
      existing.action = action;
    } else {
      state.appRulesDraft.push({ exe_name: exe, action });
    }
    post({ cmd: "saveAppRules", rules: state.appRulesDraft });
  }

  function renderPlaylistsManager() {
    const sel = document.getElementById("set-active-playlist");
    const list = document.getElementById("playlists-list");
    if (!sel || !list) return;
    sel.innerHTML = "";
    const defOpt = document.createElement("option");
    defOpt.value = "";
    defOpt.textContent = t("settings.playlists.allWallpapers", "All Wallpapers (or Favorites fallback)");
    sel.appendChild(defOpt);
    for (const pl of state.playlistsDraft) {
      const opt = document.createElement("option");
      opt.value = pl.id;
      opt.textContent = `${pl.name} (${(pl.items || []).length})`;
      sel.appendChild(opt);
    }
    sel.value = state.activePlaylistIdDraft || "";

    list.innerHTML = "";
    if (state.playlistsDraft.length === 0) {
      const li = document.createElement("li");
      li.className = "dir-empty";
      li.textContent = t("settings.playlists.empty", "No custom playlists yet. Create one above, then right-click any wallpaper to add it.");
      list.appendChild(li);
      renderPerDisplayPlaylists();
      return;
    }
    state.playlistsDraft.forEach((pl, idx) => {
      const li = document.createElement("li");
      li.className = "dir-item";
      const main = document.createElement("div");
      main.className = "rule-item-main";
      const title = document.createElement("strong");
      title.textContent = pl.name;
      const count = document.createElement("span");
      count.className = "meta-chip";
      const n = (pl.items || []).length;
      count.textContent = n === 1
        ? t("settings.playlists.countOne", "{count} wallpaper", { count: n })
        : t("settings.playlists.countMany", "{count} wallpapers", { count: n });
      main.appendChild(title);
      main.appendChild(count);
      if (state.activePlaylistIdDraft === pl.id) {
        const act = document.createElement("span");
        act.className = "meta-chip is-accent";
        act.textContent = t("settings.playlists.active", "Active");
        main.appendChild(act);
      }
      const actions = document.createElement("div");
      actions.className = "header-actions";
      if (state.activePlaylistIdDraft !== pl.id) {
        const useBtn = document.createElement("button");
        useBtn.className = "win-btn btn-sm";
        useBtn.textContent = t("settings.playlists.use", "Use");
        useBtn.addEventListener("click", () => {
          state.activePlaylistIdDraft = pl.id;
          post({
            cmd: "savePlaylists",
            playlists: state.playlistsDraft,
            active_playlist_id: state.activePlaylistIdDraft,
          });
        });
        actions.appendChild(useBtn);
      }
      const delBtn = document.createElement("button");
      delBtn.className = "win-btn btn-sm";
      delBtn.textContent = t("settings.playlists.delete", "Delete");
      delBtn.addEventListener("click", () => {
        const removed = state.playlistsDraft.splice(idx, 1)[0];
        if (removed && state.activePlaylistIdDraft === removed.id) {
          state.activePlaylistIdDraft = null;
        }
        post({
          cmd: "savePlaylists",
          playlists: state.playlistsDraft,
          active_playlist_id: state.activePlaylistIdDraft,
        });
      });
      actions.appendChild(delBtn);
      li.appendChild(main);
      li.appendChild(actions);
      list.appendChild(li);
    });
    renderPerDisplayPlaylists();
  }

  function syncFpsPresetButtons(fps) {
    document.querySelectorAll("#fps-presets .win-seg").forEach((b) => {
      b.classList.toggle("is-active", Number(b.dataset.fps) === Number(fps));
    });
  }

  function syncQualityPresetButtons() {
    document.querySelectorAll("#quality-presets .win-seg").forEach((b) => {
      b.classList.toggle("is-active", b.dataset.preset === state.qualityDraft.preset);
    });
    document.querySelectorAll("#set-render-scale .win-seg").forEach((b) => {
      b.classList.toggle("is-active", Number(b.dataset.scale) === Number(state.qualityDraft.renderScalePercent));
    });
    document.querySelectorAll("#set-particle-density .win-seg").forEach((b) => {
      b.classList.toggle("is-active", Number(b.dataset.density) === Number(state.qualityDraft.particleDensityPercent));
    });
  }

  function applyQualityPresetToSettingsForm(presetName) {
    const p = QUALITY_PRESETS[presetName];
    if (!p) return;
    state.qualityDraft.preset = presetName;
    state.qualityDraft.renderScalePercent = p.renderScalePercent;
    state.qualityDraft.particleDensityPercent = p.particleDensityPercent;
    document.getElementById("set-fps").value = String(p.targetFps);
    syncFpsPresetButtons(p.targetFps);
    document.getElementById("set-bloom").checked = p.bloomEnabled;
    document.getElementById("set-shadow-quality").value = p.shadowQuality;
    document.getElementById("set-reflections").checked = p.reflectionsEnabled;
    document.getElementById("set-ssao").checked = p.ssaoEnabled;
    syncQualityPresetButtons();
  }

  function detectMatchingQualityPreset() {
    const fps = Number(document.getElementById("set-fps").value) || 30;
    const scale = Number(state.qualityDraft.renderScalePercent);
    const pd = Number(state.qualityDraft.particleDensityPercent);
    const bloom = document.getElementById("set-bloom").checked;
    const shadow = document.getElementById("set-shadow-quality").value;
    const refl = document.getElementById("set-reflections").checked;
    const ssao = document.getElementById("set-ssao").checked;
    for (const [name, p] of Object.entries(QUALITY_PRESETS)) {
      if (
        p.targetFps === fps
        && p.renderScalePercent === scale
        && p.particleDensityPercent === pd
        && p.bloomEnabled === bloom
        && p.shadowQuality === shadow
        && p.reflectionsEnabled === refl
        && p.ssaoEnabled === ssao
      ) {
        return name;
      }
    }
    return "custom";
  }

  function openOnboardingFromSettings(s) {
    const ob = state.onboarding;
    ob.open = true;
    ob.step = 1;
    ob.preset = (s && QUALITY_PRESETS[s.qualityPreset]) ? s.qualityPreset : "high";
    ob.fps = (s && s.targetFps) ? Number(s.targetFps) : QUALITY_PRESETS[ob.preset].targetFps;
    ob.pauseFs = s ? Boolean(s.pauseOnFullscreen) : true;
    ob.pauseMax = s ? Boolean(s.pauseOnMaximized) : true;
    ob.pauseBat = s ? Boolean(s.pauseOnBatterySaver) : true;
    ob.closeTray = s ? Boolean(s.closeToTray) : true;
    ob.startWindows = s ? Boolean(s.startWithWindows) : false;
    ob.syncWindowsWallpaper = s ? Boolean(s.syncWindowsWallpaper) : true;
    ob.syncWindowsLockscreen = s ? Boolean(s.syncWindowsLockscreen) : false;
    renderOnboarding();
  }

  function renderOnboarding() {
    const modal = document.getElementById("onboarding-modal");
    if (!modal) return;
    const ob = state.onboarding;
    modal.hidden = !ob.open;
    if (!ob.open) return;

    const fill = document.getElementById("ob-progress-fill");
    if (fill) {
      fill.style.width = `${Math.round((ob.step / 3) * 1000) / 10}%`;
    }

    for (const stepNum of [1, 2, 3]) {
      const pane = document.getElementById(`ob-step-${stepNum}`);
      if (pane) pane.hidden = ob.step !== stepNum;
      const dot = document.querySelector(`[data-ob-dot="${stepNum}"]`);
      if (dot) {
        dot.classList.toggle("is-active", ob.step === stepNum);
        dot.classList.toggle("is-done", ob.step > stepNum);
        const numEl = dot.querySelector(".ob-step-num");
        if (numEl) numEl.textContent = ob.step > stepNum ? "✓" : String(stepNum);
      }
    }

    document.querySelectorAll("#ob-preset-grid .ob-preset-card").forEach((c) => {
      c.classList.toggle("is-selected", c.dataset.obPreset === ob.preset);
    });
    document.querySelectorAll("#ob-fps-pivot .win-seg").forEach((b) => {
      b.classList.toggle("is-active", Number(b.dataset.obFps) === Number(ob.fps));
    });

    document.getElementById("ob-pause-fs").checked = ob.pauseFs;
    document.getElementById("ob-pause-max").checked = ob.pauseMax;
    document.getElementById("ob-pause-bat").checked = ob.pauseBat;
    document.getElementById("ob-close-tray").checked = ob.closeTray;
    document.getElementById("ob-start-windows").checked = ob.startWindows;
    const obSyncWinWp = document.getElementById("ob-sync-win-wallpaper");
    if (obSyncWinWp) obSyncWinWp.checked = ob.syncWindowsWallpaper;
    const obSyncWinLock = document.getElementById("ob-sync-win-lockscreen");
    if (obSyncWinLock) obSyncWinLock.checked = ob.syncWindowsLockscreen;

    const p = QUALITY_PRESETS[ob.preset] || QUALITY_PRESETS.high;
    const rawPresetLabel = ob.preset.charAt(0).toUpperCase() + ob.preset.slice(1);
    const presetLabel = t(PRESET_KEYS[ob.preset] || "preset.custom", rawPresetLabel);
    const libCount = state.library.length;
    document.getElementById("ob-lib-count").textContent = libCount === 1
      ? t("ob.libCountOne", "{count} wallpaper", { count: libCount })
      : t("ob.libCountMany", "{count} wallpapers", { count: libCount });
    document.getElementById("ob-we-status").textContent = state.weInstalled
      ? t("ob.weDetected", "Detected on Steam")
      : t("ob.weNotDetected", "Not detected (Free sources ready)");
    document.getElementById("ob-profile-summary").textContent =
      t("ob.profileSummary", "{preset} · {fps} FPS · {scale}% scale", {
        preset: presetLabel,
        fps: ob.fps,
        scale: p.renderScalePercent,
      });

    document.getElementById("ob-btn-back").hidden = ob.step <= 1;
    document.getElementById("ob-btn-discover").hidden = ob.step !== 3;
    document.getElementById("ob-btn-next").textContent = ob.step === 3
      ? t("ob.finish", "Finish")
      : t("ob.next", "Next");
  }

  function finishOnboarding(openDiscoverAfter) {
    const ob = state.onboarding;
    const p = QUALITY_PRESETS[ob.preset] || QUALITY_PRESETS.high;
    const effectivePreset = Number(ob.fps) === p.targetFps ? ob.preset : "custom";
    ob.open = false;
    renderOnboarding();

    post({
      cmd: "completeOnboarding",
      quality_preset: effectivePreset,
      target_fps: ob.fps,
      render_scale_percent: p.renderScalePercent,
      particle_density_percent: p.particleDensityPercent,
      bloom_enabled: p.bloomEnabled,
      shadow_quality: p.shadowQuality,
      reflections_enabled: p.reflectionsEnabled,
      ssao_enabled: p.ssaoEnabled,
      pause_on_fullscreen: ob.pauseFs,
      pause_on_maximized: ob.pauseMax,
      pause_on_battery_saver: ob.pauseBat,
      close_to_tray: ob.closeTray,
      start_with_windows: ob.startWindows,
      sync_windows_wallpaper: ob.syncWindowsWallpaper,
      sync_windows_lockscreen: ob.syncWindowsLockscreen,
    });

    if (openDiscoverAfter) {
      switchView("discover");
      setDiscoverSource("wallhaven");
    }
  }

  function renderExtraDirs() {
    const ul = document.getElementById("dir-list");
    ul.innerHTML = "";
    if (state.extraDirsDraft.length === 0) {
      const li = document.createElement("li");
      li.className = "prop-empty";
      li.textContent = t("settings.extraDirs.empty", "No extra library folders added.");
      ul.appendChild(li);
      return;
    }
    state.extraDirsDraft.forEach((dir, idx) => {
      const li = document.createElement("li");
      li.className = "dir-item";
      const span = document.createElement("span");
      span.textContent = dir;
      const btn = document.createElement("button");
      btn.className = "dir-remove";
      btn.textContent = "×";
      btn.title = t("settings.extraDirs.remove", "Remove directory");
      btn.addEventListener("click", () => {
        state.extraDirsDraft.splice(idx, 1);
        renderExtraDirs();
      });
      li.appendChild(span);
      li.appendChild(btn);
      ul.appendChild(li);
    });
  }

  function renderStatusbar() {
    const el = document.getElementById("footer-summary");
    const ram = state.status.memoryMb != null
      ? t("statusbar.workerMemory", " · Worker {mb} MB", { mb: state.status.memoryMb.toFixed(1) })
      : "";
    const workers = state.status.workerCount > 1
      ? t("statusbar.workers", " ({count} workers)", { count: state.status.workerCount })
      : "";
    const installed = t("statusbar.installed", "{count} installed", { count: state.library.length });
    const displays = t("statusbar.displays", "{count} display(s)", { count: state.monitors.length });
    el.textContent = `${installed} · ${displays}${ram}${workers}`;
  }

  function switchView(viewName) {
    state.view = viewName;
    document.querySelectorAll("[data-view]").forEach((t) => {
      const active = t.dataset.view === viewName;
      t.classList.toggle("is-active", active);
      t.setAttribute("aria-selected", active ? "true" : "false");
    });

    const isLib = viewName === "installed" || viewName === "favorites";
    document.getElementById("view-library").classList.toggle("is-active", isLib);
    document.getElementById("view-discover").classList.toggle("is-active", viewName === "discover");
    document.getElementById("view-music").classList.toggle("is-active", viewName === "music");
    document.getElementById("view-youtube").classList.toggle("is-active", viewName === "youtube");
    document.getElementById("view-displays").classList.toggle("is-active", viewName === "displays");
    document.getElementById("view-settings").classList.toggle("is-active", viewName === "settings");

    if (isLib) {
      renderGrid();
    } else if (viewName === "discover") {
      setDiscoverSource(state.discoverSource);
    } else if (viewName === "youtube") {
      if (window.__frameYouTubeTabOpened) window.__frameYouTubeTabOpened();
    } else if (viewName === "displays") {
      requestAnimationFrame(renderDisplays);
    }
  }

  function applySelectedWallpaper(saveDefault) {
    const wp = selectedWallpaper();
    if (!wp) return;
    const monitorKey = document.getElementById("insp-monitor").value || "default";
    post({
      cmd: "applyWallpaper",
      path: wp.path,
      title: wp.title,
      monitor_key: monitorKey,
      save_default: Boolean(saveDefault),
    });
  }

  function wireEvents() {
    buildFilterDrawers();

    window.addEventListener("contextmenu", (e) => {
      const tag = (e.target && e.target.tagName) ? e.target.tagName.toLowerCase() : "";
      if (tag !== "input" && tag !== "textarea") e.preventDefault();
      if (!e.target.closest(".wp-card")) closeContextMenu();
    });

    window.addEventListener("click", (e) => {
      if (!e.target.closest("#ctx-menu")) closeContextMenu();
      if (!e.target.closest(".import-wrap")) closeImportMenu();
    });

    // Installed Filter Results drawer toggle + checkboxes
    document.getElementById("btn-lib-filters").addEventListener("click", () => {
      const drawer = document.getElementById("lib-filter-drawer");
      const btn = document.getElementById("btn-lib-filters");
      drawer.hidden = !drawer.hidden;
      btn.classList.toggle("is-open", !drawer.hidden);
    });
    document.getElementById("lib-filter-reset").addEventListener("click", () => {
      state.libFilters = {
        audioOnly: false,
        mediaOnly: false,
        customizableOnly: false,
        hideAnime: false,
        types: new Set(LIB_TYPES),
        ratings: new Set(WE_RATINGS),
        tags: new Set(),
      };
      document.getElementById("lib-f-audio").checked = false;
      document.getElementById("lib-f-media").checked = false;
      document.getElementById("lib-f-custom").checked = false;
      document.getElementById("lib-f-hide-anime").checked = false;
      buildFilterDrawers();
      updateFilterBadges();
      renderGrid();
    });
    document.getElementById("lib-f-audio").addEventListener("change", (e) => {
      state.libFilters.audioOnly = e.target.checked;
      updateFilterBadges();
      renderGrid();
    });
    document.getElementById("lib-f-media").addEventListener("change", (e) => {
      state.libFilters.mediaOnly = e.target.checked;
      updateFilterBadges();
      renderGrid();
    });
    document.getElementById("lib-f-custom").addEventListener("change", (e) => {
      state.libFilters.customizableOnly = e.target.checked;
      updateFilterBadges();
      renderGrid();
    });
    document.getElementById("lib-f-hide-anime").addEventListener("change", (e) => {
      state.libFilters.hideAnime = e.target.checked;
      updateFilterBadges();
      renderGrid();
    });
    document.getElementById("lib-tags-all").addEventListener("click", () => {
      state.libFilters.tags = new Set(WE_GENRES);
      buildFilterDrawers();
      updateFilterBadges();
      renderGrid();
    });
    document.getElementById("lib-tags-none").addEventListener("click", () => {
      state.libFilters.tags.clear();
      buildFilterDrawers();
      updateFilterBadges();
      renderGrid();
    });

    // Workshop Filter Results drawer toggle + checkboxes
    document.getElementById("btn-ws-filters").addEventListener("click", () => {
      const drawer = document.getElementById("ws-filter-drawer");
      const btn = document.getElementById("btn-ws-filters");
      drawer.hidden = !drawer.hidden;
      btn.classList.toggle("is-open", !drawer.hidden);
    });
    document.getElementById("ws-filter-reset").addEventListener("click", () => {
      state.workshop.filters = {
        approved: false,
        audio: false,
        customizable: false,
        hideAnime: false,
        types: new Set(),
        rating: "Everyone",
        resolution: "",
        genres: new Set(),
      };
      document.getElementById("ws-f-approved").checked = false;
      document.getElementById("ws-f-audio").checked = false;
      document.getElementById("ws-f-custom").checked = false;
      document.getElementById("ws-f-hide-anime").checked = false;
      document.getElementById("ws-search-input").value = "";
      document.getElementById("ws-search-clear").hidden = true;
      buildFilterDrawers();
      updateFilterBadges();
      fetchWorkshop();
    });
    document.getElementById("ws-f-approved").addEventListener("change", (e) => {
      state.workshop.filters.approved = e.target.checked;
      updateFilterBadges();
      fetchWorkshop();
    });
    document.getElementById("ws-f-audio").addEventListener("change", (e) => {
      state.workshop.filters.audio = e.target.checked;
      updateFilterBadges();
      fetchWorkshop();
    });
    document.getElementById("ws-f-custom").addEventListener("change", (e) => {
      state.workshop.filters.customizable = e.target.checked;
      updateFilterBadges();
      fetchWorkshop();
    });
    document.getElementById("ws-f-hide-anime").addEventListener("change", (e) => {
      state.workshop.filters.hideAnime = e.target.checked;
      if (e.target.checked && state.workshop.filters.genres.has("Anime")) {
        state.workshop.filters.genres.delete("Anime");
        buildFilterDrawers();
      }
      updateFilterBadges();
      fetchWorkshop();
    });
    document.getElementById("ws-tags-clear").addEventListener("click", () => {
      state.workshop.filters.genres.clear();
      buildFilterDrawers();
      updateFilterBadges();
      fetchWorkshop();
    });

    document.getElementById("btn-import").addEventListener("click", (e) => {
      e.stopPropagation();
      closeContextMenu();
      const menu = document.getElementById("import-menu");
      const btn = document.getElementById("btn-import");
      const willOpen = menu.hidden;
      menu.hidden = !willOpen;
      btn.classList.toggle("is-open", willOpen);
      btn.classList.toggle("is-active", willOpen);
      btn.setAttribute("aria-expanded", willOpen ? "true" : "false");
    });
    document.getElementById("btn-import-file").addEventListener("click", () => {
      closeImportMenu();
      post({ cmd: "importWallpaperFile" });
    });
    document.getElementById("btn-import-folder").addEventListener("click", () => {
      closeImportMenu();
      post({ cmd: "importWallpaperFolder" });
    });
    document.getElementById("btn-import-library-dir").addEventListener("click", () => {
      closeImportMenu();
      post({ cmd: "browseFolder", target: "extraDir" });
    });

    document.getElementById("ctx-menu").addEventListener("click", (e) => {
      const btn = e.target.closest("[data-action]");
      if (!btn) return;
      const wp = state.library.find((w) => w.key === state.ctxTargetKey) || selectedWallpaper();
      const action = btn.dataset.action;
      closeContextMenu();
      if (!wp) return;

      if (action === "apply") {
        state.selectedKey = wp.key;
        applySelectedWallpaper(true);
      } else if (action === "favorite") {
        post({ cmd: "toggleFavorite", path: wp.path });
      } else if (action === "openFolder") {
        post({ cmd: "openFolder", path: wp.path });
      } else if (action === "copyId") {
        if (navigator.clipboard && navigator.clipboard.writeText) {
          navigator.clipboard.writeText(wp.id).then(() => showToast("info", t("toast.copiedId", "Copied ID: {id}", { id: wp.id })));
        }
      } else if (action === "resetProps") {
        clearTimeout(state.propsCommitTimer);
        state.draftProps = {};
        post({ cmd: "resetWallpaperProperties", path: wp.path, apply_now: true });
      } else if (action === "removeImported") {
        post({ cmd: "removeImported", path: wp.path });
      } else if (action === "hideFromLibrary") {
        post({ cmd: "hideWallpaper", path: wp.path });
      } else if (action === "deleteFromDisk") {
        triggerWallpaperDeleteOrRemove(wp);
      } else if (action === "toggleFolder") {
        toggleWallpaperInFolder(btn.dataset.folderId, wp);
      } else if (action === "newFolder") {
        startFolderName("", wp.normKey);
      } else if (action === "togglePlaylist") {
        const pid = btn.dataset.playlistId;
        if (pid) toggleWallpaperInPlaylist(pid, wp);
      }
    });

    document.querySelectorAll("[data-view]").forEach((tab) => {
      tab.addEventListener("click", () => switchView(tab.dataset.view));
    });

    const wsSearchInp = document.getElementById("ws-search-input");
    const wsSearchClear = document.getElementById("ws-search-clear");
    function runDiscoverSearch() {
      // Search and Retry mean "ask the site again".
      if (isExternalDiscoverSource(state.discoverSource)) {
        fetchExternalSource(state.discoverSource, true);
      } else if (state.discoverSource === "workshop") {
        fetchWorkshop(true);
      }
    }

    wsSearchInp.addEventListener("input", () => {
      wsSearchClear.hidden = wsSearchInp.value.length === 0;
    });
    wsSearchClear.addEventListener("click", () => {
      wsSearchInp.value = "";
      wsSearchClear.hidden = true;
      runDiscoverSearch();
    });
    document.getElementById("ws-btn-search").addEventListener("click", () => runDiscoverSearch());
    const wsRetryBtn = document.getElementById("ws-btn-retry");
    if (wsRetryBtn) {
      wsRetryBtn.addEventListener("click", () => runDiscoverSearch());
    }
    wsSearchInp.addEventListener("keydown", (e) => { if (e.key === "Enter") runDiscoverSearch(); });
    document.getElementById("ws-sort").addEventListener("change", () => fetchWorkshop());
    document.getElementById("ext-sort").addEventListener("change", () => fetchExternalSource("wallhaven"));
    document.getElementById("ext-res").addEventListener("change", () => fetchExternalSource("wallhaven"));
    document.getElementById("ext-hide-anime").addEventListener("change", () => fetchExternalSource("wallhaven"));

    wireEndlessGrid();
    document.getElementById("ws-btn-subscribe").addEventListener("click", () => {
      if (state.discoverSource === "free") {
        const item = state.catalog.find((c) => c.id === state.catalogSelectedId);
        if (item) post({ cmd: "installCatalogItem", id: item.id, apply: true });
        return;
      }
      if (isExternalDiscoverSource(state.discoverSource)) {
        const ext = state.external[state.discoverSource];
        const item = ext && ext.items.find((i) => i.id === ext.selectedId);
        triggerExternalPrimaryAction(item);
        return;
      }
      const item = state.workshop.items.find((i) => i.id === state.workshop.selectedId);
      triggerWorkshopPrimaryAction(item);
    });

    document.getElementById("ws-btn-browser").addEventListener("click", () => {
      if (isExternalDiscoverSource(state.discoverSource)) {
        const ext = state.external[state.discoverSource];
        const item = ext && ext.items.find((i) => i.id === ext.selectedId);
        if (item && item.sourceUrl) post({ cmd: "openExternalUrl", url: item.sourceUrl });
        return;
      }
      const item = state.workshop.items.find((i) => i.id === state.workshop.selectedId);
      if (item) post({ cmd: "openSteamWorkshopBrowser", id: item.id });
    });
    const wsDlBtn = document.getElementById("ws-btn-steam-downloads");
    if (wsDlBtn) {
      wsDlBtn.addEventListener("click", () => {
        post({ cmd: "openExternalUrl", url: "steam://open/downloads" });
      });
    }

    document.querySelectorAll("#discover-source-pivot .win-seg").forEach((btn) => {
      btn.addEventListener("click", () => setDiscoverSource(btn.dataset.discoverSrc));
    });
    document.getElementById("btn-ws-guide-help").addEventListener("click", () => {
      state.workshopGuideForceShow = !state.workshopGuideForceShow;
      if (state.settings && !state.settings.workshopNoticeDismissed) {
        state.workshopGuideForceShow = true;
      }
      renderWorkshopGuideBanner();
    });
    document.getElementById("btn-ws-guide-dismiss").addEventListener("click", () => {
      state.workshopGuideForceShow = false;
      if (state.settings) state.settings.workshopNoticeDismissed = true;
      renderWorkshopGuideBanner();
      post({ cmd: "dismissWorkshopNotice" });
    });
    document.querySelectorAll("[data-jump-src]").forEach((btn) => {
      btn.addEventListener("click", () => setDiscoverSource(btn.dataset.jumpSrc));
    });

    document.getElementById("btn-header-update").addEventListener("click", () => {
      state.updateModalOpen = true;
      renderUpdateBanner();
    });
    document.getElementById("btn-upd-close").addEventListener("click", () => {
      state.updateModalOpen = false;
      renderUpdateBanner();
    });
    document.getElementById("update-modal").addEventListener("click", (e) => {
      if (e.target && e.target.id === "update-modal") {
        state.updateModalOpen = false;
        renderUpdateBanner();
      }
    });
    document.getElementById("btn-update-install").addEventListener("click", () => {
      if (!state.updateInfo) return;
      if (state.isPortableInstall || !state.updateInfo.msiUrl) {
        if (state.updateInfo.releaseUrl) {
          post({ cmd: "openExternalUrl", url: state.updateInfo.releaseUrl });
        }
        state.updateModalOpen = false;
        renderUpdateBanner();
        return;
      }
      state.updateProgress = {
        stage: "connecting",
        percent: 0,
        downloadedBytes: 0,
        totalBytes: state.updateInfo.msiSizeBytes || 0,
        message: t("update.stage.connecting", "Connecting to GitHub Releases…"),
      };
      renderUpdateBanner();
      post({
        cmd: "installUpdate",
        msi_url: state.updateInfo.msiUrl || null,
        msi_name: state.updateInfo.msiName || null,
        release_url: state.updateInfo.releaseUrl || null,
      });
    });
    document.getElementById("btn-update-notes").addEventListener("click", () => {
      if (state.updateInfo && state.updateInfo.releaseUrl) {
        post({ cmd: "openExternalUrl", url: state.updateInfo.releaseUrl });
      }
    });
    document.getElementById("btn-update-dismiss").addEventListener("click", () => {
      state.updateModalOpen = false;
      renderUpdateBanner();
    });
    document.getElementById("btn-check-updates").addEventListener("click", () => {
      state.updateAutoPromptedVersion = null;
      state.updateProgress = null;
      post({ cmd: "checkForUpdates" });
    });
    document.getElementById("btn-open-logs").addEventListener("click", () => {
      post({ cmd: "openLogsFolder" });
    });

    document.querySelectorAll("#density-group .win-seg").forEach((btn) => {
      btn.addEventListener("click", () => {
        state.density = btn.dataset.density;
        document.querySelectorAll("#density-group .win-seg").forEach((b) => {
          b.classList.toggle("is-active", b === btn);
        });
        renderGrid();
      });
    });

    const searchInp = document.getElementById("search-input");
    const searchClear = document.getElementById("search-clear");
    searchInp.addEventListener("input", () => {
      state.search = searchInp.value;
      searchClear.hidden = state.search.length === 0;
      renderGrid();
    });
    searchClear.addEventListener("click", () => {
      state.search = "";
      searchInp.value = "";
      searchClear.hidden = true;
      renderGrid();
    });

    document.getElementById("sort-select").addEventListener("change", (e) => {
      state.sortBy = e.target.value;
      renderGrid();
    });

    document.getElementById("btn-refresh").addEventListener("click", () => post({ cmd: "refreshLibrary" }));
    document.getElementById("btn-refresh-displays").addEventListener("click", () => post({ cmd: "refreshLibrary" }));
    document.getElementById("btn-arrange-displays").addEventListener("click", () => post({ cmd: "openDisplaySettings" }));
    // Linux reports monitor changes itself; elsewhere re-read them on the way back from Settings.
    window.addEventListener("focus", () => {
      if (document.documentElement.dataset.platform !== "linux"
        && document.getElementById("view-displays").classList.contains("is-active")) {
        post({ cmd: "bootstrap" });
      }
    });
    document.getElementById("btn-pause").addEventListener("click", () => post({ cmd: "togglePause" }));
    document.getElementById("btn-mute").addEventListener("click", () => post({ cmd: "toggleMute" }));
    document.getElementById("btn-reload").addEventListener("click", () => post({ cmd: "reloadWallpaper" }));
    document.getElementById("btn-next-wp").addEventListener("click", () => post({ cmd: "nextWallpaper" }));
    document.getElementById("btn-next-wallpaper-now").addEventListener("click", () => post({ cmd: "nextWallpaper" }));

    document.querySelectorAll("#display-mode-pivot .win-seg").forEach((btn) => {
      btn.addEventListener("click", () => {
        const mode = btn.dataset.displayMode;
        if (mode) post({ cmd: "setDisplayMode", mode });
      });
    });

    const displaysDefMonSel = document.getElementById("displays-default-monitor");
    if (displaysDefMonSel) {
      displaysDefMonSel.addEventListener("change", () => {
        state.inspectorMonitorOverridden = false;
        post({ cmd: "setDefaultMonitor", monitor_key: displaysDefMonSel.value || "default" });
      });
    }

    const inspMonSel = document.getElementById("insp-monitor");
    if (inspMonSel) {
      inspMonSel.addEventListener("change", () => {
        state.inspectorMonitorOverridden = true;
      });
    }

    const languageSelect = document.getElementById("set-language");
    if (languageSelect) {
      languageSelect.addEventListener("change", () => {
        post({ cmd: "setLanguage", language: normalizeLanguage(languageSelect.value) });
      });
    }

    document.querySelectorAll("#settings-subnav .settings-subtab").forEach((btn) => {
      btn.addEventListener("click", () => {
        state.settingsTab = btn.dataset.settingsTab || "quality";
        renderSettingsTab();
      });
    });

    const wpAlignSel = document.getElementById("wp-alignment");
    const wpSpeedInp = document.getElementById("wp-speed");
    const wpSpeedVal = document.getElementById("wp-speed-val");
    const wpSatInp = document.getElementById("wp-saturation");
    const wpHueInp = document.getElementById("wp-hue");
    const wpBriInp = document.getElementById("wp-brightness");
    const wpConInp = document.getElementById("wp-contrast");
    const wpGamInp = document.getElementById("wp-gamma");
    const wpFlipXInp = document.getElementById("wp-flip-x");
    const wpFlipYInp = document.getElementById("wp-flip-y");
    function pushWallpaperDisplay() {
      const wp = selectedWallpaper();
      if (!wp) return;
      const sat = wpSatInp ? Number(wpSatInp.value) : 1.0;
      const hue = wpHueInp ? Number(wpHueInp.value) : 0.0;
      const bri = wpBriInp ? Number(wpBriInp.value) : 1.0;
      const con = wpConInp ? Number(wpConInp.value) : 1.0;
      const gam = wpGamInp ? Number(wpGamInp.value) : 1.0;
      post({
        cmd: "saveWallpaperDisplay",
        path: wp.path,
        alignment: wpAlignSel.value || "cover",
        playback_speed: Number(wpSpeedInp.value) || 1.0,
        saturation: Number.isFinite(sat) ? sat : 1.0,
        hue: Number.isFinite(hue) ? hue : 0.0,
        brightness: Number.isFinite(bri) ? bri : 1.0,
        contrast: Number.isFinite(con) ? con : 1.0,
        gamma: Number.isFinite(gam) ? gam : 1.0,
        flip_x: Boolean(wpFlipXInp && wpFlipXInp.checked),
        flip_y: Boolean(wpFlipYInp && wpFlipYInp.checked),
        position_x: Number(document.getElementById("wp-position-x").value) / 100,
        position_y: Number(document.getElementById("wp-position-y").value) / 100,
        stop_after: Number(document.getElementById("wp-stop-after").value),
        apply_now: true,
      });
    }
    wpAlignSel.addEventListener("change", pushWallpaperDisplay);
    if (wpFlipXInp) wpFlipXInp.addEventListener("change", pushWallpaperDisplay);
    if (wpFlipYInp) wpFlipYInp.addEventListener("change", pushWallpaperDisplay);
    wpSpeedInp.addEventListener("input", () => {
      wpSpeedVal.textContent = `${Number(wpSpeedInp.value).toFixed(2)}×`;
      updateSliderFill(wpSpeedInp);
    });
    wpSpeedInp.addEventListener("change", pushWallpaperDisplay);
    document.getElementById("wp-stop-after").addEventListener("change", (event) => {
      document.getElementById("wp-stop-hint").hidden =
        Number(event.target.value) < 0 || document.documentElement.dataset.platform === "linux";
      pushWallpaperDisplay();
    });
    for (const axis of ["x", "y"]) {
      const inp = document.getElementById(`wp-position-${axis}`);
      inp.addEventListener("input", () => {
        document.getElementById(`wp-position-${axis}-val`).textContent = `${inp.value}%`;
        updateSliderFill(inp);
      });
      inp.addEventListener("change", pushWallpaperDisplay);
    }

    [
      [wpSatInp, "wp-saturation-val", (v) => `${Math.round(v * 100)}%`],
      [wpHueInp, "wp-hue-val", (v) => `${Math.round(v)}°`],
      [wpBriInp, "wp-brightness-val", (v) => `${Math.round(v * 100)}%`],
      [wpConInp, "wp-contrast-val", (v) => `${Math.round(v * 100)}%`],
      [wpGamInp, "wp-gamma-val", (v) => v.toFixed(2)],
    ].forEach(([inp, valId, fmt]) => {
      if (!inp) return;
      const out = document.getElementById(valId);
      inp.addEventListener("input", () => {
        if (out) out.textContent = fmt(Number(inp.value));
        updateSliderFill(inp);
      });
      inp.addEventListener("change", pushWallpaperDisplay);
    });

    const wpColorResetBtn = document.getElementById("btn-wp-color-reset");
    if (wpColorResetBtn) {
      wpColorResetBtn.addEventListener("click", (e) => {
        e.preventDefault();
        e.stopPropagation();
        if (wpSatInp) wpSatInp.value = "1";
        if (wpHueInp) wpHueInp.value = "0";
        if (wpBriInp) wpBriInp.value = "1";
        if (wpConInp) wpConInp.value = "1";
        if (wpGamInp) wpGamInp.value = "1";
        [
          [wpSatInp, "wp-saturation-val", "100%"],
          [wpHueInp, "wp-hue-val", "0°"],
          [wpBriInp, "wp-brightness-val", "100%"],
          [wpConInp, "wp-contrast-val", "100%"],
          [wpGamInp, "wp-gamma-val", "1.00"],
        ].forEach(([inp, valId, txt]) => {
          if (!inp) return;
          const out = document.getElementById(valId);
          if (out) out.textContent = txt;
          updateSliderFill(inp);
        });
        pushWallpaperDisplay();
      });
    }

    const wpPlSel = document.getElementById("wp-playlist-select");
    wpPlSel.addEventListener("change", () => syncInspectorPlaylistButton(selectedWallpaper()));
    document.getElementById("btn-wp-playlist-toggle").addEventListener("click", () => {
      const wp = selectedWallpaper();
      if (wp && wpPlSel.value) toggleWallpaperInPlaylist(wpPlSel.value, wp);
    });

    const ruleExeInp = document.getElementById("app-rule-exe");
    const ruleActionSel = document.getElementById("app-rule-action");
    document.getElementById("btn-add-app-rule").addEventListener("click", () => {
      addOrUpdateAppRule(ruleExeInp.value, ruleActionSel.value || "pause");
      ruleExeInp.value = "";
    });
    ruleExeInp.addEventListener("keydown", (e) => {
      if (e.key === "Enter") {
        e.preventDefault();
        addOrUpdateAppRule(ruleExeInp.value, ruleActionSel.value || "pause");
        ruleExeInp.value = "";
      }
    });
    document.querySelectorAll("#app-rule-chips .quick-chip").forEach((chip) => {
      chip.addEventListener("click", () => {
        addOrUpdateAppRule(chip.dataset.quickExe, chip.dataset.quickAction || "pause");
      });
    });

    const plNameInp = document.getElementById("playlist-new-name");
    function createNamedPlaylist() {
      const name = (plNameInp.value || "").trim();
      if (!name) return;
      const slug = `pl_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 6)}`;
      state.playlistsDraft.push({ id: slug, name, items: [] });
      if (!state.activePlaylistIdDraft) state.activePlaylistIdDraft = slug;
      plNameInp.value = "";
      post({
        cmd: "savePlaylists",
        playlists: state.playlistsDraft,
        active_playlist_id: state.activePlaylistIdDraft,
      });
    }
    document.getElementById("btn-create-playlist").addEventListener("click", createNamedPlaylist);
    plNameInp.addEventListener("keydown", (e) => {
      if (e.key === "Enter") {
        e.preventDefault();
        createNamedPlaylist();
      }
    });
    document.getElementById("set-active-playlist").addEventListener("change", (e) => {
      state.activePlaylistIdDraft = e.target.value || null;
      post({
        cmd: "savePlaylists",
        playlists: state.playlistsDraft,
        active_playlist_id: state.activePlaylistIdDraft,
      });
    });

    document.getElementById("btn-insp-fav").addEventListener("click", () => {
      const wp = selectedWallpaper();
      if (wp) post({ cmd: "toggleFavorite", path: wp.path });
    });

    document.getElementById("btn-apply").addEventListener("click", () => applySelectedWallpaper(true));
    document.getElementById("btn-try").addEventListener("click", () => {
      const wp = selectedWallpaper();
      if (!wp) return;
      const monitorKey = document.getElementById("insp-monitor").value || "default";
      post({ cmd: "tryWallpaper", path: wp.path, title: wp.title, monitor_key: monitorKey });
    });
    document.getElementById("ws-btn-try").addEventListener("click", tryDiscoverItem);
    document.getElementById("try-keep").addEventListener("click", () => {
      if (trying) post({ cmd: "tryKeep", id: trying.id });
    });
    document.getElementById("try-back").addEventListener("click", () => {
      if (trying) post({ cmd: "tryGoBack", id: trying.id });
    });
    document.getElementById("btn-stop").addEventListener("click", () => post({ cmd: "stopWallpaper" }));
    document.getElementById("btn-open-folder").addEventListener("click", () => {
      const wp = selectedWallpaper();
      if (wp) post({ cmd: "openFolder", path: wp.path });
    });
    const inspDelBtn = document.getElementById("btn-insp-delete");
    if (inspDelBtn) {
      inspDelBtn.addEventListener("click", () => {
        triggerWallpaperDeleteOrRemove(selectedWallpaper());
      });
    }

    document.getElementById("btn-save-props").addEventListener("click", () => {
      const wp = selectedWallpaper();
      if (!wp) return;
      // Leaving a field for this button has already queued the same save.
      clearTimeout(state.propsCommitTimer);
      post({ cmd: "saveWallpaperProperties", path: wp.path, overrides: state.draftProps, apply_now: true });
    });

    const wpAudioEnabled = document.getElementById("wp-audio-enabled");
    const wpAudioVol = document.getElementById("wp-audio-vol");
    const wpAudioVolVal = document.getElementById("wp-audio-vol-val");
    const wpAudioVolRow = document.getElementById("wp-audio-vol-row");

    wpAudioEnabled.addEventListener("change", () => {
      const wp = selectedWallpaper();
      if (!wp) return;
      const muted = !wpAudioEnabled.checked;
      wpAudioVolRow.classList.toggle("is-muted-row", muted);
      post({
        cmd: "saveWallpaperAudio",
        path: wp.path,
        muted,
        volume: wp.audioVolume != null ? wp.audioVolume : null,
        apply_now: true,
      });
    });

    for (const [id, cmd] of [["wp-music-pick", "pickWallpaperMusic"], ["wp-music-remove", "clearWallpaperMusic"]]) {
      document.getElementById(id).addEventListener("click", () => {
        const wp = selectedWallpaper();
        if (wp) post({ cmd, path: wp.path });
      });
    }

    wpAudioVol.addEventListener("input", () => {
      wpAudioVolVal.textContent = `${wpAudioVol.value}%`;
      updateSliderFill(wpAudioVol);
    });

    wpAudioVol.addEventListener("change", () => {
      const wp = selectedWallpaper();
      if (!wp) return;
      const vol = Math.max(0, Math.min(100, Number(wpAudioVol.value) || 0));
      const muted = !wpAudioEnabled.checked || vol === 0;
      if (vol === 0) {
        wpAudioEnabled.checked = false;
        wpAudioVolRow.classList.add("is-muted-row");
      }
      post({
        cmd: "saveWallpaperAudio",
        path: wp.path,
        muted,
        volume: vol,
        apply_now: true,
      });
    });

    document.getElementById("btn-reset-props").addEventListener("click", () => {
      const wp = selectedWallpaper();
      if (!wp) return;
      clearTimeout(state.propsCommitTimer);
      state.draftProps = {};
      post({ cmd: "resetWallpaperProperties", path: wp.path, apply_now: true });
    });

    // Settings quality presets + granular controls
    document.querySelectorAll("#quality-presets .win-seg").forEach((btn) => {
      btn.addEventListener("click", () => {
        if (btn.disabled) return;
        applyQualityPresetToSettingsForm(btn.dataset.preset);
      });
    });

    document.querySelectorAll("#set-render-scale .win-seg").forEach((btn) => {
      btn.addEventListener("click", () => {
        state.qualityDraft.renderScalePercent = Number(btn.dataset.scale) || 100;
        state.qualityDraft.preset = detectMatchingQualityPreset();
        syncQualityPresetButtons();
      });
    });

    document.querySelectorAll("#set-particle-density .win-seg").forEach((btn) => {
      btn.addEventListener("click", () => {
        state.qualityDraft.particleDensityPercent = Number(btn.dataset.density) || 100;
        state.qualityDraft.preset = detectMatchingQualityPreset();
        syncQualityPresetButtons();
      });
    });

    for (const id of ["set-bloom", "set-shadow-quality", "set-reflections", "set-ssao"]) {
      document.getElementById(id).addEventListener("change", () => {
        state.qualityDraft.preset = detectMatchingQualityPreset();
        syncQualityPresetButtons();
      });
    }

    document.querySelectorAll("#fps-presets .win-seg").forEach((btn) => {
      btn.addEventListener("click", () => {
        const fps = Number(btn.dataset.fps);
        document.getElementById("set-fps").value = String(fps);
        syncFpsPresetButtons(fps);
        state.qualityDraft.preset = detectMatchingQualityPreset();
        syncQualityPresetButtons();
      });
    });
    document.getElementById("set-pause-free-mem").addEventListener("change", syncWallpaperCacheCard);
    document.getElementById("set-fps").addEventListener("input", (e) => {
      syncFpsPresetButtons(Number(e.target.value));
      state.qualityDraft.preset = detectMatchingQualityPreset();
      syncQualityPresetButtons();
    });
    const volInp = document.getElementById("set-volume");
    volInp.addEventListener("input", () => {
      document.getElementById("set-volume-val").textContent = `${volInp.value}%`;
      updateSliderFill(volInp);
    });

    document.getElementById("btn-run-wizard").addEventListener("click", () => {
      openOnboardingFromSettings(state.settings);
    });

    // First-run onboarding wizard wiring
    document.querySelectorAll("#ob-preset-grid .ob-preset-card").forEach((card) => {
      card.addEventListener("click", () => {
        const preset = card.dataset.obPreset;
        if (!QUALITY_PRESETS[preset]) return;
        state.onboarding.preset = preset;
        state.onboarding.fps = QUALITY_PRESETS[preset].targetFps;
        renderOnboarding();
      });
    });
    document.querySelectorAll("#ob-fps-pivot .win-seg").forEach((btn) => {
      btn.addEventListener("click", () => {
        state.onboarding.fps = Number(btn.dataset.obFps) || 30;
        renderOnboarding();
      });
    });
    document.getElementById("ob-pause-fs").addEventListener("change", (e) => { state.onboarding.pauseFs = e.target.checked; });
    document.getElementById("ob-pause-max").addEventListener("change", (e) => { state.onboarding.pauseMax = e.target.checked; });
    document.getElementById("ob-pause-bat").addEventListener("change", (e) => { state.onboarding.pauseBat = e.target.checked; });
    document.getElementById("ob-close-tray").addEventListener("change", (e) => { state.onboarding.closeTray = e.target.checked; });
    document.getElementById("ob-start-windows").addEventListener("change", (e) => { state.onboarding.startWindows = e.target.checked; });
    const obSyncWinWpInp = document.getElementById("ob-sync-win-wallpaper");
    if (obSyncWinWpInp) {
      obSyncWinWpInp.addEventListener("change", (e) => { state.onboarding.syncWindowsWallpaper = e.target.checked; });
    }
    const obSyncWinLockInp = document.getElementById("ob-sync-win-lockscreen");
    if (obSyncWinLockInp) {
      obSyncWinLockInp.addEventListener("change", (e) => { state.onboarding.syncWindowsLockscreen = e.target.checked; });
    }

    document.getElementById("ob-btn-back").addEventListener("click", () => {
      if (state.onboarding.step > 1) {
        state.onboarding.step -= 1;
        renderOnboarding();
      }
    });
    document.getElementById("ob-btn-next").addEventListener("click", () => {
      if (state.onboarding.step < 3) {
        state.onboarding.step += 1;
        renderOnboarding();
      } else {
        finishOnboarding(false);
      }
    });
    document.getElementById("ob-btn-discover").addEventListener("click", () => finishOnboarding(true));
    document.getElementById("ob-btn-skip").addEventListener("click", () => finishOnboarding(false));

    document.getElementById("btn-browse-assets").addEventListener("click", () => post({ cmd: "browseFolder", target: "weAssets" }));
    const locateAssetsBtn = document.getElementById("btn-locate-we-assets");
    if (locateAssetsBtn) {
      locateAssetsBtn.addEventListener("click", () => {
        state.settingsTab = "system";
        renderSettingsTab();
        switchView("settings");
      });
    }
    document.getElementById("btn-browse-dir").addEventListener("click", () => post({ cmd: "browseFolder", target: "extraDir" }));
    const restoreHiddenBtn = document.getElementById("btn-restore-hidden");
    if (restoreHiddenBtn) {
      restoreHiddenBtn.addEventListener("click", () => post({ cmd: "restoreHiddenWallpapers" }));
    }
    document.getElementById("btn-open-config-dir").addEventListener("click", () => {
      if (state.configPath) post({ cmd: "openFolder", path: state.configPath });
    });

    document.getElementById("btn-save-settings").addEventListener("click", () => {
      const fps = Math.max(1, Math.min(240, Number(document.getElementById("set-fps").value) || 30));
      const vol = Math.max(0, Math.min(100, Number(volInp.value) || 0));
      const weAssets = document.getElementById("set-we-assets").value.trim();
      const matchedPreset = detectMatchingQualityPreset();
      state.inspectorMonitorOverridden = false;
      // Whatever the backend keeps after sanitizing is what the form should show.
      state.shownSettings = {};
      post({
        cmd: "saveSettings",
        quality_preset: matchedPreset,
        target_fps: fps,
        render_scale_percent: Number(state.qualityDraft.renderScalePercent) || 100,
        particle_density_percent: Number(state.qualityDraft.particleDensityPercent) || 100,
        bloom_enabled: document.getElementById("set-bloom").checked,
        shadow_quality: document.getElementById("set-shadow-quality").value || "high",
        reflections_enabled: document.getElementById("set-reflections").checked,
        ssao_enabled: document.getElementById("set-ssao").checked,
        master_volume: vol,
        muted: document.getElementById("set-muted").checked,
        pause_on_fullscreen: document.getElementById("set-pause-fs").checked,
        pause_on_maximized: document.getElementById("set-pause-max").checked,
        pause_on_battery_saver: document.getElementById("set-pause-bat").checked,
        pause_on_battery: document.getElementById("set-pause-battery").checked,
        pause_free_memory: Boolean(document.getElementById("set-pause-free-mem") && document.getElementById("set-pause-free-mem").checked),
        wallpaper_cache: document.getElementById("set-wallpaper-cache").checked,
        mute_on_other_audio: document.getElementById("set-mute-other-audio").checked,
        default_monitor: (document.getElementById("set-default-monitor") && document.getElementById("set-default-monitor").value) || "default",
        global_hotkeys_enabled: document.getElementById("set-global-hotkeys").checked,
        high_perf_gpu: document.getElementById("set-gpu").value === "high",
        // Linux-only setting; omitted elsewhere so the backend keeps its value.
        allow_web_redirects: document.documentElement.dataset.platform === "linux"
          ? document.getElementById("set-allow-web-redirects").checked
          : undefined,
        allow_web_pointer_input: document.documentElement.dataset.platform === "linux"
          ? document.getElementById("set-allow-web-pointer-input").checked
          : undefined,
        close_to_tray: document.getElementById("set-close-tray").checked,
        single_decode_clone: document.getElementById("set-single-decode").checked,
        hide_desktop_icons_minutes: Number(document.getElementById("set-hide-icons").value) || 0,
        start_with_windows: document.getElementById("set-start-windows").checked,
        sync_windows_wallpaper: Boolean(document.getElementById("set-sync-win-wallpaper") && document.getElementById("set-sync-win-wallpaper").checked),
        sync_windows_lockscreen: Boolean(document.getElementById("set-sync-win-lockscreen") && document.getElementById("set-sync-win-lockscreen").checked),
        check_for_updates: document.getElementById("set-check-updates").checked,
        auto_install_updates: document.getElementById("set-auto-install-updates").checked,
        playlist_interval_minutes: Number(document.getElementById("set-playlist-interval").value) || 0,
        playlist_favorites_only: document.getElementById("set-playlist-fav").checked,
        playlist_shuffle: document.getElementById("set-playlist-shuffle").checked,
        language: (document.getElementById("set-language") && document.getElementById("set-language").value) || (state.settings && state.settings.language) || "en",
        we_assets_override: weAssets.length > 0 ? weAssets : null,
        extra_library_dirs: state.extraDirsDraft,
      });
    });

    const startWinToggle = document.getElementById("set-start-windows");
    if (startWinToggle) {
      startWinToggle.addEventListener("change", () => {
        post({ cmd: "setAutostart", enabled: Boolean(startWinToggle.checked) });
      });
    }

    window.addEventListener("keydown", (e) => {
      const tag = (e.target && e.target.tagName) ? e.target.tagName.toLowerCase() : "";
      const typing = tag === "input" || tag === "textarea" || tag === "select";
      if (e.key === "Escape") {
        closeContextMenu();
        closeImportMenu();
        toggleNetworkMonitor(false);
        if (document.activeElement === searchInp) {
          state.search = "";
          searchInp.value = "";
          searchClear.hidden = true;
          searchInp.blur();
          renderGrid();
        }
      } else if (e.key === "/" && !typing) {
        e.preventDefault();
        if (state.view === "discover") wsSearchInp.focus();
        else {
          if (state.view !== "installed" && state.view !== "favorites") switchView("installed");
          searchInp.focus();
        }
      } else if ((e.key === "Enter" || e.key === " ") && e.target.matches(".wp-card")) {
        // A focused card answers the keyboard like the button it looks like.
        e.preventDefault();
        e.target.click();
      } else if (e.key === " " && !typing && !e.defaultPrevented && !e.target.closest("button, a, summary") && state.status.activePath) {
        e.preventDefault();
        post({ cmd: "togglePause" });
      }
    });

    window.addEventListener("blur", () => stopHoverAnimation());
    document.querySelectorAll(".grid-scroll").forEach((el) => {
      el.addEventListener("scroll", () => stopHoverAnimation(), { passive: true });
    });

    window.addEventListener("resize", () => {
      closeContextMenu();
      closeImportMenu();
      if (state.view === "displays") renderDisplays();
    });
  }

  // ---------------- Network Usage Monitor ----------------
  const NET_HISTORY_MAX = 60;
  const netMon = {
    open: false,
    history: [],
    peakBps: 0,
    streamSessionOffset: 0,
    lastRawSessionBytes: 0,
    dlSessionBytes: 0,
    // Downloads under way, by key: { bytes, at, bps }.
    transfers: new Map(),
    timer: null,
  };

  function formatNetRate(bps) {
    const v = Math.max(0, Number(bps) || 0);
    if (v >= 1024 * 1024) return `${(v / (1024 * 1024)).toFixed(2)} MB/s`;
    if (v >= 1024) return `${(v / 1024).toFixed(0)} KB/s`;
    return `${Math.round(v)} B/s`;
  }

  function formatNetMbps(bps) {
    const mbps = (Math.max(0, Number(bps) || 0) * 8) / 1_000_000;
    return `${mbps.toFixed(1)} Mbps`;
  }

  function formatNetBytes(bytes) {
    const b = Math.max(0, Number(bytes) || 0);
    if (b >= 1024 * 1024 * 1024) return `${(b / (1024 * 1024 * 1024)).toFixed(2)} GB`;
    if (b >= 1024 * 1024) return `${(b / (1024 * 1024)).toFixed(1)} MB`;
    if (b >= 1024) return `${(b / 1024).toFixed(0)} KB`;
    return "0 MB";
  }

  function formatElapsedShort(secs) {
    const total = Math.max(0, Math.floor(Number(secs) || 0));
    const h = Math.floor(total / 3600);
    const m = Math.floor((total % 3600) / 60);
    const s = total % 60;
    const pad = (n) => String(n).padStart(2, "0");
    return h > 0 ? `${h}:${pad(m)}:${pad(s)}` : `${m}:${pad(s)}`;
  }

  function parseSpeedToBps(text) {
    if (!text) return 0;
    const m = String(text).match(/([0-9]+(?:\.[0-9]+)?)\s*([KMG]?i?B)\/s/i);
    if (!m) return 0;
    const n = parseFloat(m[1]);
    if (!Number.isFinite(n) || n < 0) return 0;
    const unit = m[2].toUpperCase();
    if (unit === "GIB" || unit === "GB") return n * 1024 * 1024 * 1024;
    if (unit === "MIB" || unit === "MB") return n * 1024 * 1024;
    if (unit === "KIB" || unit === "KB") return n * 1024;
    return n;
  }

  function downloadBps() {
    const now = Date.now();
    let total = 0;
    for (const t of netMon.transfers.values()) {
      // A download that stopped reporting is not moving.
      if (now - t.at < 3000) total += t.bps;
    }
    return total;
  }

  function currentNetBps(status) {
    const tel = status && status.streamTelemetry;
    const streamBps = tel && !tel.paused ? Math.max(0, Number(tel.speedBps) || 0) : 0;
    return streamBps + downloadBps();
  }

  // One history point a second while anything moves, then until the chart has drained.
  function sampleNetwork() {
    const total = currentNetBps(state.status);
    netMon.history.push(total);
    if (netMon.history.length > NET_HISTORY_MAX) {
      netMon.history.shift();
    }
    if (total > netMon.peakBps) netMon.peakBps = total;
    const tel = state.status && state.status.streamTelemetry;
    if (tel && Number(tel.peakSpeedBps) > netMon.peakBps) {
      netMon.peakBps = Number(tel.peakSpeedBps);
    }
    if (!netMon.transfers.size && !tel && netMon.history.every((v) => v === 0)) {
      clearInterval(netMon.timer);
      netMon.timer = null;
    }
    renderNetworkMonitor(state.status);
  }

  function startNetworkSampling() {
    if (!netMon.timer) netMon.timer = setInterval(sampleNetwork, 1000);
  }

  /** Counts a download from its running byte total. `speedText` is used when the source has one. */
  function trackTransfer(key, downloadedBytes, speedText) {
    const bytes = Math.max(0, Number(downloadedBytes) || 0);
    const now = Date.now();
    const prev = netMon.transfers.get(key);
    // A smaller total is a new file, as when yt-dlp moves from video to audio.
    const added = prev && bytes >= prev.bytes ? bytes - prev.bytes : bytes;
    netMon.dlSessionBytes += added;
    let bps = prev ? prev.bps : 0;
    if (speedText) {
      bps = parseSpeedToBps(speedText);
    } else if (prev && now - prev.at >= 200) {
      bps = (added * 1000) / (now - prev.at);
    }
    // Keep the older time until enough has passed to measure a speed from.
    const keep = !speedText && prev && now - prev.at < 200;
    netMon.transfers.set(key, { bytes: keep ? prev.bytes : bytes, at: keep ? prev.at : now, bps });
    if (keep) netMon.dlSessionBytes -= added;
    startNetworkSampling();
    renderNetworkMonitor(state.status);
  }

  function endTransfer(key) {
    if (netMon.transfers.delete(key)) renderNetworkMonitor(state.status);
  }

  function recordStreamNetworkTelemetry(status) {
    netMon.lastRawSessionBytes = Math.max(0, Number(status && status.sessionNetworkBytes) || 0);
    if (status && status.streamTelemetry) startNetworkSampling();
    renderNetworkMonitor(status);
  }

  window.__frameRecordDownloadProgress = function (downloadedBytes, speedText, label) {
    trackTransfer("youtube", downloadedBytes, speedText);
    const note = document.getElementById("net-dl-note");
    if (note) {
      const cur = Math.max(0, Number(downloadedBytes) || 0);
      const parts = [label || t("common.downloading", "Downloading")];
      if (cur > 0) parts.push(formatNetBytes(cur));
      if (speedText) parts.push(speedText);
      note.textContent = parts.join(" · ");
      note.hidden = false;
    }
  };

  window.__frameRecordDownloadDone = function () {
    const note = document.getElementById("net-dl-note");
    if (note) note.hidden = true;
    endTransfer("youtube");
  };

  function renderNetworkSparkline() {
    const line = document.getElementById("net-spark-line");
    const area = document.getElementById("net-spark-area");
    const maxEl = document.getElementById("net-chart-max");
    if (!line || !area || !maxEl) return;

    const w = 280;
    const h = 52;
    const pts = netMon.history;
    if (pts.length === 0) {
      line.setAttribute("points", "");
      area.setAttribute("d", "");
      maxEl.textContent = "0 KB/s";
      return;
    }
    const maxVal = Math.max(64 * 1024, ...pts);
    maxEl.textContent = formatNetRate(maxVal);

    const step = w / Math.max(1, NET_HISTORY_MAX - 1);
    const startIdx = Math.max(0, NET_HISTORY_MAX - pts.length);
    const coords = pts.map((val, i) => {
      const x = ((startIdx + i) * step).toFixed(1);
      const y = (h - 2 - (Math.max(0, val) / maxVal) * (h - 6)).toFixed(1);
      return `${x},${y}`;
    });
    line.setAttribute("points", coords.join(" "));
    const firstX = ((startIdx) * step).toFixed(1);
    const lastX = ((startIdx + pts.length - 1) * step).toFixed(1);
    area.setAttribute("d", `M${firstX},${h} L${coords.join(" L")} L${lastX},${h} Z`);
  }

  function renderNetworkMonitor(status) {
    const tel = status && status.streamTelemetry;
    const pill = document.getElementById("btn-net-monitor");
    const pillText = document.getElementById("net-pill-text");
    if (!pill || !pillText) return;

    const rawSession = Math.max(0, Number(status && status.sessionNetworkBytes) || 0);
    const streamSession = Math.max(0, rawSession - netMon.streamSessionOffset);
    const totalSession = streamSession + netMon.dlSessionBytes;
    const curBps = currentNetBps(status);
    const isActive = Boolean((tel && !tel.paused) || netMon.transfers.size);

    pill.classList.toggle("is-active", isActive);
    pill.classList.toggle("is-open", netMon.open);
    // Nothing used yet, nothing to show.
    pill.hidden = !isActive && totalSession === 0 && !netMon.open;

    if (isActive) {
      const resTag = tel && tel.height ? ` ${tel.height}p` : "";
      pillText.textContent = `↓ ${formatNetRate(curBps)}${resTag} · ${formatNetBytes(totalSession)}`;
    } else {
      pillText.textContent = t("network.totalPill", "Net: {size}", { size: formatNetBytes(totalSession) });
    }

    if (!netMon.open) return;

    document.getElementById("net-rate-val").textContent = formatNetRate(curBps);
    document.getElementById("net-rate-mbps").textContent = formatNetMbps(curBps);
    document.getElementById("net-peak-val").textContent = formatNetRate(netMon.peakBps);
    document.getElementById("net-peak-mbps").textContent = formatNetMbps(netMon.peakBps);
    document.getElementById("net-stream-total").textContent = tel ? formatNetBytes(tel.sessionBytes) : "0 MB";
    document.getElementById("net-stream-time").textContent = tel
      ? `${tel.paused ? t("status.paused", "Paused") + " · " : tel.isLive ? t("yt.live", "LIVE") + " · " : ""}${formatElapsedShort(tel.elapsedSecs)}`
      : t("status.idle", "Idle");
    document.getElementById("net-session-total").textContent = formatNetBytes(totalSession);
    document.getElementById("net-dl-sub").textContent = netMon.dlSessionBytes > 0
      ? t("network.downloads", "Downloads: {size}", { size: formatNetBytes(netMon.dlSessionBytes) })
      : t("network.streamDownloads", "Stream + downloads");

    const details = document.getElementById("net-stream-details");
    if (tel) {
      details.hidden = false;
      const resEl = document.getElementById("net-badge-res");
      resEl.textContent = tel.width && tel.height ? `${tel.width}×${tel.height}` : t("network.buffering", "Buffering…");
      resEl.classList.toggle("is-accent", Boolean(tel.height && tel.height >= 1440));

      const fpsEl = document.getElementById("net-badge-fps");
      if (tel.fps) {
        fpsEl.textContent = `${Math.round(tel.fps)} fps`;
        fpsEl.hidden = false;
      } else {
        fpsEl.hidden = true;
      }

      const codecEl = document.getElementById("net-badge-codec");
      if (tel.codec) {
        codecEl.textContent = tel.codec;
        codecEl.hidden = false;
      } else {
        codecEl.hidden = true;
      }

      const protoEl = document.getElementById("net-badge-proto");
      if (tel.protocol) {
        protoEl.textContent = tel.protocol;
        protoEl.hidden = false;
      } else {
        protoEl.hidden = true;
      }

      const hwEl = document.getElementById("net-badge-hwdec");
      if (tel.hwdec) {
        hwEl.textContent = tel.hwdec === "no" ? t("network.softwareDecode", "SW decode") : tel.hwdec;
        hwEl.hidden = false;
      } else {
        hwEl.hidden = true;
      }

      const bufSecs = Math.max(0, Number(tel.bufferSecs) || 0);
      document.getElementById("net-buf-label").textContent = t("network.buffer", "Buffer: {seconds}s", { seconds: bufSecs.toFixed(1) });
      const brTotal = (Number(tel.videoBitrateBps) || 0) + (Number(tel.audioBitrateBps) || 0);
      document.getElementById("net-bitrate-label").textContent = brTotal > 0
        ? `${(brTotal / 1_000_000).toFixed(1)} Mbps`
        : "";
      const fillPct = Math.min(100, (bufSecs / 25) * 100);
      document.getElementById("net-buf-fill").style.width = `${fillPct.toFixed(1)}%`;

      const footBits = [`yt-${tel.videoId}`];
      if (tel.droppedFrames > 0) footBits.push(t("network.dropped", "{count} dropped", { count: tel.droppedFrames }));
      document.getElementById("net-meta-foot").textContent = footBits.join(" · ");
    } else {
      details.hidden = true;
    }

    renderNetworkSparkline();
  }

  function toggleNetworkMonitor(force) {
    const pop = document.getElementById("net-popover");
    const pill = document.getElementById("btn-net-monitor");
    if (!pop || !pill) return;
    netMon.open = typeof force === "boolean" ? force : !netMon.open;
    pop.hidden = !netMon.open;
    pill.setAttribute("aria-expanded", netMon.open ? "true" : "false");
    renderNetworkMonitor(state.status);
  }

  function resetNetworkMonitor() {
    netMon.history = [];
    netMon.peakBps = 0;
    netMon.streamSessionOffset = netMon.lastRawSessionBytes;
    netMon.dlSessionBytes = 0;
    renderNetworkMonitor(state.status);
  }

  function wireNetworkMonitor() {
    const pill = document.getElementById("btn-net-monitor");
    const closeBtn = document.getElementById("btn-net-close");
    const resetBtn = document.getElementById("btn-net-reset");
    if (pill) pill.addEventListener("click", () => toggleNetworkMonitor());
    if (closeBtn) closeBtn.addEventListener("click", () => toggleNetworkMonitor(false));
    if (resetBtn) resetBtn.addEventListener("click", resetNetworkMonitor);
  }

  document.addEventListener("DOMContentLoaded", () => {
    captureI18nDefaults();
    wireEvents();
    wireNetworkMonitor();
    post({ cmd: "bootstrap" });
  });
})();
