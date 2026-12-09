//! The browser host for the scene: the wasm module `@semio/scene` loads.
//!
//! A page calls [`mount`] once with a canvas, which starts an empty scene,
//! then loads robots into it with [`load`], each under an instance id the page
//! chooses, drives them with [`set_value`] and [`control`], and hears from the
//! scene through the handler it gives [`set_event_handler`]. Everything about
//! a robot names its instance.
//!
//! **One scene per page, for the life of the page.** Bevy's windowing runs on
//! winit, and winit allows one event loop per page and never returns from it,
//! so a second `mount` is refused rather than attempted. A host that shows and
//! hides the scene keeps its canvas mounted and hides that.
//!
//! Each GLB is handed over as bytes and served to Bevy's asset server from
//! memory, so the page decides where a robot comes from (a URL, an upload, a
//! database) and the scene never fetches anything itself.

use std::cell::RefCell;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use arora_scene::aurora::Aurora;
use arora_scene::controls::{
    ControlCommand, ControlCommands, ControlEvent, ControlEvents, ControlPress, ControlPresses,
    GizmoDrags, Modifiers,
};
use arora_scene::controls::{Pose, ScenePose};
use arora_scene::hidden::PauseWhileHiddenPlugin;
use arora_scene::redraw::RedrawOnChangePlugin;
use arora_scene::renderer::{RendererHealth, RendererRecoveryPlugin};
use arora_scene::robots::{
    Mount, MountOf, Outcome, Repair, RobotLoad, RobotRequest, RobotRequests,
};
use arora_scene::screens::ScreenPixelScale;
use arora_scene::stage::{BelowFloor, Environment, Palette, Theme};
use arora_scene::values::{ApplyValues, ValueWrite, ValueWrites};
use arora_scene::{Detail, SceneOptions, ScenePlugin};
use arora_visuals::active_area::ActiveArea;
use arora_visuals::annotation::{AnnotationCommand, AnnotationCommands};
use arora_visuals::camera_input::CameraBindings;
use arora_visuals::instance::{ElementNode, ElementOf, EntityInstance, InstanceIndex, Superseded};
use arora_visuals::overlay::Overlay;
use arora_visuals::pick::{ElementMeshes, Picked};
use arora_visuals::select::Selection;
use arora_visuals::transform_gizmo::GizmoPointer;
use arora_visuals::value::Decoded;
use bevy::asset::io::memory::{Dir, MemoryAssetReader};
use bevy::asset::io::AssetSourceBuilder;
use bevy::asset::AssetMetaCheck;
use bevy::camera::RenderTarget;
use bevy::ecs::system::SystemParam;
use bevy::picking::hover::HoverMap;
use bevy::picking::pointer::{PointerId, PointerLocation};
use bevy::prelude::*;
use bevy::render::renderer::RenderAdapterInfo;
use bevy::window::WindowResolution;
use bevy::winit::{EventLoopProxyWrapper, WinitUserEvent};
use serde::{Deserialize, Serialize};
use wasm_bindgen::prelude::*;

// One backend per module. Code gated on `webgpu` assumes the WebGPU backend
// alone: the device-loss wake would replace the GLES backend's single
// device-lost callback in a module built with both.
#[cfg(all(feature = "webgpu", feature = "webgl2"))]
compile_error!("build the module with one of the `webgpu` and `webgl2` features, not both");

#[cfg(feature = "bench")]
mod bench;

mod faces;

/// The asset source robots are served from.
const SOURCE: &str = "memory";

/// The memory robots are served from, once the scene is mounted.
static ROBOTS: Mutex<Option<Served>> = Mutex::new(None);

/// Robots' bytes, served by path, with how many loads still need each.
///
/// A path's bytes stay while any load of them has yet to end, either way:
/// removed while the asset server is still reading them, they fail the load
/// they were for. Loads of the same bytes share a path ([`content_path`]),
/// and the asset server reads after the frame a load is asked in, so one load
/// ending — replaced, unloaded, or loaded — must not take the bytes from
/// another of the same robot still waiting to be read. Once no load needs
/// them they go: a robot that has loaded is held by the asset server, and a
/// later load puts its bytes back before it is asked for.
#[derive(Clone, Default)]
struct Served {
    dir: Dir,
    loads: std::collections::HashMap<String, usize>,
}

impl Served {
    /// Serves `bytes` at `path` for one more load.
    fn serve(&mut self, path: &str, bytes: Vec<u8>) {
        self.dir.insert_asset(Path::new(path), bytes);
        *self.loads.entry(path.to_string()).or_default() += 1;
    }

    /// One load of `path` has ended; its bytes go once no load needs them.
    fn release(&mut self, path: &str) {
        let Some(count) = self.loads.get_mut(path) else {
            return;
        };
        *count -= 1;
        if *count == 0 {
            self.loads.remove(path);
            self.dir.remove_asset(Path::new(path));
        }
    }
}

/// What the page asked of the robots since the last frame, in order.
static REQUESTS: Mutex<Vec<Request>> = Mutex::new(Vec::new());

enum Request {
    Robot(Box<RobotRequest>),
    Frame(Vec<String>),
    Theme(Theme),
    Environment(Environment),
    BelowFloor(BelowFloor),
    Area(Option<Rect>),
    CancelDrag,
    Modifiers(Modifiers),
    Inertia(bool),
    // Screen image calls.
    ScreenImage(arora_scene::screens::ScreenImageRequest),
    // Render-only face calls share the ordered host request queue.
    Face(faces::FaceRequest),
}

/// What the floor shows of whatever has sunk below it, as JSON from the page.
#[derive(Deserialize, Default)]
#[serde(default)]
struct BelowFloorOptions {
    /// A CSS hex colour; the scene's warning colour when absent.
    color: Option<String>,
    /// How far below the floor, in metres, a surface may go unflagged.
    tolerance: Option<f32>,
}

impl BelowFloorOptions {
    /// The floor's setting, shown.
    fn shown(self) -> Result<BelowFloor, JsValue> {
        let mut below = BelowFloor {
            show: true,
            ..default()
        };
        if let Some(colour) = self.color {
            below.colour = Srgba::hex(&colour)
                .map_err(|e| error(format!("{colour:?} is not a colour: {e}")))?
                .into();
        }
        if let Some(tolerance) = self.tolerance {
            if !(tolerance.is_finite() && tolerance >= 0.0) {
                return Err(error("a tolerance is a distance of zero or more"));
            }
            below.tolerance = tolerance;
        }
        Ok(below)
    }
}

/// The floor's colour under each theme, as JSON from the page.
#[derive(Deserialize, Default)]
#[serde(default)]
struct GroundOptions {
    dark: Option<String>,
    light: Option<String>,
}

impl GroundOptions {
    /// The scene's palette with the page's ground colours in it.
    fn palette(&self) -> Result<Palette, JsValue> {
        let mut palette = Palette::default();
        for (theme, colour) in [(Theme::Dark, &self.dark), (Theme::Light, &self.light)] {
            if let Some(colour) = colour {
                palette.look_mut(theme).ground = Srgba::hex(colour)
                    .map_err(|e| error(format!("{colour:?} is not a colour: {e}")))?
                    .into();
            }
        }
        Ok(palette)
    }
}

/// The aurora's colours, as JSON from the page.
#[derive(Deserialize, Default)]
#[serde(default)]
struct AuroraOptions {
    colors: Option<[String; 3]>,
}

impl AuroraOptions {
    /// The scene's aurora with the page's colours in it.
    fn aurora(&self) -> Result<Aurora, JsValue> {
        let mut aurora = Aurora::default();
        if let Some(colours) = &self.colors {
            for (slot, colour) in aurora.colours.iter_mut().zip(colours) {
                *slot = Srgba::hex(colour)
                    .map_err(|e| error(format!("{colour:?} is not a colour: {e}")))?
                    .into();
            }
        }
        Ok(aurora)
    }
}

/// How a load is asked for, as JSON from the page. Every field is optional.
#[derive(Deserialize, Default)]
#[serde(default)]
struct LoadOptions {
    /// The page's name for the content, handed back in the load's events.
    /// Deciding that a load of what an instance already shows is a repeat is
    /// the package's, which compares keys before it calls.
    key: Option<String>,
    /// Where the robot stands, Z up, in metres. Absent, it stands where the
    /// robot it replaces stood, or at the origin.
    pose: Option<Pose>,
    /// The repairs to make to the GLB before it loads (`"nodeTransforms"`,
    /// `"zeroVertexColours"`). None is made unasked; the load's events report
    /// what the GLB had either way, so the page can offer a repair.
    repair: Vec<Repair>,
}

/// Loads the robot in `glb` into the instance `instance`, the page's own name
/// for it, with `options` as JSON (`{ key, pose }`). Under a new id it adds a
/// robot; under one the scene shows it swaps that robot, which keeps showing
/// until this one has loaded whole and then goes, with the controls on its
/// joints and elements. A `loaded` or `loadFailed` event naming the instance
/// says how it ended. Refused at once if `glb` declares nothing the scene can
/// read.
#[wasm_bindgen]
pub fn load(instance: String, glb: Vec<u8>, options: String) -> Result<(), JsValue> {
    let options: LoadOptions = match options.as_str() {
        "" => LoadOptions::default(),
        json => serde_json::from_str(json).map_err(error)?,
    };
    let mut robots = ROBOTS.lock().unwrap();
    let Some(served) = robots.as_mut() else {
        return Err(error("the scene is not mounted yet"));
    };
    // Repaired before it is named, so the same repaired bytes share a path
    // and a load of them is served what the asset server already holds.
    let (glb, issues) = arora_scene::robots::repair(glb, &options.repair);
    let path = content_path(&glb);
    let mut load = RobotLoad::read(instance, options.key, asset_id(&path), &glb)
        .map_err(|e| load_error(format!("{e:#}"), &issues))?;
    load.pose = options.pose;
    load.asset.issues = issues;
    served.serve(&path, glb);
    REQUESTS
        .lock()
        .unwrap()
        .push(Request::Robot(Box::new(RobotRequest::Load(load))));
    wake();
    Ok(())
}

/// Takes the robot in the instance `instance` away, with the controls on it
/// and anything still loading into it.
#[wasm_bindgen]
pub fn unload(instance: String) {
    REQUESTS
        .lock()
        .unwrap()
        .push(Request::Robot(Box::new(RobotRequest::Unload(instance))));
    wake();
}

// Render-only face calls.
/// Loads a face's RobotData without a device or runtime. Its result arrives
/// as faceLoaded or faceLoadFailed, independently of GPU drawing readiness.
#[wasm_bindgen]
pub fn load_face(face: String, glb: Vec<u8>) -> Result<(), JsValue> {
    if ROBOTS.lock().unwrap().is_none() {
        return Err(error("the scene is not mounted yet"));
    }
    faces::validate(&glb).map_err(error)?;
    REQUESTS
        .lock()
        .unwrap()
        .push(Request::Face(faces::FaceRequest::Load { face, glb }));
    wake();
    Ok(())
}

/// Unloads only face content under this id; another kind keeps its namespace.
#[wasm_bindgen]
pub fn unload_face(face: String) {
    REQUESTS
        .lock()
        .unwrap()
        .push(Request::Face(faces::FaceRequest::Unload(face)));
    wake();
}

/// Reads what the face layer actually received, without queueing a request.
#[wasm_bindgen]
pub fn face_value(face: &str, target: &str, feature: &str) -> JsValue {
    match faces::value(face, target, (!feature.is_empty()).then_some(feature)) {
        Some(Decoded::Scalar(value)) => JsValue::from_f64(value as f64),
        Some(Decoded::Triple(values)) => {
            let array = js_sys::Array::new();
            for value in values {
                array.push(&JsValue::from_f64(value as f64));
            }
            array.into()
        }
        None => JsValue::UNDEFINED,
    }
}

// Screen image calls.
/// Supplies external RGBA pixels, stretched to an existing screen. A mounted
/// renderer keeps its separate drawn target while these pixels are shown.
#[wasm_bindgen]
pub fn set_screen_image(
    instance: String,
    element: String,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
) -> Result<(), JsValue> {
    let image = arora_scene::screens::ScreenImage::new(width, height, rgba).map_err(error)?;
    REQUESTS.lock().unwrap().push(Request::ScreenImage(
        arora_scene::screens::ScreenImageRequest::Set(instance, element, image),
    ));
    wake();
    Ok(())
}

/// Restores the screen's drawn target.
#[wasm_bindgen]
pub fn clear_screen_image(instance: String, element: String) {
    REQUESTS.lock().unwrap().push(Request::ScreenImage(
        arora_scene::screens::ScreenImageRequest::Clear(instance, element),
    ));
    wake();
}

/// Moves the robot in the instance `instance` to `pose`, as JSON
/// (`{ position, rotation }`, Z up, in metres, the rotation a quaternion
/// `[x, y, z, w]`).
#[wasm_bindgen]
pub fn set_pose(instance: String, pose: String) -> Result<(), JsValue> {
    let pose: Pose = serde_json::from_str(&pose).map_err(error)?;
    REQUESTS
        .lock()
        .unwrap()
        .push(Request::Robot(Box::new(RobotRequest::Pose(instance, pose))));
    wake();
    Ok(())
}

/// Outlines the elements `elements` of the instance `instance`, by their
/// `RobotData` ids, in place of whatever it outlined before; none clears it.
/// A selection is the page's and is kept, by the instance, across a swap.
#[wasm_bindgen]
pub fn set_selection(instance: String, elements: Vec<String>) {
    let elements = elements.iter().map(Selection::of).collect();
    REQUESTS
        .lock()
        .unwrap()
        .push(Request::Robot(Box::new(RobotRequest::Select(
            instance, elements,
        ))));
    wake();
}

