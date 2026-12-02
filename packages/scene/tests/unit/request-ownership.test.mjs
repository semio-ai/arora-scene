import assert from "node:assert/strict";
import { test } from "node:test";
import { LoadError, start, wasLoadRetired } from "../../src/load.ts";
import { RobotRequests } from "../../src/robot-requests.ts";

const bytes = new Uint8Array([1, 2, 3]);
const robot = key => ({ key, glb: bytes });
const loaded = (instance, key) => ({
  type: "loaded", instance, key, joints: [], elements: [], screens: [], issues: [],
});
const failed = (instance, key, reason = "failed", error = "bad model") => ({
  type: "loadFailed", instance, key, reason, error, issues: [],
});
const flush = async () => { await Promise.resolve(); await Promise.resolve(); await Promise.resolve(); };

async function scene(t, loadError) {
  for (const [key, value] of Object.entries({ navigator: {}, CSS: { escape: value => value } })) {
    const previous = Object.getOwnPropertyDescriptor(globalThis, key);
    Object.defineProperty(globalThis, key, { configurable: true, value });
    t.after(() => previous ? Object.defineProperty(globalThis, key, previous) : delete globalThis[key]);
  }
  const calls = [], errors = [], events = [];
  let emit = () => {};
  const wasm = {
    default: async () => {},
    set_event_handler: handler => { emit = handler; },
    mount: () => emit({ type: "sceneReady", backend: "webgl2", adapter: "test", software: false, detail: "full" }),
    load: (id, glb, options) => {
      calls.push(["load", id, JSON.parse(options).key]);
      if (loadError) throw loadError;
    },
    unload: id => calls.push(["unload", id]),
    load_face: id => calls.push(["loadFace", id]),
    unload_face: id => calls.push(["unloadFace", id]),
  };
  const canvas = { id: "semio-scene", addEventListener() {} };
  const handle = await start(canvas, { backend: "webgl2" }, () => canvas, async () => wasm);
  handle.onEvent(event => events.push(event));
  const requests = new RobotRequests(wasLoadRetired);
  let owns = true;
  const sync = robots => requests.sync(handle, robots, () => owns, error => errors.push(error));
  return { handle, requests, sync, errors, events, calls, emit: event => emit(event),
    setOwner(value) { owns = value; } };
}

test("removing a pending robot rejects its promise without a wrapper model error", async t => {
  const s = await scene(t);
  s.sync({ model: robot("a") });
  const pending = s.handle.load("model", bytes, { key: "a" });
  const rejected = assert.rejects(pending, /instance was unloaded/);
  s.sync({});
  await rejected; await flush();
  s.emit(failed("model", "a", "unloaded"));
  await flush();
  assert.deepEqual(s.errors, []);
  assert.equal(s.events.at(-1).type, "loadFailed", "public outcomes remain visible");
  assert.equal(s.handle.loading.size, 0);
  assert.equal(s.handle.robots.size, 0);
});

test("a successful replacement retires only its former request callback", async t => {
  const s = await scene(t);
  s.sync({ model: robot("a") });
  const old = assert.rejects(s.handle.load("model", bytes, { key: "a" }), /replaced/);
  s.sync({ model: robot("b") });
  const next = s.handle.load("model", bytes, { key: "b" });
  s.emit(failed("model", "a", "replaced", "replaced"));
  await old;
  s.emit(loaded("model", "b"));
  await next; await flush();
  assert.deepEqual(s.errors, []);
  assert.equal(s.handle.robots.get("model").key, "b");
  assert.deepEqual(s.calls, [["load", "model", "a"], ["load", "model", "b"]]);
});

test("unload then reload with the same key retains the new request's real failure", async t => {
  const s = await scene(t);
  const sameModel = robot("same");
  const wanted = { model: sameModel };
  s.sync(wanted);
  const old = assert.rejects(s.handle.load("model", bytes, { key: "same" }), /instance was unloaded/);
  s.sync({});
  s.sync(wanted);
  const current = assert.rejects(s.handle.load("model", bytes, { key: "same" }), LoadError);
  await old;
  s.emit(failed("model", "same", "unloaded", "late retired outcome"));
  await flush(); assert.deepEqual(s.errors, []);
  s.emit(failed("model", "same", "failed", "its instance was unloaded"));
  await current; await flush();
  assert.equal(s.errors.length, 1);
  assert.ok(s.errors[0] instanceof LoadError);
  assert.equal(s.errors[0].message, "its instance was unloaded", "errors are not matched by text");
});

test("retiring one ID does not silence a genuine failure from another ID", async t => {
  const s = await scene(t);
  s.sync({ removed: robot("a"), kept: robot("b") });
  const old = assert.rejects(s.handle.load("removed", bytes, { key: "a" }), /instance was unloaded/);
  const current = assert.rejects(s.handle.load("kept", bytes, { key: "b" }), LoadError);
  s.sync({ kept: robot("b") });
  s.emit(failed("kept", "b", "failed", "current model failed"));
  await current; await old; await flush();
  assert.equal(s.errors.length, 1);
  assert.equal(s.errors[0].message, "current model failed");
  s.emit(failed("removed", "a", "unloaded"));
  await flush(); assert.equal(s.errors.length, 1);
});

