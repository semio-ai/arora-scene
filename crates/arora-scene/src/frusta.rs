//! Culling against the view a camera actually renders.
//!
//! A camera framed onto an active area renders through a [`SubCameraView`]:
//! Bevy's `camera_system` builds the camera's `clip_from_view` for that sub
//! view, and that is the matrix the frame is drawn with. Bevy's
//! `update_frusta`, though, builds the camera's [`Frustum`] from the bare
//! [`Projection`], which knows nothing of a sub view. The two disagree
//! wherever the active area does not fill the viewport. With a toolbar over
//! the top of the canvas, for one, the rendered view reaches up over the
//! toolbar's strip while the culling frustum stops at the area's edge, so a
//! mesh whose bounds lie wholly in that strip is culled though it is in plain
//! sight. Beside a side panel the same happens along the far edge.
//!
//! So a framed camera's frustum is rebuilt here from the matrix it renders
//! with, after Bevy writes its own and before visibility is checked. A camera
//! with no sub view keeps the frustum Bevy builds, which already matches its
//! render.
//! Culling stays on: the frustum is corrected, not widened, so a mesh outside
//! the rendered view is still culled.

use bevy::camera::primitives::Frustum;
use bevy::camera::visibility::VisibilitySystems;
use bevy::camera::{CameraUpdateSystems, SubCameraView};
use bevy::prelude::*;
use bevy::shape::ViewFrustum;

/// Keeps each framed camera's culling frustum on the view it renders
/// ([module docs](self)).
pub struct FramedFrustumPlugin;

impl Plugin for FramedFrustumPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(
            PostUpdate,
            frame_frusta
                // After Bevy's frustum, which this replaces, and after the
                // camera's matrix is computed for this frame's sub view.
                .after(VisibilitySystems::UpdateFrusta)
                .after(CameraUpdateSystems)
                .before(VisibilitySystems::CheckVisibility),
        );
    }
}

/// A camera whose rendered view may have moved since the last frame.
type FramingChanged = Or<(
    Changed<Camera>,
    Changed<GlobalTransform>,
    Changed<Projection>,
)>;

/// Rebuilds the frustum of each camera rendering a [`SubCameraView`] from the
/// camera's own `clip_from_view`, whenever anything it depends on changed.
/// `update_frusta` rewrites the frustum when the transform or projection
/// changes, which this also follows; a sub view eased to a new area changes
/// only the [`Camera`], which this follows and Bevy does not.
///
/// A camera whose sub view was just taken away gets Bevy's frustum back in the
/// same frame: Bevy only rebuilds it on the projection change `camera_system`
/// makes, and does not order its own rebuild after that.
fn frame_frusta(
    mut cameras: Query<(&Camera, &GlobalTransform, &Projection, &mut Frustum), FramingChanged>,
) {
    for (camera, transform, projection, mut frustum) in &mut cameras {
        *frustum = match camera.sub_camera_view {
            Some(sub_view) if renders_sub_view(camera, &sub_view) => {
                rendered_frustum(camera, transform, projection)
            }
            _ => projection.compute_frustum(transform),
        };
    }
}

/// Whether the camera's matrix has been computed for this sub view.
/// `camera_system` computes it only once the viewport has a size, and until
/// then `clip_from_view` holds whatever it held before, which may not be this
/// view's at all; the bare projection is the better guess meanwhile.
fn renders_sub_view(camera: &Camera, sub_view: &SubCameraView) -> bool {
    let has_size = camera
        .logical_viewport_size()
        .is_some_and(|size| size.x > 0.0 && size.y > 0.0);
    has_size
        && sub_view.full_size.x > 0
        && sub_view.full_size.y > 0
        && camera.computed.old_sub_camera_view == Some(*sub_view)
}