/// Draws the robot in the instance `instance` as a ghost, with `options` as
/// JSON (`{ color, wash, rim, opacity, depth }`, all optional), or takes
/// the page's ghost off for none: its style goes, and the ghost too unless
/// the robot was one before the page asked. Kept, by the instance, across a
/// swap; asked again with a
/// new style, the ghost changes from the next frame, so a page fades one by
/// asking for it with its opacity falling.
#[wasm_bindgen]
pub fn set_ghost(instance: String, options: String) -> Result<(), JsValue> {
    let style = match options.as_str() {
        "" => None,
        json => Some(
            serde_json::from_str::<arora_scene::ghosts::GhostOptions>(json)
                .map_err(error)?
                .style()
                .map_err(error)?,
        ),
    };
    REQUESTS
        .lock()
        .unwrap()
        .push(Request::Robot(Box::new(RobotRequest::Ghost(
            instance, style,
        ))));
    wake();
    Ok(())
}

/// The two public mount shapes, read without an extra tag in the page's JSON.
#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum MountOptions {
    Face { element: String, face: String },
    Instance { element: String, instance: String },
}

impl From<MountOptions> for Mount {
    fn from(mount: MountOptions) -> Self {
        match mount {
            MountOptions::Face { element, face } => Self {
                element,
                of: MountOf::Face(face),
            },
            MountOptions::Instance { element, instance } => Self {
                element,
                of: MountOf::Instance(instance),
            },
        }
    }
}

/// Sets an instance's mounts once, with the list as JSON. A face may be
/// loaded before or after the parent. Kept across a swap, dropped on unload;
/// mounting another instance is accepted as input but logged and ignored.
#[wasm_bindgen]
pub fn set_mounts(instance: String, mounts: String) -> Result<(), JsValue> {
    let mounts: Vec<MountOptions> = serde_json::from_str(&mounts).map_err(error)?;
    REQUESTS
        .lock()
        .unwrap()
        .push(Request::Robot(Box::new(RobotRequest::Mounts(
            instance,
            mounts.into_iter().map(Mount::from).collect(),
        ))));
    wake();
    Ok(())
}

/// Moves the camera to fit the robots in `instances`, or every robot for
/// none, as it fits the robots present when the scene first has robots.
#[wasm_bindgen]
pub fn frame(instances: Vec<String>) {
    REQUESTS.lock().unwrap().push(Request::Frame(instances));
    wake();
}

/// Lets camera motion slow to a stop after the input ends, or stop with it.
#[wasm_bindgen]
pub fn set_inertia(on: bool) {
    REQUESTS.lock().unwrap().push(Request::Inertia(on));
    wake();
}

/// Sets the theme: `"dark"` or `"light"`.
#[wasm_bindgen]
pub fn set_theme(theme: &str) -> Result<(), JsValue> {
    let theme = match theme {
        "dark" => Theme::Dark,
        "light" => Theme::Light,
        other => return Err(error(format!("unknown theme {other:?}"))),
    };
    REQUESTS.lock().unwrap().push(Request::Theme(theme));
    wake();
    Ok(())
}

/// Sets the environment: `"plain"`, the ground colour all the way up,
/// `"sky"`, which under the dark theme shows the aurora, or `"stillSky"`,
/// the same sky with its aurora held still.
#[wasm_bindgen]
pub fn set_environment(environment: &str) -> Result<(), JsValue> {
    let environment = match environment {
        "plain" => Environment::Plain,
        "sky" => Environment::Sky,
        "stillSky" => Environment::StillSky,
        other => return Err(error(format!("unknown environment {other:?}"))),
    };
    REQUESTS
        .lock()
        .unwrap()
        .push(Request::Environment(environment));
    wake();
    Ok(())
}

/// Shows what has sunk below the floor through it, with `options` as JSON
/// (`color`, `tolerance`), or stops showing it for an empty string.
#[wasm_bindgen]
pub fn set_below_floor(options: &str) -> Result<(), JsValue> {
    let below = if options.is_empty() {
        BelowFloor::default()
    } else {
        serde_json::from_str::<BelowFloorOptions>(options)
            .map_err(error)?
            .shown()?
    };
    REQUESTS.lock().unwrap().push(Request::BelowFloor(below));
    wake();
    Ok(())
}

/// Sets the part of the canvas left visible beside the host's panels,
/// `[x, y, width, height]` in CSS pixels, which the camera frames the robots
/// in, easing there from an area set before; the first is taken at once,
/// and none gives the whole canvas back at once.
#[wasm_bindgen]
pub fn set_active_area(area: Vec<f32>) -> Result<(), JsValue> {
    let area = match area.as_slice() {
        [] => None,
        [x, y, w, h] => Some(Rect::new(*x, *y, x + w, y + h)),
        _ => return Err(error("an active area is [x, y, width, height]")),
    };
    REQUESTS.lock().unwrap().push(Request::Area(area));
    wake();
    Ok(())
}

/// Where a robot's bytes are served from, named by what they hold. A load of
/// bytes another instance already shows is then answered with the robot the
/// asset server holds, its meshes and materials shared rather than read and
/// uploaded again; different bytes never share a path, so a robot edited
/// under the same key is read afresh. The content decides rather than the
/// host's key for that reason: a key names what a host means to show, not
/// what the bytes are.
fn content_path(glb: &[u8]) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    glb.hash(&mut hasher);
    format!("robot-{:016x}-{}.glb", hasher.finish(), glb.len())
}

/// Lets go of the bytes a load no longer needs once it has ended.
fn release_bytes(outcome: &Outcome) {
    let mut robots = ROBOTS.lock().unwrap();
    let (Some(served), Some(path)) = (robots.as_mut(), outcome.glb().strip_prefix(&asset_id("")))
    else {
        return;
    };
    served.release(path);
}

/// How the asset server names the robot served at `path`.
fn asset_id(path: &str) -> String {
    format!("{SOURCE}://{path}")
}

/// Hands what the page asked since the last frame to the scene, in order.
#[allow(clippy::too_many_arguments)]
fn take_requests(
    mut requests: ResMut<RobotRequests>,
    mut stage: ResMut<arora_scene::stage::Stage>,
    mut below: ResMut<BelowFloor>,
    mut drags: ResMut<GizmoDrags>,
    mut modifiers: ResMut<Modifiers>,
    mut screen_images: ResMut<arora_scene::screens::ScreenImages>,
    roots: Query<&arora_scene::robots::RobotAsset>,
    faces: Res<faces::Faces>,
    mut face_requests: ResMut<faces::FaceRequests>,
    mut refused: ResMut<faces::RefusedRobotLoads>,
    cameras: Query<Entity, With<arora_scene::OrbitCamera>>,
    mut bindings: Query<&mut CameraBindings, With<arora_scene::OrbitCamera>>,
    mut commands: Commands,
) {
    let mut namespace =
        faces::Namespace::for_frame(roots.iter().map(|asset| asset.instance.as_str()), &faces);
    for request in std::mem::take(&mut *REQUESTS.lock().unwrap()) {
        match request {
            Request::Frame(instances) => requests.frame = Some(instances),
            Request::Theme(theme) => stage.theme = theme,
            Request::Environment(environment) => stage.environment = environment,
            Request::BelowFloor(setting) => {
                if *below != setting {
                    *below = setting;
                }
            }
            Request::Area(area) => {
                for camera in &cameras {
                    match area {
                        Some(area) => commands.entity(camera).insert(ActiveArea(area)),
                        None => commands.entity(camera).remove::<ActiveArea>(),
                    };
                }
            }
            Request::Robot(request) => match *request {
                RobotRequest::Load(load) => {
                    if let Err(error) =
                        namespace.claim(&load.asset.instance, faces::ContentKind::Robot)
                    {
                        refused.0.push((load, error));
                    } else {
                        requests.robots.push(RobotRequest::Load(load));
                    }
                }
                RobotRequest::Unload(instance) => {
                    if namespace.kind(&instance) != Some(faces::ContentKind::Face) {
                        namespace.release(&instance, faces::ContentKind::Robot);
                        screen_images.requests.push(
                            arora_scene::screens::ScreenImageRequest::Forget(instance.clone()),
                        );
                        requests.robots.push(RobotRequest::Unload(instance));
                    }
                }
                other => requests.robots.push(other),
            },
            Request::Face(request) => match request {
                faces::FaceRequest::Load { face, glb } => {
                    if let Err(error) = namespace.claim(&face, faces::ContentKind::Face) {
                        face_requests
                            .0
                            .push(faces::FaceRequest::Rejected { face, error });
                    } else {
                        face_requests.0.push(faces::FaceRequest::Load { face, glb });
                    }
                }
                faces::FaceRequest::Unload(face) => {
                    if namespace.kind(&face) != Some(faces::ContentKind::Robot) {
                        namespace.release(&face, faces::ContentKind::Face);
                        face_requests.0.push(faces::FaceRequest::Unload(face));
                    }
                }
                rejected => face_requests.0.push(rejected),
            },
            Request::ScreenImage(request) => screen_images.requests.push(request),
            Request::CancelDrag => drags.cancel_drag(),
            Request::Modifiers(held) => {
                modifiers.set_if_neq(held);
            }
            Request::Inertia(on) => {
                for mut camera in &mut bindings {
                    camera.inertia = on;
                }
            }
        }
    }
}

/// How the scene starts, as JSON from the page. Every field is optional.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Options {
    // Fixed detail request; absent waits for the actual adapter.
    detail: Option<Detail>,
    // Browser-probed fallback status when the renderer name is unavailable.
    software_adapter: bool,
    /// Cast shadows. On unless turned off.
    shadows: Option<bool>,
    /// `"dark"` (the default) or `"light"`.
    theme: Option<String>,
    /// `"sky"` for the sky, which under the dark theme shows the aurora;
    /// anything else is the ground colour all the way up.
    environment: Option<String>,
    /// The part of the canvas left visible beside the host's panels,
    /// `[x, y, width, height]` in CSS pixels; the camera frames the robot in
    /// it. The whole canvas when absent.
    active_area: Option<[f32; 4]>,
    /// Show what has sunk below the floor through it. Not shown when absent.
    below_floor: Option<BelowFloorOptions>,
    /// Render at this many physical pixels per CSS pixel instead of the
    /// page's `devicePixelRatio`.
    scale_factor: Option<f32>,
    /// The camera's starting height above the model, in radians; negative
    /// looks up from below its middle.
    pitch: Option<f32>,
    /// The camera's starting yaw about the model, in radians.
    angle: Option<f32>,
    /// Let camera motion slow to a stop after its input ends. Off when absent.
    inertia: bool,
    /// Draw a held transform control's readings beside it. On when absent.
    readout: Option<bool>,
    /// The floor's colour under each theme, as CSS hex colours; the scene's
    /// own where absent. A host sets it to match the page around the canvas.
    ground: GroundOptions,
    /// The aurora's three colours, as CSS hex colours, from its lower edge
    /// up; the scene's own where absent.
    aurora: AuroraOptions,
    #[cfg(feature = "bench")]
    #[serde(flatten)]
    bench: bench::Options,
}

impl Options {
    /// The scene's starting settings, before the browser's benchmark overrides.
    fn scene_options(&self) -> SceneOptions {
        SceneOptions {
            detail: self.detail.unwrap_or_default(),
            shadows: self.shadows.unwrap_or(true),
            theme: match self.theme.as_deref() {
                Some("light") => Theme::Light,
                _ => Theme::Dark,
            },
            environment: match self.environment.as_deref() {
                Some("sky") => Environment::Sky,
                Some("stillSky") => Environment::StillSky,
                _ => Environment::Plain,
            },
            pitch: self.pitch.unwrap_or(SceneOptions::default().pitch),
            angle: self.angle.unwrap_or(SceneOptions::default().angle),
            inertia: self.inertia,
            readout: self.readout.unwrap_or(true),
            ..default()
        }
    }
}

pub(crate) fn now() -> f64 {
    web_sys::window()
        .and_then(|w| w.performance())
        .map(|p| p.now())
        .unwrap_or(0.0)
}

fn mark(_name: &str) {
    #[cfg(feature = "bench")]
    bench::mark(_name);
}

fn error(message: impl std::fmt::Display) -> JsValue {
    JsValue::from_str(&message.to_string())
}

/// A load refused at once, as an `Error` carrying what its GLB had that a
/// repair fixes, so the page can offer the repair as it can for a load that
/// fails later (`loadFailed`).
fn load_error(message: String, issues: &[arora_scene::robots::Issue]) -> JsValue {
    let refused = js_sys::Error::new(&message);
    let issues: Vec<IssueInfo> = issues.iter().map(IssueInfo::from).collect();
    if let Ok(json) = serde_json::to_string(&issues) {
        if let Ok(issues) = js_sys::JSON::parse(&json) {
            let _ = js_sys::Reflect::set(&refused, &JsValue::from_str("issues"), &issues);
        }
    }
    refused.into()
}

static MOUNTED: AtomicBool = AtomicBool::new(false);

