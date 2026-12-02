//! The robots a scene shows: loaded, swapped, placed and unloaded by
//! instance.
//!
//! **A host names each robot by an instance id** — its own string, never
//! rewritten: an Arora path, a slot name, whatever the host uses. Loading
//! under an id the scene already shows swaps that robot; the one showing keeps
//! drawing until its replacement has loaded whole, so a swap never shows an
//! empty space. A second load asked for the same id while one is still loading
//! replaces that one, which is reported [`REPLACED`]. Loads under different
//! ids are independent: each instance loads, swaps and fails on its own.
//!
//! A host asks through [`RobotRequests`] and hears back through
//! [`RobotOutcomes`], one outcome per load, in the order they settled.
//!
//! **Requests act in the order a host asked them.** A load, an unload and a
//! pose asked for between two frames act on what the ones before them left:
//! a load then an unload of one instance leaves it empty, two loads leave the
//! later one loading, and a pose after an unload finds nothing to move.
//!
//! **Where a robot stands is the host's.** A load may carry a pose, and
//! [`RobotRequest::Pose`] moves a robot loaded or loading; without either it
//! stands at the origin. Poses are in the driver's frame — Z up, metres — as
//! the controls' are ([`Pose`]).
//!
//! What a swap takes away with the old robot: its entities, and the controls on
//! its joints and elements. A selection is the host's and is kept, by the
//! instance's id, since a swap is usually a newer version of the same robot,
//! whose element ids carry over; goals are nobody's and stay. An unload takes
//! the selection away too: an id loaded later is a new instance, and must not
//! light up what an old one had selected. For the same reason it drops the
//! value writes and control adds still waiting for the instance.

use std::sync::Arc;

use bevy::asset::RecursiveDependencyLoadState;
use bevy::prelude::*;

use arora_visuals::instance::Loading;
use arora_visuals::joint_gizmo::JointGizmo;
use arora_visuals::meta::AssetMeta;
use arora_visuals::select::Selections;
use arora_visuals::transform_gizmo::TransformGizmo;

use crate::controls::{ControlCommands, Pose, ScenePose};
use crate::robot::{self, Joint};
use crate::values::ValueWrites;

/// On a robot's root: the instance it is, and the asset it shows.
#[derive(Component, Clone)]
pub struct RobotAsset {
    /// The host's name for the instance.
    pub instance: String,
    /// The host's name for the content, if it gave one: what a host compares
    /// to decide whether a load is a swap or a repeat.
    pub key: Option<String>,
    /// Where its GLB is served from.
    pub glb: String,
    /// What the GLB declares.
    pub meta: AssetMeta,
    /// Its joints, as the GLB declares them.
    pub joints: Vec<Joint>,
    /// Every screen, in element order, with its authored size and density.
    /// Shared immutable declarations when one load is copied to several instances.
    pub screens: Arc<Vec<robot::Screen>>,
    /// The defects its GLB had that a repair fixes, and which were repaired.
    pub issues: Vec<Issue>,
}

/// A repair a host may ask a load to make: each fixes one defect that makes
/// renderers disagree about a GLB ([`arora_import`] says what each does).
/// None is made unasked, so a model that draws wrongly here is a person's to
/// notice and fix, and a load reports what it found either way.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Repair {
    /// Node transforms written with `null` components, which Bevy's glTF
    /// loader rejects, so the load fails without this.
    NodeTransforms,
    /// `COLOR_0` attributes that are zero on every vertex, which glTF draws
    /// black.
    ZeroVertexColours,
}

/// A defect a load found in its GLB: which repair fixes it, how many places
/// it is in, and whether the load made the repair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub repair: Repair,
    pub count: usize,
    pub repaired: bool,
}

/// Diagnoses `bytes` and makes the repairs asked for, returning what to load
/// and what was found. A GLB the diagnosis cannot read is returned as it
/// was, with nothing found: the load itself says why it fails.
pub fn repair(bytes: Vec<u8>, repairs: &[Repair]) -> (Vec<u8>, Vec<Issue>) {
    let options = arora_import::RepairOptions {
        node_transforms: repairs.contains(&Repair::NodeTransforms),
        zero_vertex_colours: repairs.contains(&Repair::ZeroVertexColours),
    };
    let repaired = match arora_import::repair(&bytes, options) {
        Ok(repaired) => repaired,
        Err(error) => {
            log::warn!("could not diagnose a robot's GLB: {error}");
            return (bytes, Vec::new());
        }
    };
    let found = [
        (
            Repair::NodeTransforms,
            repaired.diagnosis.node_transforms.len(),
            options.node_transforms,
        ),
        (
            Repair::ZeroVertexColours,
            repaired.diagnosis.zero_vertex_colours.len(),
            options.zero_vertex_colours,
        ),
    ];
    let issues = found
        .into_iter()
        .filter(|&(_, count, _)| count > 0)
        .map(|(repair, count, repaired)| Issue {
            repair,
            count,
            repaired,
        })
        .collect();
    (repaired.bytes.unwrap_or(bytes), issues)
}

/// A robot to load into an instance.
#[derive(Clone)]
pub struct RobotLoad {
    pub asset: RobotAsset,
    /// Where it stands, in the driver's frame. `None` keeps the pose of the
    /// robot it replaces, or the origin for a new instance.
    pub pose: Option<Pose>,
}