test("a failed current replacement reports once, keeps the shown model and does not retry", async t => {
  const s = await scene(t);
  s.sync({ model: robot("shown") });
  const shown = s.handle.load("model", bytes, { key: "shown" });
  s.emit(loaded("model", "shown")); await shown;
  s.sync({ model: robot("replacement") });
  const next = assert.rejects(s.handle.load("model", bytes, { key: "replacement" }), LoadError);
  s.emit(failed("model", "replacement", "failed", "invalid replacement"));
  await next; await flush();
  assert.equal(s.errors.length, 1);
  assert.equal(s.handle.robots.get("model").key, "shown");
  s.sync({ model: robot("replacement") }); await flush();
  assert.equal(s.calls.filter(call => call[0] === "load").length, 2);
});

test("retiring a wrapper then rejoining the same pending load reports only for its new owner", async t => {
  const s = await scene(t);
  const oldErrors = [], newErrors = [];
  const wanted = { model: robot("a") };
  s.requests.sync(s.handle, wanted, () => true, error => oldErrors.push(error));
  s.requests.retire();
  s.requests.sync(s.handle, wanted, () => true, error => newErrors.push(error));
  const current = assert.rejects(s.handle.load("model", bytes, { key: "a" }), LoadError);
  s.emit(failed("model", "a"));
  await current; await flush();
  assert.deepEqual(oldErrors, []);
  assert.equal(newErrors.length, 1);
  assert.ok(newErrors[0] instanceof LoadError);
  assert.equal(s.calls.filter(call => call[0] === "load").length, 1, "same pending key still joins");
});

test("a wrapper that lost the canvas does not report its former pending request", async t => {
  const s = await scene(t);
  s.sync({ model: robot("a") });
  const pending = assert.rejects(s.handle.load("model", bytes, { key: "a" }), LoadError);
  s.setOwner(false);
  s.emit(failed("model", "a"));
  await pending; await flush();
  assert.deepEqual(s.errors, []);
});

test("a current robot namespace refusal still reports and leaves the face queue intact", async t => {
  const s = await scene(t);
  const face = s.handle.loadFace("shared", bytes);
  s.sync({ shared: robot("robot") }); await flush();
  assert.equal(s.errors.length, 1);
  assert.match(s.errors[0].message, /already names a face/);
  s.emit({ type: "faceLoaded", face: "shared", animatables: [] });
  await face;
  assert.deepEqual(s.calls, [["loadFace", "shared"]]);
});

test("a synchronous current GLB refusal reaches onError unchanged", async t => {
  const failure = new Error("decode refused");
  const s = await scene(t, failure);
  s.sync({ model: robot("a") }); await flush();
  assert.deepEqual(s.errors, [failure]);
});

test("a genuine current rejection still reaches console.error without onError", async t => {
  const s = await scene(t);
  const logged = [];
  t.mock.method(console, "error", error => logged.push(error));
  s.requests.sync(s.handle, { model: robot("a") }, () => true);
  const pending = assert.rejects(s.handle.load("model", bytes, { key: "a" }), LoadError);
  s.emit(failed("model", "a", "failed", "visible failure"));
  await pending; await flush();
  assert.equal(logged.length, 1);
  assert.equal(logged[0].message, "visible failure");
});


test("an intentional direct handle unload also retires its wrapper callback", async t => {
  const s = await scene(t);
  s.sync({ model: robot("a") });
  const pending = assert.rejects(s.handle.load("model", bytes, { key: "a" }), /instance was unloaded/);
  s.handle.unload("model");
  await pending; await flush();
  s.emit(failed("model", "a", "unloaded"));
  await flush();
  assert.deepEqual(s.errors, []);
  assert.equal(s.events.at(-1).reason, "unloaded");
});

test("an intentional direct handle replacement keeps both promise outcomes visible", async t => {
  const s = await scene(t);
  s.sync({ model: robot("a") });
  const old = assert.rejects(s.handle.load("model", bytes, { key: "a" }), /replaced/);
  const next = assert.rejects(s.handle.load("model", bytes, { key: "b" }), LoadError);
  s.emit(failed("model", "a", "replaced", "replaced"));
  await old; await flush();
  assert.deepEqual(s.errors, []);
  s.emit(failed("model", "b", "failed", "imperative current failure"));
  await next; await flush();
  assert.equal(s.events.at(-1).error, "imperative current failure");
  assert.deepEqual(s.errors, [], "the wrapper does not own the imperative replacement");
});


test("an unrecognised current failure reason is not treated as intentional retirement", async t => {
  const s = await scene(t);
  s.sync({ model: robot("a") });
  const pending = assert.rejects(s.handle.load("model", bytes, { key: "a" }), /unknown failure/);
  s.emit(failed("model", "a", "unexpected", "unknown failure"));
  await pending; await flush();
  assert.equal(s.errors.length, 1);
  assert.equal(s.errors[0].message, "unknown failure");
});