/// Starts an empty scene in the canvas whose CSS selector is `canvas`
/// (`#scene`), with `options` as JSON (see the package's `SceneOptions`
/// type). Robots come after, through [`load`].
#[wasm_bindgen]
pub fn mount(canvas: String, options: String) -> Result<(), JsValue> {
    console_error_panic_hook::set_once();
    if MOUNTED.load(Ordering::SeqCst) {
        return Err(error("the scene is already mounted; a page holds one"));
    }
    mark("start");
    let mut opts: Options = serde_json::from_str(&options).map_err(error)?;
    let below = match opts.below_floor.take() {
        Some(below) => below.shown()?,
        None => BelowFloor::default(),
    };
    let palette = opts.ground.palette()?;
    let aurora = opts.aurora.aurora()?;
    // Claimed only once the options are known good, so a mount refused for
    // bad options leaves the page free to mount again.
    if MOUNTED.swap(true, Ordering::SeqCst) {
        return Err(error("the scene is already mounted; a page holds one"));
    }

    let robots = Dir::default();
    *ROBOTS.lock().unwrap() = Some(Served {
        dir: robots.clone(),
        ..default()
    });

    let mut resolution = WindowResolution::default();
    if let Some(sf) = opts.scale_factor {
        resolution.set_scale_factor_override(Some(sf));
    }
    // Screens draw at the canvas's pixel density, so a face on one is as sharp
    // as the robot around it.
    let screen_pixels = ScreenPixelScale(
        opts.scale_factor
            .or_else(|| web_sys::window().map(|window| window.device_pixel_ratio() as f32))
            .unwrap_or(1.0),
    );

    #[cfg(feature = "bench")]
    let (still, cpu_preprocess, gizmo) = (
        opts.bench.still,
        opts.bench.cpu_preprocess,
        opts.bench
            .gizmo
            .then_some(arora_visuals::transform_gizmo::TransformModes::ALL),
    );
    // A still camera: one that turns by itself asks for a frame every frame,
    // and a scene in a page has to go idle. Only the benchmark turns it, to
    // measure a moving view. Nor is there a gizmo of the scene's own: every
    // control on a page is a driver's, added through `control`.
    #[cfg(not(feature = "bench"))]
    let (still, cpu_preprocess, gizmo) = (true, false, None);

    let mut app = App::new();
    // Sources are built when the asset plugin is added, so this comes first.
    app.register_asset_source(
        SOURCE,
        AssetSourceBuilder::new(move || {
            Box::new(MemoryAssetReader {
                root: robots.clone(),
            })
        }),
    );
    app.add_plugins(faces::FacesPlugin);
    app.add_plugins(
        DefaultPlugins
            .build()
            // Present because a dependency compiles code against it, not
            // because the scene uses it.
            .disable::<bevy::state::app::StatesPlugin>()
            .set(WindowPlugin {
                primary_window: Some(Window {
                    canvas: Some(canvas),
                    // Sized by its parent, which the host lays out.
                    fit_canvas_to_parent: true,
                    prevent_default_event_handling: true,
                    resolution,
                    ..default()
                }),
                ..default()
            })
            .set(AssetPlugin {
                // Nothing is fetched from the default source, and no `.meta`
                // files exist to fetch.
                meta_check: AssetMetaCheck::Never,
                ..default()
            })
            .set(bevy::pbr::PbrPlugin {
                use_gpu_instance_buffer_builder: !cpu_preprocess,
                ..default()
            }),
    )
    .add_plugins(ScenePlugin)
    // A lost GPU device stops the drawing and is reported to the page, which
    // asks for the rebuild once the browser can give the scene an adapter.
    .insert_resource(RendererHealth::notifying(wake))
    .add_plugins(RendererRecoveryPlugin)
    // A hidden page makes no GPU calls: a browser may take its GPU away and
    // throw from the next call rather than fail it quietly.
    .add_plugins(PauseWhileHiddenPlugin::new(page_shown))
    .add_systems(First, take_recovery)
    .insert_resource(SceneOptions {
        still,
        gizmo,
        ..opts.scene_options()
    })
    .insert_resource(below)
    .insert_resource(screen_pixels)
    .insert_resource(palette)
    .insert_resource(aurora)
    .insert_resource(DetailRequest {
        requested: opts.detail,
        software: opts.software_adapter,
        resolved: false,
    })
    .add_systems(PreStartup, resolve_detail)
    .add_systems(First, resolve_detail)
    .add_systems(Startup, keep_waker)
    .add_systems(Last, (emit_scene_ready, emit_renderer_health))
    .add_systems(
        Update,
        take_pushed
            .in_set(arora_visuals::instance::InstanceSystems::Intake)
            .before(ApplyValues)
            .before(vizij_face_layer::FaceLayerSystems),
    )
    // Before Update, where the scene carries control commands out, and after
    // the robot requests, so an unload drops only commands that were waiting
    // from earlier frames.
    .add_systems(
        PreUpdate,
        (take_controls, take_annotations).after(arora_scene::robots::RobotRequestSystems),
    )
    // Before the scene takes its robot requests in PreUpdate, so a robot
    // asked for between frames starts loading on the next one.
    .add_systems(First, take_requests)
    // Poses first, so a handler reading one in an event's handler reads
    // the frame the event is about.
    .add_systems(
        Last,
        (
            keep_poses,
            keep_screen_states,
            emit_face_events,
            emit_events,
            emit_pointer_events,
        )
            .chain(),
    );

    faces::install_screen_adapter(&mut app);
    // Each device the renderer creates, its first and any rebuilt one.
    if let Some(render_app) = app.get_sub_app_mut(bevy::render::RenderApp) {
        render_app.add_systems(bevy::render::RenderStartup, wake_on_device_loss);
    }

    #[cfg(feature = "bench")]
    let continuous = bench::install(&mut app, &opts.bench);
    #[cfg(not(feature = "bench"))]
    let continuous = false;
    if !continuous {
        app.add_plugins(RedrawOnChangePlugin);
    }
    if let Some([x, y, w, h]) = opts.active_area {
        REQUESTS
            .lock()
            .unwrap()
            .push(Request::Area(Some(Rect::new(x, y, x + w, y + h))));
    }
    wake_when_shown();
    mark("app-built");
    app.run();
    Ok(())
}

thread_local! {
    /// Wakes the event loop from outside it. The page calls in between
    /// frames, when a loop that draws only on change may be waiting
    /// indefinitely.
    static WAKE: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
    /// Whether a wake is already on its way, so that every call the page
    /// makes before it arrives shares it.
    static WAKE_PENDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// What the browser runs to deliver a wake, kept for the page's life so
    /// each wake does not allocate a closure.
    static WAKE_LATER: Closure<dyn FnMut()> = Closure::new(|| {
        WAKE_PENDING.with(|pending| pending.set(false));
        wake_now();
    });
    /// Where the scene's events go: the page's handler.
    static HANDLER: RefCell<Option<js_sys::Function>> = const { RefCell::new(None) };
}

/// Wakes the event loop once the page's current task is over, once however
/// many calls the page makes in it.
///
/// Not at once: winit cancels the animation frame it has requested and asks
/// for the next one whenever it is woken, and runs no further update until
/// that frame arrives. A page writing from inside its own animation frames,
/// as playback does, would wake it in every frame before winit's own frame
/// callback ran, putting the redraw off for as long as the writes continued.
/// A timeout runs after the browser's animation frame callbacks, so winit's
/// frame is drawn first and the wake asks for the next.
fn wake() {
    // Off the web there is no page loop to wake: only this crate's tests
    // build it natively, and they run each frame themselves.
    if cfg!(not(target_arch = "wasm32")) {
        return;
    }
    if WAKE_PENDING.with(|pending| pending.replace(true)) {
        return;
    }
    let scheduled = WAKE_LATER.with(|later| {
        web_sys::window().and_then(|window| {
            window
                .set_timeout_with_callback(later.as_ref().unchecked_ref())
                .ok()
        })
    });
    if scheduled.is_none() {
        WAKE_PENDING.with(|pending| pending.set(false));
        wake_now();
    }
}

fn wake_now() {
    WAKE.with(|wake| {
        if let Some(wake) = wake.borrow().as_ref() {
            wake();
        }
    });
}

/// Whether the page is showing. Off the web, always: only this crate's
/// tests build it natively.
fn page_shown() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        web_sys::window()
            .and_then(|window| window.document())
            .is_none_or(|document| document.visibility_state() == web_sys::VisibilityState::Visible)
    }
    #[cfg(not(target_arch = "wasm32"))]
    true
}

/// Wakes the scene when its page shows again, to draw what the page asked
/// for while it was hidden: a scene that draws only on change has no other
/// reason to.
fn wake_when_shown() {
    #[cfg(target_arch = "wasm32")]
    {
        let Some(document) = web_sys::window().and_then(|window| window.document()) else {
            return;
        };
        let shown = Closure::<dyn FnMut()>::new(|| {
            if page_shown() {
                wake();
            }
        });
        let _ = document
            .add_event_listener_with_callback("visibilitychange", shown.as_ref().unchecked_ref());
        // Kept for the page's life, as the scene is.
        shown.forget();
    }
}

/// Wakes the scene when its GPU device is lost. Bevy learns of a loss only in
/// a frame, and an idle scene that draws only on change has none coming: the
/// loss would wait for the next input, and the page would show the last frame
/// meanwhile without hearing why. Woken, the next frame reports it.
///
/// Only in the browser, where each callback is one more handler on the
/// device's `lost` promise, beside Bevy's own; natively, wgpu keeps a single
/// callback, and this would replace Bevy's.
fn wake_on_device_loss(device: Res<bevy::render::renderer::RenderDevice>) {
    #[cfg(target_arch = "wasm32")]
    device
        .wgpu_device()
        .set_device_lost_callback(|_reason, _message| wake());
    #[cfg(not(target_arch = "wasm32"))]
    let _ = device;
}

fn keep_waker(proxy: Res<EventLoopProxyWrapper>) {
    let proxy = (**proxy).clone();
    WAKE.with(|wake| {
        *wake.borrow_mut() = Some(Box::new(move || {
            let _ = proxy.send_event(WinitUserEvent::WakeUp);
        }));
    });
}

/// Writes waiting for the next frame, each stamped with when it was written.
static PUSHED: Mutex<Vec<ValueWrite>> = Mutex::new(Vec::new());

/// Hands the page's writes to the scene's one place for applied values.
fn take_pushed(
    mut writes: ResMut<ValueWrites>,
    faces: Res<faces::Faces>,
    mut commands: MessageWriter<vizij_face_layer::FaceCommand>,
) {
    for write in std::mem::take(&mut *PUSHED.lock().unwrap()) {
        if let Some(face) = write.instance.as_deref().filter(|id| faces.reserved(id)) {
            commands.write(vizij_face_layer::FaceCommand::SetValue {
                face: face.to_owned(),
                target: write.target,
                feature: write.feature,
                value: write.value,
            });
        } else {
            writes.0.push(write);
        }
    }
}

/// Writes one value, one number or three, to `target` on the robot in the
/// instance `instance`: an animatable's id as the robot's `RobotData` declares
/// it, which carries its own feature (a joint's value among them), or an
/// element's id with the `feature` to change as `RobotData` names it
/// (`rotation`, `translation`, `color`, a per-axis `translation.x`, one of
/// the element's morph target names, ...). An empty `feature` writes an
/// animatable. A feature the element does not have, or a value of the wrong
/// shape for it, is said in the log and changes nothing. Takes effect in the next frame, which the call wakes the scene
/// to draw, or, for a robot still loading, in the frame it arrives in.
#[wasm_bindgen]
pub fn set_value(
    instance: String,
    target: String,
    feature: String,
    values: Vec<f32>,
) -> Result<(), JsValue> {
    // Resolved against the element it lands on, which alone knows its morph
    // targets.
    let feature = (!feature.is_empty()).then_some(feature);
    let value = match values.as_slice() {
        [s] => Decoded::Scalar(*s),
        [x, y, z] => Decoded::Triple([*x, *y, *z]),
        _ => return Err(error("a value is one number or three")),
    };
    PUSHED.lock().unwrap().push(ValueWrite {
        instance: Some(instance),
        target,
        feature,
        value,
        // When it was written, which the scene hands back once it lands.
        stamp: Some(now()),
    });
    wake();
    Ok(())
}

/// Sets the function the scene's events go to, replacing any earlier one.
/// Each call gets one event object; its `type` says which (see the package's
/// `SceneEvent` type).
#[wasm_bindgen]
pub fn set_event_handler(handler: js_sys::Function) {
    HANDLER.with(|h| *h.borrow_mut() = Some(handler));
    // A new handler starts with the overlay as it stands, which an idle scene
    // would otherwise not send until something on screen moved.
    SNAPSHOT.store(true, Ordering::SeqCst);
    wake();
}

/// Whether the next frame sends the overlay even though it did not change.
static SNAPSHOT: AtomicBool = AtomicBool::new(false);

