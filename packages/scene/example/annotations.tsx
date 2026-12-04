import { useEffect, useRef, useState } from "react";
import { createRoot } from "react-dom/client";

import {
  Scene,
  type Annotation,
  type AnnotationMount,
  type Joint,
  type SceneEvent,
  type SceneHandle,
} from "../src";

/**
 * A page that shows each kind of annotation on a robot, a group at a time,
 * with the robot's joints swept so what is mounted on it can be seen to
 * follow. Open it with `?glb=<url>`, or choose a file.
 */

const INSTANCE = "robot";

/** What a group draws on the robot it is given. */
interface Robot {
  /** The elements its moving joints turn, from base to tip. */
  chain: string[];
  /** The element at the end of the chain. */
  tip: string;
}

interface Group {
  name: string;
  /** What to look for while it shows. */
  look: string;
  colors: string[];
  /**
   * Fixed in the world, with nothing on the robot: drawn whatever robot is
   * loaded, moving parts or none.
   */
  world?: boolean;
  /** Given no robot only when `world`. */
  draw: (robot: Robot) => Record<string, Annotation>;
}

const on = (id: string, offset?: [number, number, number]): AnnotationMount => ({
  kind: "element",
  instance: INSTANCE,
  id,
  offset,
});
const at = (position: [number, number, number]): AnnotationMount => ({
  kind: "world",
  position,
});

const GROUPS: Group[] = [
  {
    name: "Markers",
    look:
      "A yellow dot on each moving part, 12 pixels across however far away. " +
      "The red dot on the tip is 5 cm across, so it grows as you zoom in. " +
      "The grey dots stand on the floor under each part.",
    colors: ["#facc15", "#ef4444", "#a3a3a3"],
    draw: ({ chain, tip }) => ({
      ...Object.fromEntries(
        chain.flatMap((id, k) => [
          [`dot/${k}`, { kind: "marker", at: on(id), color: "#facc15" }],
          [
            `floor/${k}`,
            {
              kind: "marker",
              at: on(id),
              color: "#a3a3a3",
              size: { pixels: 8 },
              ground: true,
            },
          ],
        ]),
      ),
      big: {
        kind: "marker",
        at: on(tip),
        color: "#ef4444",
        size: { metres: 0.05 },
      },
    }),
  },
  {
    name: "Arrows: mounted vs oriented",
    look:
      "Both arrows are mounted on the tip and move with it. The orange one " +
      "points straight down in the world however the tip turns. The cyan " +
      "one points along the tip's own X and turns with it. The violet one " +
      "is mounted 10 cm off the tip along its own Z.",
    colors: ["#f97316", "#22d3ee", "#a78bfa"],
    draw: ({ tip }) => ({
      down: {
        kind: "arrow",
        at: on(tip),
        direction: [0, 0, -0.25],
        frame: "world",
        color: "#f97316",
      },
      along: {
        kind: "arrow",
        at: on(tip),
        direction: [0.25, 0, 0],
        frame: "mount",
        color: "#22d3ee",
      },
      offset: {
        kind: "arrow",
        at: on(tip, [0, 0, 0.1]),
        direction: [0, 0.15, 0],
        frame: "mount",
        color: "#a78bfa",
        size: { pixels: 40 },
      },
    }),
  },
  {
    name: "Lines",
    look:
      "A solid white line from the base to the tip, and a dashed one from " +
      "the tip to a fixed point on the floor. Both stretch as the arm moves.",
    colors: ["#ffffff", "#93c5fd"],
    draw: ({ chain, tip }) => ({
      reach: { kind: "line", from: on(chain[0]!), to: on(tip) },
      anchor: {
        kind: "line",
        from: on(tip),
        to: at([0.6, 0.6, 0]),
        dashed: true,
        color: "#93c5fd",
      },
    }),
  },
  {
    name: "Paths",
    look:
      "A dashed pink path through every moving part in order, like a " +
      "skeleton, and the same path closed and dropped to the floor in green.",
    colors: ["#e879f9", "#4ade80"],
    draw: ({ chain }) => ({
      skeleton: {
        kind: "path",
        points: chain.map((id) => on(id)),
        color: "#e879f9",
        dashed: true,
      },
      shadow: {
        kind: "path",
        points: chain.map((id) => on(id)),
        closed: true,
        ground: true,
        color: "#4ade80",
      },
    }),
  },
  {
    name: "Polygons",
    look:
      "A lime area on the floor under the moving parts, filled and outlined, " +
      "which reshapes as the arm moves. Parts straight above one another " +
      "drop to the same floor point; the area still fills correctly.",
    colors: ["#a3e635"],
    draw: ({ chain }) => ({
      footprint: {
        kind: "polygon",
        points: chain.map((id) => on(id)),
        color: "#a3e635",
        ground: true,
      },
    }),
  },
  {
    name: "Awkward polygon",
    look:
      "A U shape in the air, fixed in the world, with one corner given twice " +
      "and an extra point midway along an edge. The fill should cover the U " +
      "exactly, notch and all, with no fan across the notch.",
    colors: ["#fb7185"],
    world: true,
    draw: () => ({
      u: {
        kind: "polygon",
        points: [
          at([-0.9, -0.3, 0.6]),
          at([-0.6, -0.3, 0.6]),
          at([-0.3, -0.3, 0.6]),
          at([-0.3, -0.3, 0.6]),
          at([-0.3, -0.3, 1.0]),
          at([-0.5, -0.3, 1.0]),
          at([-0.5, -0.3, 0.8]),
          at([-0.7, -0.3, 0.8]),
          at([-0.7, -0.3, 1.0]),
          at([-0.9, -0.3, 1.0]),
        ],
        color: "#fb7185",
        fill: 0.45,
      },
    }),
  },
  {
    name: "Past the camera",
    look:
      "A 20 m line and arrow running along X through the scene. Zoom or " +
      "orbit until the camera sits beside them, with their start behind " +
      "you: the part in front of you stays drawn rather than vanishing.",
    colors: ["#fde047", "#38bdf8"],
    world: true,
    draw: () => ({
      long: {
        kind: "line",
        from: at([-10, -0.4, 0.3]),
        to: at([10, -0.4, 0.3]),
        color: "#fde047",
      },
      ray: {
        kind: "arrow",
        at: at([-10, -0.5, 0.3]),
        direction: [20, 0, 0],
        color: "#38bdf8",
        size: { pixels: 60 },
      },
    }),
  },
];

