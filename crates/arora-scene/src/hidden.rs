//! Pausing the whole app while its page is hidden.
//!
//! A browser can take a hidden tab's GPU away, and until the page is told,
//! some browsers throw from GPU calls the renderer makes rather than failing
//! them quietly. wgpu's browser backend unwraps several of those calls, and a
//! panic in a wasm module ends the page. So a hidden page makes no GPU calls
//! at all: no frame is extracted or drawn.
//!
//! The main world is paused with it, not only the render world. Extraction
//! reads asset events that Bevy keeps for two updates only, and prepares what
//! it extracts in the same frame's render; running the main world while
//! skipping either would drop a robot loaded behind a hidden tab. Paused
//! whole, the page's calls (a value written, a robot asked for) wait in the
//! host's queues, and the first frame after the page shows takes them up and
//! draws them.
//!
//! Startup is never paused: a scene mounted in a background tab still starts
//! and reports its renderer, and only then waits for the page.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use bevy::app::SubApp;
use bevy::ecs::schedule::ScheduleLabel;
use bevy::prelude::*;
use bevy::render::renderer::RenderAdapterInfo;
use bevy::render::RenderApp;

/// Runs a sub-app's own update schedule only while the app is not paused.
#[derive(ScheduleLabel, Clone, Debug, PartialEq, Eq, Hash)]
struct WhileShown;

/// Pauses the app's updates, extraction and rendering while `shown` says the
/// page is hidden, once `started` says the renderer has started. Added by a
/// host that can see its page; its work is done in [`Plugin::finish`], after
/// the render plugin has installed the schedules and extraction it wraps.
pub struct PauseWhileHiddenPlugin {
    /// Whether the page is showing.
    pub shown: fn() -> bool,
    /// Whether the scene has started far enough to be paused.
    pub started: fn(&World) -> bool,
}

impl PauseWhileHiddenPlugin {
    /// Paused once the renderer exists, so the scene first reports it.
    pub fn new(shown: fn() -> bool) -> Self {
        Self {
            shown,
            started: |world| world.contains_resource::<RenderAdapterInfo>(),
        }
    }
}

impl Plugin for PauseWhileHiddenPlugin {
    fn build(&self, _app: &mut App) {}

    fn finish(&self, app: &mut App) {
        let shown = self.shown;
        let started = self.started;
        // Armed after a main update that ran with the renderer present, and
        // taken up at the start of the next update, so one update is paused
        // or run whole: never its main world without its extraction.
        let armed = Arc::new(AtomicBool::new(false));
        let pausable = Arc::new(AtomicBool::new(false));
        let paused = {
            let pausable = pausable.clone();
            move || pausable.load(Ordering::Relaxed) && !shown()
        };

        let main_paused = {
            let (armed, pausable, paused) = (armed.clone(), pausable.clone(), paused.clone());
            move || {
                pausable.store(armed.load(Ordering::Relaxed), Ordering::Relaxed);
                paused()
            }
        };
        guard(app.main_mut(), main_paused, move |world| {
            if started(world) {
                armed.store(true, Ordering::Relaxed);
            }
        });
        if let Some(render) = app.get_sub_app_mut(RenderApp) {
            guard(render, paused.clone(), |_| {});
            if let Some(mut extract) = render.take_extract() {
                let paused = paused.clone();
                render.set_extract(move |main, sub| {
                    if !paused() {
                        extract(main, sub);
                    }
                });
            }
        }
    }
}

/// Replaces `sub_app`'s update schedule with one that runs it only while not
/// `paused`, calling `after` with the world after each update it runs.
fn guard(
    sub_app: &mut SubApp,
    paused: impl Fn() -> bool + Send + Sync + 'static,
    after: impl Fn(&World) + Send + Sync + 'static,
) {
    let Some(inner) = sub_app.update_schedule else {
        return;
    };
    sub_app.update_schedule = Some(WhileShown.intern());
    sub_app.add_systems(WhileShown, move |world: &mut World| {
        if paused() {
            return;
        }
        world.run_schedule(inner);
        after(world);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::ecs::schedule::InternedScheduleLabel;

    static SHOWN: AtomicBool = AtomicBool::new(true);

    #[derive(Resource, Default)]
    struct Count(u32);

    #[derive(Resource)]
    struct Started;

    #[derive(ScheduleLabel, Clone, Debug, PartialEq, Eq, Hash)]
    struct RenderUpdate;

    /// An app with a render sub-app that counts its extractions and updates,
    /// as Bevy's render plugin installs them.
    fn app() -> App {
        let mut app = App::new();
        app.init_resource::<Count>()
            .add_systems(Update, |mut count: ResMut<Count>| count.0 += 1);
        let mut render = SubApp::new();
        render.init_resource::<Count>();
        render.update_schedule = Some(RenderUpdate.intern());
        render.add_systems(RenderUpdate, |mut count: ResMut<Count>| count.0 += 1);
        render.set_extract(|main, sub| {
            // Extraction counts in the main world's terms: one per update
            // that read it.
            let seen = main.resource::<Count>().0;
            sub.insert_resource(Extracted(seen));
        });
        app.insert_sub_app(RenderApp, render);
        app.add_plugins(PauseWhileHiddenPlugin {
            shown: || SHOWN.load(Ordering::SeqCst),
            started: |world| world.contains_resource::<Started>(),
        });
        app.finish();
        app.cleanup();
        app
    }

    #[derive(Resource)]
    struct Extracted(u32);

    fn counts(app: &App) -> (u32, u32, Option<u32>) {
        let render = app.get_sub_app(RenderApp).unwrap();
        (
            app.world().resource::<Count>().0,
            render.world().resource::<Count>().0,
            render.world().get_resource::<Extracted>().map(|e| e.0),
        )
    }

    // One test, since `SHOWN` is shared by every test in the process.
    #[test]
    fn a_hidden_page_pauses_only_after_startup_and_resumes_when_shown() {
        let mut app = app();
        let main: InternedScheduleLabel = Main.intern();
        assert_ne!(app.main().update_schedule, Some(main), "guarded");

        // Hidden before the scene has started: it still starts.
        SHOWN.store(false, Ordering::SeqCst);
        app.update();
        assert_eq!(counts(&app), (1, 1, Some(1)));

        // Started: the update that sees it runs whole, and the next pauses.
        app.world_mut().insert_resource(Started);
        app.update();
        assert_eq!(counts(&app), (2, 2, Some(2)));

        // Hidden from here: nothing updates, extracts or renders.
        app.update();
        app.update();
        assert_eq!(counts(&app), (2, 2, Some(2)));

        // Shown again: everything runs from the next update.
        SHOWN.store(true, Ordering::SeqCst);
        app.update();
        assert_eq!(counts(&app), (3, 3, Some(3)));
    }
}
