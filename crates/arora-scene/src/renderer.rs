//! What the scene does when its renderer fails: a lost GPU device, or an
//! error the GPU reports about the scene's own use of it.
//!
//! Bevy's default answer to any render error is to quit the app. In a page
//! that leaves the canvas holding its last frame for good, and the host is
//! never told. A browser destroys a background tab's GPU device to reclaim
//! memory, so a page left idle returns to a scene that has silently stopped.
//!
//! The scene instead stops drawing and keeps running, records why in
//! [`RendererHealth`], and waits for its host. The host knows what the scene
//! cannot: whether the page is visible, and whether the browser will hand out
//! a usable adapter again yet. Once it asks ([`RendererHealth::request_recovery`]),
//! the scene rebuilds its renderer from a new adapter and device, and robots,
//! camera and selection carry over, since they live in the main world.
//!
//! Recovery is never automatic, because rebuilding against a browser that has
//! no adapter to give panics inside Bevy's renderer setup, which ends the
//! scene for the life of the page. Nor is an error ever ignored: drawing on
//! after a validation or out-of-memory error repeats it every frame, which
//! can strobe.

use bevy::prelude::*;
use bevy::render::error_handler::{ErrorType, RenderError, RenderErrorHandler, RenderErrorPolicy};
use bevy::render::settings::{RenderCreation, WgpuSettings};
use bevy::render::view::window::SurfaceData;

/// Why the renderer stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LossKind {
    /// The GPU device is gone: the browser destroyed it (a background tab, a
    /// driver reset, memory pressure), or the GPU itself went away.
    DeviceLost,
    OutOfMemory,
    /// The scene used the GPU in a way it rejected.
    Validation,
    Internal,
}

impl LossKind {
    fn of(ty: &ErrorType) -> Self {
        match ty {
            ErrorType::DeviceLost => Self::DeviceLost,
            ErrorType::OutOfMemory => Self::OutOfMemory,
            ErrorType::Validation => Self::Validation,
            _ => Self::Internal,
        }
    }

    /// The name a host sees.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DeviceLost => "deviceLost",
            Self::OutOfMemory => "outOfMemory",
            Self::Validation => "validation",
            Self::Internal => "internal",
        }
    }
}

/// A renderer stop, as the host hears of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RendererLoss {
    pub kind: LossKind,
    pub description: String,
}

/// Where the renderer stands, for a host to report and act on.
///
/// Only the first error of an outage is kept: one lost device is usually
/// followed by errors from work already queued against it, and those say
/// nothing new.
#[derive(Resource)]
pub struct RendererHealth {
    /// Why the renderer stopped, while it is stopped.
    lost: Option<RendererLoss>,
    /// A stop recorded and not yet taken by the host's reporting system.
    unreported: Option<RendererLoss>,
    /// The host asked for a rebuild, not yet started.
    recovery_requested: bool,
    /// A rebuild was started and has not yet produced a renderer.
    recovering: bool,
    /// The settings a rebuild creates the renderer with.
    settings: WgpuSettings,
    /// Called as soon as the renderer stops, so a host whose loop draws only
    /// on change wakes to report it rather than waiting for the next input.
    notify: Option<fn()>,
}

impl Default for RendererHealth {
    fn default() -> Self {
        Self {
            lost: None,
            unreported: None,
            recovery_requested: false,
            recovering: false,
            settings: WgpuSettings::default(),
            notify: None,
        }
    }
}

impl RendererHealth {
    /// With `notify` called whenever the renderer stops.
    pub fn notifying(notify: fn()) -> Self {
        Self {
            notify: Some(notify),
            ..default()
        }
    }

    /// Why the renderer is stopped, or `None` while it draws or rebuilds.
    pub fn lost(&self) -> Option<&RendererLoss> {
        self.lost.as_ref()
    }

    /// Whether a rebuild is under way.
    pub fn recovering(&self) -> bool {
        self.recovering
    }

    /// Takes a stop not yet reported.
    pub fn take_unreported(&mut self) -> Option<RendererLoss> {
        self.unreported.take()
    }

    /// Asks for the renderer to be rebuilt in the next frame. Changes nothing
    /// while it is not stopped. The caller must first know that the browser
    /// will give it an adapter (see the module's documentation).
    pub fn request_recovery(&mut self) {
        if self.lost.is_some() {
            self.recovery_requested = true;
        }
    }

    /// Marks a rebuild as finished: the host has seen a new renderer arrive.
    pub fn finish_recovery(&mut self) {
        self.recovering = false;
    }

    /// Records `error`, and says whether to rebuild now.
    fn record(&mut self, error: &RenderError) -> bool {
        if self.lost.is_none() {
            let loss = RendererLoss {
                kind: LossKind::of(&error.ty),
                description: error.description.clone(),
            };
            self.lost = Some(loss.clone());
            self.unreported = Some(loss);
            self.recovering = false;
            if let Some(notify) = self.notify {
                notify();
            }
        }
        if !std::mem::take(&mut self.recovery_requested) {
            return false;
        }
        self.lost = None;
        self.recovering = true;
        true
    }
}

