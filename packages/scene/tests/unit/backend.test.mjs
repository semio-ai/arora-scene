import assert from "node:assert/strict";
import { test } from "node:test";
import { chooseBackend, start } from "../../src/load.ts";

class Canvas {
  id = "semio-scene";
  style = { cssText: "" };
  addEventListener() {}
}

function browser(t, gpu, renderer = "ANGLE (SwiftShader)") {
  const values = {
    navigator: gpu === undefined ? {} : { gpu },
    CSS: { escape: (value) => value },
    document: {
      createElement: () => ({
        getContext: () => ({
          getExtension: (name) => name === "WEBGL_debug_renderer_info"
            ? { UNMASKED_RENDERER_WEBGL: 1 } : { loseContext() {} },
          getParameter: () => renderer,
        }),
      }),
    },
  };
  for (const [key, value] of Object.entries(values)) {
    const original = Object.getOwnPropertyDescriptor(globalThis, key);
    Object.defineProperty(globalThis, key, { configurable: true, value });
    t.after(() => original
      ? Object.defineProperty(globalThis, key, original)
      : delete globalThis[key]);
  }
}

const hardware = () => ({ requestAdapter: async () => ({ info: { description: "Hardware GPU" } }) });
const ready = (backend, fields = {}) => ({
  type: "sceneReady", backend, adapter: "Actual renderer", software: false, detail: "full", ...fields,
});

function module(backend, behavior = (emit) => emit(ready(backend))) {
  let handler = () => {};
  let mounted;
  const didMount = new Promise((resolve) => { mounted = resolve; });
  return {
    didMount,
    emit: (event) => handler(event),
    default: async () => {},
    mount: () => { mounted(); behavior((event) => handler(event)); },
    set_event_handler: (next) => { handler = next; },
  };
}

function replacement(log) {
  return (previous) => {
    const next = new Canvas();
    log.push({ previous, next });
    return next;
  };
}

test("hardware WebGPU is preferred", async (t) => {
  browser(t, hardware());
  assert.equal(await chooseBackend(), "webgpu");
});

test("software WebGPU names and fallback adapters choose WebGL 2", async (t) => {
  const adapter = { info: { description: "Google SwiftShader" } };
  browser(t, { requestAdapter: async () => adapter });
  assert.equal(await chooseBackend(), "webgl2");
  adapter.info.description = "Unreported fallback";
  adapter.isFallbackAdapter = true;
  assert.equal(await chooseBackend(), "webgl2");
  adapter.isFallbackAdapter = false;
  adapter.info.isFallbackAdapter = true;
  assert.equal(await chooseBackend(), "webgl2");
});

test("an explicit WebGPU override remains available for a software adapter", async (t) => {
  browser(t, { requestAdapter: async () => ({ info: { description: "SwiftShader" } }) });
  const tried = [];
  const handle = await start(new Canvas(), { backend: "webgpu" }, replacement([]), async (backend) => {
    tried.push(backend);
    return module(backend);
  });
  assert.deepEqual(tried, ["webgpu"]);
  const events = [];
  handle.onEvent((event) => events.push(event));
  assert.equal(events[0].software, true);
  assert.equal(events[0].detail, "full", "readiness reports the renderer's effective detail");
});

test("missing, empty and throwing WebGPU probes choose WebGL 2", async (t) => {
  browser(t, undefined);
  assert.equal(await chooseBackend(), "webgl2");
  globalThis.navigator.gpu = { requestAdapter: async () => null };
  assert.equal(await chooseBackend(), "webgl2");
  globalThis.navigator.gpu.requestAdapter = async () => { throw new Error("probe refused"); };
  assert.equal(await chooseBackend(), "webgl2");
});

test("a silent adapter probe is bounded too", async (t) => {
  browser(t, { requestAdapter: () => new Promise(() => {}) });
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const choosing = chooseBackend();
  t.mock.timers.tick(15_000);
  assert.equal(await choosing, "webgl2");
});

test("startup waits for sceneReady, then replays confirmed renderer state", async (t) => {
  browser(t, hardware());
  const wasm = module("webgpu", () => {});
  let settled = false;
  const starting = start(new Canvas(), {}, replacement([]), async () => wasm)
    .then((handle) => { settled = true; return handle; });
  await wasm.didMount;
  wasm.emit({ type: "overlay", pointer: null });
  await Promise.resolve();
  assert.equal(settled, false);
  wasm.emit(ready("webgpu", { adapter: "Real GPU", detail: "reduced" }));
  const handle = await starting;
  const events = [];
  handle.onEvent((event) => events.push(event));
  assert.deepEqual(events, [ready("webgpu", { adapter: "Real GPU", detail: "reduced" })]);
  assert.equal(handle.backend, "webgpu");
});

