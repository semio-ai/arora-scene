import type {
  AnnotationCommand,
  Backend,
  BelowFloorOptions,
  ControlCommand,
  FeatureValue,
  GhostOptions,
  Issue,
  Modifiers,
  Mount,
  Pose,
  Repair,
  SceneEvent,
  SceneOptions,
  ScreenState,
  ShownRobot,
} from "./types";

/** The wasm module's exports this package uses. */
interface Module {
  default: (input?: unknown) => Promise<unknown>;
  mount: (canvas: string, options: string) => void;
  load: (instance: string, glb: Uint8Array, options: string) => void;
  annotate: (command: string) => void;
  unload: (instance: string) => void;
  // Render-only face calls and confirmed reads.
  load_face: (face: string, glb: Uint8Array) => void;
  unload_face: (face: string) => void;
  face_value: (face: string, target: string, feature: string) => FeatureValue | undefined;
  set_pose: (instance: string, pose: string) => void;
  set_selection: (instance: string, elements: string[]) => void;
  set_ghost: (instance: string, options: string) => void;
  // Screen image calls.
  set_screen_image: (instance: string, element: string, width: number, height: number, rgba: Uint8Array) => void;
  clear_screen_image: (instance: string, element: string) => void;
  screen_state: (instance: string, element: string) => ScreenState | undefined;
  set_mounts: (instance: string, mounts: string) => void;
  frame: (instances: string[]) => void;
  set_inertia: (on: boolean) => void;
  set_theme: (theme: string) => void;
  set_environment: (environment: string) => void;
  set_below_floor: (options: string) => void;
  set_active_area: (area: Float32Array) => void;
  set_value: (
    instance: string,
    target: string,
    feature: string,
    values: Float32Array,
  ) => void;
  control: (command: string) => void;
  cancel_drag: () => void;
  recover_renderer: () => void;
  set_modifiers: (
    alt: boolean,
    shift: boolean,
    meta: boolean,
    ctrl: boolean,
  ) => void;
  element_pose: (instance: string, element: string) => Pose | undefined;
  set_event_handler: (handler: (event: SceneEvent) => void) => void;
}

// One import per backend, each a separate chunk, so a page downloads only
// the module it runs.
const modules: Record<Backend, () => Promise<Module>> = {
  webgpu: () => import("../wasm/webgpu/arora_scene_wasm.js") as Promise<Module>,
  webgl2: () => import("../wasm/webgl2/arora_scene_wasm.js") as Promise<Module>,
};

/** One startup attempt, including what the browser reports about its adapter. */
interface BackendProbe {
  backend: Backend;
  adapter: string;
  software: boolean;
  fellBack?: string;
}

interface GPUAdapter {
  info?: {
    description?: string;
    vendor?: string;
    architecture?: string;
    device?: string;
    isFallbackAdapter?: boolean;
  };
  isFallbackAdapter?: boolean;
}

const START_TIMEOUT = 15_000;
const SOFTWARE_ADAPTER = /swiftshader|llvmpipe|softpipe|software/i;
type SceneReadyEvent = Extract<SceneEvent, { type: "sceneReady" }>;

function webglProbe(): BackendProbe {
  let adapter = "";
  try {
    const canvas = document.createElement("canvas");
    const gl = canvas.getContext("webgl2");
    if (gl) {
      const debug = gl.getExtension("WEBGL_debug_renderer_info");
      if (debug) adapter = String(gl.getParameter(debug.UNMASKED_RENDERER_WEBGL) ?? "");
      // This context is a probe only, never the canvas the renderer mounts.
      gl.getExtension("WEBGL_lose_context")?.loseContext();
    }
  } catch {
    // Browsers may hide renderer information. An empty name means unknown.
  }
  return { backend: "webgl2", adapter, software: SOFTWARE_ADAPTER.test(adapter) };
}

