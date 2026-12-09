//! A host's face requests and the state confirmed by the render-only layer.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use arora_scene::robots::{
    Incoming, Outcome, RobotAsset, RobotLoad, RobotOutcomes, RobotRequestSystems,
};
use arora_scene::stage::{Palette, Stage};
use arora_visuals::instance::{EntityInstance, InstanceIndex, InstanceSystems};
use arora_visuals::meta::AssetMeta;
use bevy::asset::AssetId;
use bevy::camera::RenderTarget;
use bevy::ecs::message::MessageCursor;
use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;
use bevy::window::RequestRedraw;
use vizij_face_layer::{FaceCommand, FaceEvent, FaceLayerPlugin, FaceLayerSystems, FaceValue};

/// Main content uses zero and mounted content uses one. Shared view aids and
/// masks occupy every layer from 31 upward; face content stays below them.
const FIRST_FACE_LAYER: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ContentKind {
    Robot,
    Face,
}

/// Rebuilt from live content before a frame's ordered host requests, then
/// updated as those requests claim or release an id.
#[derive(Resource, Default)]
pub(crate) struct Namespace(HashMap<String, ContentKind>);

impl Namespace {
    pub(crate) fn for_frame<'a>(robots: impl IntoIterator<Item = &'a str>, faces: &Faces) -> Self {
        let mut ids: HashMap<_, _> = robots
            .into_iter()
            .map(|id| (id.to_owned(), ContentKind::Robot))
            .collect();
        for (id, face) in &faces.0 {
            if face.reserved {
                ids.entry(id.clone()).or_insert(ContentKind::Face);
            }
        }
        Self(ids)
    }

    pub(crate) fn kind(&self, id: &str) -> Option<ContentKind> {
        self.0.get(id).copied()
    }

    pub(crate) fn claim(&mut self, id: &str, kind: ContentKind) -> Result<(), String> {
        if self.kind(id).is_some_and(|held| held != kind) {
            return Err(format!(
                "{id:?} already names another kind of scene content"
            ));
        }
        self.0.insert(id.to_owned(), kind);
        Ok(())
    }

    pub(crate) fn release(&mut self, id: &str, kind: ContentKind) -> bool {
        if self.kind(id) != Some(kind) {
            return false;
        }
        self.0.remove(id);
        true
    }
}

/// The same shared parse the layer starts with, before a new request can
/// replace a pending load. The layer still owns normalization and rendering.
pub(crate) fn validate(glb: &[u8]) -> anyhow::Result<()> {
    let meta = AssetMeta::from_glb_bytes(glb)?;
    anyhow::ensure!(
        !meta.elements.is_empty(),
        "the GLB has no RobotData elements"
    );
    Ok(())
}

pub(crate) enum FaceRequest {
    Load { face: String, glb: Vec<u8> },
    Unload(String),
    Rejected { face: String, error: String },
}

#[derive(Resource, Default)]
pub(crate) struct FaceRequests(pub Vec<FaceRequest>);

/// Refusals join robot outcomes after its earlier ordered requests settle.
#[derive(Resource, Default)]
pub(crate) struct RefusedRobotLoads(pub Vec<(RobotLoad, String)>);

/// The screen-derived desired targets. Changes request another frame, so a
/// target discovered after instance derivation reaches the next intake.
#[derive(Resource, Default)]
pub(crate) struct FaceTargets(pub HashMap<String, Handle<Image>>);

pub(crate) struct MountedFaceTarget {
    pub face: String,
    pub instance: String,
    pub element: String,
    /// None while a still-valid screen is recreating its drawn target.
    pub image: Option<Handle<Image>>,
}

type ScreenKey = (String, String);
type BindingConflict = (String, ScreenKey, ScreenKey);

/// One screen owns each face. Image overrides change a screen's material,
/// not its ownership: every valid mounted screen stays in the candidates,
/// including a screen whose replacement target is not derived yet.
#[derive(Resource, Default)]
pub(crate) struct FaceBindings {
    owners: HashMap<String, ScreenKey>,
    warned: HashSet<BindingConflict>,
}

impl FaceBindings {
    pub(crate) fn resolve(
        &mut self,
        candidates: impl IntoIterator<Item = MountedFaceTarget>,
    ) -> HashMap<String, Handle<Image>> {
        let mut groups: BTreeMap<String, BTreeMap<ScreenKey, Option<Handle<Image>>>> =
            BTreeMap::new();
        for candidate in candidates {
            groups
                .entry(candidate.face)
                .or_default()
                .entry((candidate.instance, candidate.element))
                .or_insert(candidate.image);
        }
        self.owners.retain(|face, owner| {
            groups
                .get(face)
                .is_some_and(|screens| screens.contains_key(owner))
        });
        let mut targets = HashMap::new();
        let mut conflicts = HashSet::new();
        for (face, screens) in groups {
            // A retained pair wins even when a new, lexically earlier pair
            // appears. Removal of the owner permits deterministic reassignment.
            let owner = self
                .owners
                .entry(face.clone())
                .or_insert_with(|| screens.keys().next().unwrap().clone())
                .clone();
            if let Some(image) = &screens[&owner] {
                targets.insert(face.clone(), image.clone());
            }
            for screen in screens.keys().filter(|screen| **screen != owner) {
                let conflict = (face.clone(), owner.clone(), screen.clone());
                if !self.warned.contains(&conflict) {
                    log::warn!(
                        "face {face:?} stays on screen {:?}; ignoring conflicting screen {screen:?}",
                        owner,
                    );
                }
                conflicts.insert(conflict);
            }
        }
        self.warned = conflicts;
        targets
    }