/// Bevy calls this with every render error, and then each frame while the
/// renderer stays stopped, until it answers with something other than
/// [`RenderErrorPolicy::StopRendering`].
fn on_render_error(
    error: &RenderError,
    main_world: &mut World,
    render_world: &mut World,
) -> RenderErrorPolicy {
    let Some(mut health) = main_world.get_resource_mut::<RendererHealth>() else {
        return RenderErrorPolicy::StopRendering;
    };
    if !health.record(error) {
        return RenderErrorPolicy::StopRendering;
    }
    let settings = health.settings.clone();
    // Bevy rebuilds its device, pipelines and render assets on recovery, but
    // keeps each window's surface, which stays configured against the lost
    // device and fails every frame after. Dropped here, the surfaces are
    // created anew against the new device in the next frame.
    let windows: Vec<Entity> = render_world
        .query_filtered::<Entity, With<SurfaceData>>()
        .iter(render_world)
        .collect();
    for window in windows {
        render_world.entity_mut(window).remove::<SurfaceData>();
    }
    RenderErrorPolicy::Recover(RenderCreation::Automatic(Box::new(settings)))
}

/// Replaces Bevy's quit-on-error with [`RendererHealth`], for a host that can
/// ask for a rebuild. Bevy's render plugin only installs its own handler when
/// none is present, so this may be added before or after it. A host that
/// wants to be woken on a stop inserts its own [`RendererHealth::notifying`]
/// first.
///
/// The native test window leaves this out: with no host to ask for a
/// rebuild, a stopped renderer would only freeze its window, and quitting
/// says more.
pub struct RendererRecoveryPlugin;

impl Plugin for RendererRecoveryPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<RendererHealth>()
            .insert_resource(RenderErrorHandler(on_render_error));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error(ty: ErrorType, description: &str) -> RenderError {
        RenderError {
            ty,
            description: description.to_owned(),
            source: None,
        }
    }

    fn app() -> App {
        let mut app = App::new();
        app.add_plugins(RendererRecoveryPlugin);
        app
    }

    fn handle(app: &mut App, error: &RenderError) -> RenderErrorPolicy {
        let mut render_world = World::new();
        on_render_error(error, app.world_mut(), &mut render_world)
    }

    #[test]
    fn a_lost_device_stops_drawing_and_is_reported_once() {
        let mut app = app();
        let lost = error(ErrorType::DeviceLost, "destroyed");
        assert!(matches!(
            handle(&mut app, &lost),
            RenderErrorPolicy::StopRendering
        ));
        // Bevy polls the handler each frame while stopped.
        assert!(matches!(
            handle(&mut app, &lost),
            RenderErrorPolicy::StopRendering
        ));
        let mut health = app.world_mut().resource_mut::<RendererHealth>();
        assert_eq!(
            health.take_unreported(),
            Some(RendererLoss {
                kind: LossKind::DeviceLost,
                description: "destroyed".into(),
            })
        );
        assert_eq!(health.take_unreported(), None);
        assert_eq!(health.lost().map(|l| l.kind), Some(LossKind::DeviceLost));
    }

    #[test]
    fn only_the_first_error_of_an_outage_is_kept() {
        let mut app = app();
        handle(&mut app, &error(ErrorType::DeviceLost, "destroyed"));
        handle(&mut app, &error(ErrorType::Validation, "queued work"));
        let health = app.world().resource::<RendererHealth>();
        assert_eq!(health.lost().map(|l| l.kind), Some(LossKind::DeviceLost));
    }

    #[test]
    fn the_renderer_rebuilds_only_when_the_host_asks() {
        let mut app = app();
        let lost = error(ErrorType::DeviceLost, "destroyed");
        handle(&mut app, &lost);
        app.world_mut()
            .resource_mut::<RendererHealth>()
            .request_recovery();
        assert!(matches!(
            handle(&mut app, &lost),
            RenderErrorPolicy::Recover(_)
        ));
        let health = app.world().resource::<RendererHealth>();
        assert!(health.lost().is_none());
        assert!(health.recovering());
    }

    #[test]
    fn a_request_while_drawing_changes_nothing() {
        let mut app = app();
        app.world_mut()
            .resource_mut::<RendererHealth>()
            .request_recovery();
        // A later loss still waits for the host rather than rebuilding on a
        // request made before it.
        assert!(matches!(
            handle(&mut app, &error(ErrorType::DeviceLost, "destroyed")),
            RenderErrorPolicy::StopRendering
        ));
    }

    #[test]
    fn a_loss_during_a_rebuild_is_reported_again() {
        let mut app = app();
        let lost = error(ErrorType::DeviceLost, "destroyed");
        handle(&mut app, &lost);
        let mut health = app.world_mut().resource_mut::<RendererHealth>();
        health.take_unreported();
        health.request_recovery();
        handle(&mut app, &lost);
        handle(&mut app, &error(ErrorType::Internal, "no pipeline"));
        let mut health = app.world_mut().resource_mut::<RendererHealth>();
        assert!(!health.recovering());
        assert_eq!(
            health.take_unreported().map(|l| l.kind),
            Some(LossKind::Internal)
        );
    }

    #[test]
    fn a_stop_wakes_the_host() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static WOKEN: AtomicUsize = AtomicUsize::new(0);
        let mut app = App::new();
        app.insert_resource(RendererHealth::notifying(|| {
            WOKEN.fetch_add(1, Ordering::SeqCst);
        }))
        .add_plugins(RendererRecoveryPlugin);
        let lost = error(ErrorType::DeviceLost, "destroyed");
        handle(&mut app, &lost);
        handle(&mut app, &lost);
        assert_eq!(WOKEN.load(Ordering::SeqCst), 1);
    }
}
