/** Which GPU interface a scene draws with. */
export type Backend = "webgpu" | "webgl2";

/** The amount of rendering work chosen when a scene starts. */
export type Detail = "full" | "reduced";

/** A current screen's confirmed source; undefined when the screen is absent. */
export interface ScreenState {
  source: "face" | "image" | "none";
  face: string | null;
}

/**
 * How a scene starts. Every field is optional. The theme, environment and
 * active area and camera inertia can be changed later through the handle.
 */
export interface SceneOptions {
  /** Fixed at mount. Automatic uses reduced on software and full otherwise. */
  detail?: Detail;
  /** Cast shadows. On unless turned off. */
  shadows?: boolean;
  theme?: "dark" | "light";
  /**
   * `"sky"` shows a sky, with an aurora under the dark theme; `"stillSky"`
   * holds that aurora at time zero. `"plain"` (the default) is the ground
   * colour all the way up.
   */
  environment?: "plain" | "sky" | "stillSky";
  /**
   * The part of the canvas left visible beside the host's panels,
   * `[x, y, width, height]` in CSS pixels. The camera frames the robots in
   * it. The whole canvas when absent.
   */
  activeArea?: [number, number, number, number];
  /** Physical pixels per CSS pixel, instead of `devicePixelRatio`. */
  scaleFactor?: number;
  /** The camera's starting height above the model, in radians. */
  pitch?: number;
  /** The camera's starting yaw about the model, in radians. */
  angle?: number;
  /** Let camera motion slow to a stop after its input ends. Off when absent. */
  inertia?: boolean;
  /**
   * Draw a held transform control's readings beside it, fixed at mount. On
   * when absent; a page that draws its own tooltip from the overlay's
   * `pointer` turns it off.
   */
  readout?: boolean;
  /** Show what sinks below the floor through it. Not shown when absent. */
  belowFloor?: BelowFloorOptions;
  /**
   * The floor's colour under each theme, as CSS hex colours (`"#1e1e1e"`),
   * fixed at mount. A page sets it to match what surrounds the canvas, so
   * nothing changes colour when the scene appears. The scene's own where
   * absent; under the dark theme it must stay darker than the sky above the
   * hills, about `#282828`, for the hills to show.
   */
  ground?: { dark?: string; light?: string };
  /**
   * The aurora's three colours as CSS hex colours, from its lower edge up,
   * fixed at mount. The aurora shows in the dark theme's sky only. The
   * scene's own where absent.
   */
  aurora?: { colors?: [string, string, string] };
}

/**
 * How the floor shows what has sunk below it: seen through the floor, and
 * past `tolerance` tinted, with a solid line where it sinks past it. On the
 * WebGL 2 backend
 * the floor cannot find what is below it, and is instead half see-through
 * while this is on.
 */
export interface BelowFloorOptions {
  /** A CSS hex colour (`"#ff4d2e"`, the default). */
  color?: string;
  /**
   * How far below the floor, in metres, a surface may go before it is
   * flagged, so a foot standing on the floor is not: 0.005 when absent. A
   * surface sunk less is still seen through the floor, untinted.
   */
  tolerance?: number;
}

/**
 * A box on screen, in CSS pixels of the canvas, with its centre at `x`, `y`.
 */
export interface ScreenBox {
  x: number;
  y: number;
  min_x: number;
  min_y: number;
  max_x: number;
  max_y: number;
}

/** One element's box on screen. */
export interface ElementAnchor extends ScreenBox {
  instance: string;
  /** The element's id, as the robot's `RobotData` declares it. */
  element: string;
  /** The name of the element's glTF node. */
  node: string;
}

export type GizmoKind = "Transform" | "Joint";

/** One gizmo's box on screen, around everything it draws. */
export interface GizmoAnchor {
  /** The key the host gave the gizmo. */
  key: string;
  kind: GizmoKind;
  screen: ScreenBox;
}

/** A transform gizmo's handle, by axis (0, 1, 2 for X, Y, Z), or a joint's. */
export type GizmoHandle =
  | { Arrow: number }
  | { Plane: number }
  | { Ring: number }
  | { Ball: number }
  | "Joint";

