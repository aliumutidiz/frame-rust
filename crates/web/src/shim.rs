//! Wallpaper Engine Web Wallpaper JavaScript API compatibility shim
//! (`docs.wallpaperengine.io/en/web/api/`).
//!
//! Injected synchronously before page scripts execute via WebView2's initialization script hook.

use std::collections::BTreeMap;

use frame_scene::WallpaperProject;
use frame_scene::lively::{LivelyKind, LivelyPage};
use serde_json::{Map, Value};

use crate::error::{Result, WebError};

/// Playback state constants matching `window.wallpaperMediaIntegration`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MediaPlaybackState {
    /// No media playing (`PLAYBACK_STOPPED = 0`).
    Stopped = 0,
    /// Media actively playing (`PLAYBACK_PLAYING = 1`).
    Playing = 1,
    /// Media paused (`PLAYBACK_PAUSED = 2`).
    Paused = 2,
}

/// Media track metadata matching `window.wallpaperRegisterMediaPropertiesListener`.
#[derive(Debug, Clone, Default)]
pub struct MediaPropertiesEvent {
    /// Track title.
    pub title: String,
    /// Track artist.
    pub artist: String,
    /// Optional subtitle.
    pub sub_title: String,
    /// Album title.
    pub album_title: String,
    /// Album artist.
    pub album_artist: String,
    /// Genre tags.
    pub genres: String,
    /// Content type (`music`, `video`, ...).
    pub content_type: String,
}

/// Media timeline snapshot matching `window.wallpaperRegisterMediaTimelineListener`.
#[derive(Debug, Clone, Copy, Default)]
pub struct MediaTimelineEvent {
    /// Current playback position in seconds.
    pub position: f64,
    /// Total media duration in seconds.
    pub duration: f64,
}

/// Media thumbnail + extracted accent colors matching `window.wallpaperRegisterMediaThumbnailListener`.
#[derive(Debug, Clone, Default)]
pub struct MediaThumbnailEvent {
    /// Base64 data URI (e.g. `data:image/png;base64,...`).
    pub thumbnail: String,
    /// Primary accent hex color (`#RRGGBB`).
    pub primary_color: String,
    /// Secondary accent hex color.
    pub secondary_color: String,
    /// Tertiary accent hex color.
    pub tertiary_color: String,
    /// Foreground text hex color.
    pub text_color: String,
    /// High-contrast foreground text hex color.
    pub high_contrast_color: String,
}

/// Generates the preload JavaScript shim injected before any wallpaper script runs.
#[must_use]
pub fn build_preload_shim_js(
    initial_user_props_json: &str,
    initial_general_props_json: &str,
) -> String {
    build_preload_shim_js_with_options(
        initial_user_props_json,
        initial_general_props_json,
        1.0,
        true,
    )
}

