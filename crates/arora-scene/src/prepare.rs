//! Building the pipelines a person's first moves draw with, before a robot is
//! reported drawn.
//!
//! Bevy builds a GPU pipeline the first time something is drawn with it, and
//! in a browser that build happens inside the frame. Most of a scene's
//! pipelines are built as its robots first draw, which a host waits for
//! before it shows the scene. Two sets are first needed by an interaction
//! instead, and built then, so the view stops answering for as long as they
//! take — a fraction of a second in Chromium, around a second in Safari:
//!
//! - the selection outline's ([`PrepareOutline`]), on the first selection;
//! - the aurora's: its curtains hang outside the opening view, so they are
//!   culled until a person's first drag tilts the camera toward them.
//!
//! So while a robot is drawing — shown in the scene and not yet reported
//! drawn, which is what a host shows the scene on — the scene camera's
//! outline prepares and the aurora's curtains are drawn without frustum
//! culling for the same frames. The robot is [`Prepared`] once the camera
//! has finished preparing, and `ready` reports it only then, and only once
//! no pipeline is still waiting to be built.
//!
//! **Before the report, not after.** A build cannot be moved off the frame,
//! and the moments after a host shows the scene are the ones a person is most
//! likely to start dragging in. Built before, they overlap the robot's own
//! builds, and the view a host shows answers at once.
//!
//! **Each robot asks.** Its meshes may bring materials, vertex layouts, skins
//! or morphs the outline has not drawn, each needing a mask pipeline of its
//! own. One that brings none costs a few invisible mask passes, since every
//! pipeline it asks for is already built.

use arora_visuals::instance::Loading;
use arora_visuals::outline::{OutlineView, PrepareOutline};
use bevy::camera::visibility::NoFrustumCulling;
use bevy::prelude::*;

use crate::aurora::AuroraCurtain;
use crate::ready::Drawing;
use crate::robots::RobotAsset;
use crate::OrbitCamera;

/// On a drawing robot the scene camera's outline was asked to prepare for;
/// `begun` once the camera was seen preparing.
#[derive(Component, Debug)]
pub(crate) struct Preparing {
    begun: bool,
}

/// On a drawing robot whose first moves' pipelines are built: `ready` may
/// report it once it is drawn.
#[derive(Component, Debug)]
pub(crate) struct Prepared;

/// On an aurora curtain drawn without culling while the outline prepares, so
/// the culling it normally has is restored afterwards.
#[derive(Component)]
pub(crate) struct Unculled;

/// The outlined scene camera, and whether it is preparing.
type OutlinedCamera = (Entity, Has<PrepareOutline>);