impl RobotLoad {
    /// A load of the GLB served at `glb` with `bytes`, reading what it
    /// declares from the bytes. A robot whose joints cannot be read still
    /// loads; its joints stay where the GLB put them.
    pub fn read(
        instance: String,
        key: Option<String>,
        glb: String,
        bytes: &[u8],
    ) -> anyhow::Result<Self> {
        let meta = AssetMeta::from_glb_bytes(bytes)?;
        let joints = robot::find_joints(bytes).unwrap_or_else(|error| {
            log::warn!("could not read the joints of {glb}: {error:#}");
            Vec::new()
        });
        let screens = robot::find_screens(bytes).unwrap_or_else(|error| {
            log::warn!("could not read the screens of {glb}: {error:#}");
            Vec::new()
        });
        Ok(Self {
            asset: RobotAsset {
                instance,
                key,
                glb,
                meta,
                joints,
                screens: Arc::new(screens),
                issues: Vec::new(),
            },
            pose: None,
        })
    }
}

/// What occupies an element of an instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MountOf {
    /// A face, loaded independently by the host.
    Face(String),
    /// Another instance. Recorded by the public input but not yet supported.
    Instance(String),
}

/// One element's content, set once for the lifetime of its instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    pub element: String,
    pub of: MountOf,
}

/// One thing a host asks of an instance's robot.
#[derive(Clone)]
pub enum RobotRequest {
    /// Load a robot into its instance.
    Load(RobotLoad),
    /// Take an instance away, with anything loading into it.
    Unload(String),
    /// Stand an instance's robot, and anything loading into it, at a pose.
    Pose(String, Pose),
    /// Outline these elements of an instance, by their ids, in place of what
    /// it outlined before; none clears it. Taken in order with the rest, so
    /// a selection asked for after an unload and a load is the new one's.
    Select(String, Vec<arora_visuals::select::Selection>),
    /// Draw an instance's robot as a ghost in this style, or solid for none.
    /// Kept, by the instance, across a swap; dropped with it on an unload.
    Ghost(String, Option<arora_visuals::ghost::GhostStyle>),
    /// Set an instance's mounts once. Kept across a swap, dropped on unload;
    /// a list may arrive before either the parent or the face has loaded.
    Mounts(String, Vec<Mount>),
}

/// What a host asks of the scene's robots, taken at the start of each frame.
#[derive(Resource, Default)]
pub struct RobotRequests {
    /// In the order the host asked them.
    pub robots: Vec<RobotRequest>,
    /// Frame these instances, or every robot for none: the camera moves to
    /// fit them, as it fits the robots present at the start.
    pub frame: Option<Vec<String>>,
}

/// How one load ended.
#[derive(Debug, Clone)]
pub enum Outcome {
    /// Loaded whole and showing in its instance.
    Loaded {
        instance: String,
        key: Option<String>,
        glb: String,
        joints: Vec<Joint>,
        /// Screen element ids and dimensions in pixels, in element order.
        screens: Vec<crate::screens::ScreenInfo>,
        /// Its elements, as `(id, name)`: the name is what the author called
        /// the element (a link's `base_link`), empty where unnamed.
        elements: Vec<(String, String)>,
        /// What its GLB had that a repair fixes.
        issues: Vec<Issue>,
    },
    /// Not loaded, and why: the GLB failed to load, or a later load into the
    /// same instance replaced it first ([`REPLACED`]), or the instance was
    /// unloaded first. Whatever the instance showed before still shows.
    Failed {
        instance: String,
        key: Option<String>,
        glb: String,
        error: String,
        /// What its GLB had that a repair fixes: often why it failed.
        issues: Vec<Issue>,
    },
}

impl Outcome {
    pub fn instance(&self) -> &str {
        match self {
            Outcome::Loaded { instance, .. } | Outcome::Failed { instance, .. } => instance,
        }
    }

    pub fn glb(&self) -> &str {
        match self {
            Outcome::Loaded { glb, .. } | Outcome::Failed { glb, .. } => glb,
        }
    }
}

/// Every load's outcome, in the order they settled, until a host takes them.
#[derive(Resource, Default)]
pub struct RobotOutcomes(pub Vec<Outcome>);

/// A robot loading in the background into its instance, hidden. It is not
/// indexed, drawn or driven until it has loaded whole.
#[derive(Component, Clone)]
pub struct Incoming;

/// The error a load reports when a later load into the same instance replaced
/// it before it finished.
pub const REPLACED: &str = "replaced by a later robot before it finished loading";

/// The error a load reports when its instance was unloaded before it finished.
pub const UNLOADED: &str = "its instance was unloaded before it finished loading";

/// An asset's elements as `(id, name)`.
fn named(meta: &AssetMeta) -> Vec<(String, String)> {
    meta.elements
        .iter()
        .map(|element| (element.id.clone(), element.name.clone()))
        .collect()
}

/// Where robot requests are taken. A host that queues work for an instance
/// — value writes, control commands — queues it after this, so an unload
/// drops only work that was waiting from earlier frames.
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub struct RobotRequestSystems;