/// Generates the preload JavaScript shim with explicit render-scale and low-power WebGL hints.
#[must_use]
pub fn build_preload_shim_js_with_options(
    initial_user_props_json: &str,
    initial_general_props_json: &str,
    render_scale: f32,
    prefer_low_power_gpu: bool,
) -> String {
    let clamped_scale = render_scale.clamp(0.5, 1.0);
    let low_power_flag = if prefer_low_power_gpu {
        "true"
    } else {
        "false"
    };
    format!(
        r#"
(function() {{
  if (window.__frameWeShimInstalled) return;
  window.__frameWeShimInstalled = true;

  // Capture native devicePixelRatio before scaling so physical desktop coordinates convert
  // accurately to CSS pixels on 125% / 150% / 200% DPI monitors.
  const __nativeDpr = Number(window.devicePixelRatio) || 1;
  // Apply Quality render_scale to devicePixelRatio so WebGL/Canvas wallpapers scale pixel fill rate
  // cleanly on Low/Medium presets without breaking CSS layout.
  const __frameRenderScale = {clamped_scale:.4};
  if (__frameRenderScale < 0.999) {{
    try {{
      const __scaledDpr = Math.max(0.5, __nativeDpr * __frameRenderScale);
      Object.defineProperty(window, "devicePixelRatio", {{
        configurable: true,
        get: function() {{ return __scaledDpr; }},
      }});
    }} catch (_) {{}}
  }}

  // Prefer the integrated low-power GPU for WebGL contexts unless high_perf_gpu is enabled.
  if ({low_power_flag} && typeof HTMLCanvasElement !== "undefined") {{
    try {{
      const __origGetContext = HTMLCanvasElement.prototype.getContext;
      HTMLCanvasElement.prototype.getContext = function(type, attrs) {{
        if (type === "webgl" || type === "webgl2" || type === "experimental-webgl") {{
          const merged = Object.assign({{}}, attrs || {{}}, {{ powerPreference: "low-power" }});
          return __origGetContext.call(this, type, merged);
        }}
        return __origGetContext.call(this, type, attrs);
      }};
    }} catch (_) {{}}
  }}

  // Track Web Audio contexts so pausing or muting suspends them completely at runtime
  // (avoiding per-wallpaper `--mute-audio` browser args that trigger WebView2 0x8007139F).
  const __frameAudioContexts = [];
  function __syncAudioContexts() {{
    const shouldSuspend = state.paused || state.muted;
    for (let i = 0; i < __frameAudioContexts.length; i++) {{
      const ctx = __frameAudioContexts[i];
      if (!ctx || ctx.state === "closed") continue;
      try {{
        if (shouldSuspend && ctx.state === "running") ctx.suspend().catch(function() {{}});
        else if (!shouldSuspend && ctx.state === "suspended") ctx.resume().catch(function() {{}});
      }} catch (_) {{}}
    }}
  }}
  ["AudioContext", "webkitAudioContext"].forEach(function(ctorName) {{
    const Orig = window[ctorName];
    if (typeof Orig !== "function") return;
    try {{
      const Wrapped = function() {{
        const ctx = new (Function.prototype.bind.apply(Orig, [null].concat(Array.prototype.slice.call(arguments))))();
        __frameAudioContexts.push(ctx);
        if (state.paused || state.muted) {{
          try {{ ctx.suspend().catch(function() {{}}); }} catch (_) {{}}
        }}
        return ctx;
      }};
      Wrapped.prototype = Orig.prototype;
      window[ctorName] = Wrapped;
    }} catch (_) {{}}
  }});

  // Enforce runtime mute on newly played `<audio>`/`<video>` elements when `state.muted` is true.
  if (typeof HTMLMediaElement !== "undefined") {{
    try {{
      const __origPlay = HTMLMediaElement.prototype.play;
      HTMLMediaElement.prototype.play = function() {{
        if (state.muted) this.muted = true;
        return __origPlay.apply(this, arguments);
      }};
    }} catch (_) {{}}
  }}

  // Expose paused state through Page Visibility API so Three.js/PixiJS/GSAP loops sleep on pause.
  try {{
    Object.defineProperty(document, "hidden", {{
      configurable: true,
      get: function() {{ return Boolean(state.paused); }},
    }});
    Object.defineProperty(document, "visibilityState", {{
      configurable: true,
      get: function() {{ return state.paused ? "hidden" : "visible"; }},
    }});
  }} catch (_) {{}}

  const state = {{
    audioListeners: [],
    mediaStatusListeners: [],
    mediaPropertiesListeners: [],
    mediaPlaybackListeners: [],
    mediaTimelineListeners: [],
    mediaThumbnailListeners: [],
    lastMediaStatus: null,
    lastMediaProperties: null,
    lastMediaPlayback: null,
    lastMediaTimeline: null,
    lastMediaThumbnail: null,
    notifiedAudioListener: false,
    notifiedMediaListener: false,
    randomFileCallbacks: Object.create(null),
    nextRandomReqId: 1,
    initialUserProps: {initial_user_props_json},
    initialGeneralProps: {initial_general_props_json},
    initialDelivered: false,
    hasMouseMoveListener: false,
    hasMouseButtonListener: false,
    hasElementMoveListener: false,
    pressTarget: null,
    pressValue: null,
    paused: false,
    muted: false,
    targetFps: 30,
  }};
  function updateTargetFps(value) {{
    const fps = Number(value);
    if (!Number.isFinite(fps) || fps <= 0) return;
    const capped = Math.min(240, Math.max(1, fps));
    if (state.targetFps === capped) return;
    state.targetFps = capped;
    if (state.retimeRaf) state.retimeRaf();
  }}
  if (state.initialGeneralProps) updateTargetFps(state.initialGeneralProps.fps);
  if (state.initialGeneralProps && state.initialGeneralProps.__frameMuted === true) {{
    state.muted = true;
    __syncAudioContexts();
  }}

  // Deliver wallpaper callbacks only on native animation frames. Sleep between distant
  // deadlines rather than asking the compositor for every refresh at low target rates.
  const origRAF = window.requestAnimationFrame ? window.requestAnimationFrame.bind(window) : null;
  const origCAF = window.cancelAnimationFrame ? window.cancelAnimationFrame.bind(window) : null;
  if (origRAF) {{
    const rafQueue = new Map();
    let nextRafId = 1;
    let rafTimer = null;
    let timerLead = 4;
    let rafHandle = null;
    let lastFrameTs = null;
    let nextFrameTs = null;
    let dispatching = false;

    function flushRafFrame(ts) {{
      rafHandle = null;
      if (state.paused || rafQueue.size === 0) return;
      // Native timestamps can be rounded. Compare to the scheduled deadline, not the
      // last delivered vsync: e.g. 60 fps on 144 Hz must alternate 2 and 3 refreshes.
      if (nextFrameTs !== null && ts + 1 < nextFrameTs) {{
        scheduleRafPump();
        return;
      }}
      const period = 1000 / state.targetFps;
      if (nextFrameTs === null || ts - nextFrameTs >= period) {{
        nextFrameTs = ts; // First frame or a missed period: don't catch up after a stall.
      }}
      nextFrameTs += period;
      lastFrameTs = ts;

      // New requests belong to the next frame. A callback can still cancel its sibling.
      dispatching = true;
      for (const id of Array.from(rafQueue.keys())) {{
        if (state.paused) break;
        const cb = rafQueue.get(id);
        if (!cb) continue;
        rafQueue.delete(id);
        try {{
          cb(ts);
        }} catch (err) {{
          console.error(err);
        }}
      }}
      dispatching = false;
      scheduleRafPump();
    }}

    function scheduleRafPump() {{
      if (state.paused || dispatching || !rafQueue.size || rafTimer !== null || rafHandle !== null) {{
        return;
      }}
      const wakeAt = nextFrameTs === null ? 0 : nextFrameTs - timerLead;
      const delay = Math.floor(wakeAt - performance.now());
      if (delay >= 4) {{
        rafTimer = setTimeout(function() {{
          rafTimer = null;
          // Coarse timers need a head start; shrink it again after an isolated stall
          // so precise timers don't wake the compositor several refreshes early.
          const oversleep = performance.now() - wakeAt;
          timerLead = Math.min(16, Math.max(4, timerLead - 0.5, 4 + oversleep));
          rafHandle = origRAF(flushRafFrame);
        }}, delay);
      }} else {{
        rafHandle = origRAF(flushRafFrame);
      }}
    }}

    function stopRafPump() {{
      if (rafTimer !== null) {{
        clearTimeout(rafTimer);
        rafTimer = null;
      }}
      if (rafHandle !== null && origCAF) {{
        origCAF(rafHandle);
        rafHandle = null;
      }}
    }}

    window.requestAnimationFrame = function(cb) {{
      if (typeof cb !== "function") return 0;
      const id = nextRafId++;
      rafQueue.set(id, cb);
      scheduleRafPump();
      return id;
    }};

    window.cancelAnimationFrame = function(id) {{
      rafQueue.delete(id);
      if (!rafQueue.size) stopRafPump();
    }};

    state.pauseRaf = function() {{
      stopRafPump();
      lastFrameTs = nextFrameTs = null;
    }};
    state.resumeRaf = scheduleRafPump;
    state.retimeRaf = function() {{
      stopRafPump();
      nextFrameTs = lastFrameTs === null ? null : lastFrameTs + 1000 / state.targetFps;
      scheduleRafPump();
    }};
  }}

  // Suspend `setInterval` timers while paused so legacy interval-driven wallpapers also idle at 0% CPU/GPU.
  if (typeof window.setInterval === "function" && typeof window.clearInterval === "function") {{
    const origSetInterval = window.setInterval.bind(window);
    const origClearInterval = window.clearInterval.bind(window);
    let nextIntervalId = 1;
    const intervals = new Map();

    window.setInterval = function(handler, delay) {{
      const extraArgs = Array.prototype.slice.call(arguments, 2);
      const id = nextIntervalId++;
      const entry = {{ handler: handler, delay: delay, args: extraArgs, nativeId: null }};
      if (!state.paused) {{
        entry.nativeId = origSetInterval.apply(window, [handler, delay].concat(extraArgs));
      }}
      intervals.set(id, entry);
      return id;
    }};

    window.clearInterval = function(id) {{
      const entry = intervals.get(id);
      if (entry) {{
        if (entry.nativeId !== null) origClearInterval(entry.nativeId);
        intervals.delete(id);
      }} else {{
        origClearInterval(id);
      }}
    }};

    state.pauseIntervals = function() {{
      intervals.forEach(function(entry) {{
        if (entry.nativeId !== null) {{
          origClearInterval(entry.nativeId);
          entry.nativeId = null;
        }}
      }});
    }};

    state.resumeIntervals = function() {{
      intervals.forEach(function(entry) {{
        if (entry.nativeId === null) {{
          entry.nativeId = origSetInterval.apply(window, [entry.handler, entry.delay].concat(entry.args));
        }}
      }});
    }};
  }}

  // Captured before the page can wrap it, for listeners of our own that must not count.
  const __rawAddListener = EventTarget.prototype.addEventListener;

  // Track mouse/pointer listeners so we never wake heavy SPA frameworks when a wallpaper
  // ignores input.
  try {{
    const origAdd = EventTarget.prototype.addEventListener;
    EventTarget.prototype.addEventListener = function(type, listener, options) {{
      if (type === "mousemove" || type === "pointermove") {{
        state.hasMouseMoveListener = true;
        if (this && this.nodeType === 1) {{
          state.hasElementMoveListener = true;
        }}
      }} else if (type === "mousedown" || type === "mouseup" || type === "click" || type === "pointerdown" || type === "pointerup") {{
        state.hasMouseButtonListener = true;
      }}
      return origAdd.call(this, type, listener, options);
    }};
  }} catch (_) {{}}

  window.wallpaperMediaIntegration = Object.freeze({{
    PLAYBACK_STOPPED: 0,
    PLAYBACK_PLAYING: 1,
    PLAYBACK_PAUSED: 2,
    playback: Object.freeze({{
      STOPPED: 0,
      PLAYING: 1,
      PAUSED: 2,
    }}),
  }});

  function __notifyHostListener(kind) {{
    if (window.ipc && typeof window.ipc.postMessage === "function") {{
      try {{
        window.ipc.postMessage(JSON.stringify({{ type: "listenerRegistered", kind: kind }}));
      }} catch (_) {{}}
    }}
  }}

  window.wallpaperRegisterAudioListener = function(callback) {{
    if (typeof callback === "function") {{
      state.audioListeners.push(callback);
      if (!state.notifiedAudioListener) {{
        state.notifiedAudioListener = true;
        __notifyHostListener("audio");
      }}
    }}
  }};

  window.wallpaperRegisterMediaStatusListener = function(callback) {{
    if (typeof callback === "function") {{
      state.mediaStatusListeners.push(callback);
      if (state.lastMediaStatus !== null) {{
        try {{ callback(state.lastMediaStatus); }} catch (_) {{}}
      }}
      __notifyHostListener("media");
    }}
  }};

  window.wallpaperRegisterMediaPropertiesListener = function(callback) {{
    if (typeof callback === "function") {{
      state.mediaPropertiesListeners.push(callback);
      if (state.lastMediaProperties !== null) {{
        try {{ callback(state.lastMediaProperties); }} catch (_) {{}}
      }}
      __notifyHostListener("media");
    }}
  }};

  window.wallpaperRegisterMediaPlaybackListener = function(callback) {{
    if (typeof callback === "function") {{
      state.mediaPlaybackListeners.push(callback);
      if (state.lastMediaPlayback !== null) {{
        try {{ callback(state.lastMediaPlayback); }} catch (_) {{}}
      }}
      __notifyHostListener("media");
    }}
  }};

  window.wallpaperRegisterMediaTimelineListener = function(callback) {{
    if (typeof callback === "function") {{
      state.mediaTimelineListeners.push(callback);
      if (state.lastMediaTimeline !== null) {{
        try {{ callback(state.lastMediaTimeline); }} catch (_) {{}}
      }}
      __notifyHostListener("media");
    }}
  }};

  window.wallpaperRegisterMediaThumbnailListener = function(callback) {{
    if (typeof callback === "function") {{
      state.mediaThumbnailListeners.push(callback);
      if (state.lastMediaThumbnail !== null) {{
        try {{ callback(state.lastMediaThumbnail); }} catch (_) {{}}
      }}
      __notifyHostListener("media");
    }}
  }};

  window.wallpaperRequestRandomFileForProperty = function(propertyName, callback) {{
    const id = state.nextRandomReqId++;
    if (typeof callback === "function") {{
      state.randomFileCallbacks[id] = callback;
    }}
    if (window.ipc && typeof window.ipc.postMessage === "function") {{
      window.ipc.postMessage(JSON.stringify({{
        type: "requestRandomFile",
        id: id,
        propertyName: String(propertyName || ""),
      }}));
    }}
  }};

  // Match WE security behavior: block live microphone/camera access via getUserMedia.
  if (navigator.mediaDevices && typeof navigator.mediaDevices.getUserMedia === "function") {{
    navigator.mediaDevices.getUserMedia = function() {{
      return Promise.reject(new DOMException("Blocked in wallpaper environment", "NotAllowedError"));
    }};
  }}

  let registeredPropertyListener = window.wallpaperPropertyListener;

  function deliverInitialProperties() {{
    if (state.initialDelivered) return;
    const listener = registeredPropertyListener;
    if (!listener || typeof listener !== "object") return;
    state.initialDelivered = true;
    try {{
      if (typeof listener.applyGeneralProperties === "function") {{
        listener.applyGeneralProperties(state.initialGeneralProps);
      }}
      if (typeof listener.applyUserProperties === "function") {{
        listener.applyUserProperties(state.initialUserProps);
      }}
    }} catch (err) {{
      console.error("[frame-web] initial wallpaperPropertyListener error:", err);
    }}
  }}

  // Intercept late or module-scoped `window.wallpaperPropertyListener = ...` assignments so
  // initial general + user properties are delivered reliably even if assigned after load.
  try {{
    Object.defineProperty(window, "wallpaperPropertyListener", {{
      configurable: true,
      enumerable: true,
      get: function() {{
        return registeredPropertyListener;
      }},
      set: function(value) {{
        registeredPropertyListener = value;
        if (value && typeof value === "object" && !state.initialDelivered) {{
          if (document.readyState === "complete") {{
            setTimeout(deliverInitialProperties, 0);
          }}
        }}
      }},
    }});
  }} catch (_) {{}}

  // Deliver initial properties after all `window.load` listeners have finished initializing
  // WebGL / Canvas / DOM state (matching Wallpaper Engine's CEF lifecycle).
  window.addEventListener("load", function() {{
    setTimeout(deliverInitialProperties, 0);
  }});

  // The element under the cursor, as a real click would find it (also inside open shadow roots).
  // What is under a point, looked up inside the page's own frames too, which count from their own
  // corner. `x` and `y` are given back in the coordinates of the frame that holds `el`.
  function __hitAt(x, y) {{
    let el = __elementAt(x, y);
    let view = window;
    try {{
      while (el.tagName === "IFRAME" && el.contentDocument) {{
        const box = el.getBoundingClientRect();
        const inX = x - box.left - el.clientLeft;
        const inY = y - box.top - el.clientTop;
        const inner = el.contentDocument.elementFromPoint(inX, inY);
        if (!inner) break;
        view = el.contentWindow;
        x = inX;
        y = inY;
        el = inner;
      }}
    }} catch (_) {{}}
    return {{ el: el, view: view, x: x, y: y }};
  }}

  function __elementAt(x, y) {{
    let el = document.elementFromPoint(x, y);
    while (el && el.shadowRoot) {{
      const inner = el.shadowRoot.elementFromPoint(x, y);
      if (!inner || inner === el) break;
      el = inner;
    }}
    return el || document.body || document.documentElement;
  }}

  // Synthetic mouse events do not move a range input, so settings sliders are moved here.
  function __dragRange(el, clientX) {{
    if (!el || el.tagName !== "INPUT" || el.type !== "range" || el.disabled) return;
    const rect = el.getBoundingClientRect();
    if (!(rect.width > 0)) return;
    const min = el.min === "" ? 0 : Number(el.min);
    const max = el.max === "" ? 100 : Number(el.max);
    const ratio = Math.min(1, Math.max(0, (clientX - rect.left) / rect.width));
    const before = el.value;
    el.value = String(min + ratio * (max - min));
    if (el.value !== before) el.dispatchEvent(new Event("input", {{ bubbles: true }}));
  }}

  // A click on the desktop must never navigate the wallpaper away through a link.
  function __clickWithoutNavigating(el, init) {{
    const link = el.closest ? el.closest("a[href]") : null;
    const href = link ? String(link.getAttribute("href")) : "";
    const stay = link && !href.startsWith('#') && !href.startsWith('javascript:')
      ? function(ev) {{ ev.preventDefault(); }}
      : null;
    if (stay) __rawAddListener.call(window, "click", stay);
    el.dispatchEvent(new MouseEvent("click", init));
    if (stay) window.removeEventListener("click", stay);
  }}

  window.__frameBridge = {{
    deliverInitial: deliverInitialProperties,
    applyUserProperties: function(props) {{
      state.initialUserProps = Object.assign({{}}, state.initialUserProps, props);
      const l = window.wallpaperPropertyListener;
      if (l && typeof l.applyUserProperties === "function") {{
        l.applyUserProperties(props);
      }}
    }},
    applyGeneralProperties: function(props) {{
      state.initialGeneralProps = Object.assign({{}}, state.initialGeneralProps, props);
      if (props) updateTargetFps(props.fps);
      const l = window.wallpaperPropertyListener;
      if (l && typeof l.applyGeneralProperties === "function") {{
        l.applyGeneralProperties(props);
      }}
    }},
    setPaused: function(isPaused) {{
      state.paused = Boolean(isPaused);
      // Freeze CSS animations and active media elements while keeping the last rendered frame
      // visible on screen (0% GPU/DWM updates with zero bare-desktop flash on maximize/minimize).
      try {{
        let styleEl = document.getElementById("__frame-pause-style");
        if (state.paused) {{
          if (!styleEl && document.head) {{
            styleEl = document.createElement("style");
            styleEl.id = "__frame-pause-style";
            styleEl.textContent = "*, *::before, *::after {{ animation-play-state: paused !important; transition: none !important; }}";
            document.head.appendChild(styleEl);
          }}
          const vids = document.querySelectorAll("video");
          for (let i = 0; i < vids.length; i++) {{
            if (!vids[i].paused) {{
              vids[i].dataset.__frameWasPlaying = "1";
              vids[i].pause();
            }}
          }}
        }} else {{
          if (styleEl && styleEl.parentNode) styleEl.parentNode.removeChild(styleEl);
          const vids = document.querySelectorAll("video");
          for (let i = 0; i < vids.length; i++) {{
            if (vids[i].dataset.__frameWasPlaying === "1") {{
              delete vids[i].dataset.__frameWasPlaying;
              vids[i].play().catch(function() {{}});
            }}
          }}
        }}
      }} catch (_) {{}}
      if (state.paused) {{
        if (state.pauseRaf) state.pauseRaf();
        if (state.pauseIntervals) state.pauseIntervals();
      }} else {{
        if (state.resumeRaf) state.resumeRaf();
        if (state.resumeIntervals) state.resumeIntervals();
      }}
      __syncAudioContexts();
      try {{
        document.dispatchEvent(new Event("visibilitychange"));
      }} catch (_) {{}}
      const l = window.wallpaperPropertyListener;
      if (l && typeof l.setPaused === "function") {{
        l.setPaused(Boolean(isPaused));
      }}
    }},
    setMuted: function(isMuted) {{
      state.muted = Boolean(isMuted);
      try {{
        document.querySelectorAll("audio,video").forEach(function(el) {{ el.muted = state.muted; }});
      }} catch (_) {{}}
      __syncAudioContexts();
    }},
    directoryFilesAddedOrChanged: function(propertyName, changedFiles) {{
      const l = window.wallpaperPropertyListener;
      if (l && typeof l.userDirectoryFilesAddedOrChanged === "function") {{
        l.userDirectoryFilesAddedOrChanged(propertyName, changedFiles);
      }}
    }},
    directoryFilesRemoved: function(propertyName, removedFiles) {{
      const l = window.wallpaperPropertyListener;
      if (l && typeof l.userDirectoryFilesRemoved === "function") {{
        l.userDirectoryFilesRemoved(propertyName, removedFiles);
      }}
    }},
    resolveRandomFile: function(id, propertyName, filePath) {{
      const cb = state.randomFileCallbacks[id];
      delete state.randomFileCallbacks[id];
      if (typeof cb === "function") {{
        cb(propertyName, filePath);
      }}
    }},
    dispatchAudio: function(samples128) {{
      for (let i = 0; i < state.audioListeners.length; i++) {{
        try {{
          state.audioListeners[i](samples128);
        }} catch (_) {{}}
      }}
    }},
    dispatchMediaStatus: function(enabled) {{
      const ev = {{ enabled: Boolean(enabled) }};
      state.lastMediaStatus = ev;
      for (const cb of state.mediaStatusListeners) {{ try {{ cb(ev); }} catch (_) {{}} }}
    }},
    dispatchMediaProperties: function(ev) {{
      state.lastMediaProperties = ev;
      for (const cb of state.mediaPropertiesListeners) {{ try {{ cb(ev); }} catch (_) {{}} }}
    }},
    dispatchMediaPlayback: function(playbackState) {{
      const ev = {{ state: playbackState }};
      state.lastMediaPlayback = ev;
      for (const cb of state.mediaPlaybackListeners) {{ try {{ cb(ev); }} catch (_) {{}} }}
    }},
    dispatchMediaTimeline: function(position, duration) {{
      const ev = {{ position: position, duration: duration }};
      state.lastMediaTimeline = ev;
      for (const cb of state.mediaTimelineListeners) {{ try {{ cb(ev); }} catch (_) {{}} }}
    }},
    dispatchMediaThumbnail: function(ev) {{
      state.lastMediaThumbnail = ev;
      for (const cb of state.mediaThumbnailListeners) {{ try {{ cb(ev); }} catch (_) {{}} }}
    }},
    dispatchMouseMove: function(physX, physY, buttons) {{
      const hasInline = typeof window.onmousemove === "function"
        || typeof document.onmousemove === "function"
        || typeof window.onpointermove === "function"
        || typeof document.onpointermove === "function"
        || (document.body && (typeof document.body.onmousemove === "function" || typeof document.body.onpointermove === "function"));
      if (!state.hasMouseMoveListener && !state.hasMouseButtonListener && !hasInline && !state.pressTarget) {{
        return;
      }}
      const clientX = physX / __nativeDpr;
      const clientY = physY / __nativeDpr;
      const btns = Number(buttons) || 0;
      // While the button is held, the pressed element keeps receiving the drag. Hit testing
      // forces a layout, so plain hovering only pays for it when elements listen for moves.
      let target;
      if (btns && state.pressTarget && state.pressTarget.isConnected) {{
        target = state.pressTarget;
        __dragRange(target, clientX);
      }} else if (state.hasElementMoveListener) {{
        target = __elementAt(clientX, clientY);
      }} else {{
        target = document.querySelector("canvas") || document.body || document;
      }}
      if (typeof PointerEvent === "function") {{
        target.dispatchEvent(new PointerEvent("pointermove", {{
          bubbles: true,
          cancelable: true,
          pointerId: 1,
          pointerType: "mouse",
          isPrimary: true,
          clientX: clientX,
          clientY: clientY,
          buttons: btns,
        }}));
      }}
      target.dispatchEvent(new MouseEvent("mousemove", {{
        bubbles: true,
        cancelable: true,
        clientX: clientX,
        clientY: clientY,
        buttons: btns,
      }}));
    }},
    dispatchMouseButton: function(physX, physY, isDown) {{
      const found = __hitAt(physX / __nativeDpr, physY / __nativeDpr);
      const clientX = found.x;
      const clientY = found.y;
      const hit = found.el;
      // A frame has event types of its own.
      const PointerEvent = found.view.PointerEvent;
      const MouseEvent = found.view.MouseEvent;
      const pressed = state.pressTarget && state.pressTarget.isConnected ? state.pressTarget : null;
      const target = isDown ? hit : (pressed || hit);
      if (isDown) {{
        state.pressTarget = hit;
        state.pressValue = hit.value;
      }} else {{
        state.pressTarget = null;
      }}
      const btns = isDown ? 1 : 0;
      if (typeof PointerEvent === "function") {{
        target.dispatchEvent(new PointerEvent(isDown ? "pointerdown" : "pointerup", {{
          bubbles: true,
          cancelable: true,
          pointerId: 1,
          pointerType: "mouse",
          isPrimary: true,
          button: 0,
          buttons: btns,
          clientX: clientX,
          clientY: clientY,
        }}));
      }}
      target.dispatchEvent(new MouseEvent(isDown ? "mousedown" : "mouseup", {{
        bubbles: true,
        cancelable: true,
        button: 0,
        buttons: btns,
        clientX: clientX,
        clientY: clientY,
      }}));
      if (isDown) {{
        __dragRange(target, clientX);
        return;
      }}
      if (target.type === "range" && target.value !== state.pressValue) {{
        target.dispatchEvent(new Event("change", {{ bubbles: true }}));
      }}
      // Like a browser: the click goes to the closest element holding both press and release.
      let clicked = target;
      while (clicked && clicked !== hit && !(clicked.contains && clicked.contains(hit))) {{
        clicked = clicked.parentNode;
      }}
      if (clicked && clicked.dispatchEvent) {{
        __clickWithoutNavigating(clicked, {{
          bubbles: true,
          cancelable: true,
          button: 0,
          buttons: 0,
          clientX: clientX,
          clientY: clientY,
        }});
      }}
    }},
  }};

  function __detectCrossOriginIframe() {{
    try {{
      const frames = document.querySelectorAll("iframe");
      for (let i = 0; i < frames.length; i++) {{
        try {{
          if (!frames[i].contentDocument) return true;
        }} catch (_) {{
          return true;
        }}
      }}
    }} catch (_) {{}}
    return false;
  }}

  function __notifyCrossOriginIframeIfAny() {{
    if (__detectCrossOriginIframe() && window.ipc && typeof window.ipc.postMessage === "function") {{
      window.ipc.postMessage(JSON.stringify({{ type: "crossOriginIframe" }}));
    }}
  }}

  // Pages measure their pictures as soon as they are ready. Wallpaper Engine reads them straight from
  // the disk, so by then their size is known; here a large one is still on its way, and a scroll
  // painting took itself for empty and stood still (#248). "Ready" waits for the sizes, not for long.
  window.addEventListener("DOMContentLoaded", function(event) {{
    if (!event.isTrusted || event.target !== document) return;
    const unknown = Array.prototype.filter.call(document.images, function(img) {{
      return !img.complete && !img.naturalWidth && img.loading !== "lazy"
        && img.src.indexOf(location.origin + "/") === 0;
    }});
    if (!unknown.length) return;
    event.stopImmediatePropagation();
    const until = performance.now() + 2000;
    (function check() {{
      if (performance.now() < until && unknown.some(function(img) {{
        return !img.complete && !img.naturalWidth;
      }})) {{
        setTimeout(check, 8);
        return;
      }}
      document.dispatchEvent(new Event("DOMContentLoaded", {{ bubbles: true }}));
    }})();
  }}, true);

  // Notify host once the document finishes parsing so Rust knows the bridge is live.
  document.addEventListener("DOMContentLoaded", function() {{
    if (window.ipc && typeof window.ipc.postMessage === "function") {{
      window.ipc.postMessage(JSON.stringify({{
        type: "domReady",
        hasCrossOriginIframe: __detectCrossOriginIframe(),
      }}));
    }}
  }});
  window.addEventListener("load", __notifyCrossOriginIframeIfAny);
}})();
"#
    )
}

