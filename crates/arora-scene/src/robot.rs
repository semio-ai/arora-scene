//! Reading the robot's own metadata out of the GLB.
//!
//! Bevy's glTF loader parses the extensions it knows about and drops the rest,
//! and `RobotData` is an extension rather than `extras` — so none of it
//! reaches the spawned scene. The screen is the sharpest case: it declares a
//! size and a place and carries no mesh at all, so without reading the JSON
//! there is nothing in the world to find.
//!
//! The face crate meets the same problem for its own metadata and answers it
//! the same way, which is why `glb_json_chunk` is shared from there rather
//! than written again here.

use anyhow::{anyhow, Result};
use arora_visuals::glb_json_chunk;
use bevy::prelude::*;
use serde_json::Value as Json;

/// A screen the robot declares: a size in metres and a place to put it, with
/// no geometry of its own. Whoever renders it builds the quad.
#[derive(Debug, Clone)]
pub struct Screen {
    /// The screen element id the host addresses.
    pub element: String,
    /// The glTF node that declares the screen. The quad belongs *under* this
    /// node rather than at its world position: a screen is mounted on a robot
    /// that moves, so it has to inherit whatever the joints above it do.
    pub node: usize,
    /// Where the screen sits once its ancestors have had their say. Reported,
    /// not used to place the quad.
    pub transform: Transform,
    pub width: f32,
    pub height: f32,
    /// Pixels per metre.
    pub resolution: f32,
}

impl Screen {
    /// The render target's size, as Studio sizes it: metres times pixels per
    /// metre, in `packages/scene/src/renderables/screen.tsx`.
    pub fn texture_size(&self) -> (u32, u32) {
        (
            (self.width * self.resolution).round().max(1.0) as u32,
            (self.height * self.resolution).round().max(1.0) as u32,
        )
    }
}

/// How a joint moves, which decides what kind of control it takes.
///
/// A platform is free to use any of these on any link, so nothing downstream
/// may assume a joint turns — that assumption is what made a sliding joint
/// silently rotate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JointKind {
    /// Turns about its axis, within limits.
    Revolute,
    /// Turns about its axis without end.
    Continuous,
    /// Slides along its axis, within limits.
    Prismatic,
    /// Does not move; carries its child along.
    Fixed,
}

impl JointKind {
    fn parse(kind: &str) -> Option<Self> {
        Some(match kind {
            "revolute" => Self::Revolute,
            "continuous" => Self::Continuous,
            "prismatic" => Self::Prismatic,
            "fixed" => Self::Fixed,
            _ => return None,
        })
    }

    /// Whether a person can drive it at all.
    pub fn is_drivable(&self) -> bool {
        !matches!(self, Self::Fixed)
    }

    /// Whether its value is an angle. The alternative is a distance, and the
    /// two are not interchangeable: 0.09 is a twentieth of a turn or nine
    /// centimetres depending on this.
    pub fn is_angular(&self) -> bool {
        matches!(self, Self::Revolute | Self::Continuous)
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Revolute => "revolute",
            Self::Continuous => "continuous",
            Self::Prismatic => "prismatic",
            Self::Fixed => "fixed",
        }
    }
}

/// A joint the robot declares, with the range its value is allowed to take.
#[derive(Debug, Clone)]
pub struct Joint {
    pub name: String,
    pub kind: JointKind,
    pub axis: Vec3,
    /// The glTF index of the child body, retained as source metadata.
    /// Joint writes land on `node_name`, above this body.
    pub child_node: usize,
    /// Bevy name of the RobotData joint node: its local transform is motion
    /// from zero, separate from the origin parent and the child body.
    pub node_name: String,
    /// The `RobotData` id of the child body, carried by this joint's motion.
    pub child: String,
    /// The animatable the joint's value is written under, when it is
    /// animated. A host writes this id to move the joint.
    pub animatable: Option<String>,
    /// A mimic joint follows another joint's animatable: it stands at
    /// `value * multiplier + offset` of that value.
    pub mimic: Option<(f32, f32)>,
    pub min: f32,
    pub max: f32,
    pub default: f32,
    /// What colour this joint's control takes: the author's if they named
    /// one, otherwise derived from the axis.
    pub color: Srgba,
}