/// An event for the page, serialised as the object its handler receives.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum SceneEvent<'a> {
    /// The renderer has an adapter, independently of any robot being loaded.
    SceneReady {
        backend: &'static str,
        adapter: &'a str,
        software: bool,
        detail: &'static str,
    },
    /// A face has indexed its RobotData, independently of GPU drawing.
    FaceLoaded {
        face: &'a str,
        animatables: Vec<AnimatableInfo<'a>>,
    },
    FaceLoadFailed {
        face: &'a str,
        error: &'a str,
    },
    /// What the page needs to draw labels and tooltips over the scene this
    /// frame: element and gizmo boxes on screen, and the gizmo the pointer
    /// has.
    Overlay(&'a arora_visuals::overlay::OverlayFrame),
    /// A click on the robot, with its root-first element chain and the
    /// modifiers last given by the page. A miss has no element or path.
    Pick {
        instance: &'a str,
        element: Option<&'a str>,
        path: Vec<String>,
        modifiers: Modifiers,
    },
    /// The element under the pointer changed. Sent at most once per frame;
    /// leaving every element clears both ids and the path.
    Hover {
        instance: Option<&'a str>,
        element: Option<&'a str>,
        path: Vec<String>,
    },
    /// A drag on a control: what it asks for. Nothing has moved; the page
    /// writes the change if it wants it. Each drag closes exactly once, with
    /// `end` or `cancel`, and every event of it carries its `gesture` and the
    /// modifiers the page last said were held ([`set_modifiers`]).
    Control(&'a ControlEvent),
    /// A robot loaded whole and showing in its instance, with what it
    /// declares.
    Loaded {
        instance: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        key: Option<&'a str>,
        joints: Vec<JointInfo<'a>>,
        elements: Vec<ElementInfo<'a>>,
        /// Screens in element order, with dimensions in pixels.
        screens: &'a [arora_scene::screens::ScreenInfo],
        /// What its GLB had that a repair fixes; empty for a clean GLB.
        issues: Vec<IssueInfo>,
        /// The size its joint rings take from its bounds, for a host to give
        /// the other controls it hangs on this robot. Absent without bounds,
        /// and for a model with no robot root (no `RobotData`): it has no
        /// joints, rig or elements for a control to be hung on, so no
        /// instance is indexed for it.
        #[serde(rename = "controlSize", skip_serializing_if = "Option::is_none")]
        control_size: Option<SizeInfo>,
    },
    /// A robot showing in its instance has been drawn as it will be: every
    /// mesh of it in the camera's view with its pipeline compiled (or failed
    /// for good, which the renderer logs), and the frame done; or, `drawn`
    /// false, the scene gave up waiting to see that.
    Ready {
        instance: &'a str,
        drawn: bool,
    },
    /// A load that did not finish, and why: the GLB failed, a later load into
    /// the same instance replaced it, or the instance was unloaded. Whatever
    /// the instance showed before still shows.
    LoadFailed {
        instance: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        key: Option<&'a str>,
        error: &'a str,
        /// Why: `failed` when the GLB could not be loaded, `replaced` or
        /// `unloaded` when the page's own later request ended it.
        reason: &'static str,
        /// What its GLB had that a repair fixes: an unrepaired
        /// `nodeTransforms` is why Bevy refuses a GLB.
        issues: Vec<IssueInfo>,
    },
    /// A press with a button other than the primary on a control, which the
    /// page acts on as it likes.
    ControlPress(&'a ControlPress),
    /// The renderer stopped: the GPU device was lost, or the GPU rejected the
    /// scene's work. The canvas keeps its last frame and the scene keeps
    /// running, drawing nothing, until the page asks for a rebuild
    /// ([`recover_renderer`]).
    RendererLost {
        /// `deviceLost`, `outOfMemory`, `validation` or `internal`.
        reason: &'static str,
        message: &'a str,
    },
    /// A rebuilt renderer has its new device, and draws from the next frame.
    RendererRestored {
        backend: &'static str,
        adapter: &'a str,
    },
}

#[derive(Serialize)]
struct AnimatableInfo<'a> {
    id: &'a str,
    name: &'a str,
}

/// A defect a load found in its GLB, as the page sees it: the repair that
/// fixes it (the name `load`'s `repair` option takes), how many places it is
/// in, and whether this load made the repair.
#[derive(Serialize)]
struct IssueInfo {
    repair: Repair,
    count: usize,
    repaired: bool,
}

impl From<&arora_scene::robots::Issue> for IssueInfo {
    fn from(issue: &arora_scene::robots::Issue) -> Self {
        Self {
            repair: issue.repair,
            count: issue.count,
            repaired: issue.repaired,
        }
    }
}

/// An element as the page sees it: its id, which writes, poses and picks
/// name it by, and what its author called it.
#[derive(Serialize)]
struct ElementInfo<'a> {
    id: &'a str,
    name: &'a str,
    parent: Option<String>,
}

/// A joint as the page sees it: what to call it, what to write to move it,
/// and how far it goes.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JointInfo<'a> {
    name: &'a str,
    kind: &'static str,
    /// The element the joint moves, by its `RobotData` id.
    element: &'a str,
    /// The animatable to write to move it, absent for a joint that is not
    /// animated. Joints that mimic one another share their leader's.
    #[serde(skip_serializing_if = "Option::is_none")]
    animatable: Option<&'a str>,
    /// Present on a joint that follows another: it stands at
    /// `value * multiplier + offset` of the animatable's value.
    #[serde(skip_serializing_if = "Option::is_none")]
    mimic: Option<Mimic>,
    /// The limits, absent where the joint has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    min: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max: Option<f32>,
    default: f32,
}

#[derive(Serialize)]
struct Mimic {
    multiplier: f32,
    offset: f32,
}

impl<'a> From<&'a arora_scene::robot::Joint> for JointInfo<'a> {
    fn from(joint: &'a arora_scene::robot::Joint) -> Self {
        use arora_scene::robot::JointKind;
        Self {
            name: &joint.name,
            kind: match joint.kind {
                JointKind::Revolute => "revolute",
                JointKind::Continuous => "continuous",
                JointKind::Prismatic => "prismatic",
                JointKind::Fixed => "fixed",
            },
            element: &joint.child,
            animatable: joint.animatable.as_deref(),
            mimic: joint
                .mimic
                .map(|(multiplier, offset)| Mimic { multiplier, offset }),
            min: joint.min.is_finite().then_some(joint.min),
            max: joint.max.is_finite().then_some(joint.max),
            default: joint.default,
        }
    }
}

/// Where each element of each robot showing stood in the last frame, by its
/// instance and `RobotData` id, Z up.
type Poses = std::collections::HashMap<(String, String), Pose>;

thread_local! {
    static POSES: RefCell<Poses> = RefCell::new(Poses::new());
}

/// Records where each element of each robot showing stands, for
/// [`element_pose`]. Runs after transforms have propagated, so it reads the
/// frame about to be drawn.
fn keep_poses(
    instances: Query<
        &arora_visuals::instance::EntityInstance,
        Without<arora_scene::robots::Incoming>,
    >,
    placed: Query<&GlobalTransform>,
) {
    let mut poses = Poses::new();
    for instance in &instances {
        for (id, targets) in &instance.bindings.elements {
            if let Ok(placed) = placed.get(targets.node) {
                poses.insert(
                    (instance.id.clone(), id.clone()),
                    Pose::from_scene(&placed.compute_transform()),
                );
            }
        }
    }
    POSES.with(|kept| *kept.borrow_mut() = poses);
}

/// Where an element of the robot in the instance `instance` stood in the last
/// frame drawn, in the scene's world, Z up: `{ position, rotation }`, the
/// rotation a quaternion `[x, y, z, w]`. `undefined` for an id the robot does
/// not declare, or before it has spawned.
#[wasm_bindgen]
pub fn element_pose(instance: &str, element: &str) -> JsValue {
    POSES.with(|poses| {
        poses
            .borrow()
            .get(&(instance.to_string(), element.to_string()))
            .and_then(|pose| serde_json::to_string(pose).ok())
            .and_then(|json| js_sys::JSON::parse(&json).ok())
            .unwrap_or(JsValue::UNDEFINED)
    })
}

// Direct screen-state reads, confirmed after screen derivation and image writes.
type ScreenStates = std::collections::HashMap<(String, String), arora_scene::screens::ScreenState>;
thread_local! {
    static SCREEN_STATES: RefCell<ScreenStates> = RefCell::new(ScreenStates::new());
}

fn keep_screen_states(
    screens: Res<arora_scene::screens::Screens>,
    images: Res<arora_scene::screens::ScreenImages>,
    mounts: Res<arora_scene::mounts::Mounts>,
    bindings: Res<faces::FaceBindings>,
) {
    let states = screens
        .0
        .keys()
        .filter_map(|(instance, element)| {
            images.state(&screens, instance, element).map(|mut state| {
                if images.supplied(instance, element).is_none() {
                    if let Some(face) = mounts
                        .face(instance, element)
                        .filter(|face| bindings.owns(face, instance, element))
                    {
                        if faces::on_target(
                            face,
                            &screens.0[&(instance.clone(), element.clone())].target,
                        ) {
                            state.source = arora_scene::screens::ScreenSource::Face;
                            state.face = Some(face.to_owned());
                        }
                    }
                }
                ((instance.clone(), element.clone()), state)
            })
        })
        .collect();
    SCREEN_STATES.with(|kept| *kept.borrow_mut() = states);
}

/// What a current screen showed in the last scene frame; undefined when no
/// such screen exists. This never queues a scene request.
#[wasm_bindgen]
pub fn screen_state(instance: &str, element: &str) -> JsValue {
    SCREEN_STATES.with(|states| {
        states
            .borrow()
            .get(&(instance.to_string(), element.to_string()))
            .and_then(|state| serde_json::to_string(state).ok())
            .and_then(|json| js_sys::JSON::parse(&json).ok())
            .unwrap_or(JsValue::UNDEFINED)
    })
}

/// Controls waiting for the next frame.
static CONTROLS: Mutex<Vec<ControlCommand>> = Mutex::new(Vec::new());

/// Adds, removes, shows, hides or moves a control, by a command as JSON (see
/// the package's `ControlCommand` type). Takes effect in the next frame, or,
/// for a control on a robot still loading, in the frame it arrives in.
#[wasm_bindgen]
pub fn control(command: String) -> Result<(), JsValue> {
    let command = arora_scene::controls::read_command(&command).map_err(error)?;
    CONTROLS.lock().unwrap().push(command);
    wake();
    Ok(())
}

/// Abandons the drag in hand on a control, if there is one: it closes with a
/// `cancel` event, and nothing more is sent for it, the button coming up
/// included. For what the scene cannot see itself — Escape, the window
/// losing focus, a cancelled pointer, the page hidden. Takes effect in the
/// next frame, which the call wakes the scene for, before the gizmos handle
/// the pointer in it.
#[wasm_bindgen]
pub fn cancel_drag() {
    REQUESTS.lock().unwrap().push(Request::CancelDrag);
    wake();
}

/// Says which modifier keys are held, for the scene to stamp on each control
/// and pick event from the next frame on. The page reads them from its own pointer and
/// key events, since the canvas sees no keys while it lacks focus.
///
/// Does not wake the scene: what is held changes nothing drawn and sends
/// nothing by itself, and the pointer event a page reads them from wakes the
/// scene on its own. So a page may call this many times while the scene is
/// idle and takes no requests, and only the last state can reach an event:
/// it replaces any state still waiting rather than queueing behind it.
/// Moving it past the requests between is harmless, since none of them reads
/// what is held; events read it only once the frame's requests are taken.
#[wasm_bindgen]
pub fn set_modifiers(alt: bool, shift: bool, meta: bool, ctrl: bool) {
    let mut requests = REQUESTS.lock().unwrap();
    requests.retain(|request| !matches!(request, Request::Modifiers(_)));
    requests.push(Request::Modifiers(Modifiers {
        alt,
        shift,
        meta,
        ctrl,
    }));
}

/// Hands the page's control commands to the scene.
fn take_controls(mut commands: ResMut<ControlCommands>) {
    commands.0.append(&mut CONTROLS.lock().unwrap());
}

/// Annotations waiting for the next frame.
static ANNOTATIONS: Mutex<Vec<AnnotationCommand>> = Mutex::new(Vec::new());

/// Sets or removes an annotation, by a command as JSON (see the package's
/// `AnnotationCommand` type). Takes effect in the next frame; one on a robot
/// still loading shows once it can be placed.
#[wasm_bindgen]
pub fn annotate(command: String) -> Result<(), JsValue> {
    let command: AnnotationCommand = serde_json::from_str(&command).map_err(error)?;
    ANNOTATIONS.lock().unwrap().push(command);
    wake();
    Ok(())
}

/// Hands the page's annotation commands to the scene.
fn take_annotations(mut commands: ResMut<AnnotationCommands>) {
    commands.0.append(&mut ANNOTATIONS.lock().unwrap());
}

fn send(event: &SceneEvent) {
    #[cfg(test)]
    tests::SENT
        .lock()
        .unwrap()
        .push(serde_json::to_value(event).unwrap());
    HANDLER.with(|h| {
        let Some(handler) = h.borrow().clone() else {
            return;
        };
        let Ok(json) = serde_json::to_string(event) else {
            return;
        };
        let Ok(value) = js_sys::JSON::parse(&json) else {
            return;
        };
        // A throwing handler is the page's error; it must not stop the frame.
        if let Err(e) = handler.call1(&JsValue::NULL, &value) {
            web_sys::console::error_1(&e);
        }
    });
}

/// Whether the adapter reports a known software renderer name.
fn software_adapter(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    ["swiftshader", "llvmpipe", "softpipe", "software"]
        .iter()
        .any(|marker| name.contains(marker))
}

#[derive(Resource)]
struct DetailRequest {
    requested: Option<Detail>,
    software: bool,
    resolved: bool,
}

impl DetailRequest {
    fn confirm(&mut self, opts: &mut SceneOptions, adapter_name: &str) {
        if self.resolved {
            return;
        }
        self.software |= software_adapter(adapter_name);
        opts.detail = Detail::resolve(self.requested, self.software);
        self.resolved = true;
    }
}

/// Resolve automatic exactly once from the renderer and the browser's probe.
fn resolve_detail(
    adapter: Option<Res<RenderAdapterInfo>>,
    mut request: ResMut<DetailRequest>,
    mut opts: ResMut<SceneOptions>,
) {
    if request.resolved {
        return;
    }
    let Some(adapter) = adapter else { return };
    request.confirm(&mut opts, &adapter.name);
}

fn backend_name() -> &'static str {
    if cfg!(feature = "webgpu") {
        "webgpu"
    } else {
        "webgl2"
    }
}

/// Whether the page has asked for the renderer to be rebuilt.
static RECOVER: AtomicBool = AtomicBool::new(false);

/// Rebuilds a stopped renderer from a new adapter and device: after a
/// `rendererLost` event, once the page is visible and the browser will give
/// it an adapter. Robots, camera and selection carry over. A `rendererRestored`
/// event says the new device has arrived. Does nothing while the renderer
/// draws.
///
/// A rebuild against a browser that has no adapter to give fails inside
/// Bevy's renderer setup, which ends the scene for the life of the page; so
/// the page checks first.
#[wasm_bindgen]
pub fn recover_renderer() {
    RECOVER.store(true, Ordering::SeqCst);
    wake();
}

