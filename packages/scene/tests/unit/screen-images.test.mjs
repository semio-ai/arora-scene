import assert from "node:assert/strict";
import { test } from "node:test";
import { start } from "../../src/load.ts";

class ImageDataStub {
  constructor(data, width, height) { Object.assign(this, { data, width, height }); }
}

async function scene(t, extra = {}) {
  let handler = () => {};
  const calls = [];
  const states = new Map();
  const wasm = {
    default: async () => {},
    mount: () => handler({ type: "sceneReady", backend: "webgl2", adapter: "", software: false, detail: "full" }),
    set_event_handler: (next) => { handler = next; },
    set_screen_image: (...args) => calls.push(["set", ...args]),
    clear_screen_image: (...args) => calls.push(["clear", ...args]),
    screen_state: (...args) => states.get(args.join("/")),
  };
  const globals = { navigator: {}, CSS: { escape: (value) => value }, ImageData: ImageDataStub, ...extra };
  for (const [key, value] of Object.entries(globals)) {
    const before = Object.getOwnPropertyDescriptor(globalThis, key);
    Object.defineProperty(globalThis, key, { configurable: true, value });
    t.after(() => before ? Object.defineProperty(globalThis, key, before) : delete globalThis[key]);
  }
  const canvas = { id: "semio-scene", addEventListener() {} };
  return { calls, states, handle: await start(canvas, { backend: "webgl2" }, () => canvas, async () => wasm) };
}

test("ImageData forwards exact dimensions and only its RGBA view", async (t) => {
  const { handle, calls } = await scene(t);
  const buffer = new Uint8ClampedArray([90, 91, 1, 2, 3, 4, 5, 6, 7, 8, 92]);
  handle.setScreenImage("robot", "display", new ImageDataStub(buffer.subarray(2, 10), 2, 1));
  assert.deepEqual(calls[0].slice(0, 5), ["set", "robot", "display", 2, 1]);
  assert.deepEqual([...calls[0][5]], [1, 2, 3, 4, 5, 6, 7, 8]);
});

test("ImageBitmap uses a matching 2D canvas without closing the caller's bitmap", async (t) => {
  const bitmap = { width: 3, height: 2, close() { throw new Error("caller owns bitmap"); } };
  const pixels = new ImageDataStub(new Uint8ClampedArray(24).fill(120), 3, 2);
  const draw = [];
  const canvas = { getContext: (kind) => {
    assert.equal(kind, "2d");
    return { drawImage: (...args) => draw.push(args), getImageData: (...args) => {
      assert.deepEqual(args, [0, 0, 3, 2]); return pixels;
    } };
  } };
  const { handle, calls } = await scene(t, { document: { createElement: () => canvas } });
  handle.setScreenImage("robot", "display", bitmap);
  assert.deepEqual(draw, [[bitmap, 0, 0]]);
  assert.deepEqual([canvas.width, canvas.height], [3, 2]);
  assert.equal(calls[0][5].length, 24);
});

test("null clears the image and screenState reads confirmed state directly", async (t) => {
  const { handle, calls, states } = await scene(t);
  handle.setScreenImage("robot", "display", null);
  assert.deepEqual(calls, [["clear", "robot", "display"]]);
  assert.equal(handle.screenState("robot", "display"), undefined);
  const confirmed = { source: "image", face: null };
  states.set("robot/display", confirmed);
  assert.equal(handle.screenState("robot", "display"), confirmed);
  assert.equal(calls.length, 1, "a getter queues no write");
});