/// Runs after the shim, for a page made for Lively Wallpaper: hands on settings, sound, the song
/// and pauses in the way such a page expects them (`docs/formats/lively.md`).
#[must_use]
pub fn build_lively_js(page: &LivelyPage) -> String {
    let properties: Vec<Value> = page
        .properties
        .iter()
        .map(|(name, kind)| match kind {
            LivelyKind::Plain => serde_json::json!([name, "plain"]),
            LivelyKind::Color => serde_json::json!([name, "color"]),
            LivelyKind::Index => serde_json::json!([name, "index"]),
            LivelyKind::File(folder) => serde_json::json!([name, "file", folder]),
        })
        .collect();
    LIVELY_JS
        .replace("__PROPERTIES__", &Value::Array(properties).to_string())
        .replace("__AUDIO__", &page.audio.to_string())
        .replace("__SONG__", &page.now_playing.to_string())
        .replace("__PAUSE__", &page.pause_events.to_string())
}

const LIVELY_JS: &str = r##"
;(function() {
  if (window.__frameLively) return;
  window.__frameLively = true;
  const order = __PROPERTIES__;

  function color(value) {
    const text = String(value);
    if (text.startsWith("#")) return text;
    const parts = text.trim().split(/[\s,]+/).map(Number);
    return "#" + [0, 1, 2].map(function(i) {
      const byte = Math.round(Math.min(1, Math.max(0, parts[i] || 0)) * 255);
      return byte.toString(16).padStart(2, "0");
    }).join("");
  }

  function given(kind, folder, value) {
    if (kind === "color") return color(value);
    if (kind === "index") return Number(value) || 0;
    if (kind === "file") return value ? folder + "/" + value : null;
    return value;
  }

  window.wallpaperPropertyListener = {
    applyUserProperties: function(changed) {
      if (typeof livelyPropertyListener !== "function") return;
      for (const [name, kind, folder] of order) {
        if (!Object.prototype.hasOwnProperty.call(changed, name)) continue;
        try {
          livelyPropertyListener(name, given(kind, folder, changed[name].value));
        } catch (err) {
          console.error("[frame-web] livelyPropertyListener error:", err);
        }
      }
    },
    setPaused: function(paused) {
      if (__PAUSE__ && typeof livelyWallpaperPlaybackChanged === "function") {
        livelyWallpaperPlaybackChanged(JSON.stringify({ IsPaused: paused }));
      }
    },
  };

  if (__AUDIO__) {
    // Ours is 64 bands for the left and 64 for the right; theirs 128 from low to high.
    const bands = new Array(128).fill(0);
    window.wallpaperRegisterAudioListener(function(both) {
      if (typeof livelyAudioListener !== "function") return;
      for (let i = 0; i < 64; i++) {
        const here = (both[i] + both[i + 64]) / 2;
        const next = i < 63 ? (both[i + 1] + both[i + 65]) / 2 : here;
        bands[i * 2] = here;
        bands[i * 2 + 1] = (here + next) / 2;
      }
      livelyAudioListener(bands);
    });
  }

  if (__SONG__) {
    let song = null;
    let cover = null;
    let playing = false;
    let waiting = 0;
    // Title, cover and state come one after the other.
    const tell = function() {
      clearTimeout(waiting);
      waiting = setTimeout(function() {
        if (typeof livelyCurrentTrack !== "function") return;
        const track = playing && song ? {
          Title: song.title, Artist: song.artist, Subtitle: song.subTitle,
          AlbumTitle: song.albumTitle, AlbumArtist: song.albumArtist, AlbumTrackCount: 0,
          TrackNumber: 0, PlaybackType: "Music",
          Genres: song.genres ? String(song.genres).split(/,\s*/) : [], Thumbnail: cover,
        } : null;
        livelyCurrentTrack(JSON.stringify(track));
      }, 60);
    };
    window.wallpaperRegisterMediaPropertiesListener(function(e) { song = e; tell(); });
    window.wallpaperRegisterMediaThumbnailListener(function(e) {
      cover = e.thumbnail ? String(e.thumbnail).replace(/^data:[^,]*,/, "") : null;
      tell();
    });
    window.wallpaperRegisterMediaPlaybackListener(function(e) {
      playing = e.state !== window.wallpaperMediaIntegration.PLAYBACK_STOPPED;
      tell();
    });
  }
})();
"##;

