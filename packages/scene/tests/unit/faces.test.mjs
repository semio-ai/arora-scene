import assert from "node:assert/strict";
import { test } from "node:test";
import { start } from "../../src/load.ts";

async function scene(t) {
  for (const [key, value] of Object.entries({ navigator: {}, CSS: { escape: value => value } })) {
    const previous = Object.getOwnPropertyDescriptor(globalThis, key);
    Object.defineProperty(globalThis, key, { configurable: true, value });
    t.after(() => previous ? Object.defineProperty(globalThis, key, previous) : delete globalThis[key]);
  }
  const calls = [], confirmed = new Map();
  let emit = () => {};
  const wasm = {
    default: async () => {},
    set_event_handler: handler => { emit = handler; },
    mount: () => emit({ type: "sceneReady", backend: "webgl2", adapter: "test", software: false, detail: "full" }),
    load: (...args) => calls.push(["robot", ...args]),
    unload: id => calls.push(["unload", id]),
    load_face: (...args) => calls.push(["face", ...args]),
    unload_face: id => calls.push(["unloadFace", id]),
    face_value: (id, target, feature) => confirmed.get(`${id}/${target}/${feature}`),
    set_value: (...args) => calls.push(["value", ...args]),
  };
  const canvas = { id: "semio-scene", addEventListener() {} };
  const handle = await start(canvas, { backend: "webgl2" }, () => canvas, async () => wasm);
  return { handle, calls, confirmed, emit: event => emit(event) };
}
const bytes = new Uint8Array([1, 2, 3]);
const loaded = face => ({ type: "faceLoaded", face, animatables: [{ id: "eye", name: "Eye" }] });

test("pending faces and robots share a namespace in both request orders", async t => {
  const { handle, calls, emit } = await scene(t);
  const face = handle.loadFace("shared", bytes);
  await assert.rejects(handle.load("shared", bytes), /already names a face/);
  assert.equal(calls.length, 1);
  emit(loaded("shared")); await face;
  handle.unloadFace("shared");
  const robot = handle.load("shared", bytes);
  await assert.rejects(handle.loadFace("shared", bytes), /already names a robot/);
  emit({ type: "loadFailed", instance: "shared", reason: "failed", error: "bad model", issues: [] });
  await assert.rejects(robot, /bad model/);
  const reused = handle.loadFace("shared", bytes);emit(loaded("shared"));await reused;
});

test("unloaded face outcomes cannot settle a later load into the same id", async t => {
  const { handle, emit } = await scene(t);
  const old = handle.loadFace("face", bytes);
  const rejected = assert.rejects(old, /face was unloaded/);
  handle.unloadFace("face");await rejected;
  let settled = false;
  const next = handle.loadFace("face", bytes).then(() => { settled = true; });
  emit({ type: "faceLoadFailed", face: "face", error: "old canceled load" });
  await Promise.resolve();assert.equal(settled, false);
  emit(loaded("face"));await next;assert.equal(settled, true);
});

test("replacement face promises follow actual FIFO outcomes without a subscriber", async t => {
  const { handle, emit } = await scene(t);
  const first = handle.loadFace("face", bytes);
  const second = handle.loadFace("face", bytes);
  const rejected = assert.rejects(first, /replaced/);
  emit({ type: "faceLoadFailed", face: "face", error: "replaced" });await rejected;
  emit(loaded("face"));await second;
});

test("faceValue reads confirmed scalar/triple state and queues no writes", async t => {
  const { handle, calls, confirmed } = await scene(t);
  handle.setValue("face", "eye", 0.25);
  assert.deepEqual(calls[0].slice(0, 4), ["value", "face", "eye", ""]);
  assert.deepEqual([...calls[0][4]], [0.25]);
  assert.equal(handle.faceValue("face", "eye"), undefined, "queued intent is not a receipt");
  confirmed.set("face/eye/", 0.25);
  confirmed.set("face/node/translation", [0.1, 0.2, 0.3]);
  const count = calls.length;
  assert.equal(handle.faceValue("face", "eye"), 0.25);
  assert.deepEqual(handle.faceValue("face", "node", "translation"), [0.1, 0.2, 0.3]);
  assert.equal(calls.length, count);
});