/// The colour a control takes when the author named none.
///
/// Blended from the axis the joint moves on, the way Studio's
/// `get-color-from-axis` does it: each cardinal axis has a colour, and a
/// slanted axis mixes them by how much of it points each way. Deriving it
/// means a platform shipping no `pub.color` still gets controls that say which
/// way they move; an authored colour, where there is one, overrides it.
fn colour_of_axis(axis: Vec3) -> Srgba {
    const X: Srgba = Srgba::new(0.937, 0.267, 0.267, 1.0); // #ef4444
    const Y: Srgba = Srgba::new(0.133, 0.773, 0.369, 1.0); // #22c55e
    const Z: Srgba = Srgba::new(0.231, 0.510, 0.965, 1.0); // #3b82f6

    let axis = axis.normalize_or(Vec3::Y).abs();
    Srgba::new(
        axis.x * X.red + axis.y * Y.red + axis.z * Z.red,
        axis.x * X.green + axis.y * Y.green + axis.z * Z.green,
        axis.x * X.blue + axis.y * Y.blue + axis.z * Z.blue,
        1.0,
    )
}

impl Joint {
    /// Whether the joint's value is held within its limits: a revolute or
    /// prismatic joint whose limits are finite and in order. A `continuous`
    /// joint turns forever whatever limits it carries, and a `fixed` one does
    /// not move. Limits a whole turn or more apart are still limits — a
    /// revolute joint authored `[-π, π]` stops at either end — though a
    /// control may draw them as a full circle.
    pub fn is_limited(&self) -> bool {
        matches!(self.kind, JointKind::Revolute | JointKind::Prismatic)
            && self.min.is_finite()
            && self.max.is_finite()
            && self.max > self.min
    }
}

/// Finds every joint the robot declares, resolved to the nodes they move.
pub fn find_joints(bytes: &[u8]) -> Result<Vec<Joint>> {
    let gltf = glb_json_chunk(bytes)?;
    let nodes = gltf
        .get("nodes")
        .and_then(Json::as_array)
        .ok_or_else(|| anyhow!("glTF has no nodes"))?;

    let mut parent = vec![usize::MAX; nodes.len()];
    let mut by_id = std::collections::HashMap::new();
    for (index, node) in nodes.iter().enumerate() {
        if let Some(id) = node
            .pointer("/extensions/RobotData/id")
            .and_then(Json::as_str)
        {
            by_id.insert(id.to_string(), index);
        }
        let Some(children) = node.get("children").and_then(Json::as_array) else {
            continue;
        };
        for child in children.iter().filter_map(Json::as_u64) {
            parent[child as usize] = index;
        }
    }

    let mut joints = Vec::new();
    for (node_index, node) in nodes.iter().enumerate() {
        let Some(data) = node.pointer("/extensions/RobotData") else {
            continue;
        };
        let Some(kind) = data
            .get("type")
            .and_then(Json::as_str)
            .and_then(JointKind::parse)
        else {
            continue;
        };
        let Some(child) = data.get("child").and_then(Json::as_str) else {
            continue;
        };
        let Some(&child_node) = by_id.get(child) else {
            continue;
        };

        let axis = data
            .get("axis")
            .map(|a| {
                let at = |k: &str| a.get(k).and_then(Json::as_f64).unwrap_or_default() as f32;
                Vec3::new(at("x"), at("y"), at("z"))
            })
            .unwrap_or(Vec3::Y);

        let value = data.pointer("/features/jointValue/value");
        let number = |path: &str| {
            value
                .and_then(|v| v.pointer(path))
                .and_then(Json::as_f64)
                .map(|v| v as f32)
        };
        joints.push(Joint {
            name: data
                .get("name")
                .and_then(Json::as_str)
                .unwrap_or("(unnamed)")
                .to_string(),
            kind,
            axis: axis.normalize_or(Vec3::Y),
            child_node,
            node_name: node
                .get("name")
                .and_then(Json::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("GltfNode{node_index}")),
            child: child.to_string(),
            animatable: data
                .pointer("/features/jointValue")
                .filter(|feature| feature.get("animated").and_then(Json::as_bool) == Some(true))
                .and_then(|feature| feature.pointer("/value/id"))
                .and_then(Json::as_str)
                .map(str::to_string),
            mimic: data.get("mimicTransform").map(|mimic| {
                let at = |k: &str| mimic.get(k).and_then(Json::as_f64);
                (
                    at("multiplier").unwrap_or(1.0) as f32,
                    at("offset").unwrap_or(0.0) as f32,
                )
            }),
            min: number("/constraints/min").unwrap_or(f32::NEG_INFINITY),
            max: number("/constraints/max").unwrap_or(f32::INFINITY),
            default: number("/default").unwrap_or_default(),
            // Opaque whatever the author wrote: a control draws its colour's
            // alpha, and an asset's colour is the track's hue, not a request
            // to fade or hide the control it names.
            color: value
                .and_then(|v| v.pointer("/pub/color"))
                .and_then(Json::as_str)
                .and_then(|hex| Srgba::hex(hex).ok())
                .map(|colour| colour.with_alpha(1.0))
                .unwrap_or_else(|| colour_of_axis(axis)),
        });
    }
    Ok(joints)
}