test("a throwing WebGPU mount falls back on a fresh canvas", async (t) => {
  browser(t, hardware());
  const initial = new Canvas();
  const replacements = [];
  const tried = [];
  const failed = module("webgpu", () => { throw new Error("GPU startup failed"); });
  const fallback = module("webgl2", (emit) => emit(ready("webgl2", { adapter: "", software: true })));
  const handle = await start(initial, {}, replacement(replacements), async (backend) => {
    tried.push(backend);
    return backend === "webgpu" ? failed : fallback;
  });
  assert.deepEqual(tried, ["webgpu", "webgl2"]);
  assert.equal(replacements.length, 1);
  assert.equal(replacements[0].previous, initial);
  assert.equal(handle.canvas, replacements[0].next);
  assert.notEqual(handle.canvas, initial);
  assert.equal(handle.canvas.id, "semio-scene");
  const events = [];
  handle.onEvent((event) => events.push(event));
  assert.equal(events[0].adapter, "ANGLE (SwiftShader)");
  assert.equal(events[0].software, true);
  assert.match(events[0].fellBack, /GPU startup failed/);
  failed.emit(ready("webgpu"));
  assert.equal(events.length, 1, "late abandoned-backend events are ignored");
});

test("a renderer that confirms software WebGPU also falls back", async (t) => {
  browser(t, hardware());
  const tried = [];
  const handle = await start(new Canvas(), {}, replacement([]), async (backend) => {
    tried.push(backend);
    return module(backend, (emit) => emit(ready(backend, { software: backend === "webgpu" })));
  });
  assert.deepEqual(tried, ["webgpu", "webgl2"]);
  assert.equal(handle.backend, "webgl2");
});

test("silent WebGPU falls back after 15 s without resolving early", async (t) => {
  browser(t, hardware());
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const silent = module("webgpu", () => {});
  const fallback = module("webgl2");
  const replacements = [];
  const starting = start(new Canvas(), {}, replacement(replacements), async (backend) =>
    backend === "webgpu" ? silent : fallback);
  await silent.didMount;
  t.mock.timers.tick(14_999);
  assert.equal(replacements.length, 0);
  t.mock.timers.tick(1);
  const handle = await starting;
  assert.equal(handle.backend, "webgl2");
  assert.equal(replacements.length, 1);
  const events = [];
  handle.onEvent((event) => events.push(event));
  assert.match(events[0].fellBack, /no sceneReady within 15 s/);
});

test("startup rejects when both backend mounts fail", async (t) => {
  browser(t, hardware());
  await assert.rejects(
    start(new Canvas(), {}, replacement([]), async (backend) => module(backend, () => {
      throw new Error(`${backend} failed`);
    })),
    (error) => error instanceof AggregateError && error.errors.length === 2,
  );
});

test("silent WebGL 2 also rejects after the startup deadline", async (t) => {
  browser(t, undefined);
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const silent = module("webgl2", () => {});
  const starting = start(new Canvas(), {}, replacement([]), async () => silent);
  const rejected = assert.rejects(starting, /webgl2 sent no sceneReady within 15 s/);
  await silent.didMount;
  t.mock.timers.tick(15_000);
  await rejected;
});

test("winit's control-flow exception is accepted only after readiness", async (t) => {
  browser(t, hardware());
  const wasm = module("webgpu", (emit) => {
    emit(ready("webgpu"));
    throw new Error("Using exceptions for control flow");
  });
  assert.equal((await start(new Canvas(), {}, replacement([]), async () => wasm)).backend, "webgpu");
});

// Detail is fixed by the renderer. The browser passes its observed fallback
// flag and preserves a request, but never fabricates an effective level.
for (const detail of [undefined, "full", "reduced"]) {
  test(`detail ${detail ?? "automatic"} preserves the request and actual readiness`, async (t) => {
    browser(t, undefined);
    let mounted;
    const actual = detail ?? "reduced";
    const wasm = module("webgl2", (emit) => emit(ready("webgl2", { software: true, detail: actual })));
    const mount = wasm.mount;
    wasm.mount = (canvas, json) => { mounted = JSON.parse(json); mount(canvas, json); };
    const handle = await start(new Canvas(), detail ? { detail } : {}, replacement([]), async () => wasm);
    assert.equal(mounted.detail, detail);
    assert.equal(mounted.softwareAdapter, true);
    assert.equal(mounted.scaleFactor, undefined);
    const events = [];
    handle.onEvent((event) => events.push(event));
    assert.equal(events[0].software, true);
    assert.equal(events[0].detail, actual);
  });
}

test("detail stays an actual renderer report when a probe gives no adapter name", async (t) => {
  browser(t, hardware(), "");
  const wasm = module("webgpu", (emit) => emit(ready("webgpu", { detail: "reduced" })));
  const handle = await start(new Canvas(), { detail: "full" }, replacement([]), async () => wasm);
  const events = [];
  handle.onEvent((event) => events.push(event));
  assert.equal(events[0].detail, "reduced");
});

test("a renderer stop is replayed to a later handler until a rebuild arrives", async (t) => {
  browser(t, hardware());
  const wasm = module("webgpu");
  let recovered = 0;
  wasm.recover_renderer = () => { recovered += 1; };
  const handle = await start(new Canvas(), {}, replacement([]), async () => wasm);
  const lost = { type: "rendererLost", reason: "deviceLost", message: "destroyed" };
  wasm.emit(lost);

  const during = [];
  handle.onEvent((event) => during.push(event));
  assert.deepEqual(during, [ready("webgpu"), lost]);

  handle.recoverRenderer();
  assert.equal(recovered, 1);
  wasm.emit({ type: "rendererRestored", backend: "webgpu", adapter: "Real GPU" });

  const after = [];
  handle.onEvent((event) => after.push(event));
  assert.deepEqual(after, [ready("webgpu")]);
});