/// Hands the page's rebuild request to the renderer, which acts on it after
/// this frame's main schedule.
///
/// It also asks for the next frame. The rebuild starts after this frame's main
/// schedule, so this frame's `emit_renderer_health` still sees no rebuild and
/// asks for none; in a scene drawing only on change, nothing else would bring
/// the frame that takes up the new device.
fn take_recovery(
    mut health: ResMut<RendererHealth>,
    mut redraw: MessageWriter<bevy::window::RequestRedraw>,
) {
    if RECOVER.swap(false, Ordering::SeqCst) {
        health.request_recovery();
        redraw.write(bevy::window::RequestRedraw);
    }
}

/// Reports a renderer stop, and a rebuilt renderer's arrival: Bevy puts the
/// new adapter's description in the main world once its device is created.
fn emit_renderer_health(
    mut health: ResMut<RendererHealth>,
    adapter: Option<Res<RenderAdapterInfo>>,
    mut redraw: MessageWriter<bevy::window::RequestRedraw>,
) {
    if let Some(loss) = health.take_unreported() {
        send(&SceneEvent::RendererLost {
            reason: loss.kind.as_str(),
            message: &loss.description,
        });
    }
    if !health.recovering() {
        return;
    }
    let Some(adapter) = adapter.filter(|adapter| adapter.is_changed()) else {
        // The new device arrives from a browser promise, which wakes nothing,
        // and Bevy only takes it up in a frame: so frames keep coming until
        // it has.
        redraw.write(bevy::window::RequestRedraw);
        return;
    };
    health.finish_recovery();
    send(&SceneEvent::RendererRestored {
        backend: backend_name(),
        adapter: &adapter.name,
    });
    // The surfaces and pipelines are new and nothing on screen has changed,
    // so the loop would otherwise wait for input before drawing.
    wake();
}

/// Report the renderer's actual adapter once it exists. Bevy installs this
/// resource in the main world after its asynchronous renderer setup finishes.
fn emit_scene_ready(
    adapter: Option<Res<RenderAdapterInfo>>,
    request: Res<DetailRequest>,
    opts: Res<SceneOptions>,
    mut sent: Local<bool>,
) {
    if *sent || !request.resolved {
        return;
    }
    let Some(adapter) = adapter else { return };
    send(&SceneEvent::SceneReady {
        backend: backend_name(),
        adapter: &adapter.name,
        software: request.software,
        detail: opts.detail.as_str(),
    });
    *sent = true;
}

/// Sends the frame's overlay when it changed and the scene's load and
/// control events.
fn emit_face_events(mut outcomes: ResMut<faces::FaceOutcomes>) {
    for outcome in std::mem::take(&mut outcomes.0) {
        match outcome {
            faces::FaceOutcome::Loaded { face, animatables } => send(&SceneEvent::FaceLoaded {
                face: &face,
                animatables: animatables
                    .iter()
                    .map(|(id, name)| AnimatableInfo { id, name })
                    .collect(),
            }),
            faces::FaceOutcome::Failed { face, error } => send(&SceneEvent::FaceLoadFailed {
                face: &face,
                error: &error,
            }),
        }
    }
}

/// A control size as the page's `ControlSize` spells it.
#[derive(Serialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
enum SizeInfo {
    Metres(f32),
    Pixels(f32),
}