/// Coerces stringified `project.json` property defaults (e.g. `"value": "true"` for `type: "bool"`,
/// `"value": "150"` for `type: "slider"`) into the native JS JSON types expected by Wallpaper Engine
/// web wallpapers (`=== true`, numeric arithmetic).
fn coerce_project_property_value(prop_type: &str, value: &Value) -> Value {
    match prop_type.trim().to_ascii_lowercase().as_str() {
        "bool" => match value {
            Value::Bool(b) => Value::Bool(*b),
            Value::Null => Value::Bool(false),
            Value::Number(n) => Value::Bool(n.as_f64().is_some_and(|v| v != 0.0)),
            Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" | "on" => Value::Bool(true),
                "false" | "0" | "no" | "off" | "" => Value::Bool(false),
                _ => value.clone(),
            },
            _ => value.clone(),
        },
        "slider" => match value {
            Value::Number(_) => value.clone(),
            Value::Null => Value::from(0),
            Value::String(s) => s
                .trim()
                .parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
                .map_or_else(|| value.clone(), Value::Number),
            _ => value.clone(),
        },
        "file" | "directory" | "textinput" | "color" | "combo" => match value {
            Value::Null => Value::String(String::new()),
            _ => value.clone(),
        },
        _ => value.clone(),
    }
}