/** One amount a gizmo reads, along or about one axis. */
export interface Reading {
  /** 0, 1 or 2 for X, Y or Z; `null` for a joint, whose axis is its own. */
  axis: number | null;
  amount: number;
  unit: "Metres" | "Degrees" | "Factor";
}

/** The gizmo the pointer has. */
export interface GizmoInHand {
  key: string;
  kind: GizmoKind;
  handle: GizmoHandle;
  /** Held in a drag, rather than only under the pointer. */
  held: boolean;
  readings: Reading[];
}

/** What a host needs to draw labels and tooltips over the scene. */
export interface OverlayFrame {
  elements: ElementAnchor[];
  gizmos: GizmoAnchor[];
  pointer: GizmoInHand | null;
}

/**
 * A pose as a driver sees it: Z up, in metres, with the rotation as a
 * quaternion `[x, y, z, w]`.
 */
export interface Pose {
  position: [number, number, number];
  /** No turn when absent. */
  rotation?: [number, number, number, number];
}

/**
 * What a transform control moves: a frame in the scene. A robot's root or one
 * of its elements names the robot by its instance; a goal stands on its own.
 */
export type ControlTarget =
  /** A robot as a whole, by its instance: the name every host's controls take. */
  | { kind: "instance"; instance: string }
  /**
   * @deprecated The same target as `{ kind: "instance" }`, under the name it
   * had before the scene's controls were shared with `@vizij/runtime`'s.
   * Still read, and logged as deprecated; send `"instance"`.
   */
  | { kind: "robot"; instance: string }
  /** One element of a robot, by the id its `RobotData` gives it. */
  | { kind: "element"; instance: string; id: string }
  /** A goal at `pose`, with nothing drawn but the control: an IK target. */
  | { kind: "goal"; pose: Pose };

/**
 * How big a control is: the same on screen however near or far, in CSS
 * pixels, or fixed in the world, in metres, so it shrinks with distance as
 * what it moves does. With no explicit size, controls on a robot use one
 * quarter of its model's largest XY bounds extent, in metres. Goals have no
 * robot association; they default to 0.25 metres. Missing or invalid bounds
 * keep the shared defaults (transform 0.25 metres, joint 0.2 metres).
 * An explicit add/configure size takes precedence over these defaults.
 */
export type ControlSize = { pixels: number } | { metres: number };

/** A control a driver adds. */
export type Control =
  /** A ring or bar on a robot's joint. */
  | {
      kind: "joint";
      /** The robot, by its instance. */
      instance: string;
      /** The joint, by the animatable that drives its value. */
      joint: string;
      /** A CSS hex colour (`"#22c55e"`); the joint's own when absent. */
      color?: string;
      size?: ControlSize;
    }
  | {
      kind: "transform";
      target: ControlTarget;
      size?: ControlSize;
      /** Every mode when absent. */
      modes?: ("translate" | "rotate" | "scale")[];
      /** Handles along the target's own axes rather than the world's. */
      local?: boolean;
      /** The X, Y and Z handles' CSS hex colours; red, green, blue when absent. */
      colors?: [string, string, string];
      /**
       * The X, Y and Z rings' CSS hex colours, where they are not their axes':
       * a ring turns about its axis while its arrow and square move along it,
       * so a host colouring each handle by the value it edits can colour the
       * rings apart. Each ring in its axis's colour when absent.
       */
      ringColors?: [string, string, string];
      /**
       * The directions the X, Y and Z rings turn about, where they are not
       * their axes', each `[x, y, z]` in the driver's frame: the world's (Z
       * up), or the target's own when `local`. They need not be square to one
       * another. A host editing a rotation as euler angles gives each ring
       * the axis its angle turns about, so turning a ring changes that angle
       * alone; a drag turns about its ring's axis as the drag began. Two
       * rings given one direction, as euler angles in gimbal lock give them,
       * share a circle: a press there takes the hovered ring or else the
       * earlier, and the later cannot be picked apart until their directions
       * part. Either turns the target the same way while they coincide. Each
       * ring about its axis when absent.
       */
      ringAxes?: [
        [number, number, number],
        [number, number, number],
        [number, number, number],
      ];
      /**
       * The frame the arrows, squares and balls stand in, where it is not the
       * world's or, when `local`, the target's own: its turn as
       * `[x, y, z, w]` in the driver's frame, as a pose's rotation is. A host
       * editing a value kept in a frame of its own (a goal held in a robot's
       * base frame, say) gives that frame, so each arrow moves the value along
       * one of its axes and a drag reads that axis's change. The rings keep
       * to `local` and `ringAxes`. In the world's, or the target's own when
       * `local`, when absent.
       */
      axesFrame?: [number, number, number, number];
      /**
       * Turns each arrow, with its square and ball, to the side of its axis
       * facing the camera. Absent, they stay on the positive side, so each
       * arrow shows which way its axis runs.
       */
      faceViewer?: boolean;
    };

