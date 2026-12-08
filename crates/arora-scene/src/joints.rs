//! Joints posed from their values.
//!
//! A joint's value is a feature like any other: the robot declares an
//! animatable for it, a host writes that animatable, and the body the joint
//! moves turns about the joint's axis or slides along it. The value is the
//! source of truth, as it is for every other feature, so a value written by a
//! device and one written by a dragged control land the same way.
//!
//! **A joint is posed from zero, never from where it last stood.** RobotData
//! names the motion node: its parent carries the joint origin and its child
//! carries the body transform. Exported motion and animatable defaults do not
//! define zero. Writes replace motion on that node, including values beyond
//! the declared limits; limits guide controls rather than constrain rendering.

use std::collections::HashMap;

use arora_visuals::joint_gizmo::JointMotion;
use bevy::prelude::*;

use crate::robot::{Joint, JointKind};

/// One body a joint's value moves.
#[derive(Clone, Debug)]
pub struct JointBinding {
    pub body: Entity,
    /// The motion node's zero frame (identity for a RobotData joint).
    pub rest: Transform,
    /// Zero in the motion frame; independent of animatable defaults.
    pub rest_value: f32,
    /// The axis the body turns about or slides along, in its own frame.
    pub axis: Dir3,
    pub motion: JointMotion,
    /// A mimic joint stands at `value * multiplier + offset` of the
    /// animatable it follows.
    pub mimic: Option<(f32, f32)>,
}

impl JointBinding {
    pub fn new(joint: &Joint, body: Entity, rest: Transform) -> Option<Self> {
        let motion = match joint.kind {
            JointKind::Revolute | JointKind::Continuous => JointMotion::Turn,
            JointKind::Prismatic => JointMotion::Slide,
            _ => return None,
        };
        Some(Self {
            body,
            rest,
            rest_value: 0.0,
            axis: Dir3::new(joint.axis).unwrap_or(Dir3::Y),
            motion,
            mimic: joint.mimic,
        })
    }

    /// Apply the mimic relation without changing the value to fit limits.
    pub fn joint_value(&self, value: f32) -> f32 {
        mimicked(self.mimic, value)
    }

    /// The joint value the body stands at, read back from its transform: the
    /// inverse of [`JointBinding::pose`].
    pub fn value_of(&self, body: &Transform) -> f32 {
        let moved = match self.motion {
            JointMotion::Turn => {
                let (axis, angle) = (self.rest.rotation.inverse() * body.rotation).to_axis_angle();
                if axis.dot(*self.axis) < 0.0 {
                    -angle
                } else {
                    angle
                }
            }
            JointMotion::Slide => (self.rest.rotation.inverse()
                * (body.translation - self.rest.translation))
                .dot(*self.axis),
        };
        self.rest_value + moved
    }

    /// The body's transform at joint value `value`.
    pub fn pose(&self, value: f32) -> Transform {
        let moved = value - self.rest_value;
        match self.motion {
            JointMotion::Turn => Transform {
                rotation: self.rest.rotation * Quat::from_axis_angle(*self.axis, moved),
                ..self.rest
            },
            JointMotion::Slide => Transform {
                translation: self.rest.translation + self.rest.rotation * *self.axis * moved,
                ..self.rest
            },
        }
    }
}

/// The value a joint stands at when the animatable it follows holds `value`.
fn mimicked(mimic: Option<(f32, f32)>, value: f32) -> f32 {
    match mimic {
        Some((multiplier, offset)) => value * multiplier + offset,
        None => value,
    }
}

/// An instance's joints, by the animatable that drives them. Several joints
/// can follow one animatable: a mimic joint and the joint it mimics.
#[derive(Component, Default, Debug)]
pub struct JointRig(pub HashMap<String, Vec<JointBinding>>);

#[cfg(test)]
mod tests {
    use std::f32::consts::FRAC_PI_2;

    use super::*;

    fn joint(kind: JointKind, default: f32, mimic: Option<(f32, f32)>) -> Joint {
        Joint {
            name: "joint".into(),
            kind,
            axis: Vec3::Z,
            child_node: 0,
            node_name: "joint".into(),
            child: "body".into(),
            animatable: Some("value".into()),
            mimic,
            min: -1.0,
            max: 1.0,
            default,
            color: Srgba::WHITE,
        }
    }

