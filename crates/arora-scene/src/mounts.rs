//! Mount intent and the logical screen bindings derived from it.
//!
//! A binding records a screen's requested face; it says nothing about whether
//! that face is loaded or has rendered. The renderer owns those later states.

use std::collections::{BTreeMap, HashMap, HashSet};

use arora_visuals::instance::{ElementNode, EntityInstance, InstanceElements, InstanceSystems};
use bevy::prelude::*;

use crate::robots::{Incoming, Mount, MountOf, RobotAsset};

/// The mounts set once by a host, retained across swaps and dropped on unload.
#[derive(Resource, Default)]
pub struct Mounts {
    requested: HashMap<String, Vec<Mount>>,
    faces: BTreeMap<(String, String), String>,
    warned: HashSet<(Entity, String, &'static str)>,
}

impl Mounts {
    /// The original list, including unsupported instance mounts. `Some([])`
    /// means the host set an empty list; it is still set once until unload.
    pub fn requested(&self, instance: &str) -> Option<&[Mount]> {
        self.requested.get(instance).map(Vec::as_slice)
    }

    /// A face requested on an indexed screen. This is logical ownership,
    /// independent of the face's loading state and the target image's lifetime.
    /// During a swap it stays while the new declaration still has that screen,
    /// even if its new element nodes have not been indexed yet.
    pub fn face(&self, instance: &str, element: &str) -> Option<&str> {
        self.faces
            .get(&(instance.to_owned(), element.to_owned()))
            .map(String::as_str)
    }

    /// Valid logical `(instance, element, face)` bindings in lexical screen
    /// order. A renderer must also check its own loaded face and actual target.
    /// Several screens may request the same face; deciding its one render
    /// target belongs to that renderer, not to this input list.
    pub fn faces(&self) -> impl Iterator<Item = (&str, &str, &str)> {
        self.faces
            .iter()
            .map(|((instance, element), face)| (instance.as_str(), element.as_str(), face.as_str()))
    }

    pub(crate) fn set_once(&mut self, instance: String, mounts: Vec<Mount>) {
        if self.requested.contains_key(&instance) {
            log::warn!(
                "{instance}: mounts are already set; unload the instance before changing them"
            );
            return;
        }
        for mount in &mounts {
            if let MountOf::Instance(child) = &mount.of {
                log::warn!(
                    "{instance}: mounting instance {child:?} on {:?} is not supported; ignored",
                    mount.element
                );
            }
        }
        self.requested.insert(instance, mounts);
    }

    pub(crate) fn forget(&mut self, instance: &str) {
        self.requested.remove(instance);
        self.faces.retain(|(parent, _), _| parent != instance);
    }
}

/// Logical mounts have been validated against the current robot's declaration
/// and its indexed element nodes. Runs after shared element tagging and before
/// derived surfaces; an adapter needing actual targets runs after Derive too.
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub struct MountSystems;

pub struct MountsPlugin;

impl Plugin for MountsPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<Mounts>()
            .configure_sets(
                Update,
                MountSystems
                    .after(InstanceSystems::Apply)
                    .before(InstanceSystems::Derive),
            )
            .add_systems(Update, sync_mounts.in_set(MountSystems));
    }
}

type MountRoots<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static RobotAsset,
        Option<&'static EntityInstance>,
        Option<&'static InstanceElements>,
    ),
    Without<Incoming>,
>;