/**
 * Where a point of an annotation is: a position in the world (Z up, metres),
 * or an element of a robot, by its instance and the id its `RobotData` gives
 * it, with an offset in the element's own axes. A point on an element
 * follows it.
 */
export type AnnotationMount =
  | { kind: "world"; position: [number, number, number] }
  | {
      kind: "element";
      instance: string;
      id: string;
      offset?: [number, number, number];
    };

/**
 * Something drawn in the scene to mark what it shows, which takes no pointer
 * and draws over everything, as a control does. Where an annotation is
 * mounted and which way an arrow points are separate: an arrow on a foot
 * can point down in the world (`frame: "world"`) or along the foot's own
 * axes as it turns (`frame: "mount"`).
 */
export type Annotation =
  /** A line from one point to another. */
  | {
      kind: "line";
      from: AnnotationMount;
      to: AnnotationMount;
      /** A CSS hex colour; white when absent. */
      color?: string;
      dashed?: boolean;
    }
  /**
   * An arrow from a point along `direction`, whose length is the arrow's
   * length in metres. Its head is a transform control's arrowhead at `size`.
   */
  | {
      kind: "arrow";
      at: AnnotationMount;
      direction: [number, number, number];
      /** The frame `direction` is in; the world's when absent. */
      frame?: "world" | "mount";
      color?: string;
      size?: ControlSize;
    }
  /**
   * A dot at a point; `size` is its diameter, 12 pixels when absent. With
   * `ground`, it stands on the floor below its point.
   */
  | {
      kind: "marker";
      at: AnnotationMount;
      color?: string;
      size?: ControlSize;
      ground?: boolean;
    }
  /**
   * Lines through points in order, back to the first when `closed`. With
   * `ground`, every point drops to the floor (Z 0).
   */
  | {
      kind: "path";
      points: AnnotationMount[];
      closed?: boolean;
      color?: string;
      dashed?: boolean;
      ground?: boolean;
    }
  /**
   * An area within points in order, filled (`fill` its opacity, 0.3 when
   * absent) and outlined unless `outline` is false. Its points are taken to
   * lie in one plane. With `ground`, every point drops to the floor: a
   * polygon through a robot's feet is then its support polygon.
   */
  | {
      kind: "polygon";
      points: AnnotationMount[];
      color?: string;
      fill?: number;
      outline?: boolean;
      ground?: boolean;
    };

/**
 * An instruction about one annotation, by the host's key for it: setting a
 * key again replaces what it drew.
 */
export type AnnotationCommand =
  | { op: "set"; key: string; annotation: Annotation }
  | { op: "remove"; key: string };

/**
 * An instruction about one control, by the driver's key for it, which is
 * unique in the scene: an Arora path, say.
 */