/// Converts a parsed [`WallpaperProject`]'s `properties` map into the JSON structure
/// expected by `window.wallpaperPropertyListener.applyUserProperties(props)`.
///
/// Matches Wallpaper Engine's runtime behavior:
/// - Omits display-only `"text"` headings/labels.
/// - Delivers unset `"file"` and `"directory"` properties as `{ "value": "" }` (empty string,
///   never `null` and never omitted) so wallpapers that initialize defaults to truthy placeholders
///   (e.g. `var custom = {};` in `884307090`) reset cleanly to falsy `""` and fall back to their
///   built-in default background instead of `file:///[object Object]` or `file:///null`.
#[must_use]
pub fn project_properties_to_js_map(project: &WallpaperProject) -> Map<String, Value> {
    let mut map = Map::new();
    for (key, prop) in project.all_properties() {
        let ptype = prop.property_type.trim().to_ascii_lowercase();
        if ptype == "text" {
            continue;
        }
        let coerced = coerce_project_property_value(&prop.property_type, &prop.value);
        let mut entry = Map::new();
        entry.insert("value".to_string(), coerced);
        if !prop.property_type.is_empty() {
            entry.insert(
                "type".to_string(),
                Value::String(prop.property_type.clone()),
            );
        }
        map.insert(key.clone(), Value::Object(entry));
    }
    map
}