    pub(crate) fn owns(&self, face: &str, instance: &str, element: &str) -> bool {
        self.owners
            .get(face)
            .is_some_and(|(owner, screen)| owner == instance && screen == element)
    }
}

pub(crate) enum FaceOutcome {
    Loaded {
        face: String,
        animatables: Vec<(String, String)>,
    },
    Failed {
        face: String,
        error: String,
    },
}

#[derive(Resource, Default)]
pub(crate) struct FaceOutcomes(pub Vec<FaceOutcome>);

#[derive(Default)]
struct FaceSlot {
    reserved: bool,
    attempts: VecDeque<Attempt>,
}

struct Attempt {
    sent: bool,
    result: Option<LoadResult>,
}

enum LoadResult {
    Loaded(Vec<(String, String)>),
    Failed(String),
}

#[derive(Resource, Default)]
pub(crate) struct Faces(HashMap<String, FaceSlot>);

impl Faces {
    pub(crate) fn reserved(&self, face: &str) -> bool {
        self.0.get(face).is_some_and(|slot| slot.reserved)
    }
}

struct FaceRead {
    root: Entity,
    indexed: bool,
    active: bool,
    target: Option<Handle<Image>>,
    values: HashMap<String, HashMap<String, FaceValue>>,
}

thread_local! {
    /// Updated after the layer's intake and application, without queuing a
    /// request or copying its entire value table for each reader.
    static READS: RefCell<HashMap<String, FaceRead>> = RefCell::default();
    static READ_GENERATION: Cell<u64> = const { Cell::new(0) };
}

/// Called at app construction and by the host after teardown.
pub(crate) fn clear_read_state() {
    READS.with(|reads| reads.borrow_mut().clear());
    READ_GENERATION.with(|generation| generation.set(generation.get().wrapping_add(1)));
}

#[derive(Resource)]
struct ReadLifetime(u64);

impl Drop for ReadLifetime {
    fn drop(&mut self) {
        if READ_GENERATION
            .try_with(|generation| generation.get() == self.0)
            .unwrap_or(false)
        {
            let _ = READS.try_with(|reads| reads.borrow_mut().clear());
        }
    }
}

pub(crate) fn value(face: &str, target: &str, feature: Option<&str>) -> Option<FaceValue> {
    READS.with(|reads| {
        reads
            .borrow()
            .get(face)?
            .values
            .get(target)?
            .get(feature.unwrap_or(""))
            .copied()
    })
}

pub(crate) fn on_target(face: &str, target: &Handle<Image>) -> bool {
    READS.with(|reads| {
        reads
            .borrow()
            .get(face)
            .is_some_and(|read| read.indexed && read.active && read.target.as_ref() == Some(target))
    })
}

/// The host refreshes or culls desired targets before this intake, after
/// its ordered robot requests have settled.
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct FaceRequestSystems;

/// A mount adapter writes the complete desired-target map in this set, after
/// the instance's screen surfaces have been derived.
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct FaceTargetSystems;

pub(crate) struct FacesPlugin;

impl Plugin for FacesPlugin {
    fn build(&self, app: &mut App) {
        clear_read_state();
        app.insert_resource(ReadLifetime(READ_GENERATION.with(Cell::get)));
        // This plugin is installed before DefaultPlugins, since the layer
        // registers an independent memory source before AssetPlugin builds.
        app.add_plugins(FaceLayerPlugin {
            first_layer: FIRST_FACE_LAYER,
        })
        .init_resource::<Namespace>()
        .init_resource::<Faces>()
        .init_resource::<FaceRequests>()
        .init_resource::<RefusedRobotLoads>()
        .init_resource::<arora_scene::mounts::Mounts>()
        .init_resource::<arora_scene::screens::Screens>()
        .init_resource::<FaceTargets>()
        .init_resource::<FaceBindings>()
        .init_resource::<FaceOutcomes>()
        .add_message::<RequestRedraw>()
        .configure_sets(Update, FaceTargetSystems.after(InstanceSystems::Derive))
        .add_systems(
            PreUpdate,
            forward_requests
                .in_set(FaceRequestSystems)
                .after(RobotRequestSystems),
        )
        .add_systems(Update, observe_layer.after(FaceLayerSystems))
        .add_systems(Update, wake_for_pending_faces.after(observe_layer))
        .add_systems(Update, wake_for_targets.after(FaceTargetSystems))
        .add_systems(PostUpdate, multisample_faces);
    }
}