export type ControlCommand =
  | { op: "add"; key: string; control: Control }
  | { op: "remove"; key: string }
  | { op: "show"; key: string; visible: boolean }
  /** Moves a transform control's target to `pose`, in the world. */
  | {
      op: "setPose";
      key: string;
      pose: Pose;
      /** The target's scale along its own axes; kept as it is when absent. */
      scale?: [number, number, number];
    }
  /**
   * Changes a control in place: a joint control's `color`, a transform
   * control's `colors`, `ringColors`, `ringAxes`, `axesFrame`, `local` and
   * `faceViewer`, and for either `size`, `opacity` and `interactive`. What is
   * absent stays as it is.
   */
  | {
      op: "configure";
      key: string;
      color?: string;
      colors?: [string, string, string];
      /** A transform control's rings' colours from now on; send their axes' colours to undo. */
      ringColors?: [string, string, string];
      /**
       * A transform control's rings' axes from now on, as an add takes them.
       * Cheap to send every frame they move, as a host whose rings follow
       * euler angles does. The same axes again change nothing on the control,
       * but every configure wakes the scene for a frame, so send them only
       * when they change. Send
       * `[[1, 0, 0], [0, 1, 0], [0, 0, 1]]` to turn the rings about their
       * axes again.
       */
      ringAxes?: [
        [number, number, number],
        [number, number, number],
        [number, number, number],
      ];
      /**
       * The frame a transform control's arrows stand in from now on, as an
       * add takes it, or `null` to stand them as `local` says again. Cheap to
       * send every frame it moves, as `ringAxes` are; the same frame again
       * changes nothing on the control, but every configure wakes the scene
       * for a frame, so send it only when it changes.
       */
      axesFrame?: [number, number, number, number] | null;
      local?: boolean;
      faceViewer?: boolean;
      size?: ControlSize;
      /**
       * From 0 to 1, faded to evenly over a fifth of a second (longer while the
       * scene draws fewer than thirty frames a second), so send the value
       * wanted once; sent with the control's `add`, the control first shows
       * at it. Multiplies any alpha the control's colours carry. How
       * the control looks only: a faded control still takes the pointer.
       */
      opacity?: number;
      /**
       * `false` and the control takes no hover, press or drag: the pointer
       * reaches the robot and the view behind it, and a drag in hand ends.
       * A `highlight` still shows on it.
       */
      interactive?: boolean;
    }
  /**
   * Draws a control toward the look of the one under the pointer, or stops:
   * for a host pointing at it from elsewhere, such as its row in a list.
   * `handle` names one handle of a transform control, as the overlay names
   * it; the whole control when absent. `strength`, from 0 to 1, is how far
   * toward that look it is drawn while `on`: all the way when absent. A
   * transform handle part way keeps its resting shape and takes that share
   * of the in-hand colour and opacity; a joint control part way shows its
   * in-hand look over its resting one at that share of its opacity. A later
   * highlight for the same handle, or the whole control, replaces the
   * strength.
   */
  | {
      op: "highlight";
      key: string;
      handle?: GizmoHandle;
      on: boolean;
      strength?: number;
    };

/**
 * The modifier keys held, as the host has them. The scene cannot read them
 * itself: its canvas sees keys only while it has focus. So the host passes
 * them in (`scene.setModifiers`), from its own pointer and keyboard events.
 * The scene gives them no meaning: it stamps them on each `control` and
 * `pick` event for the driver to act on.
 */
export interface Modifiers {
  alt: boolean;
  shift: boolean;
  meta: boolean;
  ctrl: boolean;
}

/**
 * A drag on a control: what it asks its target to become. **Nothing has
 * moved**: the driver writes the joint's value, or sets the pose, if it wants
 * the change.
 *
 * Each drag sends one `start`, a `move` for each frame its value changes,
 * and exactly one closing event, after which nothing more is sent for it:
 *
 * - `end` when the pointer lets go: the drag is finished, at its last value;
 * - `cancel` when it is abandoned instead: by the host (`scene.cancelDrag`),
 *   or by its control being removed, replaced, hidden or made not
 *   `interactive` while the button is down. A `cancel` carries no value,
 *   pose or scale: the driver drops whatever the drag previewed.
 */