/// Composes a node's transform with every ancestor's, root first.
fn world_transform(nodes: &[Json], parent: &[usize], index: usize) -> Transform {
    let mut chain = vec![index];
    let mut current = index;
    while parent[current] != usize::MAX {
        current = parent[current];
        chain.push(current);
    }
    let mut transform = Transform::IDENTITY;
    for ancestor in chain.into_iter().rev() {
        transform = transform * node_transform(&nodes[ancestor]);
    }
    transform
}

/// Finds the first screen a robot declares, for a host that needs one target.
pub fn find_screen(bytes: &[u8]) -> Result<Screen> {
    find_screens(bytes)?
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("no node declares a screen"))
}

/// Every screen, in the robot's element order, including named glTF nodes.
/// A robot without screens returns an empty list.
pub fn find_screens(bytes: &[u8]) -> Result<Vec<Screen>> {
    let gltf = glb_json_chunk(bytes)?;
    let nodes = gltf
        .get("nodes")
        .and_then(Json::as_array)
        .ok_or_else(|| anyhow!("glTF has no nodes"))?;

    let mut parent = vec![usize::MAX; nodes.len()];
    for (index, node) in nodes.iter().enumerate() {
        let Some(children) = node.get("children").and_then(Json::as_array) else {
            continue;
        };
        for child in children.iter().filter_map(Json::as_u64) {
            if let Some(parent) = parent.get_mut(child as usize) {
                *parent = index;
            }
        }
    }

    nodes
        .iter()
        .enumerate()
        .filter_map(|(index, node)| {
            let data = node.pointer("/extensions/RobotData")?;
            (data.get("type")?.as_str()? == "screen").then_some((index, data))
        })
        .map(|(index, data)| {
            let number = |key: &str| data.get(key).and_then(Json::as_f64).map(|v| v as f32);
            Ok(Screen {
                element: data
                    .get("id")
                    .and_then(Json::as_str)
                    .ok_or_else(|| anyhow!("screen has no element id"))?
                    .to_string(),
                node: index,
                transform: world_transform(nodes, &parent, index),
                width: number("width").ok_or_else(|| anyhow!("screen has no width"))?,
                height: number("height").ok_or_else(|| anyhow!("screen has no height"))?,
                resolution: number("resolution").unwrap_or(1080.0),
            })
        })
        .collect()
}

/// A glTF node's own transform, given either way the format allows.
fn node_transform(node: &Json) -> Transform {
    if let Some(matrix) = node.get("matrix").and_then(Json::as_array) {
        if matrix.len() == 16 {
            let mut columns = [0.0f32; 16];
            for (slot, value) in columns.iter_mut().zip(matrix) {
                *slot = value.as_f64().unwrap_or_default() as f32;
            }
            return Transform::from_matrix(Mat4::from_cols_array(&columns));
        }
    }
    Transform {
        translation: read_vec(node.get("translation")).unwrap_or(Vec3::ZERO),
        rotation: node
            .get("rotation")
            .and_then(Json::as_array)
            .filter(|values| values.len() == 4)
            .map(|values| {
                let at = |i: usize| values[i].as_f64().unwrap_or_default() as f32;
                Quat::from_xyzw(at(0), at(1), at(2), at(3))
            })
            .unwrap_or(Quat::IDENTITY),
        scale: read_vec(node.get("scale")).unwrap_or(Vec3::ONE),
    }
}