/// What one instance holds while a frame's requests are taken.
#[derive(Default)]
struct Held {
    /// The robot showing, and where it stands.
    showing: Option<(Entity, Transform)>,
    /// The robot loading into it, what it is, and its scale.
    incoming: Option<(Entity, RobotAsset, Vec3)>,
}

/// Takes the host's requests, in the order it asked them.
///
/// Each acts on what the ones before it left, which the queries cannot say:
/// a request acts through commands, which land only once every request has
/// been taken. So the instances are followed here, request by request — a
/// robot spawned by one load is there for the next to replace, and one
/// despawned by an unload is gone for the pose after it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn take_requests(
    mut requests: ResMut<RobotRequests>,
    mut commands: Commands,
    assets: Res<AssetServer>,
    roots: Query<(Entity, &RobotAsset, &Transform, Has<Incoming>)>,
    children: Query<&Children>,
    transform_gizmos: Query<(Entity, &TransformGizmo)>,
    joint_gizmos: Query<(Entity, &JointGizmo)>,
    mut outcomes: ResMut<RobotOutcomes>,
    mut selections: ResMut<Selections>,
    mut ghosted: ResMut<crate::ghosts::GhostedInstances>,
    mut screen_images: Option<ResMut<crate::screens::ScreenImages>>,
    mut mounts: ResMut<crate::mounts::Mounts>,
    mut writes: ResMut<ValueWrites>,
    mut controls: ResMut<ControlCommands>,
    placed: Res<crate::controls::Controls>,
) {
    if requests.robots.is_empty() {
        return;
    }
    let mut held: std::collections::HashMap<String, Held> = std::collections::HashMap::new();
    for (root, asset, transform, incoming) in &roots {
        let at = held.entry(asset.instance.clone()).or_default();
        if incoming {
            at.incoming = Some((root, asset.clone(), transform.scale));
        } else {
            at.showing = Some((root, *transform));
        }
    }
    let mut gone = std::collections::HashSet::new();
    for request in std::mem::take(&mut requests.robots) {
        match request {
            RobotRequest::Unload(instance) => {
                if let Some(images) = screen_images.as_deref_mut() {
                    images.forget_instance(&instance);
                }
                mounts.forget(&instance);
                ghosted.0.remove(&instance);
                if selections.0.contains_key(&instance) {
                    selections.0.remove(&instance);
                }
                if writes
                    .0
                    .iter()
                    .any(|w| w.instance.as_ref() == Some(&instance))
                {
                    writes.0.retain(|w| w.instance.as_ref() != Some(&instance));
                }
                controls.forget_instance(&instance, &placed);
                let Some(was) = held.remove(&instance) else {
                    continue;
                };
                if let Some((root, asset, _)) = was.incoming {
                    outcomes.0.push(failed(&asset, UNLOADED));
                    commands.entity(root).despawn();
                }
                if let Some((root, _)) = was.showing {
                    gone.insert(root);
                    gone.extend(children.iter_descendants(root));
                    commands.entity(root).despawn();
                }
                log::info!("unloaded {instance}");
            }
            RobotRequest::Load(load) => {
                let asset = load.asset;
                let at = held.entry(asset.instance.clone()).or_default();
                // A load still under way into this instance is replaced; the
                // robot showing in it stays until this one has loaded.
                if let Some((root, earlier, _)) = at.incoming.take() {
                    outcomes.0.push(failed(&earlier, REPLACED));
                    commands.entity(root).despawn();
                }
                // A pose places it; the scale stays the one it replaces.
                let kept = at.showing.map(|(_, transform)| transform);
                let transform = match load.pose {
                    Some(pose) => Transform {
                        scale: kept.map_or(Vec3::ONE, |kept| kept.scale),
                        ..pose.to_scene()
                    },
                    None => kept.unwrap_or_default(),
                };
                let scene = assets.load(GltfAssetLabel::Scene(0).from_asset(asset.glb.clone()));
                log::info!("loading {} into {}", asset.glb, asset.instance);
                let root = commands
                    .spawn((
                        WorldAssetRoot(scene),
                        transform,
                        asset.clone(),
                        Incoming,
                        // Until it is indexed, so a control added on it in
                        // the frames the load takes waits for it.
                        Loading {
                            instance: asset.instance.clone(),
                        },
                        Visibility::Hidden,
                    ))
                    .id();
                at.incoming = Some((root, asset, transform.scale));
            }
            RobotRequest::Ghost(instance, style) => match style {
                Some(style) => {
                    ghosted.0.insert(instance, style);
                }
                None => {
                    ghosted.0.remove(&instance);
                }
            },
            RobotRequest::Mounts(instance, list) => mounts.set_once(instance, list),
            RobotRequest::Select(instance, elements) => {
                if elements.is_empty() {
                    selections.0.remove(&instance);
                } else {
                    selections.0.insert(instance, elements);
                }
            }
            RobotRequest::Pose(instance, pose) => {
                let Some(at) = held.get_mut(&instance) else {
                    continue;
                };
                // A pose places a robot; its scale is kept.
                let to = pose.to_scene();
                if let Some((root, transform)) = &mut at.showing {
                    *transform = Transform {
                        scale: transform.scale,
                        ..to
                    };
                    commands.entity(*root).insert(*transform);
                }
                if let Some((root, _, scale)) = &at.incoming {
                    commands.entity(*root).insert(Transform {
                        scale: *scale,
                        ..to
                    });
                }
            }
        }
    }
    despawn_gizmos_on(&gone, &transform_gizmos, &joint_gizmos, &mut commands);
}