/// The multisampling a face camera draws with at full detail.
const FACE_MSAA: Msaa = Msaa::Sample4;

/// Face cameras draw with [`FACE_MSAA`] at full detail. The face layer spawns
/// them with none, and a face is flat shapes whose edges are all there is to
/// see: drawn without multisampling, every edge steps from pixel to pixel of
/// the screen's target. Reduced detail turns multisampling off on every
/// camera, a face's among them, and this leaves them so.
fn multisample_faces(
    options: Option<Res<arora_scene::SceneOptions>>,
    faces: Res<Faces>,
    index: Res<InstanceIndex>,
    instances: Query<&EntityInstance, Without<RobotAsset>>,
    mut cameras: Query<&mut Msaa>,
) {
    if options.is_some_and(|options| options.detail == arora_scene::Detail::Reduced) {
        return;
    }
    for face in faces.0.keys() {
        let Some(instance) = index
            .current(face)
            .and_then(|root| instances.get(root).ok())
        else {
            continue;
        };
        if let Ok(mut msaa) = cameras.get_mut(instance.camera) {
            msaa.set_if_neq(FACE_MSAA);
        }
    }
}

/// Installs the actual scene-to-face adapter after both plugins are present.
pub(crate) fn install_screen_adapter(app: &mut App) {
    app.add_systems(
        PreUpdate,
        refresh_targets
            .after(RobotRequestSystems)
            .before(FaceRequestSystems),
    )
    .add_systems(Update, refresh_targets.in_set(FaceTargetSystems));
}