fn read_vec(value: Option<&Json>) -> Option<Vec3> {
    let values = value?.as_array()?;
    if values.len() != 3 {
        return None;
    }
    let at = |i: usize| values[i].as_f64().unwrap_or_default() as f32;
    Some(Vec3::new(at(0), at(1), at(2)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn joint(kind: JointKind, min: f32, max: f32) -> Joint {
        Joint {
            name: "joint".into(),
            kind,
            axis: Vec3::Z,
            child_node: 0,
            node_name: "joint".into(),
            child: "body".into(),
            animatable: None,
            mimic: None,
            min,
            max,
            default: 0.0,
            color: Srgba::WHITE,
        }
    }

    /// A GLB holding only `json`, as its JSON chunk.
    fn glb(json: serde_json::Value) -> Vec<u8> {
        let mut chunk = serde_json::to_vec(&json).unwrap();
        while !chunk.len().is_multiple_of(4) {
            chunk.push(b' ');
        }
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"glTF");
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&(12 + 8 + chunk.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
        bytes.extend_from_slice(b"JSON");
        bytes.extend_from_slice(&chunk);
        bytes
    }

    #[test]
    fn all_screens_keep_element_order_and_default_pixel_density() {
        let bytes = glb(serde_json::json!({
            "nodes": [
                { "children": [1, 2], "translation": [1, 2, 3] },
                { "name": "Named screen", "extensions": { "RobotData": {
                    "id": "named", "type": "screen", "width": 0.25, "height": 0.5
                } } },
                { "extensions": { "RobotData": {
                    "id": "unnamed", "type": "screen", "width": 0.4, "height": 0.2,
                    "resolution": 100.0
                } } }
            ]
        }));
        let screens = find_screens(&bytes).unwrap();
        assert_eq!(screens.len(), 2);
        assert_eq!(screens[0].element, "named");
        assert_eq!(screens[0].texture_size(), (270, 540));
        assert_eq!(screens[1].element, "unnamed");
        assert_eq!(screens[1].texture_size(), (40, 20));
        assert_eq!(screens[0].transform.translation, Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(find_screen(&bytes).unwrap().element, "named");
        assert!(find_screens(&glb(serde_json::json!({ "nodes": [] })))
            .unwrap()
            .is_empty());
    }

    /// A joint's authored colour names its hue; an alpha in it does not fade
    /// or hide the control drawn in it.
    #[test]
    fn a_joint_s_authored_colour_is_opaque() {
        let bytes = glb(serde_json::json!({
            "nodes": [
                { "extensions": { "RobotData": { "id": "link", "type": "group" } } },
                { "extensions": { "RobotData": {
                    "id": "j", "name": "j", "type": "revolute", "child": "link",
                    "features": { "jointValue": { "animated": true, "value": {
                        "id": "jv", "pub": { "color": "#22c55e00" }
                    } } }
                } } }
            ]
        }));
        let joints = find_joints(&bytes).unwrap();
        assert_eq!(joints.len(), 1);
        // Bevy 0.20 names an unnamed glTF node by its source index.
        assert_eq!(joints[0].node_name, "GltfNode1");
        assert_eq!(joints[0].color.alpha, 1.0);
        assert_eq!(
            joints[0].color.to_hex(),
            Srgba::hex("#22c55e").unwrap().to_hex()
        );
    }

    /// A joint is held within its limits by its kind and its limits alone:
    /// a revolute joint a whole turn wide still stops at its ends, and a
    /// continuous one never does, whatever it carries.
    #[test]
    fn a_joint_is_limited_by_its_kind_and_its_limits() {
        use std::f32::consts::PI;
        assert!(joint(JointKind::Revolute, -PI, PI).is_limited());
        assert!(joint(JointKind::Prismatic, 0.0, 0.1).is_limited());
        assert!(!joint(JointKind::Continuous, 0.0, 2.0 * PI).is_limited());
        assert!(!joint(JointKind::Fixed, 0.0, 1.0).is_limited());
        assert!(!joint(JointKind::Revolute, f32::NEG_INFINITY, 1.0).is_limited());
        assert!(!joint(JointKind::Revolute, 1.0, 1.0).is_limited());
    }
}