impl From<arora_scene::controls::GizmoSize> for SizeInfo {
    fn from(size: arora_scene::controls::GizmoSize) -> Self {
        match size {
            arora_scene::controls::GizmoSize::World(metres) => SizeInfo::Metres(metres),
            arora_scene::controls::GizmoSize::Pixels(pixels) => SizeInfo::Pixels(pixels),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_events(
    overlay: Res<Overlay>,
    index: Res<InstanceIndex>,
    instances: Query<&EntityInstance>,
    tree: ElementTree,
    mut controls: ResMut<ControlEvents>,
    mut presses: ResMut<ControlPresses>,
    mut robots: ResMut<arora_scene::robots::RobotOutcomes>,
    mut drawn: ResMut<arora_scene::ready::RobotsReady>,
) {
    for outcome in std::mem::take(&mut robots.0) {
        release_bytes(&outcome);
        send(&match &outcome {
            Outcome::Loaded {
                instance,
                key,
                joints,
                elements,
                screens,
                issues,
                ..
            } => SceneEvent::Loaded {
                instance,
                key: key.as_deref(),
                joints: joints.iter().map(JointInfo::from).collect(),
                elements: elements
                    .iter()
                    .map(|(id, name)| ElementInfo {
                        id,
                        name,
                        parent: index
                            .current(instance)
                            .and_then(|root| tree.parent(root, id)),
                    })
                    .collect(),
                screens,
                issues: issues.iter().map(IssueInfo::from).collect(),
                control_size: index
                    .current(instance)
                    .and_then(|root| instances.get(root).ok())
                    .and_then(|shown| {
                        arora_scene::controls::robot_control_size(shown.meta.root_bounds).joint
                    })
                    .map(SizeInfo::from),
            },
            Outcome::Failed {
                instance,
                key,
                error,
                issues,
                ..
            } => SceneEvent::LoadFailed {
                instance,
                key: key.as_deref(),
                error,
                reason: match error.as_str() {
                    arora_scene::robots::REPLACED => "replaced",
                    arora_scene::robots::UNLOADED => "unloaded",
                    _ => "failed",
                },
                issues: issues.iter().map(IssueInfo::from).collect(),
            },
        });
    }
    for ready in std::mem::take(&mut drawn.0) {
        send(&SceneEvent::Ready {
            instance: &ready.instance,
            drawn: ready.drawn,
        });
    }
    for event in std::mem::take(&mut controls.0) {
        send(&SceneEvent::Control(&event));
    }
    for press in std::mem::take(&mut presses.0) {
        send(&SceneEvent::ControlPress(&press));
    }
    if SNAPSHOT.swap(false, Ordering::SeqCst) || overlay.is_changed() {
        send(&SceneEvent::Overlay(&overlay.0));
    }
}

/// The authored element chain, recovered from the indexed nodes' hierarchy.
/// Untagged glTF wrapper nodes are skipped, and an instance boundary ends the
/// walk even when that instance is itself mounted under another element.
#[derive(SystemParam)]
struct ElementTree<'w, 's> {
    instances: Query<'w, 's, &'static EntityInstance>,
    elements: Query<'w, 's, (&'static ElementNode, &'static ElementOf)>,
    parents: Query<'w, 's, &'static ChildOf>,
}

impl ElementTree<'_, '_> {
    fn path(&self, root: Entity, element: Option<&str>) -> Vec<String> {
        let node = element.and_then(|id| {
            self.instances
                .get(root)
                .ok()?
                .bindings
                .elements
                .get(id)
                .map(|targets| targets.node)
        });
        let Some(node) = node else { return Vec::new() };
        let mut path: Vec<String> = std::iter::once(node)
            .chain(self.parents.iter_ancestors(node))
            .take_while(|ancestor| *ancestor != root)
            .filter_map(|ancestor| {
                let (element, of) = self.elements.get(ancestor).ok()?;
                (of.0 == root).then(|| element.id.clone())
            })
            .collect();
        path.reverse();
        path
    }

    fn parent(&self, root: Entity, element: &str) -> Option<String> {
        let mut path = self.path(root, Some(element));
        path.pop();
        path.pop()
    }
}

/// The same pointer location, camera ordering and morph-aware mesh cast as
/// picking uses. A picture rendered into an image is never a pointer view.
#[derive(SystemParam)]
struct PointerScene<'w, 's> {
    pointers: Query<'w, 's, (&'static PointerId, &'static PointerLocation)>,
    hovered: Res<'w, HoverMap>,
    windows: Query<'w, 's, Entity, With<Window>>,
    primary: Query<'w, 's, Entity, With<bevy::window::PrimaryWindow>>,
    cameras: Query<
        'w,
        's,
        (
            &'static Camera,
            &'static GlobalTransform,
            &'static RenderTarget,
        ),
    >,
    instances: Query<'w, 's, (Entity, &'static EntityInstance), Without<Superseded>>,
    rigged: Query<'w, 's, (), With<arora_scene::joints::JointRig>>,
    meshes: ElementMeshes<'w, 's>,
    gizmos: Option<Res<'w, GizmoPointer>>,
}

impl PointerScene<'_, '_> {
    fn element(&self) -> Option<(Entity, String)> {
        if self.gizmos.as_deref().is_some_and(GizmoPointer::engaged) {
            return None;
        }
        // One hover per frame: prefer the active mouse, otherwise the first
        // touch. Picking itself still handles every pointer's clicks.
        let (pointer, location) = self
            .pointers
            .iter()
            .filter_map(|(id, at)| Some((id, at.location()?)))
            .min_by_key(|(id, _)| (!id.is_mouse(), id.get_touch_id().unwrap_or(u64::MAX)))?;
        // A UI surface over the scene takes the pointer just as it takes a
        // press; never report an element behind it.
        if !self
            .hovered
            .get(pointer)
            .is_some_and(|over| over.keys().any(|entity| self.windows.contains(*entity)))
        {
            return None;
        }
        let primary = self.primary.iter().next();
        let mut nearest: Option<(isize, f32, Entity, &str)> = None;
        for (root, instance) in &self.instances {
            if !instance.ready {
                continue;
            }
            let Ok((camera, transform, target)) = self.cameras.get(instance.camera) else {
                continue;
            };
            if !camera.is_active
                || target.normalize(primary).as_ref() != Some(&location.target)
                || !camera
                    .logical_viewport_rect()
                    .is_some_and(|rect| rect.contains(location.position))
            {
                continue;
            }
            let Ok(ray) = camera.viewport_to_world(transform, location.position) else {
                continue;
            };
            for (id, targets) in &instance.bindings.elements {
                let Some(distance) = self.meshes.cast(targets, ray) else {
                    continue;
                };
                if nearest.as_ref().is_none_or(|(order, depth, ..)| {
                    camera
                        .order
                        .cmp(order)
                        .then(depth.total_cmp(&distance))
                        .is_ge()
                }) {
                    nearest = Some((camera.order, distance, root, id));
                }
            }
        }
        let (_, _, root, element) = nearest?;
        self.rigged
            .contains(root)
            .then(|| (root, element.to_string()))
    }
}

/// Picks retain their own reader; hover resolves once after picking and
/// transform propagation, and only an element/instance change sends it.
fn emit_pointer_events(
    mut picks: MessageReader<Picked>,
    scene: PointerScene,
    tree: ElementTree,
    modifiers: Res<Modifiers>,
    mut previous: Local<Option<(String, String)>>,
) {
    for pick in picks
        .read()
        .filter(|pick| scene.rigged.contains(pick.instance))
    {
        send(&SceneEvent::Pick {
            instance: &pick.instance_id,
            element: pick.element_id.as_deref(),
            path: tree.path(pick.instance, pick.element_id.as_deref()),
            modifiers: *modifiers,
        });
    }
    let hovered = scene.element();
    let current = hovered.as_ref().and_then(|(root, element)| {
        Some((tree.instances.get(*root).ok()?.id.clone(), element.clone()))
    });
    if *previous != current {
        send(&SceneEvent::Hover {
            instance: current.as_ref().map(|(instance, _)| instance.as_str()),
            element: current.as_ref().map(|(_, element)| element.as_str()),
            path: hovered
                .as_ref()
                .map(|(root, element)| tree.path(*root, Some(element)))
                .unwrap_or_default(),
        });
        *previous = current;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rebuild_request_asks_for_the_next_frame() {
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.init_resource::<RendererHealth>();
        world.init_resource::<Messages<bevy::window::RequestRedraw>>();
        let redraws = |world: &World| {
            world
                .resource::<Messages<bevy::window::RequestRedraw>>()
                .len()
        };
        world.run_system_once(take_recovery).unwrap();
        assert_eq!(redraws(&world), 0, "nothing asked, nothing drawn");
        RECOVER.store(true, Ordering::SeqCst);
        world.run_system_once(take_recovery).unwrap();
        assert_eq!(redraws(&world), 1);
        assert!(!RECOVER.load(Ordering::SeqCst), "taken once");
    }

    #[test]
    fn automatic_detail_waits_for_actual_adapter_and_resolves_once() {
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.insert_resource(SceneOptions::default());
        world.insert_resource(DetailRequest {
            requested: None,
            software: false,
            resolved: false,
        });
        world.run_system_once(resolve_detail).unwrap();
        assert!(!world.resource::<DetailRequest>().resolved);
        let mut request = world.remove_resource::<DetailRequest>().unwrap();
        let mut opts = world.resource_mut::<SceneOptions>();
        request.confirm(&mut opts, "ANGLE SwiftShader");
        assert_eq!(opts.detail, Detail::Reduced);
        assert!(request.software);
        request.confirm(&mut opts, "Hardware GPU");
        assert_eq!(opts.detail, Detail::Reduced, "fixed at mount");
    }

    #[test]
    fn explicit_full_wins_on_software_and_probe_fallback_is_honoured() {
        for requested in [None, Some(Detail::Full), Some(Detail::Reduced)] {
            let mut opts = SceneOptions::default();
            let mut request = DetailRequest {
                requested,
                software: true,
                resolved: false,
            };
            request.confirm(&mut opts, "");
            assert_eq!(opts.detail, requested.unwrap_or(Detail::Reduced));
            assert!(request.software);
        }
        assert!(serde_json::from_str::<Options>(r#"{"detail":"other"}"#).is_err());
        assert_eq!(
            serde_json::from_str::<Options>(r#"{"detail":"full"}"#)
                .unwrap()
                .detail,
            Some(Detail::Full)
        );
    }

    /// A page's floor and aurora colours reach the scene's palette and
    /// aurora; what it leaves out keeps the scene's own.
    #[test]
    fn mount_json_sets_ground_and_aurora_colours() {
        let opts: Options = serde_json::from_str(
            r##"{"ground":{"dark":"#2a3b4c"},"aurora":{"colors":["#50C4B6","#F56B29","#FF9E00"]}}"##,
        )
        .unwrap();
        let palette = opts.ground.palette().unwrap();
        // Not the scene's own dark floor, so the host's colour is what shows.
        assert_ne!(palette.dark.ground, Palette::default().dark.ground);
        assert_eq!(
            palette.dark.ground,
            Color::from(Srgba::hex("#2a3b4c").unwrap())
        );
        assert_eq!(palette.light, Palette::default().light);
        let aurora = opts.aurora.aurora().unwrap();
        assert_eq!(
            aurora.colours,
            ["#50C4B6", "#F56B29", "#FF9E00"].map(|c| Color::from(Srgba::hex(c).unwrap()))
        );
        assert_eq!(aurora.brightness, Aurora::default().brightness);

        let unset: Options = serde_json::from_str("{}").unwrap();
        assert_eq!(unset.ground.palette().unwrap(), Palette::default());
        assert_eq!(unset.aurora.aurora().unwrap(), Aurora::default());
    }

    #[test]
    fn mount_json_accepts_both_contract_shapes_without_changing_ids() {
        let mounts: Vec<MountOptions> = serde_json::from_str(
            r#"[{"element":"display","face":"face@parent@target"},{"element":"tool","instance":"child"}]"#,
        )
        .unwrap();
        assert_eq!(
            mounts.into_iter().map(Mount::from).collect::<Vec<_>>(),
            vec![
                Mount {
                    element: "display".into(),
                    of: MountOf::Face("face@parent@target".into())
                },
                Mount {
                    element: "tool".into(),
                    of: MountOf::Instance("child".into())
                },
            ]
        );
        assert!(serde_json::from_str::<Vec<MountOptions>>(
            r#"[{"element":"display","face":"f","instance":"other"}]"#
        )
        .is_err());
        assert!(serde_json::from_str::<Vec<MountOptions>>(r#"[{"element":"display"}]"#).is_err());
    }

    #[test]
    fn scene_ready_serializes_the_renderer_state() {
        let event = SceneEvent::SceneReady {
            backend: "webgl2",
            adapter: "SwiftShader",
            software: true,
            detail: "full",
        };
        assert_eq!(
            serde_json::to_value(event).unwrap(),
            serde_json::json!({
                "type": "sceneReady", "backend": "webgl2", "adapter": "SwiftShader",
                "software": true, "detail": "full"
            })
        );
        assert!(software_adapter(
            "ANGLE (Google, Vulkan SwiftShader Device)"
        ));
        assert!(software_adapter("llvmpipe"));
        assert!(software_adapter("SOFTPIPE"));
        assert!(software_adapter("Software Rasterizer"));
        assert!(!software_adapter("Apple M3"));
        assert!(!software_adapter(""));
    }

    #[test]
    fn loaded_event_reports_screen_element_ids_and_pixel_sizes() {
        let screens = vec![
            arora_scene::screens::ScreenInfo {
                element: "named".into(),
                width: 270,
                height: 540,
            },
            arora_scene::screens::ScreenInfo {
                element: "unnamed".into(),
                width: 40,
                height: 20,
            },
        ];
        let event = SceneEvent::Loaded {
            instance: "robot",
            key: None,
            joints: Vec::new(),
            elements: Vec::new(),
            screens: &screens,
            issues: Vec::new(),
            control_size: Some(SizeInfo::Metres(0.5)),
        };
        let event = serde_json::to_value(event).unwrap();
        assert_eq!(event["type"], "loaded");
        assert_eq!(event["controlSize"], serde_json::json!({ "metres": 0.5 }));
        assert_eq!(
            event["screens"],
            serde_json::json!([
                { "element": "named", "width": 270, "height": 540 },
                { "element": "unnamed", "width": 40, "height": 20 }
            ])
        );
    }

    // The page queues belong to the module, so tests driving them take turns.
    static PAGE: Mutex<()> = Mutex::new(());
    /// The actual scene and face plugins, with GPU/window creation disabled.
    /// Browser evidence separately proves the render path.
    fn combined_app() -> App {
        REQUESTS.lock().unwrap().clear();
        PUSHED.lock().unwrap().clear();
        SENT.lock().unwrap().clear();
        let source = Dir::default();
        *ROBOTS.lock().unwrap() = Some(Served {
            dir: source.clone(),
            ..default()
        });
        let mut app = App::new();
        app.register_asset_source(
            SOURCE,
            AssetSourceBuilder::new(move || {
                Box::new(MemoryAssetReader {
                    root: source.clone(),
                })
            }),
        );
        app.add_plugins(faces::FacesPlugin)
            .add_plugins(AssetPlugin {
                meta_check: AssetMetaCheck::Never,
                ..default()
            })
            .init_asset::<bevy::shader::Shader>()
            .init_asset_loader::<bevy::shader::ShaderLoader>()
            .add_plugins(
                DefaultPlugins
                    .build()
                    .disable::<AssetPlugin>()
                    .disable::<bevy::winit::WinitPlugin>()
                    .disable::<bevy::render::RenderPlugin>()
                    .disable::<bevy::log::LogPlugin>(),
            )
            .insert_resource(bevy::image::CompressedImageFormatSupport(
                bevy::image::CompressedImageFormats::NONE,
            ))
            .add_plugins(ScenePlugin)
            .insert_resource(SceneOptions {
                shadows: false,
                environment: arora_scene::stage::Environment::Plain,
                ..default()
            })
            .add_systems(First, take_requests)
            .add_systems(
                Update,
                take_pushed
                    .in_set(arora_visuals::instance::InstanceSystems::Intake)
                    .before(ApplyValues)
                    .before(vizij_face_layer::FaceLayerSystems),
            )
            .add_systems(
                Last,
                (
                    keep_poses,
                    keep_screen_states,
                    emit_face_events,
                    emit_events,
                )
                    .chain(),
            );
        faces::install_screen_adapter(&mut app);
        // Wasm's scene schedules run on the page thread; native receipt
        // tests use that same model for the thread-local direct readers.
        app.edit_schedule(Last, |schedule| {
            schedule.set_executor(bevy::ecs::schedule::SingleThreadedExecutor::new());
        });
        app.finish();
        app.cleanup();
        app
    }

    fn screen_glb() -> Vec<u8> {
        let mut json = serde_json::to_vec(&serde_json::json!({
            "asset":{"version":"2.0"},"extensionsUsed":["RobotData"],"scene":0,
            "scenes":[{"nodes":[0]}],"nodes":[
                {"name":"Host","children":[1,2],"extensions":{"RobotData":{"id":"root","name":"Host","type":"group"}}},
                {"name":"Display","extensions":{"RobotData":{"id":"display","name":"Display","type":"screen","width":1.0,"height":0.5,"resolution":120}}},
                {"translation":[1.2,0.0,0.0],"extensions":{"RobotData":{"id":"other","name":"Other","type":"screen","width":1.0,"height":0.5,"resolution":120}}}
            ]
        })).unwrap();
        while !json.len().is_multiple_of(4) {
            json.push(b' ');
        }
        let mut glb = b"glTF".to_vec();
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&((20 + json.len()) as u32).to_le_bytes());
        glb.extend_from_slice(&(json.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"JSON");
        glb.extend(json);
        glb
    }

    fn until(app: &mut App, ready: impl Fn(&World) -> bool) {
        for _ in 0..1000 {
            app.update();
            if ready(app.world()) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("combined scene did not reach its expected state");
    }

    #[test]
    fn combined_faces_draw_into_current_screens_and_image_precedence_is_confirmed() {
        let _turn = PAGE.lock().unwrap_or_else(|p| p.into_inner());
        let mut app = combined_app();
        load("host".into(), screen_glb(), String::new()).unwrap();
        set_mounts(
            "host".into(),
            r#"[{"element":"display","face":"left"},{"element":"other","face":"right"}]"#.into(),
        )
        .unwrap();
        load_face("left".into(), faces::tests::face_glb()).unwrap();
        load_face("right".into(), faces::tests::face_glb()).unwrap();
        PUSHED.lock().unwrap().push(ValueWrite {
            instance: Some("left".into()),
            target: "slide".into(),
            feature: None,
            value: Decoded::Scalar(0.3),
            stamp: None,
        });
        until(&mut app, |_| {
            SCREEN_STATES.with(|s| {
                s.borrow()
                    .get(&("host".into(), "display".into()))
                    .is_some_and(|state| state.face.as_deref() == Some("left"))
            })
        });
        let root = app
            .world()
            .resource::<InstanceIndex>()
            .current("left")
            .unwrap();
        let node = app
            .world()
            .get::<EntityInstance>(root)
            .unwrap()
            .bindings
            .elements["shape"]
            .node;
        assert_eq!(
            app.world().get::<Transform>(node).unwrap().translation.x,
            0.3
        );
        assert_eq!(
            faces::value("left", "slide", None),
            Some(Decoded::Scalar(0.3))
        );
        assert_eq!(faces::value("right", "slide", None), None);
        let old = app.world().resource::<arora_scene::screens::Screens>().0
            [&("host".into(), "display".into())]
            .target
            .clone();
        set_screen_image("host".into(), "display".into(), 1, 1, vec![255, 0, 0, 255]).unwrap();
        app.update();
        SCREEN_STATES.with(|s| {
            assert_eq!(
                s.borrow()[&("host".into(), "display".into())].source,
                arora_scene::screens::ScreenSource::Image
            )
        });
        assert!(
            faces::on_target("left", &old),
            "image hides rather than steals target ownership"
        );
        clear_screen_image("host".into(), "display".into());
        app.update();
        SCREEN_STATES.with(|s| {
            assert_eq!(
                s.borrow()[&("host".into(), "display".into())]
                    .face
                    .as_deref(),
                Some("left")
            )
        });
        load(
            "host".into(),
            screen_glb(),
            r#"{"key":"replacement"}"#.into(),
        )
        .unwrap();
        until(&mut app, |w| {
            w.resource::<arora_scene::screens::Screens>()
                .0
                .get(&("host".into(), "display".into()))
                .is_some_and(|surface| {
                    surface.target != old && faces::on_target("left", &surface.target)
                })
        });
        unload_face("left".into());
        app.update();
        assert_eq!(faces::value("left", "slide", None), None);
        SCREEN_STATES.with(|s| {
            let s = s.borrow();
            assert_eq!(
                s[&("host".into(), "display".into())].source,
                arora_scene::screens::ScreenSource::None
            );
            assert_eq!(
                s[&("host".into(), "other".into())].face.as_deref(),
                Some("right")
            );
        });
        unload("host".into());
        app.update();
        assert!(app
            .world()
            .resource::<arora_scene::screens::Screens>()
            .0
            .is_empty());
        assert!(SCREEN_STATES.with(|s| s.borrow().is_empty()));
    }

    #[test]
    fn combined_namespace_includes_pending_loads_and_unload_reuse_in_both_orders() {
        let _turn = PAGE.lock().unwrap_or_else(|p| p.into_inner());
        let mut app = combined_app();
        load_face("shared".into(), faces::tests::face_glb()).unwrap();
        load("shared".into(), screen_glb(), String::new()).unwrap();
        until(&mut app, |_| {
            SENT.lock()
                .unwrap()
                .iter()
                .any(|e| e["type"] == "loadFailed" && e["instance"] == "shared")
        });
        assert!(app.world().resource::<faces::Faces>().reserved("shared"));
        unload_face("shared".into());
        load("shared".into(), screen_glb(), String::new()).unwrap();
        until(&mut app, |w| {
            w.resource::<InstanceIndex>()
                .current("shared")
                .is_some_and(|root| w.get::<arora_scene::robots::RobotAsset>(root).is_some())
        });
        load_face("shared".into(), faces::tests::face_glb()).unwrap();
        until(&mut app, |_| {
            SENT.lock()
                .unwrap()
                .iter()
                .any(|e| e["type"] == "faceLoadFailed" && e["face"] == "shared")
        });
        unload("shared".into());
        load_face("shared".into(), faces::tests::face_glb()).unwrap();
        until(&mut app, |w| {
            w.resource::<InstanceIndex>()
                .current("shared")
                .is_some_and(|root| {
                    w.get::<arora_scene::robots::RobotAsset>(root).is_none()
                        && w.get::<EntityInstance>(root)
                            .is_some_and(|i| i.bindings.indexed)
                })
        });
        assert!(app.world().resource::<faces::Faces>().reserved("shared"));
    }

    // Native test schedules can send from Bevy worker threads.
    pub(super) static SENT: Mutex<Vec<serde_json::Value>> = Mutex::new(Vec::new());

    #[test]
    fn inertia_option_sets_the_spawned_camera() {
        for (json, expected) in [
            ("{}", false),
            (r#"{"inertia":true}"#, true),
            (r#"{"inertia":false}"#, false),
        ] {
            let options: Options = serde_json::from_str(json).unwrap();
            let mut app = App::new();
            app.insert_resource(options.scene_options())
                .init_resource::<Assets<Image>>()
                .add_systems(Startup, arora_scene::setup);
            app.update();
            let bindings = app
                .world_mut()
                .query_filtered::<&CameraBindings, With<arora_scene::OrbitCamera>>()
                .single(app.world())
                .unwrap();
            assert_eq!(bindings.inertia, expected, "{json}");
        }
    }

    /// A load ending — replaced, unloaded or loaded — leaves the bytes of
    /// the same robot for another load still waiting to read them, and the
    /// bytes go once the last load of them ends.
    #[test]
    fn bytes_stay_while_any_load_of_them_waits() {
        let mut served = Served::default();
        let robot = vec![1u8, 2, 3];
        let path = content_path(&robot);
        let there = |served: &Served| served.dir.get_asset(Path::new(&path)).is_some();
        // `load("a", X)`, `load("b", X)`, then a's load ends before the
        // asset server has read either.
        served.serve(&path, robot.clone());
        served.serve(&path, robot.clone());
        served.release(&path);
        assert!(there(&served), "b's load still needs them");
        served.release(&path);
        assert!(!there(&served), "no load needs them");
        // An outcome for bytes no load is serving changes nothing.
        served.release(&path);
        served.serve(&path, robot);
        assert!(there(&served), "a later load puts them back");
    }

    /// Loads of the same bytes share one path, so the asset server answers
    /// the second with the robot it holds; different bytes never share one.
    #[test]
    fn the_same_bytes_are_served_from_one_path() {
        let robot = vec![1u8, 2, 3, 4];
        assert_eq!(content_path(&robot), content_path(&robot.clone()));
        assert_ne!(content_path(&robot), content_path(&[1, 2, 3, 5]));
        assert_ne!(content_path(&robot), content_path(&[1, 2, 3]));
    }

    mod picking {
        use std::sync::MutexGuard;

        use arora_scene::joints::JointRig;
        use arora_visuals::binding::{ElementTargets, SceneBindings};
        use arora_visuals::instance::InstancePlugin;
        use arora_visuals::meta::AssetMeta;
        use arora_visuals::pick::PickPlugin;
        use bevy::asset::RenderAssetUsages;
        use bevy::camera::{
            CameraProjection, ComputedCameraValues, NormalizedRenderTarget, RenderTargetInfo,
        };
        use bevy::mesh::PrimitiveTopology;
        use bevy::picking::pointer::{Location, PointerAction, PointerButton, PointerInput};
        use bevy::picking::{InteractionPlugin, PickingPlugin};
        use bevy::window::{PrimaryWindow, WindowRef};
        use serde_json::{json, Value};

        use super::*;

        /// A synthetic authored tree with a non-element glTF wrapper between
        /// its root and joint. Real picking sees a triangle on its leaf.
        struct Page {
            app: App,
            window: Entity,
            root: Entity,
            camera: Entity,
            leaf: Entity,
            _turn: MutexGuard<'static, ()>,
        }

        impl Page {
            fn new() -> Self {
                let turn = PAGE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                REQUESTS.lock().unwrap().clear();
                SENT.lock().unwrap().clear();
                let mut app = App::new();
                app.add_plugins((
                    MinimalPlugins,
                    PickingPlugin,
                    InteractionPlugin,
                    PickPlugin,
                    InstancePlugin,
                ))
                .init_resource::<Assets<Mesh>>()
                .init_resource::<RobotRequests>()
                .init_resource::<faces::Faces>()
                .init_resource::<faces::FaceRequests>()
                .init_resource::<faces::RefusedRobotLoads>()
                .init_resource::<arora_scene::screens::ScreenImages>()
                .init_resource::<arora_scene::mounts::Mounts>()
                .init_resource::<faces::FaceBindings>()
                .init_resource::<BelowFloor>()
                .init_resource::<GizmoDrags>()
                .init_resource::<Modifiers>()
                .init_resource::<ControlEvents>()
                .init_resource::<ControlPresses>()
                .init_resource::<arora_scene::robots::RobotOutcomes>()
                .init_resource::<arora_scene::ready::RobotsReady>()
                .init_resource::<Overlay>()
                .insert_resource(arora_scene::stage::Stage {
                    theme: default(),
                    environment: default(),
                    lighting: default(),
                })
                .add_systems(First, take_requests)
                .add_systems(Last, (emit_events, emit_pointer_events).chain());
                let world = app.world_mut();
                let window = world.spawn((Window::default(), PrimaryWindow)).id();
                let camera = world
                    .spawn((
                        Camera {
                            computed: ComputedCameraValues {
                                clip_from_view: PerspectiveProjection {
                                    aspect_ratio: 1.0,
                                    ..default()
                                }
                                .get_clip_from_view(),
                                target_info: Some(RenderTargetInfo {
                                    physical_size: UVec2::splat(400),
                                    scale_factor: 1.0,
                                }),
                                ..default()
                            },
                            ..default()
                        },
                        GlobalTransform::from(
                            Transform::from_xyz(0.0, 0.0, 3.0).looking_at(Vec3::ZERO, Vec3::Y),
                        ),
                        RenderTarget::Window(WindowRef::Entity(window)),
                    ))
                    .id();
                let meta = AssetMeta::from_gltf_json(&json!({
                    "nodes": [
                        {"name":"base", "children":[1], "extensions":{"RobotData":{"id":"base", "name":"Base", "type":"group"}}},
                        {"name":"wrapper", "children":[2]},
                        {"name":"joint", "children":[3], "extensions":{"RobotData":{"id":"joint", "name":"Joint", "type":"group"}}},
                        {"name":"tip", "extensions":{"RobotData":{"id":"tip", "name":"Tip", "type":"shape"}}}
                    ]
                })).unwrap();
                let root = world.spawn_empty().id();
                let base = world.spawn(ChildOf(root)).id();
                let wrapper = world.spawn(ChildOf(base)).id();
                let joint = world.spawn(ChildOf(wrapper)).id();
                let mut triangle = Mesh::new(
                    PrimitiveTopology::TriangleList,
                    RenderAssetUsages::MAIN_WORLD,
                );
                triangle.insert_attribute(
                    Mesh::ATTRIBUTE_POSITION,
                    vec![[-0.5, -0.5, 0.0], [0.5, -0.5, 0.0], [0.0, 0.5, 0.0]],
                );
                let triangle = world.resource_mut::<Assets<Mesh>>().add(triangle);
                let leaf = world
                    .spawn((ChildOf(joint), Mesh3d(triangle), GlobalTransform::IDENTITY))
                    .id();
                let mut bindings = SceneBindings {
                    indexed: true,
                    ..default()
                };
                for (id, node, mesh) in [
                    ("base", base, None),
                    ("joint", joint, None),
                    ("tip", leaf, Some(leaf)),
                ] {
                    bindings.elements.insert(
                        id.to_string(),
                        ElementTargets {
                            node,
                            mesh,
                            morph: None,
                        },
                    );
                }
                world.entity_mut(root).insert((
                    JointRig::default(),
                    EntityInstance {
                        id: "arm".to_string(),
                        asset_path: String::new(),
                        meta,
                        bindings,
                        camera,
                        draw_order: 0,
                        ready: true,
                    },
                ));
                world.spawn(PointerId::Mouse);
                app.update();
                SENT.lock().unwrap().clear();
                Self {
                    app,
                    window,
                    root,
                    camera,
                    leaf,
                    _turn: turn,
                }
            }

            fn frame(&mut self, inputs: &[(f32, PointerAction)]) -> Vec<Value> {
                let target = NormalizedRenderTarget::Window(
                    WindowRef::Entity(self.window).normalize(None).unwrap(),
                );
                for (x, action) in inputs {
                    self.app.world_mut().write_message(PointerInput {
                        pointer_id: PointerId::Mouse,
                        location: Location {
                            target: target.clone(),
                            position: Vec2::new(*x, 200.0),
                        },
                        action: *action,
                    });
                }
                self.app.update();
                std::mem::take(&mut *SENT.lock().unwrap())
            }

            fn point(&mut self, x: f32) -> Vec<Value> {
                self.frame(&[(x, PointerAction::Move { delta: Vec2::ONE })])
            }

            fn click(&mut self, x: f32) -> Vec<Value> {
                self.frame(&[
                    (x, PointerAction::Move { delta: Vec2::ONE }),
                    (x, PointerAction::Press(PointerButton::Primary)),
                    (x, PointerAction::Release(PointerButton::Primary)),
                ])
            }
        }

        fn events<'a>(sent: &'a [Value], kind: &str) -> Vec<&'a Value> {
            sent.iter().filter(|event| event["type"] == kind).collect()
        }

        #[test]
        fn nested_pick_has_a_root_first_path_and_miss_has_none() {
            let mut page = Page::new();
            let sent = page.click(200.0);
            let picked = events(&sent, "pick");
            assert_eq!(picked.len(), 1, "one real click: {sent:?}");
            assert_eq!(picked[0]["instance"], "arm");
            assert_eq!(picked[0]["element"], "tip");
            assert_eq!(picked[0]["path"], json!(["base", "joint", "tip"]));
            let sent = page.click(380.0);
            let missed = events(&sent, "pick");
            assert_eq!(missed.len(), 1, "one real miss: {sent:?}");
            assert_eq!(missed[0]["instance"], "arm");
            assert_eq!(missed[0]["element"], Value::Null);
            assert_eq!(missed[0]["path"], json!([]));
        }

        #[test]
        fn hover_enters_and_leaves_once_without_per_frame_repeats() {
            let mut page = Page::new();
            let sent = page.point(200.0);
            assert_eq!(
                events(&sent, "hover"),
                [&json!({
                    "type":"hover", "instance":"arm", "element":"tip", "path":["base","joint","tip"]
                })]
            );
            for _ in 0..3 {
                assert!(events(&page.frame(&[]), "hover").is_empty());
            }
            // Many input moves in a slow frame produce only its final hover.
            let moved = PointerAction::Move { delta: Vec2::ONE };
            let sent = page.frame(&[(380.0, moved), (200.0, moved), (380.0, moved)]);
            assert_eq!(
                events(&sent, "hover"),
                [&json!({
                    "type":"hover", "instance":null, "element":null, "path":[]
                })]
            );
            assert!(events(&page.point(380.0), "hover").is_empty());
            assert!(events(&page.frame(&[]), "hover").is_empty());
        }

        #[test]
        fn pick_modifiers_round_trip_through_the_page_setter() {
            let mut page = Page::new();
            for (alt, shift, meta, ctrl) in [
                (true, false, true, false),
                (false, true, false, true),
                (false, false, false, false),
            ] {
                set_modifiers(alt, shift, meta, ctrl);
                let sent = page.click(200.0);
                let picked = events(&sent, "pick");
                assert_eq!(picked.len(), 1);
                assert_eq!(
                    picked[0]["modifiers"],
                    json!({"alt":alt,"shift":shift,"meta":meta,"ctrl":ctrl})
                );
            }
        }

        #[test]
        fn loaded_elements_report_the_authored_element_parents() {
            let mut page = Page::new();
            page.app
                .world_mut()
                .resource_mut::<arora_scene::robots::RobotOutcomes>()
                .0
                .push(Outcome::Loaded {
                    instance: "arm".into(),
                    key: None,
                    glb: String::new(),
                    joints: vec![],
                    screens: vec![],
                    issues: vec![],
                    elements: vec![
                        ("base".into(), "Base".into()),
                        ("joint".into(), "Joint".into()),
                        ("tip".into(), "Tip".into()),
                    ],
                });
            let sent = page.frame(&[]);
            let loaded = events(&sent, "loaded");
            assert_eq!(loaded.len(), 1);
            assert_eq!(
                loaded[0]["elements"],
                json!([
                    {"id":"base","name":"Base","parent":null},
                    {"id":"joint","name":"Joint","parent":"base"},
                    {"id":"tip","name":"Tip","parent":"joint"}
                ])
            );
        }

        #[test]
        fn a_missing_pointer_or_an_unloaded_element_clears_hover_once() {
            let mut page = Page::new();
            page.point(200.0);
            let pointer = page
                .app
                .world_mut()
                .query_filtered::<Entity, With<PointerId>>()
                .single(page.app.world())
                .unwrap();
            page.app
                .world_mut()
                .entity_mut(pointer)
                .insert(PointerLocation::default());
            let sent = page.frame(&[]);
            assert_eq!(events(&sent, "hover").len(), 1);
            assert_eq!(events(&sent, "hover")[0]["element"], Value::Null);
            assert!(events(&page.frame(&[]), "hover").is_empty());
            page.point(200.0);
            page.app.world_mut().entity_mut(page.leaf).despawn();
            let sent = page.frame(&[]);
            assert_eq!(events(&sent, "hover").len(), 1);
            assert_eq!(events(&sent, "hover")[0]["path"], json!([]));
            assert!(events(&page.frame(&[]), "hover").is_empty());
        }

        #[test]
        fn an_image_camera_is_neither_hovered_nor_picked() {
            let mut page = Page::new();
            page.app
                .world_mut()
                .entity_mut(page.camera)
                .insert(RenderTarget::Image(Handle::<Image>::default().into()));
            assert!(events(&page.point(200.0), "hover").is_empty());
            assert!(events(&page.click(200.0), "pick").is_empty());
        }

        #[test]
        fn ancestry_stops_at_the_instance_even_when_it_is_mounted() {
            let mut page = Page::new();
            let other = page.app.world_mut().spawn_empty().id();
            let parent = page
                .app
                .world_mut()
                .spawn((
                    ElementNode {
                        id: "external".into(),
                    },
                    ElementOf(other),
                ))
                .id();
            page.app
                .world_mut()
                .entity_mut(page.root)
                .insert(ChildOf(parent));
            let sent = page.click(200.0);
            assert_eq!(
                events(&sent, "pick")[0]["path"],
                json!(["base", "joint", "tip"])
            );
        }
    }

    mod drags {
        use std::sync::MutexGuard;

        use arora_scene::OrbitCamera;
        use arora_visuals::transform_gizmo::{
            GizmoHandle, GizmoPointer, HandleMaterial, TransformGizmo, TransformGizmoPlugin,
        };
        use bevy::camera::visibility::VisibilityPlugin;
        use bevy::camera::{
            CameraProjection, ComputedCameraValues, NormalizedRenderTarget, RenderTarget,
            RenderTargetInfo,
        };
        use bevy::picking::backend::HitData;
        use bevy::picking::events::{Pointer, PointerPress};
        use bevy::picking::pointer::{Location, PointerButton, PointerId};
        use bevy::window::{RequestRedraw, WindowRef};
        use serde_json::{json, Value};

        use super::super::*;

        /// The page's queues are the module's, one each, so tests that go
        /// through them take turns.
        use super::PAGE;

        #[test]
        fn inertia_setter_changes_only_the_orbit_camera() {
            let mut page = Page::new();
            let world = page.app.world_mut();
            let camera = world
                .query_filtered::<Entity, With<OrbitCamera>>()
                .single(world)
                .unwrap();
            world.entity_mut(camera).insert(CameraBindings::default());
            let other = world.spawn(CameraBindings::default()).id();
            for on in [true, false] {
                set_inertia(on);
                page.app.update();
                let world = page.app.world();
                assert_eq!(world.get::<CameraBindings>(camera).unwrap().inertia, on);
                assert!(!world.get::<CameraBindings>(other).unwrap().inertia);
            }
        }

        const KEY: &str = "goal";

        /// The page's side of a scene: the handle's own intake of requests
        /// and control commands, the scene's controls and transform gizmos,
        /// and a window and camera for a pointer to drag in. The camera
        /// draws 400 pixels a side, looking at the origin, where the page's
        /// goal control stands. The left button is pressed and let go by
        /// hand, with nothing clearing it between frames but the test.
        struct Page {
            app: App,
            window: Entity,
            /// Where on the window a handle of the goal is, once found.
            spot: Vec2,
            _turn: MutexGuard<'static, ()>,
        }

        impl Page {
            /// A page whose goal control moves, turns and scales, with a
            /// spot on a handle that is not a ring: seen edge on along the
            /// row through the goal, a ring cannot be taken there.
            fn new() -> Self {
                Self::with(
                    json!({
                        "kind": "transform",
                        "target": { "kind": "goal", "pose": { "position": [0, 0, 0] } },
                    }),
                    |handle| !matches!(handle, GizmoHandle::Ring(_)),
                )
            }

            /// A page whose goal control is `goal`, with a spot on the first
            /// handle along the row through the goal that is `wanted`.
            fn with(goal: Value, wanted: impl Fn(GizmoHandle) -> bool) -> Self {
                let turn = PAGE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                REQUESTS.lock().unwrap().clear();
                CONTROLS.lock().unwrap().clear();
                let mut app = App::new();
                app.add_plugins((
                    MinimalPlugins,
                    AssetPlugin::default(),
                    bevy::transform::TransformPlugin,
                    VisibilityPlugin,
                ))
                // What the gizmos' handles are drawn with, and what visibility
                // reads meshes' bounds from, which the render plugins would
                // otherwise provide.
                .init_asset::<Mesh>()
                .init_asset::<bevy::mesh::skinning::SkinnedMeshInverseBindposes>()
                .init_asset::<HandleMaterial>()
                .init_asset::<StandardMaterial>()
                .add_message::<RequestRedraw>()
                .init_resource::<ButtonInput<MouseButton>>()
                .init_resource::<RobotRequests>()
                .init_resource::<faces::Faces>()
                .init_resource::<faces::FaceRequests>()
                .init_resource::<faces::RefusedRobotLoads>()
                .init_resource::<arora_scene::screens::ScreenImages>()
                .init_resource::<arora_scene::mounts::Mounts>()
                .init_resource::<faces::FaceBindings>()
                .init_resource::<BelowFloor>()
                .insert_resource(arora_scene::stage::Stage {
                    theme: default(),
                    environment: default(),
                    lighting: default(),
                })
                .add_plugins((arora_scene::controls::ControlsPlugin, TransformGizmoPlugin))
                .add_systems(First, take_requests)
                .add_systems(PreUpdate, take_controls);
                let world = app.world_mut();
                let window = world.spawn(Window::default()).id();
                world.spawn((
                    OrbitCamera,
                    Camera {
                        computed: ComputedCameraValues {
                            clip_from_view: PerspectiveProjection {
                                aspect_ratio: 1.0,
                                ..default()
                            }
                            .get_clip_from_view(),
                            target_info: Some(RenderTargetInfo {
                                physical_size: UVec2::splat(400),
                                scale_factor: 1.0,
                            }),
                            ..default()
                        },
                        ..default()
                    },
                    Transform::from_xyz(0.0, 0.4, 1.5).looking_at(Vec3::ZERO, Vec3::Y),
                    RenderTarget::Window(WindowRef::Entity(window)),
                ));
                let mut page = Self {
                    app,
                    window,
                    spot: Vec2::ZERO,
                    _turn: turn,
                };
                control(json!({ "op": "add", "key": KEY, "control": goal }).to_string()).unwrap();
                page.app.update();
                page.app.update();
                page.spot = (0..200)
                    .map(|x| Vec2::new(200.0 + x as f32, 200.0))
                    .find(|&at| {
                        page.point_at(at);
                        let pointer = page.app.world().resource::<GizmoPointer>();
                        pointer.hovered.is_some_and(|(_, handle)| wanted(handle))
                    })
                    .expect("a handle of the goal on the row through it");
                page.sent();
                page
            }

            fn point_at(&mut self, at: Vec2) {
                let mut window = self.app.world_mut().get_mut::<Window>(self.window).unwrap();
                window.set_cursor_position(Some(at));
                self.app.update();
            }

            fn buttons(&mut self) -> Mut<'_, ButtonInput<MouseButton>> {
                self.app
                    .world_mut()
                    .resource_mut::<ButtonInput<MouseButton>>()
            }

            /// A left press on the scene where the cursor is, as winit and
            /// Bevy's picking would report one on the window.
            fn press(&mut self) {
                let camera = self
                    .app
                    .world_mut()
                    .query_filtered::<Entity, With<OrbitCamera>>()
                    .single(self.app.world())
                    .unwrap();
                let at = self.spot;
                self.app.world_mut().trigger(PointerPress {
                    entity: self.window,
                    pointer: Pointer::new(
                        PointerId::Mouse,
                        Location {
                            target: NormalizedRenderTarget::Window(
                                WindowRef::Entity(self.window).normalize(None).unwrap(),
                            ),
                            position: at,
                        },
                    ),
                    button: PointerButton::Primary,
                    hit: HitData::new(camera, 0.0, None, None),
                    count: 1,
                });
                self.buttons().press(MouseButton::Left);
                self.app.update();
                // Still down, no longer just pressed.
                self.buttons().clear();
            }

            fn release(&mut self) {
                self.buttons().release(MouseButton::Left);
                self.app.update();
                self.buttons().clear();
            }

            /// Takes a drag on the goal and moves it, so the drag has
            /// something to keep or drop.
            fn drag(&mut self) {
                self.press();
                self.point_at(self.spot + Vec2::new(6.0, -4.0));
            }

            /// The control events since last asked, as the page's handler
            /// receives them.
            fn sent(&mut self) -> Vec<Value> {
                std::mem::take(&mut self.app.world_mut().resource_mut::<ControlEvents>().0)
                    .iter()
                    .map(|event| serde_json::to_value(SceneEvent::Control(event)).unwrap())
                    .collect()
            }
        }

        /// The phases of `events`, in order.
        fn phases(events: &[Value]) -> Vec<&str> {
            events
                .iter()
                .map(|event| event["phase"].as_str().unwrap())
                .collect()
        }

        /// Checks that `events` are one whole drag on the goal closed by
        /// `closing`: a start, at least one move, then the one closing
        /// event, every one under the same gesture with the modifiers
        /// `held`. A `cancel` carries no pose; every other event does.
        fn one_drag(events: &[Value], closing: &str, held: Value) {
            let phases = phases(events);
            assert_eq!(phases.first(), Some(&"start"), "{phases:?}");
            assert!(phases.contains(&"move"), "{phases:?}");
            assert_eq!(phases.last(), Some(&closing), "{phases:?}");
            assert_eq!(
                phases
                    .iter()
                    .filter(|phase| matches!(**phase, "end" | "cancel"))
                    .count(),
                1,
                "closed once: {phases:?}"
            );
            let gesture = &events[0]["gesture"];
            assert!(gesture.is_u64(), "{:?}", events[0]);
            for event in events {
                assert_eq!(event["type"], "control");
                assert_eq!(event["key"], KEY);
                assert_eq!(&event["gesture"], gesture, "one drag, one gesture");
                assert_eq!(event["modifiers"], held);
                let cancel = event["phase"] == "cancel";
                for field in ["pose", "scale", "handle"] {
                    assert_eq!(event.get(field).is_none(), cancel, "{field} on {event}");
                }
                assert!(event.get("value").is_none());
            }
        }

        fn none_held() -> Value {
            json!({ "alt": false, "shift": false, "meta": false, "ctrl": false })
        }

        /// Modifiers set while the scene takes no requests wait as one, the
        /// last set, however many times the page sets them.
        #[test]
        fn modifiers_set_between_frames_wait_as_the_last_set() {
            let mut page = Page::new();
            for shift in [true, false, true] {
                set_modifiers(false, shift, false, false);
                cancel_drag();
            }
            let waiting: Vec<Modifiers> = REQUESTS
                .lock()
                .unwrap()
                .iter()
                .filter_map(|request| match request {
                    Request::Modifiers(held) => Some(*held),
                    _ => None,
                })
                .collect();
            assert_eq!(
                waiting,
                [Modifiers {
                    shift: true,
                    ..default()
                }]
            );
            page.app.update();
            assert!(page.app.world().resource::<Modifiers>().shift);
        }

        /// A drag let go of ends once, carrying the modifiers the page said
        /// were held, and sends nothing after it.
        #[test]
        fn a_drag_let_go_of_ends_once() {
            let mut page = Page::new();
            set_modifiers(true, false, true, false);
            page.drag();
            page.release();
            let held = json!({ "alt": true, "shift": false, "meta": true, "ctrl": false });
            one_drag(&page.sent(), "end", held);
            page.point_at(page.spot);
            assert!(page.sent().is_empty(), "nothing after the end");

            // The next drag is a gesture of its own, under what is held now.
            set_modifiers(false, false, false, false);
            page.drag();
            page.release();
            one_drag(&page.sent(), "end", none_held());
        }

        /// A drag on a ring names that ring by its place among the rings,
        /// on its start, every move and its end, whatever direction it turns
        /// about: the ring facing the camera is the Z ring with the rings on
        /// their axes, and the X ring once the host turns that one about Z.
        /// The ring seen edge on through the goal cannot be taken, so each
        /// drag is on the facing ring, where the row crosses it.
        #[test]
        fn a_drag_on_a_ring_names_that_ring() {
            for (ring_axes, facing) in [
                (None, 2),
                (Some(json!([[0, 0, 1], [0, 1, 0], [1, 0, 0]])), 0),
            ] {
                let mut goal = json!({
                    "kind": "transform",
                    "target": { "kind": "goal", "pose": { "position": [0, 0, 0] } },
                    "modes": ["rotate"],
                });
                if let Some(axes) = ring_axes {
                    goal["ringAxes"] = axes;
                }
                let mut page = Page::with(goal, |handle| handle == GizmoHandle::Ring(facing));
                page.drag();
                page.release();
                let events = page.sent();
                one_drag(&events, "end", none_held());
                for event in &events {
                    assert_eq!(event["handle"], json!({ "Ring": facing }), "{event}");
                }
            }
        }

        /// A drag the page cancels closes with one `cancel`, carrying no
        /// pose, and sends nothing more: not while the button stays down,
        /// nor when it comes up.
        #[test]
        fn a_drag_the_page_cancels_closes_with_cancel() {
            let mut page = Page::new();
            page.drag();
            let gesture = page.sent()[0]["gesture"].clone();
            cancel_drag();
            page.app.update();
            let closed = page.sent();
            assert_eq!(phases(&closed), ["cancel"]);
            assert_eq!(closed[0]["gesture"], gesture);
            assert_eq!(closed[0]["modifiers"], none_held());
            assert!(closed[0].get("pose").is_none());

            page.point_at(page.spot + Vec2::new(12.0, -9.0));
            page.release();
            assert!(page.sent().is_empty(), "nothing after the cancel");
        }

        /// A drag whose control the page hides while the button is down
        /// closes with one `cancel`, and its release sends nothing.
        #[test]
        fn a_drag_on_a_control_hidden_mid_drag_is_cancelled() {
            let mut page = Page::new();
            page.drag();
            control(json!({ "op": "show", "key": KEY, "visible": false }).to_string()).unwrap();
            page.point_at(page.spot + Vec2::new(12.0, -9.0));
            page.point_at(page.spot + Vec2::new(14.0, -10.0));
            page.release();
            one_drag(&page.sent(), "cancel", none_held());
        }

        /// A drag whose control the page removes while the button is down
        /// closes with one `cancel`, though there is no gizmo left to report
        /// it, and its release sends nothing.
        #[test]
        fn a_drag_on_a_control_removed_mid_drag_is_cancelled() {
            let mut page = Page::new();
            page.drag();
            control(json!({ "op": "remove", "key": KEY }).to_string()).unwrap();
            page.app.update();
            assert!(
                page.app
                    .world_mut()
                    .query::<&TransformGizmo>()
                    .iter(page.app.world())
                    .next()
                    .is_none(),
                "the control is gone"
            );
            page.point_at(page.spot + Vec2::new(12.0, -9.0));
            page.release();
            one_drag(&page.sent(), "cancel", none_held());
        }
    }
}