fn sync_mounts(roots: MountRoots, elements: Query<&ElementNode>, mut mounts: ResMut<Mounts>) {
    let mut faces = BTreeMap::new();
    let mut warnings = Vec::new();
    let mut live = HashSet::new();
    for (root, asset, indexed, members) in &roots {
        live.insert(root);
        let Some(requested) = mounts.requested(&asset.instance) else {
            continue;
        };
        for mount in requested {
            let MountOf::Face(face) = &mount.of else {
                continue;
            };
            let key = (asset.instance.clone(), mount.element.clone());
            let screen = asset
                .screens
                .iter()
                .any(|screen| screen.element == mount.element);
            if !screen {
                let reason = if asset.meta.elements.iter().any(|e| e.id == mount.element) {
                    "element is not a screen"
                } else {
                    "instance has no such element"
                };
                warnings.push((root, mount.element.clone(), reason));
                continue;
            }
            let node = indexed
                .filter(|indexed| indexed.id == asset.instance)
                .and(members)
                .and_then(|members| {
                    members.nodes().iter().find(|node| {
                        elements
                            .get(**node)
                            .is_ok_and(|element| element.id == mount.element)
                    })
                });
            // A screen target is recreated on swap. A previously validated
            // logical owner stays during indexing, but a new request must
            // first meet a real node; a declaration alone cannot add a binding.
            let held = indexed.is_none() && mounts.faces.get(&key) == Some(face);
            if node.is_none() && !held {
                continue;
            }
            if let Some(previous) = faces.get(&key) {
                if previous != face {
                    warnings.push((
                        root,
                        mount.element.clone(),
                        "screen already has a face mount",
                    ));
                }
                continue;
            }
            faces.insert(key, face.clone());
        }
    }
    mounts.warned.retain(|(root, _, _)| live.contains(root));
    for (root, element, reason) in warnings {
        if mounts.warned.insert((root, element.clone(), reason)) {
            let (_, asset, _, _) = roots.get(root).expect("a warning names a live root");
            log::warn!(
                "{}: cannot mount face on {element:?}: {reason}; ignored",
                asset.instance
            );
        }
    }
    if mounts.faces != faces {
        mounts.faces = faces;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, Once};

    use arora_visuals::instance::InstancePlugin;
    use bevy::world_serialization::WorldAsset;
    use serde_json::json;

    use super::*;
    use crate::robots::{self, RobotLoad, RobotRequest, RobotRequests};

    struct Warnings(Mutex<Vec<String>>);
    static WARNINGS: Warnings = Warnings(Mutex::new(Vec::new()));
    static LOGGER: Once = Once::new();

    impl log::Log for Warnings {
        fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
            metadata.level() <= log::Level::Warn && metadata.target() == "arora_scene::mounts"
        }
        fn log(&self, record: &log::Record<'_>) {
            if self.enabled(record.metadata()) {
                self.0.lock().unwrap().push(record.args().to_string());
            }
        }
        fn flush(&self) {}
    }

    fn warnings(instance: &str) -> Vec<String> {
        WARNINGS
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.starts_with(&format!("{instance}:")))
            .cloned()
            .collect()
    }

    fn glb(screen: bool) -> Vec<u8> {
        let mut json = serde_json::to_vec(&json!({
            "asset": {"version": "2.0"},
            "nodes": [
                {"name": "Display", "extensions": {"RobotData": {
                    "id": "display", "type": if screen {"screen"} else {"body"},
                    "width": 0.3, "height": 0.2
                }}},
                {"extensions": {"RobotData": {
                    "id": "second", "type": "screen", "width": 0.2, "height": 0.1
                }}},
                {"name": "Body", "extensions": {"RobotData": {"id": "body", "type": "body"}}}
            ]
        }))
        .unwrap();
        json.resize(json.len().div_ceil(4) * 4, b' ');
        let mut bytes = b"glTF".to_vec();
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&(20 + json.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&(json.len() as u32).to_le_bytes());
        bytes.extend_from_slice(b"JSON");
        bytes.extend(json);
        bytes
    }

    fn app() -> App {
        LOGGER.call_once(|| {
            log::set_logger(&WARNINGS).expect("mount tests install the only logger");
            log::set_max_level(log::LevelFilter::Warn);
        });
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            InstancePlugin,
            MountsPlugin,
        ))
        .init_asset::<WorldAsset>()
        .init_resource::<RobotRequests>()
        .init_resource::<robots::RobotOutcomes>()
        .init_resource::<crate::ghosts::GhostedInstances>()
        .init_resource::<arora_visuals::select::Selections>()
        .init_resource::<crate::values::ValueWrites>()
        .init_resource::<crate::controls::ControlCommands>()
        .init_resource::<crate::controls::Controls>()
        .add_message::<robots::RobotLoaded>()
        .add_systems(
            PreUpdate,
            (
                robots::take_requests.in_set(robots::RobotRequestSystems),
                synthetic_asset_handles,
                robots::finish_loads,
            )
                .chain(),
        )
        .add_systems(
            Update,
            crate::instance::index_instances.in_set(InstanceSystems::Index),
        );
        app.world_mut().spawn(crate::OrbitCamera);
        app
    }

    // Queue handling is real. This CPU fixture provides spawned nodes rather
    // than running the asynchronous glTF renderer, so no file I/O decides when
    // a synthetic load finishes. finish_loads still waits for those children.
    fn synthetic_asset_handles(mut incoming: Query<&mut WorldAssetRoot, With<Incoming>>) {
        for mut scene in &mut incoming {
            scene.0 = Handle::default();
        }
    }

    fn load(instance: &str, key: &str, screen: bool) -> RobotRequest {
        RobotRequest::Load(
            RobotLoad::read(
                instance.into(),
                Some(key.into()),
                format!("{key}.glb"),
                &glb(screen),
            )
            .unwrap(),
        )
    }

    fn face(element: &str, face: &str) -> Mount {
        Mount {
            element: element.into(),
            of: MountOf::Face(face.into()),
        }
    }

    fn ask(app: &mut App, requests: impl IntoIterator<Item = RobotRequest>) {
        app.world_mut()
            .resource_mut::<RobotRequests>()
            .robots
            .extend(requests);
        app.update();
    }

    fn complete(app: &mut App, instance: &str) -> Entity {
        let (root, names) = app
            .world_mut()
            .query_filtered::<(Entity, &RobotAsset), With<Incoming>>()
            .iter(app.world())
            .filter(|(_, asset)| asset.instance == instance)
            .map(|(root, asset)| {
                (
                    root,
                    asset
                        .meta
                        .elements
                        .iter()
                        .map(|e| e.node_name.clone())
                        .collect::<Vec<_>>(),
                )
            })
            .next()
            .expect("requested incoming instance");
        for name in names {
            app.world_mut()
                .spawn((Name::new(name), Transform::IDENTITY, ChildOf(root)));
        }
        app.update();
        assert!(app.world().get::<EntityInstance>(root).is_some());
        root
    }

    #[test]
    fn mount_before_parent_waits_for_its_indexed_named_and_unnamed_screens() {
        let mut app = app();
        ask(
            &mut app,
            [RobotRequest::Mounts(
                "before".into(),
                vec![face("display", "f"), face("second", "g")],
            )],
        );
        assert!(app.world().resource::<Mounts>().faces().next().is_none());
        ask(&mut app, [load("before", "first", true)]);
        assert!(app
            .world()
            .resource::<Mounts>()
            .face("before", "display")
            .is_none());
        complete(&mut app, "before");
        assert_eq!(
            app.world().resource::<Mounts>().faces().collect::<Vec<_>>(),
            vec![("before", "display", "f"), ("before", "second", "g")]
        );
    }

    #[test]
    fn parent_before_mount_records_the_face_without_claiming_it_loaded() {
        let mut app = app();
        ask(&mut app, [load("after", "first", true)]);
        complete(&mut app, "after");
        ask(
            &mut app,
            [RobotRequest::Mounts(
                "after".into(),
                vec![face("display", "not-loaded-yet")],
            )],
        );
        assert_eq!(
            app.world().resource::<Mounts>().face("after", "display"),
            Some("not-loaded-yet")
        );
        // Face loading is deliberately absent: this is its stable input, not
        // a receipt that a camera has loaded or targets the screen.
    }

    #[test]
    fn swap_keeps_the_list_and_a_valid_logical_owner_during_target_recreation() {
        let mut app = app();
        ask(
            &mut app,
            [
                load("swap", "first", true),
                RobotRequest::Mounts("swap".into(), vec![face("display", "f")]),
            ],
        );
        let old = complete(&mut app, "swap");
        ask(&mut app, [load("swap", "replacement", true)]);
        assert!(app.world().get_entity(old).is_ok());
        assert_eq!(
            app.world().resource::<Mounts>().face("swap", "display"),
            Some("f")
        );
        let new = complete(&mut app, "swap");
        assert_ne!(old, new);
        assert!(app.world().get_entity(old).is_err());
        assert_eq!(
            app.world().resource::<Mounts>().face("swap", "display"),
            Some("f")
        );
        app.world_mut()
            .entity_mut(new)
            .remove::<(WorldAssetRoot, EntityInstance, InstanceElements)>();
        app.update();
        assert_eq!(
            app.world().resource::<Mounts>().face("swap", "display"),
            Some("f"),
            "logical owner survives indexing gap"
        );
        app.world_mut()
            .entity_mut(new)
            .insert(WorldAssetRoot(Handle::<WorldAsset>::default()));
        app.update();
        assert_eq!(
            app.world().resource::<Mounts>().face("swap", "display"),
            Some("f")
        );
    }

    #[test]
    fn a_swap_that_removes_the_screen_retires_the_binding_but_keeps_the_request() {
        let mut app = app();
        ask(
            &mut app,
            [
                load("removed", "first", true),
                RobotRequest::Mounts("removed".into(), vec![face("display", "f")]),
            ],
        );
        complete(&mut app, "removed");
        ask(&mut app, [load("removed", "replacement", false)]);
        complete(&mut app, "removed");
        assert!(app
            .world()
            .resource::<Mounts>()
            .face("removed", "display")
            .is_none());
        assert_eq!(
            app.world().resource::<Mounts>().requested("removed"),
            Some([face("display", "f")].as_slice())
        );
    }

    #[test]
    fn unload_and_reload_in_one_frame_drop_the_old_mount_list() {
        let mut app = app();
        ask(
            &mut app,
            [
                load("reuse", "first", true),
                RobotRequest::Mounts("reuse".into(), vec![face("display", "old")]),
            ],
        );
        complete(&mut app, "reuse");
        ask(
            &mut app,
            [
                RobotRequest::Unload("reuse".into()),
                load("reuse", "new", true),
            ],
        );
        complete(&mut app, "reuse");
        assert!(app
            .world()
            .resource::<Mounts>()
            .requested("reuse")
            .is_none());
        assert!(app
            .world()
            .resource::<Mounts>()
            .face("reuse", "display")
            .is_none());
        ask(
            &mut app,
            [RobotRequest::Mounts(
                "reuse".into(),
                vec![face("display", "new")],
            )],
        );
        assert_eq!(
            app.world().resource::<Mounts>().face("reuse", "display"),
            Some("new")
        );
        ask(
            &mut app,
            [
                RobotRequest::Unload("reuse".into()),
                load("reuse", "again", true),
                RobotRequest::Mounts("reuse".into(), vec![face("display", "latest")]),
            ],
        );
        complete(&mut app, "reuse");
        assert_eq!(
            app.world().resource::<Mounts>().face("reuse", "display"),
            Some("latest")
        );
    }

    #[test]
    fn unload_drops_mounts_even_when_the_parent_has_never_loaded() {
        let mut app = app();
        ask(
            &mut app,
            [
                RobotRequest::Mounts("pending".into(), vec![face("display", "f")]),
                RobotRequest::Unload("pending".into()),
                load("pending", "first", true),
            ],
        );
        complete(&mut app, "pending");
        assert!(app
            .world()
            .resource::<Mounts>()
            .requested("pending")
            .is_none());
        assert!(app
            .world()
            .resource::<Mounts>()
            .face("pending", "display")
            .is_none());
    }

    #[test]
    fn invalid_elements_and_unsupported_instance_mounts_warn_once_and_do_not_bind() {
        let mut app = app();
        ask(
            &mut app,
            [
                load("invalid-mount", "first", true),
                RobotRequest::Mounts(
                    "invalid-mount".into(),
                    vec![
                        face("body", "f"),
                        face("absent", "f"),
                        Mount {
                            element: "display".into(),
                            of: MountOf::Instance("child".into()),
                        },
                    ],
                ),
            ],
        );
        complete(&mut app, "invalid-mount");
        app.update();
        assert!(app.world().resource::<Mounts>().faces().next().is_none());
        let logs = warnings("invalid-mount");
        assert_eq!(
            logs.len(),
            3,
            "warnings are not repeated each frame: {logs:?}"
        );
        assert!(logs
            .iter()
            .any(|line| line.contains("body") && line.contains("not a screen")));
        assert!(logs
            .iter()
            .any(|line| line.contains("absent") && line.contains("no such element")));
        assert!(logs
            .iter()
            .any(|line| line.contains("child") && line.contains("not supported")));
    }

    #[test]
    fn the_first_list_and_first_face_on_a_screen_stay_until_unload() {
        let mut app = app();
        ask(
            &mut app,
            [
                load("once", "first", true),
                RobotRequest::Mounts(
                    "once".into(),
                    vec![
                        face("display", "f"),
                        face("display", "f"),
                        face("display", "other"),
                    ],
                ),
            ],
        );
        complete(&mut app, "once");
        ask(
            &mut app,
            [RobotRequest::Mounts(
                "once".into(),
                vec![face("display", "replacement")],
            )],
        );
        assert_eq!(
            app.world().resource::<Mounts>().face("once", "display"),
            Some("f")
        );
        let logs = warnings("once");
        assert_eq!(
            logs.iter()
                .filter(|line| line.contains("already has a face"))
                .count(),
            1
        );
        assert_eq!(
            logs.iter()
                .filter(|line| line.contains("mounts are already set"))
                .count(),
            1
        );
        ask(
            &mut app,
            [
                RobotRequest::Unload("once".into()),
                RobotRequest::Mounts("once".into(), Vec::new()),
                load("once", "new", true),
            ],
        );
        complete(&mut app, "once");
        assert_eq!(
            app.world().resource::<Mounts>().requested("once"),
            Some([].as_slice())
        );
        assert!(app
            .world()
            .resource::<Mounts>()
            .face("once", "display")
            .is_none());
    }
}