async function probeBackend(asked?: Backend): Promise<BackendProbe> {
  if (asked === "webgl2") return webglProbe();
  const gpu = (navigator as Navigator & {
    gpu?: { requestAdapter(): Promise<GPUAdapter | null> };
  }).gpu;
  let fellBack = "WebGPU is not available";
  if (gpu) {
    let timeout: ReturnType<typeof setTimeout> | undefined;
    try {
      const adapter = await Promise.race([
        gpu.requestAdapter(),
        new Promise<never>((_, reject) => {
          timeout = setTimeout(
            () => reject(new Error("WebGPU adapter probe timed out after 15 s")),
            START_TIMEOUT,
          );
        }),
      ]);
      if (adapter) {
        const info = adapter.info;
        const name = info?.description ||
          [info?.vendor, info?.architecture, info?.device].filter(Boolean).join(" ");
        const software = adapter.isFallbackAdapter === true ||
          info?.isFallbackAdapter === true || SOFTWARE_ADAPTER.test(name);
        if (!software || asked === "webgpu")
          return { backend: "webgpu", adapter: name, software };
        fellBack = "WebGPU offered only a software adapter";
      } else fellBack = "WebGPU offered no adapter";
    } catch (error) {
      fellBack = `WebGPU adapter probe failed: ${String(error)}`;
    } finally {
      clearTimeout(timeout);
    }
  }
  if (asked === "webgpu")
    return { backend: "webgpu", adapter: "", software: false };
  return { ...webglProbe(), fellBack };
}

/** Hardware WebGPU first; WebGL 2 when WebGPU is unavailable or software-only. */
export async function chooseBackend(): Promise<Backend> {
  return (await probeBackend()).backend;
}

/** How a robot is loaded into an instance. */
export interface LoadOptions {
  /**
   * Names the model: Studio's asset id, a content hash, any string the host
   * keeps stable for the same model. Loading a key an instance already shows,
   * with none loading, or the key it is loading, changes nothing.
   */
  key?: string;
  /**
   * Where the robot stands, Z up, in metres. Absent, it stands where the
   * robot it replaces stood, or at the origin.
   */
  pose?: Pose;
  /**
   * The repairs to make to the GLB before it loads. None is made unasked;
   * the load reports what the GLB had either way (`issues`). A load under a
   * key already showing changes nothing, so a repaired model loaded in place
   * of the same model unrepaired takes a key of its own.
   */
  repair?: Repair[];
}

/**
 * Why the scene refused or failed a load, with what its GLB had that a
 * repair fixes: a load refused for an unrepaired `nodeTransforms` lists it
 * here, so a host can offer the repair. A load that did not finish for
 * another reason, its instance unloaded or a later load into it replacing
 * it, rejects with a plain `Error`: nothing about its GLB went wrong.
 */
export class LoadError extends Error {
  readonly issues: Issue[];

  constructor(message: string, issues: Issue[]) {
    super(message);
    this.name = "LoadError";
    this.issues = issues;
  }
}

/**
 * A running scene. **Every robot in it is an instance the host names**: its
 * own string, never rewritten, which every call about that robot and every
 * event from it carries.
 */