type LiveRobots<'w, 's> = Query<'w, 's, (Entity, &'static RobotAsset), Without<Incoming>>;

/// A valid logical binding can wait for its new physical image on swap.
fn refresh_targets(
    mounts: Res<arora_scene::mounts::Mounts>,
    screens: Res<arora_scene::screens::Screens>,
    robots: LiveRobots,
    mut bindings: ResMut<FaceBindings>,
    mut targets: ResMut<FaceTargets>,
) {
    let candidates = mounts.faces().filter_map(|(instance, element, face)| {
        let (root, _) = robots.iter().find(|(_, asset)| {
            asset.instance == instance
                && asset.screens.iter().any(|screen| screen.element == element)
        })?;
        let image = screens
            .0
            .get(&(instance.to_owned(), element.to_owned()))
            .filter(|surface| surface.root == root)
            .map(|surface| surface.target.clone());
        Some(MountedFaceTarget {
            face: face.to_owned(),
            instance: instance.to_owned(),
            element: element.to_owned(),
            image,
        })
    });
    targets.0 = bindings.resolve(candidates);
}

fn forward_requests(world: &mut World) {
    let refused = std::mem::take(&mut world.resource_mut::<RefusedRobotLoads>().0);
    if !refused.is_empty() {
        world
            .resource_mut::<RobotOutcomes>()
            .0
            .extend(refused.into_iter().map(|(load, error)| Outcome::Failed {
                instance: load.asset.instance,
                key: load.asset.key,
                glb: load.asset.glb,
                error,
                issues: load.asset.issues,
            }));
    }
    let requests = std::mem::take(&mut world.resource_mut::<FaceRequests>().0);
    let mut reloaded = HashSet::new();
    for request in requests {
        match request {
            FaceRequest::Load { face, glb } => {
                let replacing_pending =
                    world.resource::<Faces>().0.get(&face).is_some_and(|slot| {
                        slot.attempts
                            .iter()
                            .any(|attempt| attempt.sent && attempt.result.is_none())
                    });
                if replacing_pending {
                    // A refused new load must not overtake the previous
                    // pending outcome. Cancel that pending producer first.
                    world.write_message(FaceCommand::Unload { face: face.clone() });
                }
                let mut faces = world.resource_mut::<Faces>();
                let slot = faces.0.entry(face.clone()).or_default();
                slot.reserved = true;
                slot.attempts.push_back(Attempt {
                    sent: true,
                    result: None,
                });
                reloaded.insert(face.clone());
                world.write_message(FaceCommand::Load { face, glb });
            }
            FaceRequest::Unload(face) => {
                let owned = {
                    let mut faces = world.resource_mut::<Faces>();
                    if let Some(slot) = faces.0.get_mut(&face) {
                        slot.reserved = false;
                        true
                    } else {
                        false
                    }
                };
                if owned {
                    world.write_message(FaceCommand::Unload { face });
                }
            }
            FaceRequest::Rejected { face, error } => {
                world
                    .resource_mut::<Faces>()
                    .0
                    .entry(face)
                    .or_default()
                    .attempts
                    .push_back(Attempt {
                        sent: false,
                        result: Some(LoadResult::Failed(error)),
                    });
            }
        }
    }
    let wanted = &world.resource::<FaceTargets>().0;
    let targets: Vec<_> = world
        .resource::<Faces>()
        .0
        .iter()
        .filter(|(_, slot)| slot.reserved)
        .filter_map(|(face, _)| {
            let target = wanted.get(face).cloned();
            let changed = READS.with(|reads| {
                reads
                    .borrow()
                    .get(face)
                    .and_then(|read| read.target.as_ref())
                    != target.as_ref()
            });
            (changed || reloaded.contains(face)).then(|| (face.clone(), target))
        })
        .collect();
    for (face, target) in targets {
        world.write_message(FaceCommand::SetTarget { face, target });
    }
}

struct ActualFace {
    root: Entity,
    indexed: bool,
    active: bool,
    target: Option<Handle<Image>>,
}

fn actual_faces(world: &World) -> HashMap<String, ActualFace> {
    let index = world.resource::<InstanceIndex>();
    world
        .resource::<Faces>()
        .0
        .keys()
        .filter_map(|face| {
            let root = index.current(face)?;
            // An id released by an unload may already belong to a robot.
            if world.get::<RobotAsset>(root).is_some() {
                return None;
            }
            let instance = world.get::<EntityInstance>(root)?;
            let target = match world.get::<RenderTarget>(instance.camera) {
                Some(RenderTarget::Image(target)) => Some(target.handle.clone()),
                _ => None,
            };
            Some((
                face.clone(),
                ActualFace {
                    root,
                    indexed: instance.bindings.indexed,
                    active: world
                        .get::<Camera>(instance.camera)
                        .is_some_and(|camera| camera.is_active),
                    target,
                },
            ))
        })
        .collect()
}

fn observe_layer(
    world: &mut World,
    mut commands: Local<MessageCursor<FaceCommand>>,
    mut events: Local<MessageCursor<FaceEvent>>,
) {
    // Read only value messages: cloning Load would copy the GLB a second time.
    // The host orders value intake before FaceLayerSystems, after its loads.
    let writes: Vec<_> = commands
        .read(world.resource::<Messages<FaceCommand>>())
        .filter_map(|command| match command {
            FaceCommand::SetValue {
                face,
                target,
                feature,
                value,
            } => Some((face.clone(), target.clone(), feature.clone(), *value)),
            _ => None,
        })
        .collect();
    let outcomes: Vec<_> = events
        .read(world.resource::<Messages<FaceEvent>>())
        .map(|event| match event {
            FaceEvent::Loaded { face, animatables } => {
                (face.clone(), LoadResult::Loaded(animatables.clone()))
            }
            FaceEvent::LoadFailed { face, error } => {
                (face.clone(), LoadResult::Failed(error.clone()))
            }
        })
        .collect();
    let actual = actual_faces(world);
    let live_targets: HashSet<_> = actual
        .values()
        .filter(|face| face.indexed && face.active)
        .filter_map(|face| face.target.as_ref().map(Handle::id))
        .collect();
    let retired = READS.with(|reads| {
        reads
            .borrow()
            .values()
            .filter(|read| read.indexed && read.active)
            .filter_map(|read| read.target.as_ref().map(Handle::id))
            .filter(|target| !live_targets.contains(target))
            .collect::<HashSet<_>>()
    });
    blank_retired_targets(world, retired);
    READS.with(|reads| {
        let mut reads = reads.borrow_mut();
        reads.retain(|face, _| actual.contains_key(face));
        for (face, now) in &actual {
            let read = reads.entry(face.clone()).or_insert_with(|| FaceRead {
                root: now.root,
                indexed: now.indexed,
                active: now.active,
                target: now.target.clone(),
                values: HashMap::new(),
            });
            if read.root != now.root {
                read.values.clear();
                read.root = now.root;
            }
            read.indexed = now.indexed;
            read.active = now.active;
            read.target.clone_from(&now.target);
        }
        for (face, target, feature, value) in writes {
            if let Some(read) = reads.get_mut(&face) {
                read.values
                    .entry(target)
                    .or_default()
                    .insert(feature.unwrap_or_default(), value);
            }
        }
    });
    let mut settled = Vec::new();
    let mut faces = world.resource_mut::<Faces>();
    for (face, result) in outcomes {
        if let Some(slot) = faces.0.get_mut(&face) {
            if let Some(attempt) = slot
                .attempts
                .iter_mut()
                .find(|attempt| attempt.sent && attempt.result.is_none())
            {
                attempt.result = Some(result);
            }
        }
    }
    for (face, slot) in &mut faces.0 {
        while slot
            .attempts
            .front()
            .is_some_and(|attempt| attempt.result.is_some())
        {
            match slot.attempts.pop_front().unwrap().result.unwrap() {
                LoadResult::Loaded(animatables) => settled.push(FaceOutcome::Loaded {
                    face: face.clone(),
                    animatables,
                }),
                LoadResult::Failed(error) => settled.push(FaceOutcome::Failed {
                    face: face.clone(),
                    error,
                }),
            }
        }
        if !actual.contains_key(face) && slot.attempts.is_empty() {
            slot.reserved = false;
        }
    }
    faces.0.retain(|face, slot| {
        slot.reserved || !slot.attempts.is_empty() || actual.contains_key(face)
    });
    world.resource_mut::<FaceOutcomes>().0.extend(settled);
}

/// A camera stopping does not erase what it last rendered. Restore the
/// screen's blank pixels once, without reading face pixels back from the GPU.
fn blank_retired_targets(world: &mut World, targets: HashSet<AssetId<Image>>) {
    if targets.is_empty() {
        return;
    }
    let palette = world.get_resource::<Palette>().copied().unwrap_or_default();
    let theme = world
        .get_resource::<Stage>()
        .map(|stage| stage.theme)
        .unwrap_or_default();
    let pixel = palette.look(theme).ground.to_srgba().to_u8_array();
    let mut images = world.resource_mut::<Assets<Image>>();
    for target in targets {
        let Some(mut image) = images.get_mut(target) else {
            continue;
        };
        if image.texture_descriptor.format != TextureFormat::Rgba8UnormSrgb {
            log::warn!("cannot reset a face target with a non-screen texture format");
            continue;
        }
        let size = image.texture_descriptor.size;
        let Some(bytes) = (size.width as usize)
            .checked_mul(size.height as usize)
            .and_then(|pixels| pixels.checked_mul(size.depth_or_array_layers as usize))
            .and_then(|pixels| pixels.checked_mul(4))
        else {
            log::warn!("cannot reset a face target with an invalid texture size");
            continue;
        };
        // Extraction takes Image::data on upload. Recreate the blank data;
        // merely touching an uploaded asset with data=None uploads nothing.
        let mut blank = Vec::new();
        if blank.try_reserve_exact(bytes).is_err() {
            log::warn!("could not allocate blank pixels for a face target");
            continue;
        }
        blank.resize(bytes, 0);
        for rgba in blank.as_chunks_mut::<4>().0 {
            *rgba = pixel;
        }
        image.data = Some(blank);
    }
}

/// Asset loading can finish between reactive frames. Keep asking while an
/// actual producer load is pending; indexing ends this obligation and does
/// not claim that the GPU has drawn it.
fn wake_for_pending_faces(faces: Res<Faces>, mut redraw: MessageWriter<RequestRedraw>) {
    if faces.0.values().any(|slot| {
        slot.attempts
            .iter()
            .any(|attempt| attempt.sent && attempt.result.is_none())
    }) {
        redraw.write(RequestRedraw);
    }
}

fn wake_for_targets(
    targets: Res<FaceTargets>,
    mut previous: Local<HashMap<String, Handle<Image>>>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    if *previous != targets.0 {
        previous.clone_from(&targets.0);
        redraw.write(RequestRedraw);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use bevy::asset::io::memory::{Dir, MemoryAssetReader};
    use bevy::asset::io::AssetSourceBuilder;
    use bevy::asset::{AssetApp, AssetMetaCheck};
    use serde_json::json;

    fn app() -> App {
        let mut app = App::new();
        app.register_asset_source(
            "host-model",
            AssetSourceBuilder::new(|| {
                Box::new(MemoryAssetReader {
                    root: Dir::default(),
                })
            }),
        );
        app.add_plugins((
            MinimalPlugins,
            FacesPlugin,
            AssetPlugin {
                meta_check: AssetMetaCheck::Never,
                ..default()
            },
            bevy::transform::TransformPlugin,
            bevy::image::ImagePlugin::default(),
            bevy::mesh::MeshPlugin,
            bevy::world_serialization::WorldSerializationPlugin,
            bevy::scene::ScenePlugin,
            bevy::gltf::GltfPlugin::default(),
        ))
        .init_asset::<StandardMaterial>();
        app.finish();
        app.cleanup();
        app
    }

    pub(crate) fn face_glb() -> Vec<u8> {
        let fixed = |value: serde_json::Value| json!({"animated": false, "value": value});
        let mut json = serde_json::to_vec(&json!({
            "asset": {"version": "2.0"},
            "extensionsUsed": ["RobotData"],
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [
                {"name": "root", "children": [1], "extensions": {"RobotData": {
                    "id": "root", "name": "Root", "type": "group",
                    "rootBounds": {"center": {"x": 0.0, "y": 0.0}, "size": {"x": 4.0, "y": 2.0}}
                }}},
                {"name": "shape", "extensions": {"RobotData": {
                    "id": "shape", "name": "Shape", "type": "rectangle", "material": "basic",
                    "features": {
                        "translation.x": {"animated": true, "value": {
                            "id": "slide", "name": "Slide", "type": "number", "default": 0.0
                        }},
                        "width": fixed(json!(1.0)), "height": fixed(json!(0.5)),
                        "fillColor": fixed(json!({"r": 0.2, "g": 0.7, "b": 1.0}))
                    }
                }}}
            ]
        }))
        .unwrap();
        while !json.len().is_multiple_of(4) {
            json.push(b' ');
        }
        let mut glb = b"glTF".to_vec();
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&((20 + json.len()) as u32).to_le_bytes());
        glb.extend_from_slice(&(json.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"JSON");
        glb.extend_from_slice(&json);
        glb
    }

    fn load(app: &mut App, face: &str) {
        app.world_mut()
            .resource_mut::<FaceRequests>()
            .0
            .push(FaceRequest::Load {
                face: face.into(),
                glb: face_glb(),
            });
    }

    fn wait_loaded(app: &mut App, face: &str) -> Entity {
        for _ in 0..1000 {
            app.update();
            if let Some(root) = app.world().resource::<InstanceIndex>().current(face) {
                if app
                    .world()
                    .get::<EntityInstance>(root)
                    .is_some_and(|instance| instance.bindings.indexed)
                {
                    return root;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("synthetic face did not finish indexing");
    }

    fn target(app: &mut App) -> Handle<Image> {
        app.world_mut()
            .resource_mut::<Assets<Image>>()
            .add(Image::new_target_texture(
                120,
                80,
                TextureFormat::Rgba8UnormSrgb,
                None,
            ))
    }

    #[test]
    fn reads_confirm_received_values_and_the_actual_bound_node_changes() {
        let mut app = app();
        let glb = face_glb();
        validate(&glb).unwrap();
        load(&mut app, "face");
        app.update();
        app.world_mut().write_message(FaceCommand::SetValue {
            face: "face".into(),
            target: "slide".into(),
            feature: None,
            value: FaceValue::Scalar(0.3),
        });
        assert_eq!(value("face", "slide", None), None, "queued is not received");
        let root = wait_loaded(&mut app, "face");
        assert_eq!(value("face", "slide", None), Some(FaceValue::Scalar(0.3)));
        let instance = app.world().get::<EntityInstance>(root).unwrap();
        assert!(!instance.ready, "indexing is not a GPU drawing claim");
        let shape = instance.bindings.elements["shape"].node;
        assert_eq!(
            app.world().get::<Transform>(shape).unwrap().translation.x,
            0.3
        );
        assert!(app.world().resource::<FaceOutcomes>().0.iter().any(|outcome| {
            matches!(outcome, FaceOutcome::Loaded { face, animatables }
                if face == "face" && animatables.iter().any(|(id, name)| id == "slide" && name == "Slide"))
        }));
        app.world_mut().write_message(FaceCommand::SetValue {
            face: "face".into(),
            target: "shape".into(),
            feature: Some("translation".into()),
            value: FaceValue::Triple([0.1, 0.2, 0.3]),
        });
        app.update();
        assert_eq!(value("face", "slide", None), Some(FaceValue::Scalar(0.3)));
        assert_eq!(
            value("face", "shape", Some("translation")),
            Some(FaceValue::Triple([0.1, 0.2, 0.3])),
        );
        assert_eq!(
            app.world().get::<Transform>(shape).unwrap().translation,
            Vec3::new(0.1, 0.2, 0.3),
        );
    }

    #[test]
    fn constructing_a_new_app_clears_the_previous_direct_reads() {
        let mut first = app();
        load(&mut first, "face");
        wait_loaded(&mut first, "face");
        first.world_mut().write_message(FaceCommand::SetValue {
            face: "face".into(),
            target: "slide".into(),
            feature: None,
            value: FaceValue::Scalar(0.4),
        });
        first.update();
        assert_eq!(value("face", "slide", None), Some(FaceValue::Scalar(0.4)));
        let _next = app();
        assert_eq!(value("face", "slide", None), None);
    }

    #[test]
    fn dropping_an_old_app_keeps_new_receipts_and_current_teardown_clears_them() {
        let first = app();
        let mut next = app();
        load(&mut next, "face");
        wait_loaded(&mut next, "face");
        next.world_mut().write_message(FaceCommand::SetValue {
            face: "face".into(),
            target: "slide".into(),
            feature: None,
            value: FaceValue::Scalar(0.7),
        });
        next.update();
        drop(first);
        assert_eq!(value("face", "slide", None), Some(FaceValue::Scalar(0.7)));
        drop(next);
        assert_eq!(value("face", "slide", None), None);
    }

    #[test]
    fn the_actual_face_target_is_set_and_cleared() {
        let mut app = app();
        let image = target(&mut app);
        app.world_mut()
            .resource_mut::<FaceTargets>()
            .0
            .insert("face".into(), image.clone());
        load(&mut app, "face");
        let root = wait_loaded(&mut app, "face");
        assert!(on_target("face", &image));
        let camera = app.world().get::<EntityInstance>(root).unwrap().camera;
        assert!(matches!(app.world().get::<RenderTarget>(camera),
            Some(RenderTarget::Image(target)) if target.handle == image));
        app.world_mut().resource_mut::<FaceTargets>().0.clear();
        app.update();
        assert!(!on_target("face", &image));
        assert!(!app.world().get::<Camera>(camera).unwrap().is_active);
        assert!(matches!(
            app.world().get::<RenderTarget>(camera),
            Some(RenderTarget::None { .. })
        ));
    }

    #[test]
    fn a_face_camera_multisamples_at_full_detail_only() {
        for (detail, expected) in [
            (arora_scene::Detail::Full, FACE_MSAA),
            (arora_scene::Detail::Reduced, Msaa::Off),
        ] {
            let mut app = app();
            app.insert_resource(arora_scene::SceneOptions {
                detail,
                ..default()
            });
            load(&mut app, "face");
            let root = wait_loaded(&mut app, "face");
            app.update();
            let camera = app.world().get::<EntityInstance>(root).unwrap().camera;
            assert_eq!(
                app.world().get::<Msaa>(camera),
                Some(&expected),
                "{detail:?}"
            );
        }
    }

    #[test]
    fn unload_clears_confirmed_face_reads_and_releases_its_namespace() {
        let mut app = app();
        load(&mut app, "face");
        let root = wait_loaded(&mut app, "face");
        let namespace = Namespace::for_frame([], app.world().resource::<Faces>());
        assert_eq!(namespace.kind("face"), Some(ContentKind::Face));
        app.world_mut().write_message(FaceCommand::SetValue {
            face: "face".into(),
            target: "slide".into(),
            feature: None,
            value: FaceValue::Scalar(0.2),
        });
        app.update();
        assert_eq!(value("face", "slide", None), Some(FaceValue::Scalar(0.2)));
        app.world_mut()
            .resource_mut::<FaceRequests>()
            .0
            .push(FaceRequest::Unload("face".into()));
        app.update();
        assert!(app.world().get_entity(root).is_err());
        assert_eq!(value("face", "slide", None), None);
        let mut namespace = Namespace::for_frame([], app.world().resource::<Faces>());
        assert_eq!(namespace.kind("face"), None);
        namespace.claim("face", ContentKind::Robot).unwrap();
        assert!(namespace.claim("face", ContentKind::Face).is_err());
        assert!(!namespace.release("face", ContentKind::Face));
        assert!(namespace.release("face", ContentKind::Robot));
        namespace.claim("face", ContentKind::Face).unwrap();
    }

    #[test]
    fn replacing_a_pending_face_settles_the_old_attempt_before_the_new_one() {
        let mut app = app();
        load(&mut app, "face");
        load(&mut app, "face");
        wait_loaded(&mut app, "face");
        let outcomes = &app.world().resource::<FaceOutcomes>().0;
        assert!(matches!(outcomes.as_slice(), [
            FaceOutcome::Failed {face: first, ..},
            FaceOutcome::Loaded {face: second, ..},
        ] if first == "face" && second == "face"));
    }

    #[test]
    fn an_owned_rejection_does_not_overtake_an_earlier_producer_attempt() {
        let mut app = app();
        load(&mut app, "face");
        app.world_mut()
            .resource_mut::<FaceRequests>()
            .0
            .push(FaceRequest::Rejected {
                face: "face".into(),
                error: "a later request was refused".into(),
            });
        wait_loaded(&mut app, "face");
        let outcomes = &app.world().resource::<FaceOutcomes>().0;
        assert!(matches!(outcomes.as_slice(), [
            FaceOutcome::Loaded {face: first, ..},
            FaceOutcome::Failed {face: second, error},
        ] if first == "face" && second == "face" && error == "a later request was refused"));
    }

    #[test]
    fn losing_a_face_uploads_blank_pixels_once_after_gpu_data_was_taken() {
        let mut app = app();
        let image = target(&mut app);
        app.world_mut()
            .resource_mut::<FaceTargets>()
            .0
            .insert("face".into(), image.clone());
        load(&mut app, "face");
        wait_loaded(&mut app, "face");
        // This is what GPU image extraction does to an uploaded main-world image.
        app.world_mut()
            .resource_mut::<Assets<Image>>()
            .get_mut(&image)
            .unwrap()
            .data = None;
        app.update();
        assert!(
            app.world()
                .resource::<Assets<Image>>()
                .get(&image)
                .unwrap()
                .data
                .is_none(),
            "a live face is not cleared each frame"
        );
        app.world_mut()
            .resource_mut::<FaceRequests>()
            .0
            .push(FaceRequest::Unload("face".into()));
        app.update();
        let expected = Palette::default()
            .look(default())
            .ground
            .to_srgba()
            .to_u8_array();
        let images = app.world().resource::<Assets<Image>>();
        let data = images.get(&image).unwrap().data.as_ref().unwrap();
        assert_eq!(data.len(), 120 * 80 * 4);
        assert!(data
            .as_chunks::<4>()
            .0
            .iter()
            .all(|pixel| pixel == &expected));
        // A subsequent upload consumes this clear too; no face remains to retire.
        app.world_mut()
            .resource_mut::<Assets<Image>>()
            .get_mut(&image)
            .unwrap()
            .data = None;
        app.update();
        assert!(
            app.world()
                .resource::<Assets<Image>>()
                .get(&image)
                .unwrap()
                .data
                .is_none(),
            "the one-off clear is not repeated"
        );
    }

    #[test]
    fn a_live_replacement_target_is_not_cleared() {
        let mut app = app();
        let image = target(&mut app);
        app.world_mut()
            .resource_mut::<FaceTargets>()
            .0
            .insert("first".into(), image.clone());
        load(&mut app, "first");
        load(&mut app, "second");
        wait_loaded(&mut app, "first");
        wait_loaded(&mut app, "second");
        app.world_mut()
            .resource_mut::<Assets<Image>>()
            .get_mut(&image)
            .unwrap()
            .data = None;
        {
            let mut targets = app.world_mut().resource_mut::<FaceTargets>();
            targets.0.remove("first");
            targets.0.insert("second".into(), image.clone());
        }
        app.world_mut()
            .resource_mut::<FaceRequests>()
            .0
            .push(FaceRequest::Unload("first".into()));
        app.update();
        assert!(on_target("second", &image));
        assert!(!on_target("first", &image));
        assert!(
            app.world()
                .resource::<Assets<Image>>()
                .get(&image)
                .unwrap()
                .data
                .is_none(),
            "another actual active owner retains the image"
        );
    }

    fn mounted(
        face: &str,
        instance: &str,
        element: &str,
        image: &Handle<Image>,
    ) -> MountedFaceTarget {
        MountedFaceTarget {
            face: face.into(),
            instance: instance.into(),
            element: element.into(),
            image: Some(image.clone()),
        }
    }

    #[test]
    fn singular_target_choice_is_lexical_then_retains_its_valid_owner() {
        let mut images = Assets::<Image>::default();
        let a = images.add(Image::default());
        let b = images.add(Image::default());
        let mut bindings = FaceBindings::default();
        let chosen = bindings.resolve([
            mounted("face", "b", "display", &b),
            mounted("face", "a", "display", &a),
        ]);
        assert_eq!(chosen["face"], a);
        assert!(bindings.owns("face", "a", "display"));
        assert!(!bindings.owns("face", "b", "display"));
        // An image override leaves the owning mount in this complete list.
        let chosen = bindings.resolve([
            mounted("face", "0", "new-display", &b),
            mounted("face", "a", "display", &a),
        ]);
        assert_eq!(chosen["face"], a);
        assert!(bindings.owns("face", "a", "display"));
        let chosen = bindings.resolve([mounted("face", "0", "new-display", &b)]);
        assert_eq!(chosen["face"], b);
        assert!(!bindings.owns("face", "a", "display"));
        assert!(bindings.owns("face", "0", "new-display"));
    }

    #[test]
    fn a_valid_owner_waits_for_its_recreated_image_without_transferring() {
        let mut images = Assets::<Image>::default();
        let previous = images.add(Image::default());
        let replacement = images.add(Image::default());
        let conflict = images.add(Image::default());
        let mut bindings = FaceBindings::default();
        bindings.resolve([mounted("face", "owner", "display", &previous)]);
        let pending = MountedFaceTarget {
            face: "face".into(),
            instance: "owner".into(),
            element: "display".into(),
            image: None,
        };
        let targets =
            bindings.resolve([mounted("face", "a-conflict", "display", &conflict), pending]);
        assert!(targets.is_empty(), "no retired image or conflicting target");
        assert!(bindings.owns("face", "owner", "display"));
        assert!(!bindings.owns("face", "a-conflict", "display"));
        let targets = bindings.resolve([
            mounted("face", "a-conflict", "display", &conflict),
            mounted("face", "owner", "display", &replacement),
        ]);
        assert_eq!(targets["face"], replacement);
        let targets = bindings.resolve([mounted("face", "a-conflict", "display", &conflict)]);
        assert_eq!(
            targets["face"], conflict,
            "actual owner removal permits reassignment"
        );
    }

    #[test]
    fn repeated_identical_mounts_are_harmless_and_removal_releases_the_owner() {
        let mut images = Assets::<Image>::default();
        let image = images.add(Image::default());
        let mut bindings = FaceBindings::default();
        let chosen = bindings.resolve([
            mounted("face", "robot", "display", &image),
            mounted("face", "robot", "display", &image),
        ]);
        assert_eq!(chosen.len(), 1);
        assert_eq!(chosen["face"], image);
        assert!(bindings.owns("face", "robot", "display"));
        assert!(bindings.resolve([]).is_empty());
        assert!(!bindings.owns("face", "robot", "display"));
    }

    #[derive(Resource)]
    struct DiscoveredTarget(Handle<Image>);

    #[test]
    fn a_target_discovered_after_derivation_requests_the_next_intake() {
        let mut app = app();
        let image = target(&mut app);
        app.insert_resource(DiscoveredTarget(image.clone()))
            .add_systems(
                Update,
                (|image: Res<DiscoveredTarget>, mut targets: ResMut<FaceTargets>| {
                    targets.0.insert("face".into(), image.0.clone());
                })
                .in_set(FaceTargetSystems),
            );
        load(&mut app, "face");
        app.update();
        assert!(!on_target("face", &image), "not a late producer command");
        assert!(app
            .world_mut()
            .resource_mut::<Messages<RequestRedraw>>()
            .drain()
            .next()
            .is_some());
        wait_loaded(&mut app, "face");
        assert!(on_target("face", &image));
    }
}