/// Builds a JS call updating user properties (`applyUserProperties`).
pub fn build_apply_user_properties_js(props: &BTreeMap<String, Value>) -> Result<String> {
    let mut obj = Map::new();
    for (k, v) in props {
        let mut inner = Map::new();
        inner.insert("value".to_string(), v.clone());
        obj.insert(k.clone(), Value::Object(inner));
    }
    let json = serde_json::to_string(&Value::Object(obj))
        .map_err(|e| WebError::Serialization(e.to_string()))?;
    Ok(format!(
        "window.__frameBridge && window.__frameBridge.applyUserProperties({json});"
    ))
}

/// Builds a JS call updating general settings (`fps`, `language`).
pub fn build_apply_general_properties_js(fps: u32, language: &str) -> Result<String> {
    let payload = serde_json::json!({
        "fps": fps,
        "language": language,
    });
    let json =
        serde_json::to_string(&payload).map_err(|e| WebError::Serialization(e.to_string()))?;
    Ok(format!(
        "window.__frameBridge && window.__frameBridge.applyGeneralProperties({json});"
    ))
}

/// Builds a JS call notifying pause/resume (`setPaused`).
#[must_use]
pub fn build_set_paused_js(paused: bool) -> String {
    format!(
        "window.__frameBridge && window.__frameBridge.setPaused({});",
        if paused { "true" } else { "false" }
    )
}