    fn rest() -> Transform {
        Transform::from_xyz(1.0, 2.0, 3.0).with_rotation(Quat::from_rotation_x(FRAC_PI_2))
    }

    fn bind(kind: JointKind, default: f32, mimic: Option<(f32, f32)>) -> Option<JointBinding> {
        JointBinding::new(&joint(kind, default, mimic), Entity::PLACEHOLDER, rest())
    }

    #[test]
    fn a_default_does_not_define_the_motion_zero() {
        let binding = bind(JointKind::Revolute, 0.3, None).unwrap();
        assert_eq!(binding.pose(0.0), rest());
    }

    #[test]
    fn a_turn_is_about_the_axis_in_the_body_s_own_frame() {
        let posed = bind(JointKind::Revolute, 0.0, None)
            .unwrap()
            .pose(FRAC_PI_2);
        assert_eq!(posed.translation, rest().translation);
        let expected = rest().rotation * Quat::from_rotation_z(FRAC_PI_2);
        assert!(posed.rotation.abs_diff_eq(expected, 1e-6));
    }

    #[test]
    fn a_slide_is_along_the_axis_in_the_body_s_own_frame() {
        let posed = bind(JointKind::Prismatic, 0.0, None).unwrap().pose(0.5);
        // The rest's quarter turn about X carries the body's Z onto world -Y.
        assert!(posed
            .translation
            .abs_diff_eq(Vec3::new(1.0, 1.5, 3.0), 1e-6));
        assert_eq!(posed.rotation, rest().rotation);
    }

    #[test]
    fn a_mimic_poses_its_own_value_from_zero() {
        let binding = bind(JointKind::Revolute, -0.035, Some((-1.0, 0.0))).unwrap();
        let posed = binding.pose(binding.joint_value(-0.035));
        assert!(posed
            .rotation
            .abs_diff_eq(rest().rotation * Quat::from_rotation_z(0.035), 1e-6));
    }

    #[test]
    fn a_mimic_joint_follows_its_leader_scaled_and_offset() {
        let binding = bind(JointKind::Revolute, 0.0, Some((-2.0, 0.1))).unwrap();
        assert!((binding.joint_value(0.5) - -0.9).abs() < 1e-6);
    }

    #[test]
    fn out_of_range_writes_are_preserved_before_the_mimic() {
        let plain = bind(JointKind::Revolute, 0.0, None).unwrap();
        assert_eq!(plain.joint_value(2.0), 2.0);
        assert_eq!(plain.joint_value(-3.0), -3.0);
        let mimic = bind(JointKind::Revolute, 0.0, Some((-2.0, 0.1))).unwrap();
        assert!((mimic.joint_value(0.8) - -1.5).abs() < 1e-6);
        assert!((mimic.joint_value(2.0) - -3.9).abs() < 1e-6);
    }

    #[test]
    fn an_out_of_range_slide_is_drawn_and_reads_back() {
        let binding = bind(JointKind::Prismatic, 0.04, Some((2.0, 0.0))).unwrap();
        let value = binding.joint_value(0.09);
        let posed = binding.pose(value);
        assert!(posed
            .translation
            .abs_diff_eq(rest().translation + rest().rotation * Vec3::Z * 0.18, 1e-6));
        assert!((binding.value_of(&posed) - 0.18).abs() < 1e-6);
    }

    #[test]
    fn a_continuous_joint_turns_without_end() {
        let binding = bind(JointKind::Continuous, 0.0, None).unwrap();
        assert_eq!(binding.joint_value(7.0), 7.0);
    }

    #[test]
    fn a_pose_reads_back_as_the_value_that_made_it() {
        for kind in [JointKind::Revolute, JointKind::Prismatic] {
            let binding = bind(kind, 0.2, None).unwrap();
            for value in [-0.7, 0.2, 0.9] {
                let read = binding.value_of(&binding.pose(value));
                assert!(
                    (read - value).abs() < 1e-5,
                    "{kind:?} at {value}: read {read}"
                );
            }
        }
    }

    #[test]
    fn a_fixed_joint_binds_nothing() {
        assert!(bind(JointKind::Fixed, 0.0, None).is_none());
    }
}