export interface SceneHandle {
  readonly backend: Backend;
  /** The canvas the scene draws into, wherever it is currently placed. */
  readonly canvas: HTMLCanvasElement;
  /**
   * Loads the robot in `glb` into the instance `instance`. Under a new id it
   * adds a robot; under one the scene shows it swaps that robot, which keeps
   * showing until the new one has loaded whole, and then goes with the
   * controls on its joints and elements. Resolves once the robot is showing.
   * Rejects, keeping what the instance showed, if `glb` is not a robot the
   * scene can read, fails to load, or a later load into the same instance
   * replaces it first.
   */
  load(instance: string, glb: Uint8Array, options?: LoadOptions): Promise<void>;
  /**
   * Takes the robot in `instance` away, with the controls on it and anything
   * still loading into it, whose promise rejects.
   */
  unload(instance: string): void;
  /** Loads a render-only face into the shared face/instance namespace. */
  loadFace(face: string, glb: Uint8Array): Promise<void>;
  /** Releases the face and rejects any of its unfinished loads. */
  unloadFace(face: string): void;
  /** What the layer actually received; never queues a request. */
  faceValue(face: string, target: string, feature?: string): FeatureValue | undefined;
  /** Moves the robot in `instance`: Z up, in metres. */
  setPose(instance: string, pose: Pose): void;
  /**
   * Outlines `elements` of the robot in `instance`, by their `RobotData` ids,
   * in place of whatever it outlined; none clears it. Kept across a swap.
   */
  setSelection(instance: string, elements: string[]): void;
  /**
   * Draws the robot in `instance` as a ghost, styled by `ghost`, or takes
   * the page's ghost off for `null`: its style goes, and the ghost too unless
   * the robot was one before the page asked. Kept across a swap; called again with a new style, the
   * ghost changes from the next frame, so a page fades one by calling it with
   * a falling `opacity`.
   */
  setGhost(instance: string, ghost: GhostOptions | null): void;
  /** Supplies external pixels, stretched to the screen, until cleared with
   * null. Kept across a model swap; dropped on unload. A ghost stays ghosted.
   * Unknown instances or elements are logged and ignored. */
  setScreenImage(instance: string, element: string, image: ImageBitmap | ImageData | null): void;
  /** Reads the last scene frame without queuing a request; undefined for an
   * absent screen. Supplied images take precedence over mounted faces. */
  screenState(instance: string, element: string): ScreenState | undefined;
  /**
   * Sets mounts once for this instance. Face mounts wait for both ends to
   * load, survive a swap, and are dropped on unload. To change the list,
   * unload and reload the instance. Instance mounts are logged and ignored.
   */
  setMounts(instance: string, mounts: Mount[]): void;
  /**
   * Writes a value to the robot in `instance`.
   *
   * With a `feature`, `target` is an element's id and `feature` the feature
   * to change, as `RobotData` names it: `translation`, `rotation` (an euler,
   * radians), `scale` (three, or one scaling evenly), `color`, `emissive`
   * (linear RGB), `opacity`, `metalness`, `emissiveIntensity` (one), one
   * component of a triple by its per-axis name (`translation.x`,
   * `rotation.r`, `color.g`: one), or one of the element's morph target
   * names (a weight). These are the names, shapes and meaning
   * `@vizij/runtime`'s `setValue` takes for a face's elements.
   * `emissiveIntensity` scales the element's `emissive` colour, each kept on
   * its own, so writing either leaves the other as it was.
   *
   * Without one, `target` is an animatable's id as the robot's `RobotData`
   * declares it, which carries its own feature (a joint's value among them).
   * A face loaded with loadFace accepts the same animatable form. The host
   * writes both robot and face values here; no device or runtime runs them.
   *
   * A feature the element lacks, or a value of the wrong shape for it,
   * changes nothing. Drawn in the next frame; for a robot still loading, in
   * the frame it arrives in.
   */
  setValue(
    instance: string,
    target: string,
    value: FeatureValue,
    feature?: string,
  ): void;
  /**
   * Adds, removes, shows, hides or moves a control, by the driver's key for
   * it, unique in the scene. A drag on a control moves nothing: it arrives as
   * a `control` event, and the driver writes the change.
   */
  control(command: ControlCommand): void;
  /**
   * Sets or removes an annotation, by the host's key for it: a line, an
   * arrow or a marker drawn to mark what the scene shows. One on a robot
   * still loading shows once the robot is there.
   */
  annotate(command: AnnotationCommand): void;
  /**
   * Abandons the drag in hand on a control, if there is one: it closes with a
   * `cancel` event, and nothing more is sent for it, the button coming up
   * included. Call it for what the scene cannot see itself: Escape, the
   * window losing focus, a `pointercancel`, the page being hidden. Takes
   * effect in the next frame, before anything else happens to the drag.
   */
  cancelDrag(): void;
  /**
   * Rebuilds the renderer after a `rendererLost` event, from a new adapter
   * and device, keeping every robot, control, selection and the camera. A
   * `rendererRestored` event says the new device has arrived. Does nothing
   * while the renderer draws.
   *
   * Call it only once the page is visible and `navigator.gpu` gives a
   * hardware adapter again (for the WebGL 2 backend, once the canvas's
   * context is restored): a rebuild the browser has no adapter for fails
   * inside the renderer's setup, which ends the scene for the life of the
   * page.
   */
  recoverRenderer(): void;
  /**
   * Says which modifier keys are held, for the scene to stamp on each
   * `control` event from the next frame on, until called again. Pass the
   * state from the page's own pointer events (`altKey`, `shiftKey`,
   * `metaKey`, `ctrlKey`), and its key events where a key changes mid-drag:
   * the canvas sees no keys while it lacks focus. Every key not held is
   * `false`; none is held until this is first called.
   */
  setModifiers(modifiers: Modifiers): void;
  /**
   * The robots showing, by instance, as their `loaded` events described
   * them. A robot's event can come before a page has set its handler, so
   * read this rather than rely on hearing it.
   */
  readonly robots: ReadonlyMap<string, ShownRobot>;
  /** The instances with a load under way, showing a robot yet or not. */
  readonly loading: ReadonlySet<string>;
  /**
   * Where an element of the robot in `instance` stood in the last frame
   * drawn, by its `RobotData` id: Z up, in metres, the rotation a quaternion
   * `[x, y, z, w]`, the frame goal poses are given in. `undefined` for an id
   * the robot does not declare, or before it has spawned.
   */
  elementPose(instance: string, element: string): Pose | undefined;
  /**
   * Moves the camera to fit the robots in `instances`, or every robot when
   * none are named. The camera fits the robots present when the scene first
   * has robots by itself; robots loaded after that are framed only when
   * asked.
   */
  frame(instances?: string[]): void;
  /** Let camera motion slow to a stop after the input ends, or stop with it. */
  setInertia(on: boolean): void;
  setTheme(theme: NonNullable<SceneOptions["theme"]>): void;
  setEnvironment(environment: NonNullable<SceneOptions["environment"]>): void;
  /**
   * Shows what has sunk below the floor through it, or stops showing it for
   * `undefined`.
   */
  setBelowFloor(options: BelowFloorOptions | undefined): void;
  /**
   * The part of the canvas left visible beside the host's panels,
   * `[x, y, width, height]` in CSS pixels, which the camera frames the robots
   * in, easing there from an area set before; the first is taken at once,
   * and `undefined` gives the whole canvas back at once.
   */
  setActiveArea(area: SceneOptions["activeArea"]): void;
  /**
   * Sets where the scene's events go, replacing any earlier handler, and
   * delivers the confirmed sceneReady snapshot immediately.
   */
  onEvent(handler: (event: SceneEvent) => void): void;
}