/// Asks the scene camera's outline to prepare for each drawing robot, with
/// the aurora drawn whole for those frames, and marks each robot
/// [`Prepared`] once the camera is done.
///
/// A robot waits to be indexed, since preparing covers the indexed
/// instances' meshes; and it waits while the camera is already preparing,
/// since that window may have begun before its meshes were there.
#[allow(clippy::type_complexity)]
pub(crate) fn prepare_drawing(
    mut robots: Query<
        (Entity, Option<&mut Preparing>),
        (
            With<RobotAsset>,
            With<Drawing>,
            Without<Loading>,
            Without<Prepared>,
        ),
    >,
    cameras: Query<OutlinedCamera, (With<OrbitCamera>, With<OutlineView>)>,
    curtains: Query<(Entity, Has<Unculled>), With<AuroraCurtain>>,
    mut commands: Commands,
) {
    let busy = cameras.iter().any(|(_, preparing)| preparing);
    let mut asking = false;
    let mut waiting = false;
    for (root, preparing) in &mut robots {
        match preparing {
            // Nothing outlined to prepare.
            None if cameras.is_empty() => {
                commands.entity(root).insert(Prepared);
            }
            None if !busy => {
                commands.entity(root).insert(Preparing { begun: false });
                asking = true;
            }
            None => waiting = true,
            Some(mut preparing) if busy => {
                preparing.begun = true;
                waiting = true;
            }
            Some(preparing) if preparing.begun => {
                commands.entity(root).remove::<Preparing>().insert(Prepared);
            }
            // Asked by the last frame's commands; the camera has not taken it.
            Some(_) => waiting = true,
        }
    }
    if asking {
        for (camera, _) in &cameras {
            commands.entity(camera).insert(PrepareOutline);
        }
        for (curtain, unculled) in &curtains {
            if !unculled {
                commands
                    .entity(curtain)
                    .insert((NoFrustumCulling, Unculled));
            }
        }
    } else if !waiting && !busy {
        for (curtain, unculled) in &curtains {
            if unculled {
                commands
                    .entity(curtain)
                    .remove::<(NoFrustumCulling, Unculled)>();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> (App, Entity, Entity, Entity) {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_systems(Update, prepare_drawing);
        let camera = app
            .world_mut()
            .spawn((OrbitCamera, OutlineView::default()))
            .id();
        let curtain = app.world_mut().spawn(AuroraCurtain::default()).id();
        let robot = app
            .world_mut()
            .spawn((
                RobotAsset {
                    instance: "robot".into(),
                    key: None,
                    glb: String::new(),
                    meta: Default::default(),
                    joints: Vec::new(),
                    screens: Default::default(),
                    issues: Vec::new(),
                },
                Loading {
                    instance: "robot".into(),
                },
            ))
            .id();
        (app, camera, curtain, robot)
    }

    fn asked(app: &App, camera: Entity) -> bool {
        app.world().get::<PrepareOutline>(camera).is_some()
    }

    fn prepared(app: &App, robot: Entity) -> bool {
        app.world().get::<Prepared>(robot).is_some()
    }

    fn unculled(app: &App, curtain: Entity) -> bool {
        app.world().get::<NoFrustumCulling>(curtain).is_some()
    }

    /// Stands in for the outline: a frame of preparing, then `PrepareOutline`
    /// taken away as in the frame the view returns to idle.
    fn finish_preparing(app: &mut App, camera: Entity) {
        app.update();
        app.world_mut()
            .entity_mut(camera)
            .remove::<PrepareOutline>();
    }

    /// A drawing robot, once indexed, has the outline prepare and the aurora
    /// drawn whole; it is prepared only after the camera is done, and the
    /// aurora is culled again.
    #[test]
    fn a_drawing_robot_is_prepared_before_it_is_reported() {
        let (mut app, camera, curtain, robot) = app();
        app.world_mut().entity_mut(robot).insert(Drawing);
        app.update();
        assert!(!asked(&app, camera), "not indexed yet");

        app.world_mut().entity_mut(robot).remove::<Loading>();
        app.update();
        assert!(asked(&app, camera));
        assert!(unculled(&app, curtain));
        assert!(!prepared(&app, robot));

        app.update();
        assert!(!prepared(&app, robot), "still preparing");
        assert!(unculled(&app, curtain));

        finish_preparing(&mut app, camera);
        app.update();
        assert!(prepared(&app, robot));
        assert!(!unculled(&app, curtain), "culled again");
        assert!(!asked(&app, camera));
    }

    /// A robot arriving while the camera prepares for another waits for that
    /// window to end, which may have begun before its meshes were there, and
    /// then has one of its own.
    #[test]
    fn a_robot_arriving_mid_preparing_asks_again() {
        let (mut app, camera, _, first) = app();
        app.world_mut()
            .entity_mut(first)
            .remove::<Loading>()
            .insert(Drawing);
        app.update();
        app.update();
        let asset = app.world().get::<RobotAsset>(first).unwrap().clone();
        let second = app.world_mut().spawn((asset, Drawing)).id();
        app.update();
        assert!(app.world().get::<Preparing>(second).is_none(), "waits");

        finish_preparing(&mut app, camera);
        app.update();
        assert!(prepared(&app, first));
        assert!(asked(&app, camera), "asked again for the second");
        app.update();
        finish_preparing(&mut app, camera);
        app.update();
        assert!(prepared(&app, second));
    }

    /// With no outlined camera there is nothing to prepare, and a robot is
    /// prepared as soon as it is indexed.
    #[test]
    fn without_an_outlined_camera_a_robot_is_prepared_at_once() {
        let (mut app, camera, curtain, robot) = app();
        app.world_mut().despawn(camera);
        app.world_mut()
            .entity_mut(robot)
            .remove::<Loading>()
            .insert(Drawing);
        app.update();
        assert!(prepared(&app, robot));
        assert!(!unculled(&app, curtain));
    }
}