/// The frustum of the view the camera renders, built as Bevy builds one from
/// a projection, with the camera's computed matrix in the projection's place.
fn rendered_frustum(
    camera: &Camera,
    transform: &GlobalTransform,
    projection: &Projection,
) -> Frustum {
    let clip_from_world = camera.clip_from_view() * transform.affine().inverse();
    Frustum(ViewFrustum::from_clip_from_world_custom_far(
        &clip_from_world,
        &transform.translation(),
        &transform.back(),
        projection.far(),
    ))
}

#[cfg(test)]
mod tests {
    use bevy::camera::primitives::Aabb;
    use bevy::camera::{CameraProjection, ComputedCameraValues, RenderTargetInfo};
    use bevy::math::{Affine3A, Vec3A};

    use super::*;

    /// A canvas the size of a laptop's, with Studio's toolbar over its top
    /// 64 pixels, so the active area is everything below it.
    const VIEWPORT: UVec2 = UVec2::new(1280, 800);
    const TOOLBAR: f32 = 64.0;

    fn perspective() -> PerspectiveProjection {
        PerspectiveProjection {
            aspect_ratio: VIEWPORT.x as f32 / VIEWPORT.y as f32,
            ..default()
        }
    }

    /// The camera as `camera_system` leaves it once framed onto `area`.
    fn framed_camera(area: Rect) -> (Camera, Projection) {
        let sub_view = arora_visuals::active_area::framing(area, VIEWPORT.as_vec2());
        let lens = perspective();
        let camera = Camera {
            sub_camera_view: Some(sub_view),
            computed: ComputedCameraValues {
                clip_from_view: lens.get_clip_from_view_for_sub(&sub_view),
                old_sub_camera_view: Some(sub_view),
                target_info: Some(RenderTargetInfo {
                    physical_size: VIEWPORT,
                    scale_factor: 1.0,
                }),
                ..default()
            },
            ..default()
        };
        (camera, Projection::Perspective(lens))
    }

    /// A small box drawn at `pixel` (logical, from the viewport's top-left)
    /// five metres in front of the camera, through the matrix it renders with.
    fn box_at(camera: &Camera, pixel: Vec2) -> Aabb {
        let ndc = Vec2::new(
            pixel.x / VIEWPORT.x as f32 * 2.0 - 1.0,
            1.0 - pixel.y / VIEWPORT.y as f32 * 2.0,
        );
        // Bevy's perspective is reversed and infinite: depth is near / distance.
        let depth = perspective().near / 5.0;
        let view = camera
            .clip_from_view()
            .inverse()
            .project_point3(ndc.extend(depth));
        Aabb {
            center: view.into(),
            half_extents: Vec3A::splat(0.01),
        }
    }

    fn app_with(camera: Camera, projection: Projection, framed: bool) -> (App, Entity) {
        let mut app = App::new();
        app.add_systems(
            PostUpdate,
            bevy::camera::visibility::update_frusta.in_set(VisibilitySystems::UpdateFrusta),
        );
        if framed {
            app.add_plugins(FramedFrustumPlugin);
        }
        let entity = app
            .world_mut()
            .spawn((
                camera,
                projection,
                GlobalTransform::IDENTITY,
                Frustum::default(),
            ))
            .id();
        app.update();
        (app, entity)
    }

    fn sees(app: &App, camera: Entity, aabb: &Aabb) -> bool {
        app.world().get::<Frustum>(camera).unwrap().intersects_obb(
            aabb,
            &Affine3A::IDENTITY,
            true,
            false,
        )
    }