/// Builds a JS call delivering 128 stereo FFT audio floats (`0..63` L, `64..127` R).
#[must_use]
pub fn build_audio_dispatch_js(samples: &[f32; 128]) -> String {
    let mut out = String::with_capacity(128 * 7 + 64);
    out.push_str("window.__frameBridge && window.__frameBridge.dispatchAudio([");
    for (i, &v) in samples.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let clamped = if v.is_finite() { v.max(0.0) } else { 0.0 };
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{clamped:.4}");
    }
    out.push_str("]);");
    out
}

/// Builds a JS call delivering a `MediaPropertiesEvent`.
pub fn build_media_properties_js(ev: &MediaPropertiesEvent) -> Result<String> {
    let payload = serde_json::json!({
        "title": ev.title,
        "artist": ev.artist,
        "subTitle": ev.sub_title,
        "albumTitle": ev.album_title,
        "albumArtist": ev.album_artist,
        "genres": ev.genres,
        "contentType": ev.content_type,
    });
    let json =
        serde_json::to_string(&payload).map_err(|e| WebError::Serialization(e.to_string()))?;
    Ok(format!(
        "window.__frameBridge && window.__frameBridge.dispatchMediaProperties({json});"
    ))
}

/// Builds a JS call delivering a `MediaThumbnailEvent`.
pub fn build_media_thumbnail_js(ev: &MediaThumbnailEvent) -> Result<String> {
    let payload = serde_json::json!({
        "thumbnail": ev.thumbnail,
        "primaryColor": ev.primary_color,
        "secondaryColor": ev.secondary_color,
        "tertiaryColor": ev.tertiary_color,
        "textColor": ev.text_color,
        "highContrastColor": ev.high_contrast_color,
    });
    let json =
        serde_json::to_string(&payload).map_err(|e| WebError::Serialization(e.to_string()))?;
    Ok(format!(
        "window.__frameBridge && window.__frameBridge.dispatchMediaThumbnail({json});"
    ))
}

