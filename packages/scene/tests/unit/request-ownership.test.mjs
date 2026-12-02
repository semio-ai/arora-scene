import assert from "node:assert/strict";
import { test } from "node:test";
import { LoadError, start, wasLoadRetired, wasLoadRefused } from "../../src/load.ts";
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
      if (typeof loadError === "function") loadError(id, glb, JSON.parse(options));
      else if (loadError) throw loadError;
    },
    unload: id => calls.push(["unload", id]),
    load_face: id => calls.push(["loadFace", id]),
    unload_face: id => calls.push(["unloadFace", id]),
  };
  const canvas = { id: "semio-scene", addEventListener() {} };
  const handle = await start(canvas, { backend: "webgl2" }, () => canvas, async () => wasm);
  handle.onEvent(event => events.push(event));
  const loads = [];
  const load = handle.load.bind(handle);
  handle.load = (...args) => {
    const pending = load(...args);
    loads.push({ id: args[0], glb: args[1], key: args[2]?.key, pending });
    return pending;
  };
  const requests = new RobotRequests(wasLoadRetired, wasLoadRefused);
  let owns = true;
  const sync = robots => requests.sync(handle, robots, () => owns,
    error => errors.push(error), event => events.push(event));
  return { handle, requests, sync, errors, events, calls, loads, emit: event => emit(event),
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


// Structurally complete GLBs with an application-extension material field.
// The renderer boundary models its immediate typed-reader refusal; no GPU runs.
function modelGlb(material) {
  const text = JSON.stringify({
    asset: { version: "2.0" }, extensionsUsed: ["RobotData"], scene: 0,
    scenes: [{ nodes: [0] }],
    nodes: [{ name: "root", extensions: { RobotData: {
      id: "root", name: "Root", root: true, material, features: {},
    } } }],
  });
  const json = new TextEncoder().encode(text.padEnd(Math.ceil(text.length / 4) * 4, " "));
  const bytes = new Uint8Array(20 + json.length);
  const view = new DataView(bytes.buffer);
  view.setUint32(0, 0x46546c67, true);
  view.setUint32(4, 2, true);
  view.setUint32(8, bytes.length, true);
  view.setUint32(12, json.length, true);
  view.setUint32(16, 0x4e4f534a, true);
  bytes.set(json, 20);
  return bytes;
}

test("an early malformed GLB refusal reports its exact key/issues and a valid peer can settle", async t => {
  const bad = modelGlb(17), good = modelGlb("basic"), issues = [];
  const refusal = Object.assign(new Error("invalid material: expected a string"), { issues });
  const s = await scene(t, (id, glb) => {
    if (id === "bad") {
      assert.equal(glb, bad);
      assert.equal(JSON.parse(new TextDecoder().decode(glb.subarray(20))).nodes[0].extensions.RobotData.material, 17);
      throw refusal;
    }
    assert.equal(glb, good);
  });
  s.sync({ bad: { key: "bad-model", glb: bad }, peer: { key: "peer-model", glb: good } });
  const error = await s.loads[0].pending.catch(error => error);
  s.emit(loaded("peer", "peer-model"));
  await s.loads[1].pending; await flush();
  const failures = s.events.filter(event => event.type === "loadFailed");
  assert.equal(failures.length, 1);
  assert.deepEqual({ ...failures[0], issues: null }, {
    type: "loadFailed", instance: "bad", key: "bad-model", reason: "failed",
    error: error.message, issues: null,
  });
  assert.ok(error instanceof LoadError);
  assert.equal(failures[0].issues, issues);
  assert.equal(error.issues, issues);
  assert.deepEqual(s.errors, [error], "the original public rejection object reaches onError");
  assert.equal(s.handle.loading.size, 0);
  assert.equal(s.handle.robots.get("peer").key, "peer-model");
  assert.deepEqual(s.events.filter(event => ["loaded", "loadFailed"].includes(event.type))
    .map(event => [event.instance, event.key, event.type]).sort(), [
      ["bad", "bad-model", "loadFailed"], ["peer", "peer-model", "loaded"],
    ]);
});

test("an early replacement refusal never consumes the older admitted FIFO request", async t => {
  const bad = modelGlb(17);
  const s = await scene(t, (_id, glb) => { if (glb === bad) throw new Error("decode refused"); });
  s.sync({ model: robot("admitted") });
  const older = s.loads[0].pending;
  let outcome = "pending";
  const observed = older.then(() => { outcome = "loaded"; }, () => { outcome = "failed"; });
  s.sync({ model: { key: "refused", glb: bad } });
  await s.loads[1].pending.catch(() => {}); await flush();
  assert.equal(outcome, "pending");
  assert.equal(s.events.filter(event => event.type === "loadFailed").length, 1);
  assert.equal(s.events.at(-1).key, "refused");
  s.emit(loaded("model", "admitted")); await observed;
  assert.equal(outcome, "loaded");
  assert.equal(s.handle.robots.get("model").key, "admitted");
});

test("retiring an early-refused owner emits neither stale callback nor synthetic event", async t => {
  const s = await scene(t, new Error("decode refused"));
  s.sync({ model: robot("a") });
  s.requests.retire();
  await s.loads[0].pending.catch(() => {}); await flush();
  assert.deepEqual(s.errors, []);
  assert.equal(s.events.filter(event => event.type === "loadFailed").length, 0);
});

test("a successful new request suppresses an older early-refusal event", async t => {
  const bad = modelGlb(17);
  const s = await scene(t, (_id, glb) => { if (glb === bad) throw new Error("decode refused"); });
  s.sync({ model: { key: "a", glb: bad } });
  s.sync({ model: robot("b") });
  await s.loads[0].pending.catch(() => {}); await flush();
  assert.deepEqual(s.errors, []);
  assert.equal(s.events.filter(event => event.type === "loadFailed").length, 0);
  s.emit(loaded("model", "b")); await s.loads[1].pending;
});

test("a canvas-lost early-refused owner emits no synthetic event or stale error", async t => {
  const s = await scene(t, new Error("decode refused"));
  s.sync({ model: robot("a") });
  s.setOwner(false);
  await s.loads[0].pending.catch(() => {}); await flush();
  assert.deepEqual(s.errors, []);
  assert.equal(s.events.filter(event => event.type === "loadFailed").length, 0);
});

test("same-key rerender routes early refusal to the current event and error callbacks", async t => {
  const s = await scene(t, new Error("decode refused"));
  const oldEvents = [], newEvents = [], oldErrors = [], newErrors = [];
  const wanted = { model: robot("a") };
  s.requests.sync(s.handle, wanted, () => true, error => oldErrors.push(error), event => oldEvents.push(event));
  s.requests.sync(s.handle, wanted, () => true, error => newErrors.push(error), event => newEvents.push(event));
  const error = await s.loads[0].pending.catch(error => error); await flush();
  assert.deepEqual(oldEvents, []); assert.deepEqual(oldErrors, []);
  assert.equal(newEvents.length, 1); assert.deepEqual(newErrors, [error]);
  assert.equal(newEvents[0].instance, "model"); assert.equal(newEvents[0].key, "a");
  assert.equal(s.calls.filter(call => call[0] === "load").length, 1);
});

test("queued native failure still emits its original event exactly once", async t => {
  const s = await scene(t);
  s.sync({ model: robot("a") });
  const native = failed("model", "a", "failed", "queued failure");
  s.emit(native);
  const error = await s.loads[0].pending.catch(error => error); await flush();
  assert.deepEqual(s.events.filter(event => event.type === "loadFailed"), [native]);
  assert.equal(s.events.filter(event => event.type === "loadFailed")[0], native);
  assert.deepEqual(s.errors, [error]);
});


test("a throwing early-refusal observer is logged and preserves the original model error", async t => {
  const issues = [];
  const refusal = Object.assign(new Error("decode refused"), { issues });
  const observerError = new Error("observer failed");
  const logged = [], reported = [], received = [];
  t.mock.method(console, "error", error => logged.push(error));
  const s = await scene(t, refusal);
  s.requests.sync(s.handle, { model: robot("a") }, () => true,
    error => reported.push(error), event => { received.push(event); throw observerError; });
  const error = await s.loads[0].pending.catch(error => error); await flush();
  assert.deepEqual(logged, [observerError]);
  assert.deepEqual(reported, [error]);
  assert.ok(error instanceof LoadError);
  assert.equal(error.issues, issues);
  assert.equal(received.length, 1);
  assert.equal(received[0].issues, issues);
});
