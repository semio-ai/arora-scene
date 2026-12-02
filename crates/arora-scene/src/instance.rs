//! Making each robot an entity instance the shared layer can work on.
//!
//! The scene spawns a robot as a glTF scene under a root entity. What the
//! shared layer wants is that root carrying an
//! [`EntityInstance`](arora_visuals::EntityInstance): the asset's declared
//! elements joined to the entities they actually became, so a pick or an
//! outline can address an element by the id `RobotData` gives it rather than
//! by whatever Bevy called the node.
//!
//! **Every join is scoped to its own root.** A world holding several robots —
//! several of one asset among them — has several entities under each glTF
//! node name, so a lookup across the whole world binds an element to whichever
//! robot it reaches first — silently, because a name collision is a successful
//! lookup. The walk here is over one root's descendants, with the declaration
//! and joints that root's own [`RobotAsset`] carries, and the instance takes
//! the host's id for it.

use arora_visuals::binding::{ElementTargets, SceneBinding, SceneBindings};
use arora_visuals::instance::{EntityInstance, Loading};
use arora_visuals::meta::FeatureKind;
use bevy::ecs::system::SystemParam;
use bevy::mesh::morph::MorphWeights;
use bevy::prelude::*;

use crate::joints::{JointBinding, JointRig};
use crate::robots::RobotAsset;
use crate::OrbitCamera;

/// The spawned scene, as the join reads it.
#[derive(SystemParam)]
pub struct SpawnedScene<'w, 's> {
    children: Query<'w, 's, &'static Children>,
    names: Query<'w, 's, &'static Name>,
    meshes: Query<'w, 's, Entity, With<Mesh3d>>,
    morphs: Query<'w, 's, Entity, With<MorphWeights>>,
}

/// A robot root not indexed yet. An incoming robot is indexed once its swap
/// is finished, so until then values, controls and picks keep addressing the
/// robot that is showing in its instance.
type Unindexed = (
    With<WorldAssetRoot>,
    Without<EntityInstance>,
    Without<crate::robots::Incoming>,
    Without<Unindexable>,
);

/// On a loaded robot root that has had indexing passes in which none of its
/// declared nodes was found: how many.
#[derive(Component, Default)]
pub struct Unmatched(u8);

/// On a loaded robot root whose scene names none of the nodes its
/// declaration does, so it will never be indexed.
#[derive(Component)]
pub struct Unindexable;

/// Passes after a robot's load finishes in which none of its declared nodes
/// may be found before it is taken to have none. A loaded robot's scene has
/// spawned whole, so one pass should settle it; the second allows for the
/// spawn's commands landing a frame late.
const UNMATCHED_PASSES: u8 = 2;