/**
 * A load waiting for its outcome. One whose instance was unloaded is already
 * settled, and stays only to take its own outcome when that arrives.
 */
interface Pending {
  key?: string;
  resolve: () => void;
  reject: (error: Error) => void;
  /** Its instance was unloaded after it was asked for. */
  unloaded?: true;
  /** A later load or unload intentionally ended this request. */
  retired?: true;
}

const loadRequests = new WeakMap<Promise<void>, Pending>();
const refusedLoads = new WeakSet<Promise<void>>();

function refuseLoad(error: unknown): Promise<void> {
  const request = Promise.reject<void>(error);
  refusedLoads.add(request);
  return request;
}

/** @internal A robot load refused before it entered the renderer's queue. */
export function wasLoadRefused(request: Promise<void>): boolean {
  return refusedLoads.has(request);
}

/** @internal Whether a robot load ended by a later request, not a model error. */
export function wasLoadRetired(request: Promise<void>): boolean {
  return loadRequests.get(request)?.retired === true;
}

/** What the package knows of one instance. */
interface Instance {
  /** The robot showing, once one is. */
  robot?: ShownRobot;
  /** Loads asked for and not yet settled, oldest first. */
  pending: Pending[];
  /** The load asked for last and not yet settled, so a repeat joins it. */
  loading?: { key?: string; done: Promise<void> };
}

