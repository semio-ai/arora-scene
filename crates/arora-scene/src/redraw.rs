//! Drawing a frame only when something in it changed.
//!
//! A robot scene in an editor sits still most of the time, and a frame drawn
//! when nothing moved is the same picture again at the full cost of one. So
//! the app waits for winit to wake it — any input, a window event, a value
//! pushed from outside — and every frame decides whether it needs the next:
//!
//! - **anything moved**: a global transform is not where it was last frame.
//!   Compared by value, because propagation rewrites a child's transform
//!   whenever its parent's was written, moved or not. That covers
//!   the camera however it moves (a gesture, the controller's smoothing, the
//!   opening glide, an orbit), a gizmo drag, a joint, a bound value, a scene
//!   arriving. One rule rather than one per feature, so a new thing that
//!   moves needs nothing added here;
//! - **anything appeared or was restyled**: a mesh added, a mesh or material
//!   or image asset added or changed, a visibility toggled (by value, as
//!   transforms are), a selection or stage choice changed;
//! - **work is still owed**: the robots have not been measured for the first
//!   framing or one asked for, a robot has not spawned or not yet
//!   been reported drawn, a pipeline is still compiling, the outline is
//!   preparing, or the aurora is warming or fading in — each of which only
//!   finishes on a later frame;
//! - **something animates by itself**: the aurora's light changes every frame
//!   in its shader, so while a curtain is in view the scene ticks at
//!   [`Redraw::aurora_hz`] rather than at the display's rate.
//!
//! Requesting the next frame from the one that saw a change costs one frame
//! after the last change, which is what lets motion that continues on its own
//! — inertia, a glide — carry itself frame to frame.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bevy::prelude::*;
use bevy::render::render_resource::PipelineCache;
use bevy::render::{Render, RenderApp, RenderSystems};
use bevy::window::RequestRedraw;
use bevy::winit::{UpdateMode, WinitSettings};

use crate::aurora::AuroraCurtain;
use crate::stage::{BelowFloor, Environment, Palette, Stage};
use crate::Glide;

/// How the scene redraws when it is not changing.
#[derive(Resource, Clone, Copy, Debug)]
pub struct Redraw {
    /// Frames a second while an aurora curtain is in view. Its light drifts
    /// slowly; this is how smoothly.
    pub aurora_hz: f32,
}

impl Default for Redraw {
    fn default() -> Self {
        Self { aurora_hz: 30.0 }
    }
}

/// Whether the render world still has pipelines compiling, as of its last
/// frame. Shared by the two worlds, since a waiting pipeline is a render
/// world fact and the decision to draw again is the main world's.
#[derive(Resource, Clone, Default)]
struct PipelinesPending(Arc<AtomicBool>);

/// Puts the app in reactive mode and requests a frame whenever one is owed.
/// A host that wants continuous frames leaves it out.
pub struct RedrawOnChangePlugin;

impl Plugin for RedrawOnChangePlugin {
    fn build(&self, app: &mut App) {
        let pending = PipelinesPending::default();
        app.insert_resource(WinitSettings {
            focused_mode: UpdateMode::reactive(Duration::MAX),
            unfocused_mode: UpdateMode::reactive(Duration::MAX),
        })
        .init_resource::<Redraw>()
        .insert_resource(pending.clone())
        .add_systems(Last, (request_redraw, tick_for_aurora));
        if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
            render_app
                .insert_resource(pending)
                .add_systems(Render, note_pipelines.in_set(RenderSystems::Cleanup));
        }
    }
}

fn note_pipelines(cache: Res<PipelineCache>, pending: Res<PipelinesPending>) {
    pending.0.store(
        cache.waiting_pipelines().next().is_some(),
        Ordering::Relaxed,
    );
}

/// A mesh given another material, either kind.
type Swapped = Or<(
    Changed<MeshMaterial3d<StandardMaterial>>,
    Changed<MeshMaterial3d<arora_visuals::ghost::GhostMaterial>>,
)>;

