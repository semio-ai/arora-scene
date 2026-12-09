import assert from "node:assert/strict";
import { test } from "node:test";
import { start } from "../../src/load.ts";

test("setMounts forwards both public shapes and an empty list as exact JSON", async (t) => {
  t.mock.method(globalThis, "setTimeout", () => 1);
  const original = Object.getOwnPropertyDescriptor(globalThis, "CSS");
  Object.defineProperty(globalThis, "CSS", { configurable: true, value: { escape: (id) => id } });
  t.after(() => original ? Object.defineProperty(globalThis, "CSS", original) : delete globalThis.CSS);
  let emit;
  const calls = [];
  const wasm = {
    default: async () => {},
    set_event_handler: (handler) => { emit = handler; },
    mount: () => emit({ type: "sceneReady", backend: "webgl2", adapter: "test", software: false, detail: "full" }),
    set_mounts: (instance, mounts) => calls.push([instance, mounts]),
  };
  const canvas = { id: "semio-scene", addEventListener() {} };
  const handle = await start(canvas, { backend: "webgl2" }, () => canvas, async () => wasm);
  const mounts = [
    { element: "display", face: "face@parent@target" },
    { element: "tool", instance: "child@target" },
  ];
  handle.setMounts("parent@target", mounts);
  handle.setMounts("empty", []);
  assert.deepEqual(calls, [["parent@target", JSON.stringify(mounts)], ["empty", "[]"]]);
  assert.deepEqual(mounts[1], { element: "tool", instance: "child@target" }, "unsupported native mounts still cross the public input unchanged");
});