/**
 * The page's one scene. The renderer's event loop runs for the life of the
 * page and cannot be started twice, so the scene is started once and its
 * canvas moves between whichever containers show it.
 */
let running:
  | {
      canvas: HTMLCanvasElement;
      handle: Promise<SceneHandle>;
    }
  | undefined;

/**
 * Where the canvas waits while no container shows it. It stays in the
 * document so the renderer still finds it, and draws nothing there: a canvas
 * with no size has no frames to draw.
 */
function parking(): HTMLElement {
  const id = "semio-scene-parking";
  let el = document.getElementById(id);
  if (!el) {
    el = document.createElement("div");
    el.id = id;
    el.hidden = true;
    document.body.append(el);
  }
  return el;
}

/**
 * Shows the page's scene in `container`, starting it, empty, with `options`
 * if it is not running; later calls move the running scene into their
 * container, and their `options` are ignored. Robots are loaded through the
 * handle. Resolves after sceneReady; rejects if neither backend starts.
 */
export function mountScene(
  container: HTMLElement,
  options: SceneOptions & { backend?: Backend } = {},
): Promise<SceneHandle> {
  if (!running) {
    let canvas = document.createElement("canvas");
    canvas.id = "semio-scene";
    canvas.style.cssText =
      "display:block;width:100%;height:100%;outline:none;touch-action:none";
    container.append(canvas);
    const handle = start(canvas, options, (previous) => {
      const replacement = document.createElement("canvas");
      replacement.id = "semio-scene";
      replacement.style.cssText = previous.style.cssText;
      previous.replaceWith(replacement);
      canvas = replacement;
      if (running?.handle === handle) running.canvas = replacement;
      return replacement;
    });
    running = { canvas, handle };
    // Drop a failed start so a transient download or options error can be
    // retried. A backend that already started winit's event loop cannot be
    // mounted again on this page; a post-mount failure needs a page reload.
    handle.catch(() => {
      if (running?.handle !== handle) return;
      canvas.remove();
      running = undefined;
    });
  } else {
    container.append(running.canvas);
  }
  return running.handle;
}

/**
 * Takes the scene out of `container`, if it is there, and parks it until a
 * container shows it again.
 */
export function unmountScene(container: HTMLElement): void {
  if (running && running.canvas.parentElement === container)
    parking().append(running.canvas);
}

/**
 * @internal Startup accepts a module loader so its failure paths can be
 * checked without a GPU.
 */