/// Finishes each load once its robot has loaded whole and spawned, taking
/// away the robot it replaces; or abandons it if it failed, keeping that one.
#[allow(clippy::too_many_arguments)]
pub(crate) fn finish_loads(
    mut commands: Commands,
    assets: Res<AssetServer>,
    incoming: Query<(Entity, &WorldAssetRoot, &RobotAsset, Has<Children>), With<Incoming>>,
    showing: Query<(Entity, &RobotAsset), Without<Incoming>>,
    children: Query<&Children>,
    transform_gizmos: Query<(Entity, &TransformGizmo)>,
    joint_gizmos: Query<(Entity, &JointGizmo)>,
    mut outcomes: ResMut<RobotOutcomes>,
    mut loaded: MessageWriter<RobotLoaded>,
) {
    for (root, scene, asset, spawned) in &incoming {
        if let Some(RecursiveDependencyLoadState::Failed(error)) =
            assets.get_recursive_dependency_load_state(scene.0.id())
        {
            log::warn!(
                "could not load {} into {}: {error}",
                asset.glb,
                asset.instance
            );
            outcomes.0.push(failed(asset, &error.to_string()));
            commands.entity(root).despawn();
            continue;
        }
        // A scene spawns its entities once everything it depends on has
        // arrived, so children mean it is whole.
        if !spawned {
            continue;
        }
        let mut old = std::collections::HashSet::new();
        for (previous, held) in &showing {
            if held.instance == asset.instance {
                old.insert(previous);
                old.extend(children.iter_descendants(previous));
                commands.entity(previous).despawn();
            }
        }
        despawn_gizmos_on(&old, &transform_gizmos, &joint_gizmos, &mut commands);
        commands
            .entity(root)
            .remove::<Incoming>()
            .insert((Visibility::Inherited, crate::ready::Drawing));
        outcomes.0.push(Outcome::Loaded {
            instance: asset.instance.clone(),
            key: asset.key.clone(),
            glb: asset.glb.clone(),
            joints: asset.joints.clone(),
            screens: asset
                .screens
                .iter()
                .map(crate::screens::ScreenInfo::from)
                .collect(),
            elements: named(&asset.meta),
            issues: asset.issues.clone(),
        });
        loaded.write(RobotLoaded {
            instance: asset.instance.clone(),
        });
        log::info!("{} now shows {}", asset.instance, asset.glb);
    }
}

/// A robot that finished loading into its instance this frame, for the
/// scene's own systems; a host reads [`RobotOutcomes`].
#[derive(Message, Clone, Debug)]
pub struct RobotLoaded {
    pub instance: String,
}

fn failed(asset: &RobotAsset, error: &str) -> Outcome {
    Outcome::Failed {
        instance: asset.instance.clone(),
        key: asset.key.clone(),
        glb: asset.glb.clone(),
        error: error.to_string(),
        issues: asset.issues.clone(),
    }
}

/// Despawns every gizmo whose target is among `gone`: the controls on a robot
/// taken away go with it.
fn despawn_gizmos_on(
    gone: &std::collections::HashSet<Entity>,
    transform_gizmos: &Query<(Entity, &TransformGizmo)>,
    joint_gizmos: &Query<(Entity, &JointGizmo)>,
    commands: &mut Commands,
) {
    if gone.is_empty() {
        return;
    }
    for (gizmo, control) in transform_gizmos {
        if gone.contains(&control.target) {
            commands.entity(gizmo).despawn();
        }
    }
    for (gizmo, control) in joint_gizmos {
        if gone.contains(&control.target) {
            commands.entity(gizmo).despawn();
        }
    }
}

#[cfg(test)]
mod tests {
    use bevy::world_serialization::WorldAsset;

    use super::*;