/// Joins each spawned robot's elements to its entities, once its scene exists.
///
/// Runs until each root is indexed, because a glTF scene spawns
/// asynchronously and there is no event that says all of it has arrived.
#[allow(clippy::too_many_arguments)]
pub fn index_instances(
    camera: Query<Entity, With<OrbitCamera>>,
    mut roots: Query<(Entity, &RobotAsset, Option<&mut Unmatched>), Unindexed>,
    scene: SpawnedScene,
    mut commands: Commands,
) {
    let Ok(camera) = camera.single() else {
        return;
    };
    for (root, asset, unmatched) in &mut roots {
        let id = &asset.instance;
        let meta = &asset.meta;
        let mut by_name = std::collections::HashMap::new();
        for entity in scene.children.iter_descendants(root) {
            if let Ok(name) = scene.names.get(entity) {
                by_name.entry(name.as_str().to_string()).or_insert(entity);
            }
        }
        // A loaded robot whose scene shows none of its declared nodes, pass
        // after pass, never will. It gives up its `Loading` mark, because
        // while that is on, the shared controls hold every change for a key
        // not yet placed as though this robot might still add it: the queue
        // grows without bound, and a stale change lands on whatever control
        // is later added under its key.
        let mut give_up = |what: &str| {
            let passes = unmatched.as_ref().map_or(0, |u| u.0) + 1;
            if passes < UNMATCHED_PASSES {
                commands.entity(root).insert(Unmatched(passes));
                return;
            }
            log::warn!("{id}: {what}; it will not be indexed, so it takes no controls or values");
            commands
                .entity(root)
                .remove::<(Loading, Unmatched)>()
                .insert(Unindexable);
        };
        if by_name.is_empty() {
            give_up("its scene has no named nodes");
            continue;
        }

        let mut elements = std::collections::HashMap::new();
        for element in &meta.elements {
            let Some(&node) = by_name.get(&element.node_name) else {
                continue;
            };
            let own = std::iter::once(node).chain(scene.children.iter_descendants(node));
            elements.insert(
                element.id.clone(),
                ElementTargets {
                    node,
                    mesh: scene.meshes.get(node).ok().or_else(|| {
                        scene
                            .children
                            .iter_descendants(node)
                            .find(|e| scene.meshes.contains(*e))
                    }),
                    morph: own.into_iter().find(|e| scene.morphs.contains(*e)),
                },
            );
        }
        if elements.is_empty() {
            give_up(&format!(
                "{} named nodes, none of the {} its declaration names",
                by_name.len(),
                meta.elements.len()
            ));
            continue;
        }
        log::info!(
            "{id}: joined {}/{} declared elements",
            elements.len(),
            meta.elements.len()
        );

        // Every place each animatable lands: its nodes for a transform
        // feature, the mesh at or under each node for a material one.
        let mut by_id: std::collections::HashMap<String, Vec<SceneBinding>> =
            std::collections::HashMap::new();
        for (animatable, binding) in &meta.animatables {
            // A morph target is found by name among a mesh's targets, which
            // this scene does not read; a robot's declaration carries none.
            if matches!(binding.feature, FeatureKind::Morph(_)) {
                continue;
            }
            let transform = matches!(
                binding.feature,
                FeatureKind::Translation | FeatureKind::Rotation | FeatureKind::Scale
            );
            for node_name in &binding.node_names {
                let Some(&node) = by_name.get(node_name) else {
                    continue;
                };
                // A material feature lands on every primitive the node draws
                // with, each of which has a material of its own.
                let entities = if transform {
                    vec![node]
                } else {
                    crate::values::primitives(node, &scene.children, |e| scene.meshes.contains(e))
                };
                for entity in entities {
                    by_id
                        .entry(animatable.clone())
                        .or_default()
                        .push(SceneBinding {
                            entity,
                            feature: binding.feature.clone(),
                            axis: binding.axis,
                            morph_index: None,
                        });
                }
            }
        }

        // RobotData lives on the motion node, below the fixed joint origin
        // and above the authored body transform. Its zero frame is identity,
        // regardless of the motion baked into the exported GLB.
        let mut rig = JointRig::default();
        for joint in &asset.joints {
            let (Some(animatable), Some(body)) =
                (&joint.animatable, by_name.get(&joint.node_name).copied())
            else {
                continue;
            };
            if let Some(binding) = JointBinding::new(joint, body, Transform::IDENTITY) {
                rig.0.entry(animatable.clone()).or_default().push(binding);
            }
        }

        commands
            .entity(root)
            .remove::<(Loading, Unmatched)>()
            .insert(rig)
            .insert(EntityInstance {
                id: id.clone(),
                asset_path: asset.glb.clone(),
                meta: meta.clone(),
                bindings: SceneBindings {
                    by_id,
                    elements,
                    indexed: true,
                },
                // Every instance shares the scene's one camera, where a face
                // renderer gives each of its own. That is what `drawn` cannot
                // accommodate — see the note below.
                camera,
                draw_order: 0,
                // Set here rather than earned, because the shared layer's
                // readiness is decided by `drawn`, which moves an instance's
                // camera from below the clear to above it. With one camera over
                // every instance there is no per-instance order to move, so this
                // scene cannot use that mechanism and claims readiness outright.
                ready: true,
            });
    }
}

#[cfg(test)]
mod tests {
    use bevy::world_serialization::WorldAsset;

    use super::*;