export async function start(
  canvas: HTMLCanvasElement,
  { backend: asked, ...options }: SceneOptions & { backend?: Backend },
  replaceCanvas: (previous: HTMLCanvasElement) => HTMLCanvasElement,
  loadModule: (backend: Backend) => Promise<Module> = (backend) => modules[backend](),
): Promise<SceneHandle> {
  let probe = await probeBackend(asked);
  const boot = async (attempt: BackendProbe) => {
    const wasm = await loadModule(attempt.backend);
    await wasm.default();
    let timeout: ReturnType<typeof setTimeout> | undefined;
    const ready = new Promise<SceneReadyEvent>((resolve, reject) => {
      timeout = setTimeout(
        () => reject(new Error(`${attempt.backend} sent no sceneReady within 15 s`)),
        START_TIMEOUT,
      );
      // Installed before mount: a renderer may confirm its adapter immediately.
      wasm.set_event_handler((event) => {
        if (event.type !== "sceneReady") return;
        resolve({
          ...event,
          backend: attempt.backend,
          adapter: event.adapter || attempt.adapter,
          software: event.software || attempt.software,
          ...(attempt.fellBack === undefined ? {} : { fellBack: attempt.fellBack }),
        });
      });
    });
    try {
      try {
        // Retain the explicit detail request. Rust resolves automatic from its
        // actual adapter plus a browser-reported fallback adapter flag.
        wasm.mount(`#${CSS.escape(canvas.id)}`, JSON.stringify({
          ...options,
          softwareAdapter: attempt.software,
        }));
      } catch (error) {
        // winit hands its event loop to the browser with this exception.
        if (!String(error).includes("Using exceptions for control flow")) throw error;
      }
      const confirmed = await ready;
      if (attempt.backend === "webgpu" && confirmed.software && asked !== "webgpu")
        throw new Error("WebGPU started with a software adapter");
      return { wasm, ready: confirmed };
    } catch (error) {
      // A late event from an abandoned backend must not reach the new scene.
      wasm.set_event_handler(() => {});
      throw error;
    } finally {
      clearTimeout(timeout);
    }
  };
  let started;
  try {
    started = await boot(probe);
  } catch (error) {
    if (probe.backend !== "webgpu") throw error;
    canvas = replaceCanvas(canvas);
    probe = { ...webglProbe(), fellBack: `WebGPU startup failed: ${String(error)}` };
    try {
      started = await boot(probe);
    } catch (fallbackError) {
      throw new AggregateError(
        [error, fallbackError],
        "Neither WebGPU nor WebGL 2 could start the scene",
      );
    }
  }
  const { wasm, ready: sceneReady } = started;
  const backend = probe.backend;
  const instances = new Map<string, Instance>();
  const robots = new Map<string, ShownRobot>();
  const robotIds = new Set<string>();
  const faceIds = new Set<string>();
  const faces = new Map<string, { loaded: boolean; pending: Pending[] }>();
  const face = (id: string) => {
    let held = faces.get(id);
    if (!held) { held = { loaded: false, pending: [] }; faces.set(id, held); }
    return held;
  };
  const instance = (id: string): Instance => {
    let held = instances.get(id);
    if (!held) {
      held = { pending: [] };
      instances.set(id, held);
    }
    return held;
  };
  // Whether the pointer is over a control, from the overlay, and whether the
  // last press other than the primary's was (see the listeners below).
  let overControl = false;
  let pressedOnControl = false;
  // The renderer's stop not yet followed by a rebuild, replayed to a handler
  // set while it lasts: a host remounting its view mid-outage must still
  // hear that nothing is drawing.
  let lost: Extract<SceneEvent, { type: "rendererLost" }> | undefined;
  // Every handler the page sets goes through this, so each load is settled
  // whether or not the page listens. An instance's outcomes arrive in the
  // order its loads were asked for, so each settles the oldest still waiting.
  const dispatch =
    (handler?: (event: SceneEvent) => void) => (event: SceneEvent) => {
      if (event.type === "overlay")
        overControl = event.pointer !== null && !event.pointer.held;
      if (event.type === "rendererLost") lost = event;
      if (event.type === "rendererRestored") lost = undefined;
      if (event.type === "faceLoaded" || event.type === "faceLoadFailed") {
        const held = face(event.face);
        const settled = held.pending.shift();
        if (!settled?.unloaded) {
          if (event.type === "faceLoaded") { held.loaded = true; settled?.resolve(); }
          else settled?.reject(new Error(event.error));
        }
        if (!held.loaded && !held.pending.some(waiting => !waiting.unloaded)) faceIds.delete(event.face);
      }
      if (event.type === "loaded" || event.type === "loadFailed") {
        const held = instance(event.instance);
        const settled = held.pending.shift();
        if (
          settled && event.type === "loadFailed" &&
          (event.reason === "replaced" || event.reason === "unloaded")
        ) settled.retired = true;
        // A load whose instance was unloaded since is answered already, and
        // what it loaded is going: the scene takes it away next frame.
        if (settled?.unloaded) {
          // Nothing to settle or show.
        } else if (event.type === "loaded") {
          const { type: _, ...robot } = event;
          // Set before the handler hears of it, so the handle already says
          // which robot is showing when it does.
          held.robot = robot;
          robots.set(event.instance, robot);
          settled?.resolve();
        } else
          settled?.reject(
            // Only a GLB the scene could not load is a LoadError; a load the
            // page's own later request ended is not.
            event.reason === "failed"
              ? new LoadError(event.error, event.issues)
              : new Error(event.error),
          );
        // With nothing it asked for left unsettled, the instance is no longer
        // loading — said before the handler hears of it, as the robot is.
        if (!held.pending.some((waiting) => !waiting.unloaded))
          held.loading = undefined;
        if (!held.robot && !held.pending.some(waiting => !waiting.unloaded)) robotIds.delete(event.instance);
      }
      handler?.(event);
    };
  wasm.set_event_handler(dispatch());
  // A right-click over a control is the host's, to open its own menu there:
  // the renderer prevents every context menu on its canvas, and a menu
  // component skips an event already prevented. So one over a control is
  // prevented here, which keeps the browser's own menu shut, kept from the
  // renderer, and sent on as a fresh, unprevented copy from the canvas's
  // container, where a menu wrapped around the scene hears it.
  //
  // Whether it is over a control is read from the overlay at the press,
  // before the scene has seen the press, since a browser may fire the menu
  // event only once the button is released. That reading lasts for the one
  // press: the next press replaces it, and it lapses once the button is up,
  // so a menu opened from the keyboard later is never taken for it.
  canvas.addEventListener(
    "pointerdown",
    (e) => {
      pressedOnControl = e.button !== 0 && overControl;
    },
    { capture: true },
  );
  canvas.addEventListener(
    "pointerup",
    () => {
      setTimeout(() => (pressedOnControl = false));
    },
    { capture: true },
  );
  canvas.addEventListener(
    "contextmenu",
    (e) => {
      if (!e.isTrusted || !pressedOnControl) return;
      pressedOnControl = false;
      e.preventDefault();
      e.stopImmediatePropagation();
      canvas.parentElement?.dispatchEvent(new MouseEvent("contextmenu", e));
    },
    { capture: true },
  );
  return {
    backend,
    canvas,
    robots,
    get loading() {
      const ids = new Set<string>();
      for (const [id, held] of instances) if (held.loading) ids.add(id);
      return ids;
    },
    elementPose(id, element) {
      return wasm.element_pose(id, element);
    },
    setValue(id, target, value, feature) {
      const values = typeof value === "number" ? [value] : value;
      wasm.set_value(id, target, feature ?? "", Float32Array.from(values));
    },
    annotate(command) {
      wasm.annotate(JSON.stringify(command));
    },
    control(command) {
      wasm.control(JSON.stringify(command));
    },
    cancelDrag() {
      wasm.cancel_drag();
    },
    recoverRenderer() {
      wasm.recover_renderer();
    },
    setModifiers({ alt, shift, meta, ctrl }) {
      wasm.set_modifiers(alt, shift, meta, ctrl);
    },
    setPose(id, pose) {
      wasm.set_pose(id, JSON.stringify(pose));
    },
    setSelection(id, elements) {
      wasm.set_selection(id, elements);
    },
    setGhost(id, ghost) {
      wasm.set_ghost(id, ghost ? JSON.stringify(ghost) : "");
    },
    // Screen image calls.
    setScreenImage(id, element, image) {
      if (image === null) {
        wasm.clear_screen_image(id, element);
        return;
      }
      let pixels: ImageData;
      if (image instanceof ImageData) pixels = image;
      else {
        const canvas = document.createElement("canvas");
        canvas.width = image.width;
        canvas.height = image.height;
        const context = canvas.getContext("2d");
        if (!context) throw new Error("a 2D canvas is required to read a screen image");
        context.drawImage(image, 0, 0);
        pixels = context.getImageData(0, 0, image.width, image.height);
      }
      wasm.set_screen_image(id, element, pixels.width, pixels.height,
        new Uint8Array(pixels.data.buffer, pixels.data.byteOffset, pixels.data.byteLength));
    },
    screenState(id, element) {
      return wasm.screen_state(id, element);
    },
    setMounts(id, mounts) {
      wasm.set_mounts(id, JSON.stringify(mounts));
    },
    frame(ids = []) {
      wasm.frame(ids);
    },
    setInertia(on) {
      wasm.set_inertia(on);
    },
    setTheme(theme) {
      wasm.set_theme(theme);
    },
    setEnvironment(environment) {
      wasm.set_environment(environment);
    },
    setBelowFloor(options) {
      wasm.set_below_floor(options ? JSON.stringify(options) : "");
    },
    setActiveArea(area) {
      wasm.set_active_area(Float32Array.from(area ?? []));
    },
    loadFace(id, glb) {
      if (robotIds.has(id)) return Promise.reject(new Error(`${id} already names a robot instance`));
      try { wasm.load_face(id, glb); } catch (error) { return Promise.reject(error); }
      faceIds.add(id);
      return new Promise<void>((resolve, reject) => face(id).pending.push({ resolve, reject }));
    },
    unloadFace(id) {
      wasm.unload_face(id);
      faceIds.delete(id);
      const held = faces.get(id);
      if (!held) return;
      held.loaded = false;
      for (const waiting of held.pending) {
        if (waiting.unloaded) continue;
        waiting.reject(new Error("its face was unloaded"));
        waiting.unloaded = true;
      }
    },
    faceValue(id, target, feature) { return wasm.face_value(id, target, feature ?? ""); },
    unload(id) {
      robotIds.delete(id);
      robots.delete(id);
      wasm.unload(id);
      const held = instances.get(id);
      if (!held) return;
      held.robot = undefined;
      held.loading = undefined;
      // Anything still loading into it is settled now; the scene answers each
      // with a `loadFailed` later. Each stays queued, settled, to take that
      // answer, so a load asked for after this one settles on its own.
      for (const waiting of held.pending) {
        if (waiting.unloaded) continue;
        waiting.retired = true;
        waiting.reject(new Error("its instance was unloaded"));
        waiting.unloaded = true;
      }
    },
    load(id, glb, { key, pose, repair } = {}) {
      if (faceIds.has(id)) return refuseLoad(new Error(`${id} already names a face`));
      const held = instance(id);
      // Compared with the robot last asked for, not only the one showing: a
      // request for the robot showing while another loads must replace that
      // one, or the robot asked for last would not be the one left showing.
      if (key !== undefined) {
        if (held.loading) {
          if (held.loading.key === key) return held.loading.done;
        } else if (held.robot?.key === key) {
          return Promise.resolve();
        }
      }
      try {
        wasm.load(id, glb, JSON.stringify({ key, pose, repair }));
      } catch (error) {
        // Refused at once: what the GLB had comes with the refusal.
        const issues = (error as { issues?: Issue[] } | null)?.issues;
        return refuseLoad(
          Array.isArray(issues)
            ? new LoadError(String((error as Error).message), issues)
            : error,
        );
      }
      robotIds.add(id);
      let request!: Pending;
      const settled = new Promise<void>((resolve, reject) => {
        request = { key, resolve, reject };
        held.pending.push(request);
      });
      const loading = {
        key,
        done: settled.finally(() => {
          if (held.loading === loading) held.loading = undefined;
        }),
      };
      held.loading = loading;
      loadRequests.set(loading.done, request);
      return loading.done;
    },
    onEvent(handler) {
      wasm.set_event_handler(dispatch(handler));
      // mountScene resolves after readiness, so a host subscribes afterwards.
      // Replay that confirmed snapshot without asking the renderer to emit twice.
      try {
        handler(sceneReady);
        if (lost) handler(lost);
      } catch (error) {
        console.error(error);
      }
    },
  };
}