export interface ControlEvent {
  key: string;
  phase: "start" | "move" | "end" | "cancel";
  /**
   * The drag this belongs to: the same on every event of one drag, and
   * different from every other drag's in the scene.
   */
  gesture: number;
  /** The modifier keys the host said were held when it was sent. */
  modifiers: Modifiers;
  /**
   * The handle the drag is on, which says what the pose's change is: a move
   * along an arrow, a turn about a ring, and so on. `"Joint"` on a joint
   * control's drag; absent on a `cancel`.
   */
  handle?: GizmoHandle;
  /** A joint control's value; absent on a `cancel`. */
  value?: number;
  /** A transform control's target's pose, in the world; absent on a `cancel`. */
  pose?: Required<Pose>;
  /**
   * A transform control's target's scale, along its own axes; absent on a
   * `cancel`.
   */
  scale?: [number, number, number];
}

/**
 * Why a renderer stopped: its GPU device was lost, or the GPU reported an
 * out-of-memory, validation or internal error about the scene's work.
 */
export type RendererLossReason = "deviceLost" | "outOfMemory" | "validation" | "internal";

/** Something the scene reports, by its `type`. */
export type SceneEvent =
  /** The face has indexed its animatables; this does not claim GPU pixels. */
  | { type: "faceLoaded"; face: string; animatables: { id: string; name: string }[] }
  | { type: "faceLoadFailed"; face: string; error: string }
  /** The renderer has started, once per mount; replayed to a newly set handler. */
  | {
      type: "sceneReady";
      backend: Backend;
      adapter: string;
      software: boolean;
      detail: Detail;
      fellBack?: string;
    }
  /**
   * The renderer stopped, and the canvas keeps its last frame: the GPU
   * device was lost (`deviceLost`: a browser destroys a background tab's
   * device to reclaim memory), or the GPU rejected the scene's work. The
   * scene keeps running, drawing nothing, until the page asks for a rebuild
   * (`scene.recoverRenderer`). Sent once per stop.
   */
  | { type: "rendererLost"; reason: RendererLossReason; message: string }
  /** A rebuilt renderer has its new device, and draws from the next frame. */
  | { type: "rendererRestored"; backend: Backend; adapter: string }
  /** Sent each frame the overlay changed. */
  | ({ type: "overlay" } & OverlayFrame)
  /**
   * A click on a robot, by its instance: the element under it, or `null` for
   * a click that hit no element. `path` is its root-first chain of element
   * ids, empty for a miss; `modifiers` are what the host last set.
   */
  | {
      type: "pick";
      instance: string;
      element: string | null;
      path: string[];
      modifiers: Modifiers;
    }
  /** The element under the pointer changed; sent at most once per frame. */
  | {
      type: "hover";
      instance: string | null;
      element: string | null;
      path: string[];
    }
  /** A drag on a control the driver added. */
  | ({ type: "control" } & ControlEvent)
  /**
   * A press with a button other than the primary on a control's handle,
   * which is the host's to act on: it moves nothing and turns no view.
   * `position` is in the canvas's CSS pixels. A right-click over a control
   * also reaches the page as an ordinary `contextmenu` event, not prevented,
   * so a context menu wrapped around `<Scene>` opens there.
   */
  | {
      type: "controlPress";
      key: string;
      handle: GizmoHandle;
      button: "secondary" | "middle";
      position: [number, number];
    }
  /**
   * A robot loaded whole and showing in its instance, with its joints and
   * its elements, each with the name its author gave it (`""` where
   * unnamed). `load`'s promise resolves from this.
   */
  | ({ type: "loaded" } & ShownRobot)
  /**
   * A robot showing in its instance has been drawn as it will be: every mesh
   * of it in the camera's view with its pipeline compiled (or failed for
   * good, which the renderer logs), and the frame done. After `loaded`: a
   * robot can be loaded and still drawing nothing while its pipelines
   * compile. `drawn` is false when the scene gave up waiting to see that.
   */
  | { type: "ready"; instance: string; drawn: boolean }
  /**
   * A load into an instance that did not finish, and why: the GLB failed, a
   * later load into the same instance replaced it, or the instance was
   * unloaded. Whatever the instance showed before still shows. `load`'s
   * promise rejects from this.
   */
  | {
      type: "loadFailed";
      instance: string;
      key?: string;
      error: string;
      /**
       * Why: `failed` when the GLB could not be loaded; `replaced` or
       * `unloaded` when a later load into the instance, or its unload, ended
       * it first.
       */
      reason: "failed" | "replaced" | "unloaded";
      /**
       * What the GLB had that a repair fixes: an unrepaired `nodeTransforms`
       * is why the scene refuses a GLB.
       */
      issues: Issue[];
    };