    /// A loading robot whose declaration names a node `name`, spawned with
    /// one child node called `child`.
    fn loaded_robot(app: &mut App, child: &str) -> Entity {
        let mut meta = arora_visuals::meta::AssetMeta::default();
        meta.elements.push(arora_visuals::meta::Element {
            id: "head".into(),
            name: String::new(),
            node_name: "Head".into(),
            kind: "shape".into(),
            material: None,
            morph_targets: Vec::new(),
            primitive: None,
        });
        let root = app
            .world_mut()
            .spawn((
                WorldAssetRoot(Handle::<WorldAsset>::default()),
                crate::robots::RobotAsset {
                    instance: "a".into(),
                    key: None,
                    glb: String::new(),
                    meta,
                    joints: Vec::new(),
                    screens: Default::default(),
                    issues: Vec::new(),
                },
                Loading {
                    instance: "a".into(),
                },
                Transform::default(),
            ))
            .id();
        app.world_mut().spawn((
            Name::new(child.to_string()),
            Transform::default(),
            ChildOf(root),
        ));
        root
    }

    fn indexing() -> App {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_systems(Update, index_instances);
        app.world_mut().spawn(OrbitCamera);
        app
    }

    /// Studio exports the current motion on the RobotData node; its default
    /// is only host metadata. Model an export at 0.8 with a default of 0.3,
    /// and a mimic export at -0.7 (leader * -1 + 0.1).
    #[test]
    fn exported_motion_and_defaults_do_not_move_the_joint_zero_frame() {
        let mut app = indexing();
        let root = loaded_robot(&mut app, "Head");
        let body = app
            .world_mut()
            .query::<(Entity, &Name)>()
            .iter(app.world())
            .find(|(_, name)| name.as_str() == "Head")
            .unwrap()
            .0;
        let origin_pose =
            Transform::from_xyz(0.2, 0.4, 0.6).with_rotation(Quat::from_rotation_x(0.4));
        let body_pose =
            Transform::from_xyz(0.03, 0.02, -0.01).with_rotation(Quat::from_rotation_y(0.2));
        let origin = app.world_mut().spawn((origin_pose, ChildOf(root))).id();
        let motion = app
            .world_mut()
            .spawn((
                Name::new("Joint"),
                Transform::from_rotation(Quat::from_rotation_z(0.8)),
                ChildOf(origin),
            ))
            .id();
        app.world_mut()
            .entity_mut(body)
            .insert((body_pose, ChildOf(motion)));
        // Parse an exported model, including a named motion node and its
        // independent child body; the export pose differs from the default.
        let json = serde_json::json!({"nodes": [
            {"name":"Joint", "rotation":[0,0,0.3894183423,0.9210609940], "children":[1],
             "extensions":{"RobotData":{"id":"joint", "type":"revolute", "child":"head",
                "axis":{"x":0,"y":0,"z":1}, "features":{"jointValue":{"animated":true,
                "value":{"id":"value", "default":0.3,"constraints":{"min":-0.5,"max":0.5}}}}}}},
            {"name":"Head", "translation":[0.03,0.02,-0.01],
             "extensions":{"RobotData":{"id":"head","type":"body"}}}
        ]});
        let mut chunk = serde_json::to_vec(&json).unwrap();
        chunk.resize(chunk.len().div_ceil(4) * 4, b' ');
        let mut bytes = b"glTF".to_vec();
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&(20 + chunk.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
        bytes.extend_from_slice(b"JSON");
        bytes.extend_from_slice(&chunk);
        let joints = crate::robot::find_joints(&bytes).unwrap();
        app.world_mut().get_mut::<RobotAsset>(root).unwrap().joints = joints;
        app.update();
        let binding = &app.world().get::<JointRig>(root).unwrap().0["value"][0];
        assert_eq!(binding.body, motion, "move RobotData, not its child body");
        assert!(
            (binding.value_of(app.world().get::<Transform>(motion).unwrap()) - 0.8).abs() < 1e-6
        );
        // Out-of-range writes replace exported motion, with no default delta.
        let posed = binding.pose(binding.joint_value(1.2));
        assert!(posed.rotation.abs_diff_eq(Quat::from_rotation_z(1.2), 1e-6));
        assert!((binding.value_of(&posed) - 1.2).abs() < 1e-6);
        let mut mimic = app.world().get::<RobotAsset>(root).unwrap().joints[0].clone();
        mimic.mimic = Some((-1.0, 0.1));
        let follower = JointBinding::new(&mimic, motion, Transform::IDENTITY).unwrap();
        assert!(follower
            .pose(follower.joint_value(0.8))
            .rotation
            .abs_diff_eq(Quat::from_rotation_z(-0.7), 1e-6));
        assert_eq!(*app.world().get::<Transform>(origin).unwrap(), origin_pose);
        assert_eq!(*app.world().get::<Transform>(body).unwrap(), body_pose);
        let expected = origin_pose * posed * body_pose;
        app.world_mut().entity_mut(motion).insert(posed);
        let actual = *app.world().get::<Transform>(origin).unwrap()
            * *app.world().get::<Transform>(motion).unwrap()
            * *app.world().get::<Transform>(body).unwrap();
        assert!(actual.translation.abs_diff_eq(expected.translation, 1e-6));
        assert!(actual.rotation.abs_diff_eq(expected.rotation, 1e-6));
    }

    /// A loaded robot whose scene never shows a node its declaration names
    /// gives up its loading mark, so the shared controls stop holding changes
    /// for keys it might have added; it is not tried again.
    #[test]
    fn a_robot_naming_nodes_its_scene_lacks_stops_loading() {
        let mut app = indexing();
        let root = loaded_robot(&mut app, "Neck");
        app.update();
        assert!(
            app.world().get::<Loading>(root).is_some(),
            "a pass short of giving up"
        );
        app.update();
        assert!(app.world().get::<Loading>(root).is_none(), "gave up");
        assert!(app.world().get::<Unindexable>(root).is_some());
        assert!(app.world().get::<EntityInstance>(root).is_none());
        app.update();
        assert!(
            app.world().get::<Unmatched>(root).is_none(),
            "not counted again"
        );
    }

    /// A node that lands a pass late is still found.
    #[test]
    fn a_node_arriving_a_pass_late_is_still_indexed() {
        let mut app = indexing();
        let root = loaded_robot(&mut app, "Neck");
        app.update();
        app.world_mut()
            .spawn((Name::new("Head"), Transform::default(), ChildOf(root)));
        app.update();
        assert!(app.world().get::<EntityInstance>(root).is_some(), "indexed");
        assert!(app.world().get::<Unmatched>(root).is_none());
        assert!(app.world().get::<Loading>(root).is_none());
    }

    /// Indexing a robot takes off the mark that said it was coming: left on,
    /// the shared controls would hold every change for a key nothing will
    /// add, as though a robot were still on its way.
    #[test]
    fn indexing_a_robot_takes_its_loading_mark_off() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_systems(Update, index_instances);
        app.world_mut().spawn(OrbitCamera);
        let mut meta = arora_visuals::meta::AssetMeta::default();
        meta.elements.push(arora_visuals::meta::Element {
            id: "head".into(),
            name: String::new(),
            node_name: "Head".into(),
            kind: "shape".into(),
            material: None,
            morph_targets: Vec::new(),
            primitive: None,
        });
        let root = app
            .world_mut()
            .spawn((
                WorldAssetRoot(Handle::<WorldAsset>::default()),
                crate::robots::RobotAsset {
                    instance: "a".into(),
                    key: None,
                    glb: String::new(),
                    meta,
                    joints: Vec::new(),
                    screens: Default::default(),
                    issues: Vec::new(),
                },
                Loading {
                    instance: "a".into(),
                },
                Transform::default(),
            ))
            .id();
        app.world_mut()
            .spawn((Name::new("Head"), Transform::default(), ChildOf(root)));
        app.update();
        assert!(app.world().get::<EntityInstance>(root).is_some(), "indexed");
        assert!(
            app.world().get::<Loading>(root).is_none(),
            "no longer coming"
        );
    }
}