function Page() {
  const [glb, setGlb] = useState<Uint8Array>();
  const [error, setError] = useState<string>();

  useEffect(() => {
    const url = new URLSearchParams(location.search).get("glb");
    if (url)
      fetch(url)
        .then((r) =>
          r.ok
            ? r.arrayBuffer()
            : Promise.reject(new Error(`${url}: ${r.status}`)),
        )
        .then((bytes) => setGlb(new Uint8Array(bytes)))
        .catch((e: unknown) => setError(String(e)));
  }, []);

  if (!glb)
    return (
      <div style={{ padding: 24 }}>
        <p>
          Choose a robot GLB (an arm such as a UR5 shows every group best),
          or open this page with <code>?glb=&lt;url&gt;</code>.
        </p>
        <input
          type="file"
          accept=".glb,model/gltf-binary"
          onChange={async (e) => {
            const file = e.target.files?.[0];
            if (file) setGlb(new Uint8Array(await file.arrayBuffer()));
          }}
        />
        {error && <p style={{ color: "#f87171" }}>{error}</p>}
      </div>
    );
  return <Showing glb={glb} />;
}

function Showing({ glb }: { glb: Uint8Array }) {
  const [scene, setScene] = useState<SceneHandle>();
  const [joints, setJoints] = useState<Joint[]>();
  const [on, setOn] = useState<Set<string>>(() => new Set([GROUPS[1]!.name]));
  const [sweeping, setSweeping] = useState(true);
  const [failed, setFailed] = useState<string>();
  // Every key set, by group, so turning a group off removes exactly those.
  const drawn = useRef(new Map<string, string[]>());

  const robot: Robot | undefined = (() => {
    const chain = [
      ...new Set(
        (joints ?? []).filter((j) => j.kind !== "fixed").map((j) => j.element),
      ),
    ];
    return chain.length ? { chain, tip: chain[chain.length - 1]! } : undefined;
  })();

  // Draws the groups turned on and takes away the ones turned off.
  useEffect(() => {
    // Once a robot has loaded, whether or not it has moving parts: a group
    // fixed in the world draws on any robot.
    if (!scene || !joints) return;
    for (const group of GROUPS) {
      const keys = drawn.current.get(group.name) ?? [];
      for (const key of keys) scene.annotate({ op: "remove", key });
      drawn.current.delete(group.name);
      if (!on.has(group.name)) continue;
      if (!robot && !group.world) continue;
      const annotations = group.draw(robot ?? { chain: [], tip: "" });
      for (const [name, annotation] of Object.entries(annotations))
        scene.annotate({
          op: "set",
          key: `${group.name}/${name}`,
          annotation,
        });
      drawn.current.set(
        group.name,
        Object.keys(annotations).map((name) => `${group.name}/${name}`),
      );
    }
  }, [scene, joints, on]);

  // Swings each driven joint slowly through part of its range, so whatever
  // is mounted on the robot can be seen to follow it.
  useEffect(() => {
    if (!scene || !joints || !sweeping) return;
    const driven = new Map<string, Joint>();
    for (const joint of joints)
      if (joint.animatable && !joint.mimic && joint.kind !== "fixed")
        driven.set(joint.animatable, joint);
    let frame = 0;
    const started = performance.now();
    const step = (now: number) => {
      const t = (now - started) / 1000;
      [...driven.entries()].forEach(([animatable, joint], k) => {
        const low = joint.min ?? joint.default - 1;
        const high = joint.max ?? joint.default + 1;
        const middle = Math.min(Math.max(joint.default, low), high);
        const swing = Math.min(0.6, (high - low) / 3);
        const value = middle + swing * Math.sin(t * 0.5 + k * 1.3);
        scene.setValue(
          INSTANCE,
          animatable,
          Math.min(Math.max(value, low), high),
        );
      });
      frame = requestAnimationFrame(step);
    };
    frame = requestAnimationFrame(step);
    return () => cancelAnimationFrame(frame);
  }, [scene, joints, sweeping]);

  const onEvent = (event: SceneEvent) => {
    if (event.type === "loaded" && event.instance === INSTANCE) {
      setFailed(undefined);
      setJoints(event.joints);
    }
    if (event.type === "loadFailed" && event.instance === INSTANCE)
      setFailed(event.error);
  };

  const toggle = (name: string) =>
    setOn((was) => {
      const next = new Set(was);
      if (!next.delete(name)) next.add(name);
      return next;
    });

  return (
    <div
      style={{
        display: "grid",
        gridTemplateColumns: "1fr 340px",
        height: "100%",
      }}
    >
      <Scene
        robots={{ [INSTANCE]: { glb, key: "demo" } }}
        options={{ environment: "sky" }}
        onReady={setScene}
        onEvent={onEvent}
        onError={(error) => setFailed(String(error))}
        style={{ height: "100%" }}
      />
      <aside
        style={{
          padding: "12px 16px",
          overflow: "auto",
          borderLeft: "1px solid #333",
        }}
      >
        <h3 style={{ margin: "0 0 4px" }}>Annotations</h3>
        <p style={{ margin: "0 0 8px", color: "#a3a3a3" }}>
          Turn groups on and off. Everything draws over the robot, so marks
          on parts behind it stay visible. Drag to orbit, scroll to zoom.
        </p>
        <div style={{ display: "flex", gap: 8, marginBottom: 8 }}>
          <button type="button" onClick={() => setSweeping((s) => !s)}>
            {sweeping ? "Hold the joints still" : "Sweep the joints"}
          </button>
          <button
            type="button"
            onClick={() => setOn(new Set(GROUPS.map((g) => g.name)))}
          >
            All
          </button>
          <button type="button" onClick={() => setOn(new Set())}>
            None
          </button>
        </div>
        {failed ? (
          <p style={{ color: "#f87171" }}>The robot did not load: {failed}</p>
        ) : (
          !joints && <p>Loading the robot…</p>
        )}
        {joints && !robot && (
          <p style={{ color: "#fbbf24" }}>
            This robot has no moving parts, so only the groups fixed in the
            world draw.
          </p>
        )}
        {robot && robot.chain.length < 2 && (
          <p style={{ color: "#fbbf24" }}>
            This robot has fewer than two moving parts, so the lines, paths
            and polygons on it have little to show. An arm works best.
          </p>
        )}
        {GROUPS.map((group) => (
          <label key={group.name} className="group">
            <input
              type="checkbox"
              checked={on.has(group.name)}
              disabled={!!joints && !robot && !group.world}
              onChange={() => toggle(group.name)}
            />
            <b>
              {group.colors.map((c) => (
                <i key={c} className="swatch" style={{ background: c }} />
              ))}
              {group.name}
            </b>
            <span>{group.look}</span>
          </label>
        ))}
      </aside>
    </div>
  );
}

createRoot(document.getElementById("root")!).render(<Page />);