    /// A mesh drawn in the strip under the toolbar is on screen, so the
    /// camera's frustum keeps it, though Bevy's frustum alone, built from the
    /// projection without the sub view, culls it. That gap is what hid a
    /// robot's upper arm framed near the top of Studio's canvas.
    #[test]
    fn a_framed_camera_keeps_what_it_draws_under_a_toolbar() {
        let area = Rect::new(0.0, TOOLBAR, VIEWPORT.x as f32, VIEWPORT.y as f32);
        let (camera, projection) = framed_camera(area);
        let under_toolbar = box_at(&camera, Vec2::new(640.0, TOOLBAR / 2.0));

        let (bevy_only, entity) = app_with(camera.clone(), projection.clone(), false);
        assert!(
            !sees(&bevy_only, entity, &under_toolbar),
            "Bevy's own frustum ignores the sub view; if it now keeps this box, \
             the correction here may no longer be needed"
        );

        let (framed, entity) = app_with(camera, projection, true);
        assert!(sees(&framed, entity, &under_toolbar));
    }

    /// Beside a side panel the rendered view reaches past the area on the far
    /// side, and a mesh drawn there is kept too.
    #[test]
    fn a_framed_camera_keeps_what_it_draws_beside_a_panel() {
        let area = Rect::new(0.0, 0.0, 900.0, VIEWPORT.y as f32);
        let (camera, projection) = framed_camera(area);
        let past_area = box_at(&camera, Vec2::new(1240.0, 400.0));

        let (framed, entity) = app_with(camera, projection, true);
        assert!(sees(&framed, entity, &past_area));
    }

    /// The frustum is corrected, not opened up: a mesh just off any edge of
    /// the rendered view is still culled.
    #[test]
    fn a_framed_camera_still_culls_what_it_does_not_draw() {
        let area = Rect::new(0.0, TOOLBAR, VIEWPORT.x as f32, VIEWPORT.y as f32);
        let (camera, projection) = framed_camera(area);
        let (framed, entity) = app_with(camera.clone(), projection, true);
        let (w, h) = (VIEWPORT.x as f32, VIEWPORT.y as f32);
        for off in [
            Vec2::new(w / 2.0, -20.0),
            Vec2::new(w / 2.0, h + 20.0),
            Vec2::new(-20.0, h / 2.0),
            Vec2::new(w + 20.0, h / 2.0),
        ] {
            assert!(!sees(&framed, entity, &box_at(&camera, off)), "kept {off}");
        }
    }

    /// A camera with no sub view keeps the frustum Bevy built for it.
    #[test]
    fn an_unframed_camera_keeps_bevys_frustum() {
        let lens = perspective();
        let camera = Camera {
            computed: ComputedCameraValues {
                // Not the projection's matrix, so a frustum rebuilt from it
                // would show.
                clip_from_view: Mat4::ZERO,
                target_info: Some(RenderTargetInfo {
                    physical_size: VIEWPORT,
                    scale_factor: 1.0,
                }),
                ..default()
            },
            ..default()
        };
        let projection = Projection::Perspective(lens.clone());
        let (framed, entity) = app_with(camera, projection, true);
        let bevys = lens.compute_frustum(&GlobalTransform::IDENTITY);
        let ours = framed.world().get::<Frustum>(entity).unwrap();
        assert_eq!(ours.half_spaces, bevys.half_spaces);
    }

    /// Taking the active area away hands the camera back the frustum of its
    /// whole view in the same frame, though nothing Bevy watches for its own
    /// rebuild has changed by then.
    #[test]
    fn a_camera_unframed_gets_bevys_frustum_back() {
        let area = Rect::new(0.0, TOOLBAR, VIEWPORT.x as f32, VIEWPORT.y as f32);
        let (camera, projection) = framed_camera(area);
        let (mut app, entity) = app_with(camera, projection, true);

        let lens = perspective();
        let mut camera = app.world_mut().get_mut::<Camera>(entity).unwrap();
        camera.sub_camera_view = None;
        camera.computed.old_sub_camera_view = None;
        camera.computed.clip_from_view = lens.get_clip_from_view();
        app.update();

        let bevys = lens.compute_frustum(&GlobalTransform::IDENTITY);
        let ours = app.world().get::<Frustum>(entity).unwrap();
        assert_eq!(ours.half_spaces, bevys.half_spaces);
    }
}