/**
 * A repair `load` can make to a GLB before it loads, each fixing one defect
 * that makes renderers disagree about a file. None is made unless asked.
 *
 * - `nodeTransforms`: node transforms written with `null` components, which
 *   the scene refuses (three.js draws such a node unrotated). Rebuilt from
 *   the origin of the joint the node carries.
 * - `zeroVertexColours`: `COLOR_0` attributes that are zero on every vertex,
 *   which glTF draws black (three.js ignores them unless a material sets
 *   `vertexColors`). Dropped.
 */
export type Repair = "nodeTransforms" | "zeroVertexColours";

/**
 * A defect a load found in its GLB: the repair that fixes it, how many
 * places it is in (nodes, or primitives), and whether this load made the
 * repair. A host can offer an unrepaired one as a fix for a model that draws
 * wrongly.
 */
export interface Issue {
  repair: Repair;
  count: number;
  repaired: boolean;
}

/** A robot showing in an instance, as its `loaded` event described it. */
export interface ShownRobot {
  instance: string;
  key?: string;
  /**
   * The size its joint rings take from its bounds, for the other controls a
   * host hangs on this robot (a target's handles) so they match. Absent
   * without bounds, and for a model with no robot root (no `RobotData`),
   * which has no joints, rig or elements for a control to be hung on.
   */
  controlSize?: ControlSize;
  joints: Joint[];
  /** Each element's authored name (`""` if unnamed) and parent id (`null` for a root). */
  elements: { id: string; name: string; parent: string | null }[];
  /** Screens in element order, with dimensions in pixels. Empty when none. */
  screens: { element: string; width: number; height: number }[];
  /** What its GLB had that a repair fixes; empty for a clean GLB. */
  issues: Issue[];
}

/** One of a robot's joints, as its `RobotData` declares it. */
export interface Joint {
  name: string;
  kind: "revolute" | "continuous" | "prismatic" | "fixed";
  /** The element the joint moves, by its `RobotData` id. */
  element: string;
  /**
   * The animatable to write with `setValue` to move it, and the `joint` a
   * joint control on it names. Absent for a joint that is not animated; joints that mimic
   * one another share their leader's.
   */
  animatable?: string;
  /**
   * Present on a joint that follows another: it stands at
   * `value * multiplier + offset` of its animatable's value.
   */
  mimic?: { multiplier: number; offset: number };
  /** The limits, absent where the joint has none. */
  min?: number;
  max?: number;
  default: number;
}

/**
 * A value for one feature: one number (a joint's angle or travel) or three
 * (a translation, an euler rotation, a linear RGB colour).
 */
export type FeatureValue = number | [number, number, number];

/**
 * How a robot drawn as a ghost shows (`scene.setGhost`). What is left out
 * comes from the scene's look: each element in its own colour washed toward
 * white, nearly clear facing the camera and near-opaque at its outline, drawn
 * over everything.
 */
export interface GhostOptions {
  /** A CSS hex colour every element is drawn in, in place of its own. */
  color?: string;
  /** A CSS hex colour the ghost is washed toward. */
  wash?: string;
  /** How opaque the outline is, against the scene's: two is twice as opaque. */
  rim?: number;
  /** How opaque the whole ghost is, from 0 to 1: what a page fades it by. */
  opacity?: number;
  /**
   * `"overEverything"`, as a ghost beside its own robot wants to be drawn, or
   * `"tested"`, hidden by the solid robots and scene in front of it, as the
   * poses of a trace want to be. Ghosts do not hide one another: overlapping
   * ghosts show through each other either way.
   */
  depth?: "overEverything" | "tested";
}

/** Content assigned once to an element of an instance, retained across swaps. */
export type Mount =
  | { element: string; face: string }
  | { element: string; instance: string };
