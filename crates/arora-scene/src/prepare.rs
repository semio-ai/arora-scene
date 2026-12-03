//! Preparing the selection outline once a robot is drawn and the view is
//! still.
//!
//! The outline builds its GPU pipelines the first time it draws them, and in
//! a browser that build happens inside the frame: left alone, it stalls a
//! person's first selection. So once a robot has been drawn the scene asks
//! its camera's outline to prepare ([`PrepareOutline`]), which builds them
//! invisibly over a few frames.
//!
//! It waits until no robot is still waiting to be drawn, the robots have been
//! counted for framing, and the camera has finished gliding to its framing.
//! A robot's `ready` report, which a host reveals the scene on, is never held
//! for it, and the stall lands on a still view rather than on a robot's
//! arrival or the opening motion.
//!
//! **Each robot drawn asks again.** Its meshes may bring materials, vertex
//! layouts, skins or morphs the outline has not drawn, each needing a mask
//! pipeline of its own. One that brings none costs a few invisible mask
//! passes, since every pipeline it asks for is already built.

use arora_visuals::outline::{OutlineView, PrepareOutline};
use bevy::prelude::*;

use crate::ready::Drawing;
use crate::robots::RobotAsset;
use crate::{Census, Glide, OrbitCamera};

/// Whether a robot has been drawn since the outline last prepared. A
/// reactive host owes frames while it is set, so the preparing it waits for
/// is not left until the next input.
#[derive(Resource, Default)]
pub(crate) struct PrepareOwed(pub(crate) bool);

/// Notes each robot drawn this frame.
pub(crate) fn note_drawn(
    mut drawn: RemovedComponents<Drawing>,
    robots: Query<(), With<RobotAsset>>,
    mut owed: ResMut<PrepareOwed>,
) {
    // Counted rather than stopped at the first, so every removal is read.
    if drawn.read().filter(|root| robots.contains(*root)).count() > 0 {
        owed.0 = true;
    }
}

/// The scene's outlined camera, and whether it is gliding.
type OutlinedCamera = (Entity, Has<Glide>);

/// Asks the scene camera's outline to prepare, once the view is still.
pub(crate) fn prepare_when_still(
    mut owed: ResMut<PrepareOwed>,
    census: Res<Census>,
    drawing: Query<(), With<Drawing>>,
    cameras: Query<OutlinedCamera, (With<OrbitCamera>, With<OutlineView>)>,
    mut commands: Commands,
) {
    if !owed.0 || !census.taken || !drawing.is_empty() {
        return;
    }
    if cameras.iter().any(|(_, gliding)| gliding) {
        return;
    }
    for (camera, _) in &cameras {
        commands.entity(camera).insert(PrepareOutline);
    }
    owed.0 = false;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> (App, Entity, Entity) {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .init_resource::<Census>()
            .init_resource::<PrepareOwed>()
            .add_systems(Update, (note_drawn, prepare_when_still).chain());
        let camera = app
            .world_mut()
            .spawn((OrbitCamera, OutlineView::default()))
            .id();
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
                Drawing,
            ))
            .id();
        (app, camera, robot)
    }

    fn glide() -> Glide {
        Glide {
            from: Transform::IDENTITY,
            to: Transform::IDENTITY,
            elapsed: 0.0,
        }
    }

    fn asked(app: &App, camera: Entity) -> bool {
        app.world().get::<PrepareOutline>(camera).is_some()
    }

    /// Nothing is prepared while a robot is still to be drawn or the camera
    /// glides to its framing; once both are done, the outline prepares once.
    #[test]
    fn the_outline_prepares_after_a_robot_is_drawn_and_the_view_is_still() {
        let (mut app, camera, robot) = app();
        app.world_mut().resource_mut::<Census>().taken = true;
        app.update();
        assert!(!asked(&app, camera), "nothing drawn yet");

        app.world_mut().entity_mut(camera).insert(glide());
        app.world_mut().entity_mut(robot).remove::<Drawing>();
        app.update();
        assert!(!asked(&app, camera), "the camera is still gliding");
        assert!(app.world().resource::<PrepareOwed>().0);

        app.world_mut().entity_mut(camera).remove::<Glide>();
        app.update();
        assert!(asked(&app, camera));
        assert!(!app.world().resource::<PrepareOwed>().0);

        app.world_mut()
            .entity_mut(camera)
            .remove::<PrepareOutline>();
        app.update();
        assert!(!asked(&app, camera), "asked once per robot drawn");
    }

    /// Robots not yet counted for framing are not prepared for: the glide to
    /// the framing that count starts has not begun.
    #[test]
    fn the_outline_waits_for_the_robots_to_be_counted() {
        let (mut app, camera, robot) = app();
        app.world_mut().entity_mut(robot).remove::<Drawing>();
        app.update();
        assert!(!asked(&app, camera));
        app.world_mut().resource_mut::<Census>().taken = true;
        app.update();
        assert!(asked(&app, camera));
    }

    /// Another robot drawn later asks again, since it may bring pipelines
    /// the outline has not built.
    #[test]
    fn each_robot_drawn_asks_again() {
        let (mut app, camera, robot) = app();
        app.world_mut().resource_mut::<Census>().taken = true;
        app.world_mut().entity_mut(robot).remove::<Drawing>();
        app.update();
        app.world_mut()
            .entity_mut(camera)
            .remove::<PrepareOutline>();

        let asset = app.world().get::<RobotAsset>(robot).unwrap().clone();
        let later = app.world_mut().spawn((asset, Drawing)).id();
        app.update();
        assert!(!asked(&app, camera), "the later robot is still drawing");
        app.world_mut().entity_mut(later).remove::<Drawing>();
        app.update();
        assert!(asked(&app, camera));
    }
}