    /// A GLB with both defects a repair fixes: a null rotation on the node
    /// above a joint, and a primitive whose vertex colours are all zero.
    fn defective_glb() -> Vec<u8> {
        let doc = serde_json::json!({
            "asset": { "version": "2.0" },
            "nodes": [
                { "rotation": [null, null, null, null], "children": [1] },
                { "mesh": 0, "extensions": { "RobotData": { "type": "fixed",
                    "origin": { "rotation": { "r": 1.0, "p": null, "y": null } } } } }
            ],
            "meshes": [{ "primitives": [{ "attributes": { "COLOR_0": 0 } }] }],
            "buffers": [{ "byteLength": 24 }],
            "bufferViews": [{ "buffer": 0, "byteLength": 24 }],
            "accessors": [{ "bufferView": 0, "componentType": 5126, "type": "VEC3", "count": 2 }]
        });
        let mut json = serde_json::to_vec(&doc).unwrap();
        json.resize(json.len().div_ceil(4) * 4, b' ');
        let bin = [0u8; 24];
        let total = 12 + 8 + json.len() + 8 + bin.len();
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(b"glTF");
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(json.len() as u32).to_le_bytes());
        out.extend_from_slice(b"JSON");
        out.extend_from_slice(&json);
        out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        out.extend_from_slice(b"BIN\0");
        out.extend_from_slice(&bin);
        out
    }

    fn issue(repair: Repair, repaired: bool) -> Issue {
        Issue {
            repair,
            count: 1,
            repaired,
        }
    }

    #[test]
    fn a_load_asking_no_repair_keeps_its_bytes_and_reports_what_it_found() {
        let glb = defective_glb();
        let (bytes, issues) = repair(glb.clone(), &[]);
        assert_eq!(bytes, glb);
        assert_eq!(
            issues,
            vec![
                issue(Repair::NodeTransforms, false),
                issue(Repair::ZeroVertexColours, false)
            ]
        );
    }

    #[test]
    fn only_the_repairs_asked_for_are_made() {
        let glb = defective_glb();
        let (bytes, issues) = repair(glb.clone(), &[Repair::NodeTransforms]);
        assert_ne!(bytes, glb);
        // What the load found is the original's; whether each was repaired
        // is what was asked.
        assert_eq!(
            issues,
            vec![
                issue(Repair::NodeTransforms, true),
                issue(Repair::ZeroVertexColours, false)
            ]
        );
        let after = arora_import::diagnose(&bytes).unwrap();
        assert!(after.node_transforms.is_empty());
        assert_eq!(after.zero_vertex_colours.len(), 1);
    }

    #[test]
    fn bytes_the_diagnosis_cannot_read_are_loaded_as_they_are() {
        let (bytes, issues) = repair(b"not a glb".to_vec(), &[Repair::NodeTransforms]);
        assert_eq!(bytes, b"not a glb");
        assert!(issues.is_empty());
    }
    use crate::controls::ControlCommand;

    fn asset(instance: &str, glb: &str) -> RobotAsset {
        RobotAsset {
            instance: instance.into(),
            key: None,
            glb: glb.into(),
            meta: AssetMeta::default(),
            joints: Vec::new(),
            screens: Default::default(),
            issues: Vec::new(),
        }
    }

    /// An app that runs `systems` each update, with what they read.
    fn app<M>(systems: impl IntoScheduleConfigs<bevy::ecs::system::ScheduleSystem, M>) -> App {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<WorldAsset>()
            .init_resource::<RobotRequests>()
            .init_resource::<crate::ghosts::GhostedInstances>()
            .init_resource::<crate::mounts::Mounts>()
            .init_resource::<RobotOutcomes>()
            .init_resource::<Selections>()
            .init_resource::<ValueWrites>()
            .init_resource::<ControlCommands>()
            .init_resource::<crate::controls::Controls>()
            .add_message::<RobotLoaded>()
            .add_systems(Update, systems);
        app
    }

    /// A robot root already spawned whole, showing or `incoming`.
    fn root(app: &mut App, asset: RobotAsset, incoming: bool) -> (Entity, Entity) {
        let world = app.world_mut();
        let mut root = world.spawn((
            WorldAssetRoot(Handle::default()),
            asset,
            Transform::default(),
        ));
        if incoming {
            root.insert(Incoming);
        }
        let root = root.id();
        let body = world.spawn((Transform::default(), ChildOf(root))).id();
        (root, body)
    }

    fn outcomes(app: &mut App) -> Vec<(String, Result<String, String>)> {
        std::mem::take(&mut app.world_mut().resource_mut::<RobotOutcomes>().0)
            .into_iter()
            .map(|outcome| match outcome {
                Outcome::Loaded { instance, glb, .. } => (instance, Ok(glb)),
                Outcome::Failed {
                    instance, error, ..
                } => (instance, Err(error)),
            })
            .collect()
    }

    /// A robot loaded into one instance replaces that instance's robot, and
    /// the controls on it, and leaves every other instance as it was.
    #[test]
    fn a_load_swaps_its_own_instance_only() {
        let mut app = app(finish_loads);
        let (old_a, old_a_body) = root(&mut app, asset("a", "a1.glb"), false);
        let (b, b_body) = root(&mut app, asset("b", "b1.glb"), false);
        let (new_a, _) = root(&mut app, asset("a", "a2.glb"), true);
        let camera = app.world_mut().spawn_empty().id();
        let on_old_a = app
            .world_mut()
            .spawn(TransformGizmo::new(old_a_body, camera))
            .id();
        let on_b = app
            .world_mut()
            .spawn(TransformGizmo::new(b_body, camera))
            .id();
        app.update();

        assert!(app.world().get_entity(old_a).is_err(), "the old robot went");
        assert!(app.world().get_entity(on_old_a).is_err(), "and its control");
        assert!(app.world().get_entity(b).is_ok(), "b is untouched");
        assert!(app.world().get_entity(on_b).is_ok());
        assert!(app.world().get::<Incoming>(new_a).is_none());
        assert_eq!(
            app.world().get::<Visibility>(new_a),
            Some(&Visibility::Inherited)
        );
        assert_eq!(outcomes(&mut app), vec![("a".into(), Ok("a2.glb".into()))]);
    }

    /// A robot not yet spawned whole stays loading, and the one it will
    /// replace stays showing.
    #[test]
    fn a_robot_still_spawning_replaces_nothing_yet() {
        let mut app = app(finish_loads);
        let (old, _) = root(&mut app, asset("a", "a1.glb"), false);
        let loading = app
            .world_mut()
            .spawn((
                WorldAssetRoot(Handle::default()),
                asset("a", "a2.glb"),
                Incoming,
            ))
            .id();
        app.update();
        assert!(app.world().get_entity(old).is_ok());
        assert!(app.world().get::<Incoming>(loading).is_some());
        assert!(outcomes(&mut app).is_empty());
    }

    /// A second load into an instance replaces the one still loading there,
    /// keeps the robot showing, and stands where that robot stands unless it
    /// brings a pose of its own.
    #[test]
    fn a_later_load_replaces_one_still_loading_into_the_same_instance() {
        let mut app = app(take_requests);
        let (showing, _) = root(&mut app, asset("a", "a1.glb"), false);
        let placed = Transform::from_xyz(1.0, 0.0, 2.0);
        app.world_mut().entity_mut(showing).insert(placed);
        let (earlier, _) = root(&mut app, asset("a", "a2.glb"), true);
        ask(
            &mut app,
            [RobotRequest::Load(RobotLoad {
                asset: asset("a", "a3.glb"),
                pose: None,
            })],
        );
        app.update();

        assert!(app.world().get_entity(earlier).is_err());
        assert!(app.world().get_entity(showing).is_ok());
        assert_eq!(outcomes(&mut app), vec![("a".into(), Err(REPLACED.into()))]);
        let mut loading = app
            .world_mut()
            .query_filtered::<(&RobotAsset, &Transform), With<Incoming>>();
        let (asset, at) = loading.single(app.world()).unwrap();
        assert_eq!((asset.glb.as_str(), *at), ("a3.glb", placed));
    }

    /// Unloading takes an instance's robot, its controls and anything loading
    /// into it away, and no other instance's; a pose moves only its own
    /// instance's robot.
    #[test]
    fn unloads_and_poses_reach_their_own_instance_only() {
        let mut app = app(take_requests);
        let (a, a_body) = root(&mut app, asset("a", "a1.glb"), false);
        let (a_loading, _) = root(&mut app, asset("a", "a2.glb"), true);
        let (b, _) = root(&mut app, asset("b", "b1.glb"), false);
        let camera = app.world_mut().spawn_empty().id();
        let on_a = app
            .world_mut()
            .spawn(TransformGizmo::new(a_body, camera))
            .id();
        let pose = Pose {
            position: [1.0, 2.0, 3.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
        };
        {
            let mut selections = app.world_mut().resource_mut::<Selections>();
            for instance in ["a", "b"] {
                selections.0.insert(
                    instance.into(),
                    vec![arora_visuals::select::Selection::of("x")],
                );
            }
        }
        ask(
            &mut app,
            [
                RobotRequest::Unload("a".into()),
                RobotRequest::Pose("b".into(), pose),
            ],
        );
        app.update();

        for gone in [a, a_loading, on_a] {
            assert!(app.world().get_entity(gone).is_err());
        }
        assert_eq!(outcomes(&mut app), vec![("a".into(), Err(UNLOADED.into()))]);
        assert_eq!(app.world().get::<Transform>(b), Some(&pose.to_scene()));
        let selections = app.world().resource::<Selections>();
        assert!(!selections.0.contains_key("a"), "its selection went");
        assert!(selections.0.contains_key("b"));
    }

    /// A host's ghost is kept by its instance until the host asks for the
    /// robot solid or unloads the instance.
    #[test]
    fn a_hosts_ghost_is_kept_until_cleared_or_unloaded() {
        use arora_visuals::ghost::GhostStyle;
        let mut app = app(take_requests);
        let ghosted = |app: &App| {
            let mut ids: Vec<String> = app
                .world()
                .resource::<crate::ghosts::GhostedInstances>()
                .0
                .keys()
                .cloned()
                .collect();
            ids.sort();
            ids
        };
        let style = GhostStyle::default();
        ask(
            &mut app,
            [
                RobotRequest::Ghost("a".into(), Some(style)),
                RobotRequest::Ghost("b".into(), Some(style)),
            ],
        );
        app.update();
        assert_eq!(ghosted(&app), vec!["a".to_string(), "b".to_string()]);
        ask(
            &mut app,
            [
                RobotRequest::Ghost("a".into(), None),
                RobotRequest::Unload("b".into()),
            ],
        );
        app.update();
        assert!(ghosted(&app).is_empty(), "cleared, and unloaded");
    }

    fn ask(app: &mut App, requests: impl IntoIterator<Item = RobotRequest>) {
        app.world_mut()
            .resource_mut::<RobotRequests>()
            .robots
            .extend(requests);
    }

    fn load(instance: &str, glb: &str, pose: Option<Pose>) -> RobotRequest {
        RobotRequest::Load(RobotLoad {
            asset: asset(instance, glb),
            pose,
        })
    }

    fn at(x: f32) -> Pose {
        Pose {
            position: [x, 0.0, 0.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
        }
    }

    /// The robots loading, as `(instance, glb, transform)`.
    fn loading(app: &mut App) -> Vec<(String, String, Transform)> {
        let mut query = app
            .world_mut()
            .query_filtered::<(&RobotAsset, &Transform), With<Incoming>>();
        query
            .iter(app.world())
            .map(|(asset, at)| (asset.instance.clone(), asset.glb.clone(), *at))
            .collect()
    }

    /// A robot loading carries the shared controls' mark for its instance, so
    /// a control added on it in the frames the load takes waits for it.
    #[test]
    fn a_robot_loading_is_marked_for_the_controls() {
        let mut app = app(take_requests);
        ask(&mut app, [load("a", "a1.glb", None)]);
        app.update();
        let mut marks = app.world_mut().query::<&Loading>();
        let marked: Vec<String> = marks
            .iter(app.world())
            .map(|mark| mark.instance.clone())
            .collect();
        assert_eq!(marked, vec!["a".to_string()]);
    }

    /// Two loads into one instance between frames leave the later one
    /// loading, and report the earlier replaced before the later settles.
    #[test]
    fn of_two_loads_asked_together_the_later_is_kept() {
        let mut app = app(take_requests);
        ask(
            &mut app,
            [load("a", "a1.glb", None), load("a", "a2.glb", None)],
        );
        app.update();

        let kept: Vec<_> = loading(&mut app)
            .into_iter()
            .map(|(_, glb, _)| glb)
            .collect();
        assert_eq!(kept, vec!["a2.glb".to_string()]);
        assert_eq!(outcomes(&mut app), vec![("a".into(), Err(REPLACED.into()))]);
    }

    /// A load then an unload of one instance between frames leaves it
    /// empty, the load reported unloaded.
    #[test]
    fn a_load_then_an_unload_leaves_the_instance_empty() {
        let mut app = app(take_requests);
        ask(
            &mut app,
            [load("a", "a1.glb", None), RobotRequest::Unload("a".into())],
        );
        app.update();

        assert!(loading(&mut app).is_empty());
        assert_eq!(outcomes(&mut app), vec![("a".into(), Err(UNLOADED.into()))]);
    }

    /// An unload then a load of one instance between frames starts it
    /// afresh: the load stands at the origin, not where the robot taken away
    /// stood.
    #[test]
    fn an_unload_then_a_load_starts_the_instance_afresh() {
        let mut app = app(take_requests);
        let (showing, _) = root(&mut app, asset("a", "a1.glb"), false);
        app.world_mut()
            .entity_mut(showing)
            .insert(Transform::from_xyz(4.0, 0.0, 0.0));
        ask(
            &mut app,
            [RobotRequest::Unload("a".into()), load("a", "a2.glb", None)],
        );
        app.update();

        assert!(app.world().get_entity(showing).is_err());
        assert_eq!(
            loading(&mut app),
            vec![("a".into(), "a2.glb".into(), Transform::default())]
        );
    }

    /// A pose then an unload of one instance between frames moves nothing:
    /// the robot is gone before the pose would land.
    #[test]
    fn a_pose_then_an_unload_moves_nothing() {
        let mut app = app(take_requests);
        let (showing, _) = root(&mut app, asset("a", "a1.glb"), false);
        ask(
            &mut app,
            [
                RobotRequest::Pose("a".into(), at(1.0)),
                RobotRequest::Unload("a".into()),
            ],
        );
        app.update();
        assert!(app.world().get_entity(showing).is_err());
    }

    /// An unload then a pose of one instance between frames moves nothing,
    /// and asks nothing of the robot taken away.
    #[test]
    fn a_pose_after_an_unload_finds_nothing_to_move() {
        let mut app = app(take_requests);
        let (showing, _) = root(&mut app, asset("a", "a1.glb"), false);
        ask(
            &mut app,
            [
                RobotRequest::Unload("a".into()),
                RobotRequest::Pose("a".into(), at(1.0)),
            ],
        );
        app.update();
        assert!(app.world().get_entity(showing).is_err());
    }

    /// An unload drops the writes and control adds still waiting for its
    /// instance, and no other instance's.
    #[test]
    fn an_unload_drops_the_work_waiting_for_its_instance() {
        let mut app = app(take_requests);
        let write = |instance: &str| crate::values::ValueWrite {
            instance: Some(instance.into()),
            target: "joint".into(),
            feature: None,
            value: arora_visuals::value::Decoded::Scalar(1.0),
            stamp: None,
        };
        let add = |instance: &str| ControlCommand::Add {
            key: format!("on-{instance}"),
            control: crate::controls::Control::Joint {
                instance: instance.into(),
                joint: "joint".into(),
                color: None,
                size: None,
            },
        };
        app.world_mut()
            .resource_mut::<ValueWrites>()
            .0
            .extend([write("a"), write("b")]);
        app.world_mut().resource_mut::<ControlCommands>().0.extend([
            add("a"),
            ControlCommand::Show {
                key: "on-a".into(),
                visible: false,
            },
            add("b"),
            // The same key, asked for on another instance after.
            ControlCommand::Add {
                key: "on-a".into(),
                control: crate::controls::Control::Joint {
                    instance: "b".into(),
                    joint: "joint".into(),
                    color: None,
                    size: None,
                },
            },
        ]);
        ask(&mut app, [RobotRequest::Unload("a".into())]);
        app.update();

        let writes: Vec<_> = app
            .world()
            .resource::<ValueWrites>()
            .0
            .iter()
            .map(|w| w.instance.clone())
            .collect();
        assert_eq!(writes, vec![Some("b".to_string())]);
        let keys: Vec<_> = app
            .world()
            .resource::<ControlCommands>()
            .0
            .iter()
            .map(|c| c.key().to_string())
            .collect();
        assert_eq!(keys, vec!["on-b".to_string(), "on-a".to_string()]);
    }

    /// An unload drops the changes sent before a control add on it, as well
    /// as those after, and keeps a remove behind the add.
    #[test]
    fn an_unload_drops_the_changes_before_its_add_and_keeps_a_remove() {
        let mut app = app(take_requests);
        let add = |key: &str, instance: &str| ControlCommand::Add {
            key: key.into(),
            control: crate::controls::Control::Joint {
                instance: instance.into(),
                joint: "joint".into(),
                color: None,
                size: None,
            },
        };
        let show = |key: &str| ControlCommand::Show {
            key: key.into(),
            visible: false,
        };
        app.world_mut().resource_mut::<ControlCommands>().0.extend([
            show("k"),
            add("k", "a"),
            show("k"),
            ControlCommand::Remove { key: "k".into() },
            show("m"),
            add("m", "b"),
        ]);
        ask(&mut app, [RobotRequest::Unload("a".into())]);
        app.update();

        let left: Vec<(String, &str)> = app
            .world()
            .resource::<ControlCommands>()
            .0
            .iter()
            .map(|command| {
                let kind = match command {
                    ControlCommand::Add { .. } => "add",
                    ControlCommand::Remove { .. } => "remove",
                    _ => "change",
                };
                (command.key().to_string(), kind)
            })
            .collect();
        assert_eq!(
            left,
            vec![
                ("k".to_string(), "remove"),
                ("m".to_string(), "change"),
                ("m".to_string(), "add"),
            ]
        );
    }

    /// A selection asked for after an unload of its instance is kept: it is
    /// the next robot's there.
    #[test]
    fn a_selection_after_an_unload_is_kept() {
        let mut app = app(take_requests);
        let (_, _) = root(&mut app, asset("a", "a1.glb"), false);
        ask(
            &mut app,
            [
                RobotRequest::Unload("a".into()),
                load("a", "a2.glb", None),
                RobotRequest::Select("a".into(), vec![arora_visuals::select::Selection::of("x")]),
            ],
        );
        app.update();
        assert!(app.world().resource::<Selections>().0.contains_key("a"));
    }

    /// A pose moves a robot and keeps its scale, as does a load that
    /// replaces it.
    #[test]
    fn a_pose_keeps_the_robots_scale() {
        let mut app = app(take_requests);
        let (showing, _) = root(&mut app, asset("a", "a1.glb"), false);
        app.world_mut()
            .entity_mut(showing)
            .insert(Transform::from_scale(Vec3::splat(2.0)));
        ask(
            &mut app,
            [
                RobotRequest::Pose("a".into(), at(1.0)),
                load("a", "a2.glb", Some(at(3.0))),
            ],
        );
        app.update();
        let moved = app.world().get::<Transform>(showing).unwrap();
        assert_eq!(moved.scale, Vec3::splat(2.0));
        assert_eq!(moved.translation, at(1.0).to_scene().translation);
        let (_, _, incoming) = loading(&mut app).remove(0);
        assert_eq!(incoming.scale, Vec3::splat(2.0));
        assert_eq!(incoming.translation, at(3.0).to_scene().translation);
    }

    /// A selection asked for with a load from a file follows the requests
    /// before it: an unload of the instance asked for earlier does not take
    /// it away.
    #[test]
    fn a_selection_loaded_with_a_robot_outlasts_an_earlier_unload() {
        let mut app = app(take_requests);
        ask(&mut app, [RobotRequest::Unload("a".into())]);
        {
            let mut requests = app.world_mut().resource_mut::<RobotRequests>();
            crate::queue_loads(
                &mut requests,
                &RobotLoad {
                    asset: asset("", "a.glb"),
                    pose: None,
                },
                &[("a".to_string(), None), ("b".to_string(), None)],
                &[arora_visuals::select::Selection::of("x")],
            );
        }
        app.update();
        let selections = app.world().resource::<Selections>();
        assert!(selections.0.contains_key("a") && selections.0.contains_key("b"));
        let mut loading: Vec<String> = loading(&mut app).into_iter().map(|(i, ..)| i).collect();
        loading.sort();
        assert_eq!(loading, vec!["a".to_string(), "b".to_string()]);
    }

    /// A pose asked for with a load, before it has loaded, places it.
    #[test]
    fn a_pose_reaches_a_robot_still_loading() {
        let mut app = app(take_requests);
        ask(
            &mut app,
            [
                load("a", "a1.glb", Some(at(1.0))),
                RobotRequest::Pose("a".into(), at(2.0)),
            ],
        );
        app.update();
        assert_eq!(
            loading(&mut app),
            vec![("a".into(), "a1.glb".into(), at(2.0).to_scene())]
        );
    }
}