/// Builds a JS call resolving a `wallpaperRequestRandomFileForProperty` request.
pub fn build_resolve_random_file_js(
    req_id: u64,
    property_name: &str,
    file_path: &str,
) -> Result<String> {
    let prop_json =
        serde_json::to_string(property_name).map_err(|e| WebError::Serialization(e.to_string()))?;
    let path_json =
        serde_json::to_string(file_path).map_err(|e| WebError::Serialization(e.to_string()))?;
    Ok(format!(
        "window.__frameBridge && window.__frameBridge.resolveRandomFile({req_id}, {prop_json}, {path_json});"
    ))
}

/// Builds a JS call notifying directory additions/changes (`fetchall` mode).
pub fn build_directory_files_js(
    property_name: &str,
    files: &[String],
    removed: bool,
) -> Result<String> {
    let prop_json =
        serde_json::to_string(property_name).map_err(|e| WebError::Serialization(e.to_string()))?;
    let files_json =
        serde_json::to_string(files).map_err(|e| WebError::Serialization(e.to_string()))?;
    let fn_name = if removed {
        "directoryFilesRemoved"
    } else {
        "directoryFilesAddedOrChanged"
    };
    Ok(format!(
        "window.__frameBridge && window.__frameBridge.{fn_name}({prop_json}, {files_json});"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_we_api_preload_and_dispatch_scripts() {
        let shim = build_preload_shim_js(r#"{"speed":{"value":2}}"#, r#"{"fps":30}"#);
        assert!(shim.contains("wallpaperRegisterAudioListener"));
        assert!(shim.contains("wallpaperRegisterMediaPropertiesListener"));
        assert!(shim.contains("wallpaperRegisterMediaTimelineListener"));
        assert!(shim.contains("lastMediaProperties"));
        assert!(shim.contains("lastMediaTimeline"));
        assert!(shim.contains("listenerRegistered"));
        assert!(shim.contains("wallpaperRequestRandomFileForProperty"));
        assert!(shim.contains("PLAYBACK_PLAYING: 1"));
        assert!(shim.contains(r#"Object.defineProperty(window, "wallpaperPropertyListener""#));
        assert!(shim.contains("hasMouseMoveListener"));
        assert!(shim.contains("hasMouseButtonListener"));
        assert!(shim.contains("__nativeDpr"));
        assert!(shim.contains("dispatchMouseButton"));
        assert!(shim.contains("pointermove"));
        assert!(shim.contains("pointerdown"));
        assert!(shim.contains("pointerup"));
        assert!(shim.contains("hasCrossOriginIframe"));
        assert!(shim.contains("crossOriginIframe"));
        // Events must reach what is under the cursor, not whatever registered a listener last.
        assert!(shim.contains("elementFromPoint"));
        // Also inside the frames of the page, and "ready" waits for the size of its pictures.
        assert!(shim.contains("contentDocument.elementFromPoint"));
        assert!(shim.contains("naturalWidth"));

        let samples = [0.25f32; 128];
        let audio_js = build_audio_dispatch_js(&samples);
        assert!(
            audio_js
                .starts_with("window.__frameBridge && window.__frameBridge.dispatchAudio([0.2500,")
        );
        assert!(audio_js.ends_with("0.2500]);"));

        let pause_js = build_set_paused_js(true);
        assert!(pause_js.contains("setPaused(true)"));

        let scaled = build_preload_shim_js_with_options("{}", r#"{"fps":30}"#, 0.75, true);
        assert!(scaled.contains("const __frameRenderScale = 0.7500;"));
        assert!(scaled.contains(r#"powerPreference: "low-power""#));
        assert!(scaled.contains("state.pauseIntervals"));
        assert!(scaled.contains("visibilitychange"));
        assert!(scaled.contains("__frameAudioContexts"));
    }

    #[test]
    fn a_lively_page_gets_only_what_it_asks_for() {
        let page = LivelyPage {
            properties: vec![
                ("tint".into(), LivelyKind::Color),
                ("img".into(), LivelyKind::File("textures".into())),
            ],
            audio: true,
            ..LivelyPage::default()
        };
        let js = build_lively_js(&page);
        assert!(js.contains(r#"[["tint","color"],["img","file","textures"]]"#));
        assert!(js.contains("if (true) {") && js.contains("if (false) {"));
        assert!(!js.contains("__AUDIO__") && !js.contains("__PROPERTIES__"));
    }

    #[test]
    fn converts_project_json_properties_to_we_listener_shape() {
        let proj = WallpaperProject::parse_str(
            r#"{
                "title": "Clock",
                "type": "web",
                "file": "index.html",
                "general": {
                    "properties": {
                        "clock_color": { "type": "color", "value": "1 0.5 0" },
                        "show_seconds": { "type": "bool", "value": true },
                        "logorings": { "type": "bool", "value": "true" },
                        "showbottom": { "type": "slider", "value": "150" },
                        "section_header": { "type": "text", "value": "Settings" },
                        "customdirectory": { "type": "directory", "value": null },
                        "customimage": { "type": "file", "value": "" },
                        "set_image": { "type": "file", "value": "C:\\bg.png" }
                    }
                }
            }"#,
        )
        .unwrap();

        let map = project_properties_to_js_map(&proj);
        assert_eq!(map["show_seconds"]["value"], Value::Bool(true));
        assert_eq!(map["logorings"]["value"], Value::Bool(true));
        assert_eq!(map["showbottom"]["value"].as_f64(), Some(150.0));
        assert_eq!(map["clock_color"]["value"], Value::String("1 0.5 0".into()));
        assert!(!map.contains_key("section_header"));
        assert_eq!(
            map["customdirectory"]["value"],
            Value::String(String::new())
        );
        assert_eq!(map["customimage"]["value"], Value::String(String::new()));
        assert_eq!(
            map["set_image"]["value"],
            Value::String(r"C:\bg.png".into())
        );
    }
}