/// What says another frame is owed.
#[derive(bevy::ecs::system::SystemParam)]
struct Owed<'w, 's> {
    census: Res<'w, crate::Census>,
    /// Robots not yet reported drawn: the report reaches the main world only
    /// on a frame after the GPU finishes, so one is owed until it has.
    drawing: Query<'w, 's, (), With<crate::ready::Drawing>>,
    /// Every robot, loading or showing: an empty scene has nothing to frame,
    /// so its unframed camera owes nothing.
    robots: Query<'w, 's, (), With<crate::robots::RobotAsset>>,
    /// Active areas, with where each stands as it eases: one still on its way,
    /// or newly set, moves the view.
    areas: Query<
        'w,
        's,
        (
            Ref<'static, arora_visuals::active_area::ActiveArea>,
            Option<&'static arora_visuals::active_area::ActiveAreaShown>,
        ),
    >,
    pending: Res<'w, PipelinesPending>,
    /// A view preparing its outline: its frames are what build the
    /// pipelines.
    preparing: Query<'w, 's, (), With<arora_visuals::outline::PrepareOutline>>,
    /// The aurora warming unseen or fading up, or waiting under a night sky
    /// for a frame with nothing else in it: each frame moves it on.
    aurora: Res<'w, crate::aurora::AuroraShow>,
    glides: Query<'w, 's, (), With<Glide>>,
    moved: Query<'w, 's, (Entity, &'static GlobalTransform), Changed<GlobalTransform>>,
    /// Where each entity whose transform was written last stood.
    stood: Local<'s, bevy::ecs::entity::EntityHashMap<GlobalTransform>>,
    shown: Query<'w, 's, (Entity, &'static Visibility), Changed<Visibility>>,
    /// What each entity whose visibility was written was last set to.
    was: Local<'s, bevy::ecs::entity::EntityHashMap<Visibility>>,
    added: Query<'w, 's, (), Added<Mesh3d>>,
    /// Meshes given another material: a ghost put on or taken off. The mesh
    /// is drawn with its new material only once it has been specialized for
    /// it, a frame after the swap, so the swap owes that frame.
    swapped: Query<'w, 's, (), Swapped>,
    unspawned: Query<'w, 's, (), (With<WorldAssetRoot>, Without<Children>)>,
    stage: Res<'w, Stage>,
    palette: Res<'w, Palette>,
    below: Res<'w, BelowFloor>,
    selections: Res<'w, arora_visuals::select::Selections>,
    meshes: MessageReader<'w, 's, AssetEvent<Mesh>>,
    materials: MessageReader<'w, 's, AssetEvent<StandardMaterial>>,
    images: MessageReader<'w, 's, AssetEvent<Image>>,
    ghosts: MessageReader<'w, 's, AssetEvent<arora_visuals::ghost::GhostMaterial>>,
}

impl Owed<'_, '_> {
    /// Whether any written transform actually changed. Every one is looked at,
    /// so the record stays current for the next frame's comparison.
    fn moved_any(&mut self) -> bool {
        let mut moved = false;
        for (entity, global) in &self.moved {
            if self.stood.insert(entity, *global) != Some(*global) {
                moved = true;
            }
        }
        moved
    }

    /// Whether any written visibility actually changed, likewise by value:
    /// a system that sets the same visibility every frame shows nothing new.
    fn shown_any(&mut self) -> bool {
        let mut shown = false;
        for (entity, visibility) in &self.shown {
            if self.was.insert(entity, *visibility) != Some(*visibility) {
                shown = true;
            }
        }
        shown
    }

    fn any(&mut self) -> bool {
        let moved = self.moved_any();
        let shown = self.shown_any();
        // Every reader is drained, so a change is seen once.
        let assets = self.meshes.read().count()
            + self.materials.read().count()
            + self.images.read().count()
            + self.ghosts.read().count()
            > 0;
        let easing = self
            .areas
            .iter()
            .any(|(area, shown)| area.is_changed() || shown.is_none_or(|shown| shown.0 != area.0));
        assets
            || easing
            // Owed until the census is taken: a census that found nothing
            // to fit leaves the camera unfitted, and waiting on it would
            // never end.
            || (!self.census.taken && !self.robots.is_empty())
            || !self.drawing.is_empty()
            || self.pending.0.load(Ordering::Relaxed)
            || !self.preparing.is_empty()
            || self.aurora.changing()
            || (*self.aurora == crate::aurora::AuroraShow::Hidden
                && crate::aurora::is_night(&self.stage))
            || !self.glides.is_empty()
            || moved
            || shown
            || !self.added.is_empty()
            || !self.swapped.is_empty()
            || !self.unspawned.is_empty()
            || self.stage.is_changed()
            || self.palette.is_changed()
            || self.below.is_changed()
            || self.selections.is_changed()
    }
}

fn request_redraw(mut owed: Owed, mut redraw: MessageWriter<RequestRedraw>) {
    if owed.any() {
        redraw.write(RequestRedraw);
    }
}

/// Ticks at the aurora's rate while an animated curtain was in view last
/// frame. A still sky idles even while its curtains are visible.
fn tick_for_aurora(
    opts: Res<crate::SceneOptions>,
    stage: Res<Stage>,
    rate: Res<Redraw>,
    curtains: Query<&ViewVisibility, With<AuroraCurtain>>,
    mut settings: ResMut<WinitSettings>,
) {
    let wait = if opts.detail == crate::Detail::Full
        && stage.environment == Environment::Sky
        && rate.aurora_hz > 0.0
        && curtains.iter().any(|seen| seen.get())
    {
        Duration::from_secs_f32(1.0 / rate.aurora_hz)
    } else {
        Duration::MAX
    };
    let mode = UpdateMode::reactive(wait);
    if settings.focused_mode != mode {
        settings.focused_mode = mode;
        settings.unfocused_mode = mode;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn still_sky_adds_no_aurora_tick_even_with_visible_curtains() {
        use bevy::ecs::system::RunSystemOnce;

        let mut world = World::new();
        world.insert_resource(crate::SceneOptions::default());
        world.insert_resource(Stage {
            environment: Environment::Sky,
            theme: crate::stage::Theme::Dark,
            lighting: default(),
        });
        world.insert_resource(Redraw::default());
        world.insert_resource(WinitSettings::default());
        world.spawn((AuroraCurtain::default(), ViewVisibility::VISIBLE));
        let tick = UpdateMode::reactive(Duration::from_secs_f32(1.0 / 30.0));
        let idle = UpdateMode::reactive(Duration::MAX);

        world.run_system_once(tick_for_aurora).unwrap();
        assert_eq!(world.resource::<WinitSettings>().focused_mode, tick);
        assert_eq!(world.resource::<WinitSettings>().unfocused_mode, tick);

        world.resource_mut::<Stage>().environment = Environment::StillSky;
        for _ in 0..3 {
            world.run_system_once(tick_for_aurora).unwrap();
            assert_eq!(world.resource::<WinitSettings>().focused_mode, idle);
            assert_eq!(world.resource::<WinitSettings>().unfocused_mode, idle);
        }

        world.resource_mut::<Stage>().environment = Environment::Sky;
        world.run_system_once(tick_for_aurora).unwrap();
        assert_eq!(world.resource::<WinitSettings>().focused_mode, tick);
        world.resource_mut::<Stage>().environment = Environment::Plain;
        world.run_system_once(tick_for_aurora).unwrap();
        assert_eq!(world.resource::<WinitSettings>().focused_mode, idle);
    }

    #[test]
    fn reduced_sky_never_requests_a_timed_aurora_frame() {
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.insert_resource(crate::SceneOptions {
            detail: crate::Detail::Reduced,
            ..default()
        });
        world.insert_resource(Stage {
            environment: Environment::Sky,
            theme: crate::stage::Theme::Dark,
            lighting: default(),
        });
        world.insert_resource(Redraw::default());
        world.insert_resource(WinitSettings::default());
        world.spawn((AuroraCurtain::default(), ViewVisibility::VISIBLE));
        let idle = UpdateMode::reactive(Duration::MAX);
        for _ in 0..3 {
            world.run_system_once(tick_for_aurora).unwrap();
            assert_eq!(world.resource::<WinitSettings>().focused_mode, idle);
            assert_eq!(world.resource::<WinitSettings>().unfocused_mode, idle);
        }
        world.resource_mut::<crate::SceneOptions>().detail = crate::Detail::Full;
        world.run_system_once(tick_for_aurora).unwrap();
        assert_eq!(
            world.resource::<WinitSettings>().focused_mode,
            UpdateMode::reactive(Duration::from_secs_f32(1.0 / 30.0))
        );
    }

    /// Taking a ghost off a mesh, which swaps its material back, owes a
    /// frame: the scene would otherwise idle on the ghost until something
    /// else moved.
    #[test]
    fn a_material_swap_owes_a_frame() {
        let opts = crate::SceneOptions::default();
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<Mesh>()
            .init_asset::<StandardMaterial>()
            .init_asset::<Image>()
            .init_asset::<arora_visuals::ghost::GhostMaterial>()
            .init_resource::<crate::Census>()
            .init_resource::<arora_visuals::select::Selections>()
            .init_resource::<PipelinesPending>()
            .init_resource::<crate::aurora::AuroraShow>()
            .init_resource::<Palette>()
            .init_resource::<BelowFloor>()
            .insert_resource(Stage {
                theme: opts.theme,
                environment: opts.environment,
                lighting: opts.lighting,
            })
            .add_message::<RequestRedraw>()
            .add_systems(Last, request_redraw);
        let mesh = app.world_mut().spawn_empty().id();
        let owed = |app: &mut App| {
            app.update();
            let mut messages = app.world_mut().resource_mut::<Messages<RequestRedraw>>();
            let owed = !messages.is_empty();
            messages.clear();
            owed
        };
        // Settle what the first frames owe.
        for _ in 0..3 {
            owed(&mut app);
        }
        assert!(!owed(&mut app), "nothing owed at rest");

        let material = app
            .world_mut()
            .resource_mut::<Assets<StandardMaterial>>()
            .reserve_handle();
        app.world_mut()
            .entity_mut(mesh)
            .insert(MeshMaterial3d(material));
        assert!(owed(&mut app), "the swap owes a frame");
        assert!(!owed(&mut app), "and only one");

        // A ghost put on swaps in its material, and a ghost's material
        // changing — a ghost fading — changes what is drawn.
        let ghost = app
            .world_mut()
            .resource_mut::<Assets<arora_visuals::ghost::GhostMaterial>>()
            .add(arora_visuals::ghost::GhostMaterial::default());
        owed(&mut app);
        assert!(!owed(&mut app), "at rest again");
        app.world_mut()
            .entity_mut(mesh)
            .insert(MeshMaterial3d(ghost.clone()));
        assert!(owed(&mut app), "a ghost put on owes a frame");
        assert!(!owed(&mut app));
        app.world_mut()
            .resource_mut::<Assets<arora_visuals::ghost::GhostMaterial>>()
            .get_mut(&ghost)
            .unwrap()
            .ghost
            .opacity = 0.5;
        assert!(owed(&mut app), "a ghost fading owes a frame");
    }
}
