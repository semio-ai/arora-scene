import React, { StrictMode, useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { Scene } from "@semio-ai/arora-scene";

const proof = (window.proof = {
  events: {},
  writes: 0,
  overlays: 0,
  errors: [],
});
let scene;
let driving = false;
function drive() {
  if (scene?.robots.has("robot")) {
    const element = scene.robots.get("robot").elements[0];
    scene.setValue(
      "robot",
      element.id,
      [Math.sin(proof.writes / 20) * 0.1, 0, 0],
      "translation",
    );
    // Also move the whole instance, so changes are visible regardless of
    // which feature the supplied fixture's first element supports.
    scene.setPose("robot", {
      position: [Math.sin(proof.writes / 20) * 0.1, 0, 0],
    });
    proof.writes++;
  }
  requestAnimationFrame(drive);
}
function App() {
  const [robots, setRobots] = useState();
  useEffect(() => {
    let live = true;
    fetch("/fixture.glb")
      .then((r) => {
        if (!r.ok) throw Error(`fixture: ${r.status}`);
        return r.arrayBuffer();
      })
      .then((bytes) => {
        if (live)
          setRobots({
            robot: {
              glb: new Uint8Array(bytes),
              key: "fixture",
              repair: ["nodeTransforms", "zeroVertexColours"],
            },
          });
      })
      .catch((error) => proof.errors.push(String(error)));
    return () => {
      live = false;
    };
  }, []);
  return (
    <Scene
      backend="webgl2"
      robots={robots}
      style={{ width: "100vw", height: "100vh" }}
      onReady={(handle) => {
        scene = window.scene = handle;
        handle.control({
          op: "add",
          key: "goal",
          control: {
            kind: "transform",
            target: { kind: "goal", pose: { position: [0, 0, 0.2] } },
            size: { pixels: 100 },
          },
        });
        if (!driving) {
          driving = true;
          requestAnimationFrame(drive);
        }
      }}
      onError={(error) => proof.errors.push(String(error))}
      onEvent={(event) => {
        proof.events[event.type] = (proof.events[event.type] ?? 0) + 1;
        if (event.type === "overlay") {
          proof.overlay = event;
          proof.overlays++;
        }
        if (event.type === "ready") proof.ready = event;
        if (event.type === "control") proof.control = event;
      }}
    />
  );
}
createRoot(document.getElementById("root")).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
