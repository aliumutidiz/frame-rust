// The companion Rust test supplies the actual generated preload on stdin.
"use strict";
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { Script, createContext } = require("node:vm");
const preload = new Script(readFileSync(0, "utf8"));

// A native rAF fires on the next display tick, a timeout on its own clock.
// The wallpaper only has access to the shimmed APIs after preload executes.
function display(hz, fps, { coarseTimestamps = false, timerLag = 0 } = {}) {
  let now = 0, nextId = 0, paints = 0;
  const tick = 1000 / hz;
  const events = new Map();
  const post = (due, cb) => {
    events.set(++nextId, { due, cb });
    return nextId;
  };
  const win = {
    document: { addEventListener() {}, getElementById() {}, querySelectorAll: () => [], dispatchEvent() {} },
    EventTarget: class { addEventListener() {} }, Event: class {}, navigator: {}, addEventListener() {},
    performance: { now: () => now },
    requestAnimationFrame: cb => {
      const ts = (Math.floor(now / tick + 1e-9) + 1) * tick;
      return post(ts + (coarseTimestamps ? 0.6 : 0), () => {
        paints++;
        cb(coarseTimestamps ? Math.floor(ts) : ts);
      });
    },
    cancelAnimationFrame: id => events.delete(id),
    setTimeout: (cb, ms) => post(now + Math.max(1, Math.floor(ms)) + timerLag, cb),
    clearTimeout: id => events.delete(id),
  };
  win.window = win;
  preload.runInContext(createContext(win));
  const bridge = win.__frameBridge;
  bridge.applyGeneralProperties({ fps });
  function advance(end) {
    let deliveries = 0;
    while (events.size) {
      assert.ok(++deliveries < 100000, "virtual clock is spinning");
      const [id, event] = [...events.entries()].reduce((a, b) => a[1].due <= b[1].due ? a : b);
      if (event.due > end + 1e-7) break;
      now = event.due;
      events.delete(id);
      event.cb(now);
    }
    now = end;
  }
  return { win, bridge, advance, get paints() { return paints; }, get pending() { return events.size; } };
}

function animate(d) {
  const times = [];
  let id;
  function frame(ts) {
    times.push(ts);
    id = d.win.requestAnimationFrame(frame);
  }
  id = d.win.requestAnimationFrame(frame);
  return { times, stop: () => d.win.cancelAnimationFrame(id) };
}

// Include targets below 10, nondivisors, the previous 120-FPS bypass and above-refresh settings.
for (const hz of [60, 120, 144, 165, 240]) {
  for (const fps of [1, 15, 24, 30, 60, 119, 120, 144, 240]) {
    const d = display(hz, fps), loop = animate(d), rate = Math.min(hz, fps);
    d.advance(10500);
    const times = loop.times.filter(ts => ts >= 500 && ts < 10500);
    assert.ok(Math.abs(times.length - rate * 10) <= 2, hz + "Hz / " + fps + " FPS: count " + times.length);
    // Non-integral ratios must alternate display ticks, not accumulate rounding drift.
    for (let i = 1; i < times.length; i++) {
      assert.ok(times[i] > times[i - 1]);
      assert.ok(Math.abs((times[i] - times[0]) * rate / 1000 - i) <= 2, "phase drift at " + hz + "/" + fps);
    }
    if (fps === 1) assert.ok(d.paints < 40, "low FPS must not poll every vsync");
    loop.stop();
    assert.equal(d.pending, 0, "no native work after cancelling the last callback");
  }
}

// Some webviews expose integer-millisecond frame timestamps. Also simulate a
// consistently late platform timer, after giving the timing correction time to settle.
for (const [hz, fps, timerLag] of [[120, 120, 0], [240, 240, 0], [144, 30, 12]]) {
  const d = display(hz, fps, { coarseTimestamps: true, timerLag }), loop = animate(d);
  d.advance(20000);
  const times = loop.times.filter(ts => ts >= 10000 && ts < 20000);
  assert.ok(Math.abs(times.length - fps * 10) <= 2, hz + "Hz / " + fps + " FPS with coarse clock: count " + times.length);
  // A steady timer delay must not leave the settled cadence a refresh or more behind its deadline.
  if (timerLag) for (let i = 0; i < loop.times.length; i++) {
    if (loop.times[i] < 10000) continue;
    assert.ok(Math.abs(loop.times[i] - loop.times[0] - i * 1000 / fps) <= 1000 / hz + 1);
  }
  loop.stop();
  assert.equal(d.pending, 0);
}

// Callbacks retain native invocation semantics even if they define their own .call.
{
  const d = display(144, 30);
  let receiver = null, seen = 0;
  function callback() { receiver = this; seen++; }
  callback.call = null;
  d.win.requestAnimationFrame(callback);
  d.advance(100);
  assert.equal(seen, 1);
  assert.equal(receiver, undefined);
  assert.equal(d.pending, 0);
}

// Both live changes must invalidate a pending timer, without discarding callbacks.
{
  const d = display(144, 1), loop = animate(d);
  d.advance(1200);
  const before = loop.times.length;
  d.bridge.applyGeneralProperties({ fps: 120 });
  d.advance(1300);
  const fast = loop.times.length;
  assert.ok(fast - before >= 10, "still waiting for the old 1 FPS deadline");
  d.bridge.applyGeneralProperties({ fps: 1 });
  d.advance(2050);
  assert.ok(loop.times.length - fast <= 1, "old fast pump still active");
  loop.stop();
  assert.equal(d.pending, 0);
}

// Keep native batch timestamps and cancellation semantics, also across pause/resume.
{
  const d = display(144, 30), frames = [], raf = cb => d.win.requestAnimationFrame(cb);
  let cancelled;
  raf(ts => {
    frames.push(["first", ts]);
    d.win.cancelAnimationFrame(cancelled);
    d.bridge.setPaused(true);
    raf(t => frames.push(["reentrant", t]));
  });
  cancelled = raf(ts => frames.push(["cancelled", ts]));
  raf(ts => frames.push(["sibling", ts]));
  d.advance(1000);
  assert.deepEqual(frames.map(e => e[0]), ["first"]);
  assert.equal(d.pending, 0, "paused with pending wallpaper callbacks");
  d.bridge.setPaused(false);
  d.advance(1100);
  assert.deepEqual(frames.map(e => e[0]), ["first", "sibling", "reentrant"]);
  assert.ok(frames[1][1] > frames[0][1]);
  assert.equal(frames[1][1], frames[2][1]);
  assert.equal(d.pending, 0, "no native work when the wallpaper is idle");
}
