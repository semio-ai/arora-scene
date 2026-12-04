//! The aurora: curtains of light high over the night sky.
//!
//! **Geometry, not backdrop.** Each curtain is a ribbon of mesh hanging in the
//! world, so it shifts against the stars as the camera moves, as something at
//! a real height does. It is an augment to the sky rather than part of it: it
//! shows over the sky environment under a dark theme, and nowhere else.
//!
//! The curtains run nearly overhead, side by side along the direction the
//! scene opens looking in, from the horizon behind to the horizon ahead. Seen
//! from the default view they recede down the line toward the hills.
//!
//! The ribbons sway mostly side to side, with a little rise and fall. That
//! motion is the vertex shader's, from the view's time (or a held time) and
//! the curtain's shape in its material: the mesh is only a strip of `uv`s,
//! uploaded once, so a swaying curtain costs the CPU nothing per frame. Each
//! curtain's bounds cover everywhere its sway can carry it, and the engine
//! is told not to remeasure them, so its own frustum culling decides what is
//! in view. Their light comes from `aurora.wesl` too, drawn additively.
//!
//! **Shown once it is built, by a fade.** The aurora is decoration, so a
//! host's view of the robots never waits for it, and its pipeline is not
//! built with theirs. Once every robot is drawn and nothing is moving the
//! view — no glide, gesture or held button — the curtains are drawn for a
//! few frames unculled at no brightness ([`AuroraShow`]), which builds the
//! pipeline without changing a pixel: a curtain adds its light, and adds
//! none at nought. Then they fade up over [`FADE_SECONDS`]. Until then they
//! stay hidden wherever the camera looks, so a drag that tilts toward them
//! never meets the build. Whenever the night sky returns they fade up again
//! rather than appear at once.
//!
//! [`Aurora`] holds what is tuned by eye; the tuning panel moves it.

use bevy::asset::{embedded_asset, embedded_path, AssetPath, RenderAssetUsages};
use bevy::camera::primitives::Aabb;
use bevy::camera::visibility::{NoAutoAabb, NoFrustumCulling};
use bevy::camera_controller::pan_orbit_camera::prelude::PanOrbitCamera;
use bevy::light::{NotShadowCaster, NotShadowReceiver};
use bevy::mesh::{Indices, MeshVertexBufferLayoutRef, PrimitiveTopology};
use bevy::pbr::{Material, MaterialPipeline, MaterialPipelineKey, MaterialPlugin};
use bevy::prelude::*;
use bevy::render::render_resource::{
    AsBindGroup, RenderPipelineDescriptor, ShaderType, SpecializedMeshPipelineError,
};
use bevy::shader::ShaderRef;

use crate::ready::Drawing;
use crate::stage::{Environment, Stage, StageMesh, Theme};
use crate::{Glide, OrbitCamera, SceneOptions};

/// How long the curtains take to fade up once their pipeline is built.
pub const FADE_SECONDS: f32 = 0.8;

/// Frames the curtains are drawn unseen to build their pipeline. As for the
/// outline's preparing: a browser builds a pipeline in the first frame that
/// draws with it, a material attached that frame can push it to the next,
/// and the third is margin.
const WARM_FRAMES: u32 = 3;

/// Where the aurora is in being shown under the night sky.
#[derive(Resource, Clone, Copy, Debug, Default, PartialEq)]
pub enum AuroraShow {
    /// Hidden: its pipeline is not built, or the sky is not a night sky.
    #[default]
    Hidden,
    /// Drawn unculled at no brightness, for this many more frames.
    Warming(u32),
    /// Fading up, this many seconds in.
    Fading(f32),
    /// Shown whole.
    Shown,
}

impl AuroraShow {
    /// How much of its brightness the aurora shows.
    pub fn level(&self) -> f32 {
        match self {
            Self::Hidden | Self::Warming(_) => 0.0,
            Self::Fading(elapsed) => {
                let t = (elapsed / FADE_SECONDS).clamp(0.0, 1.0);
                t * t * (3.0 - 2.0 * t)
            }
            Self::Shown => 1.0,
        }
    }

    /// Whether the curtains are drawn at all.
    fn drawn(&self) -> bool {
        !matches!(self, Self::Hidden)
    }

    /// Whether another frame is owed to finish warming or fading.
    pub fn changing(&self) -> bool {
        matches!(self, Self::Warming(_) | Self::Fading(_))
    }
}

/// What is tuned by eye.
#[derive(Resource, Clone, Copy, Debug, PartialEq)]
pub struct Aurora {
    /// How bright the curtains are at their strongest.
    pub brightness: f32,
    /// How far the ribbons wave, in metres.
    pub wave: f32,
    /// How fast they wave, in cycles a second.
    pub speed: f32,
    /// How high the curtains' lower edges hang, in metres.
    pub altitude: f32,
    /// How far a curtain fades where it is seen edge-on, from not at all to
    /// fully. A sheet with no thickness, drawn additively, piles up where it
    /// turns edge-on and then stops dead, which reads as a hard line; a real
    /// curtain's brightness falls away there over its thickness.
    pub edge_fade: f32,
    /// The curtains' colours, as a gradient through all three.
    ///
    /// Where on the gradient a point falls is set by a field of noise laid
    /// over the sky and slowly changing, not by where the point is on its
    /// curtain. That keeps colour a channel of its own, apart from the
    /// brightness: each curtain crosses its own stretch of the field, so no
    /// two are coloured alike and none is banded the same way along its
    /// height.
    pub colours: [Color; 3],
    /// How wide a patch of one colour is, in metres.
    pub colour_scale: f32,
    /// How fast the colours change, in changes a second.
    pub colour_speed: f32,
    /// How far up the gradient a curtain's colour leans toward its top, from
    /// not at all to a whole colour's worth, as a real curtain turns from
    /// green below to red above.
    pub colour_lift: f32,
}

impl Default for Aurora {
    fn default() -> Self {
        Self {
            brightness: 0.31,
            wave: 60.0,
            speed: 0.001,
            altitude: 400.0,
            edge_fade: 1.0,
            colour_scale: 2000.0,
            colour_speed: 0.175,
            colour_lift: 0.15,
            colours: [
                Color::srgb_u8(0x14, 0xe8, 0x1e),
                Color::srgb_u8(0xd0, 0x2a, 0x5c),
                Color::srgb_u8(0xb0, 0x30, 0x90),
            ],
        }
    }
}

/// One curtain's place in the sky and share of the aurora's brightness.
struct Curtain {
    /// How far to the right of overhead it runs, in metres; negative is left.
    offset: f32,
    /// Where it starts and ends along the line it runs, in metres ahead of the
    /// camera's starting point; negative is behind.
    from: f32,
    to: f32,
    /// How much higher than [`Aurora::altitude`] its lower edge hangs, in
    /// metres.
    lift: f32,
    /// How tall it is, in metres.
    height: f32,
    /// How far its line bends to either side, in metres. A curtain seen from
    /// beneath reads by its bright lower edge, and that edge sweeps across the
    /// sky in long curves, not straight lines.
    bend: f32,
    /// How many half-turns of bend it makes along its length.
    bends: f32,
    /// Its own offset in the wave, so the curtains do not move in step.
    phase: f32,
    /// Its share of the brightness.
    weight: f32,
}

fn shapes() -> [Curtain; 5] {
    [
        Curtain {
            offset: -1100.0,
            from: -3000.0,
            to: 4500.0,
            lift: 60.0,
            height: 750.0,
            bend: 300.0,
            bends: 1.4,
            phase: 0.0,
            weight: 0.7,
        },
        Curtain {
            offset: -520.0,
            from: -3500.0,
            to: 5000.0,
            lift: 0.0,
            height: 900.0,
            bend: 420.0,
            bends: 2.2,
            phase: 2.1,
            weight: 1.0,
        },
        Curtain {
            offset: 40.0,
            from: -2500.0,
            to: 4200.0,
            lift: 90.0,
            height: 680.0,
            bend: 280.0,
            bends: 1.1,
            phase: 4.0,
            weight: 0.8,
        },
        Curtain {
            offset: 600.0,
            from: -3200.0,
            to: 4800.0,
            lift: 30.0,
            height: 820.0,
            bend: 380.0,
            bends: 1.9,
            phase: 5.3,
            weight: 0.9,
        },
        Curtain {
            offset: 1180.0,
            from: -2800.0,
            to: 3800.0,
            lift: 140.0,
            height: 720.0,
            bend: 320.0,
            bends: 1.6,
            phase: 1.2,
            weight: 0.6,
        },
    ]
}

/// Segments along each ribbon: enough that the waving reads as a curve over
/// several kilometres.
const SEGMENTS: usize = 240;

#[derive(ShaderType, Clone, Debug, Default, PartialEq)]
pub struct AuroraUniform {
    pub colours: [Vec4; 3],
    pub brightness: f32,
    pub edge_fade: f32,
    pub colour_scale: f32,
    pub colour_speed: f32,
    pub colour_lift: f32,
    /// Negative follows the view's clock; otherwise holds this time in seconds.
    pub time: f32,
    pub _padding: Vec3,
    /// The curtain's [`Curtain::offset`], `from`, `to` and `lift`.
    pub place: Vec4,
    /// Its `height`, `bend`, `bends` and `phase`.
    pub form: Vec4,
    /// [`Aurora::wave`], `speed` and `altitude`, and nought.
    pub motion: Vec4,
    /// The way the curtains run, and the way they are spaced; see [`ahead`].
    pub forward: Vec4,
    pub right: Vec4,
}

/// A curtain's material; see `aurora.wesl`.
#[derive(Asset, TypePath, AsBindGroup, Clone, Debug, Default)]
pub struct AuroraMaterial {
    #[uniform(0)]
    pub aurora: AuroraUniform,
}

impl Material for AuroraMaterial {
    fn vertex_shader() -> ShaderRef {
        ShaderRef::Path(
            AssetPath::from_path_buf(embedded_path!("aurora.wesl")).with_source("embedded"),
        )
    }

    fn fragment_shader() -> ShaderRef {
        ShaderRef::Path(
            AssetPath::from_path_buf(embedded_path!("aurora.wesl")).with_source("embedded"),
        )
    }

    fn alpha_mode(&self) -> AlphaMode {
        AlphaMode::Add
    }

    /// Both faces: the camera can stand on either side of a curtain.
    fn specialize(
        _pipeline: &MaterialPipeline,
        descriptor: &mut RenderPipelineDescriptor,
        _layout: &MeshVertexBufferLayoutRef,
        _key: MaterialPipelineKey<Self>,
    ) -> Result<(), SpecializedMeshPipelineError> {
        descriptor.primitive.cull_mode = None;
        Ok(())
    }
}

/// A curtain, by its index in [`shapes`].
#[derive(Component)]
#[cfg_attr(test, derive(Default))]
pub(crate) struct AuroraCurtain {
    index: usize,
}

/// The box a curtain can reach anywhere in its sway, with the aurora as tuned
/// and the scene opening the way it does.
///
/// Taken from the bounds of every term in [`wave`] rather than from the
/// ribbon as it stands, so it holds for the whole run without being
/// remeasured: the box a mesh is given once is otherwise the box it was
/// spawned with.
fn reach(shape: &Curtain, aurora: &Aurora, opts: &SceneOptions) -> Aabb {
    let (forward, right) = ahead(opts);
    // Side to side: the bend, and the two waves at full stretch together.
    let side = shape.bend.abs() + 1.5 * aurora.wave.abs();
    let rise = 0.2 * aurora.wave.abs();
    let low = aurora.altitude + shape.lift - rise;
    let high = aurora.altitude + shape.lift + rise + shape.height;
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    for along in [shape.from, shape.to] {
        for across in [shape.offset - side, shape.offset + side] {
            for up in [low, high] {
                let corner = forward * along + right * across + Vec3::Y * up;
                min = min.min(corner);
                max = max.max(corner);
            }
        }
    }
    Aabb::from_min_max(min, max)
}

pub struct AuroraPlugin;

impl Plugin for AuroraPlugin {
    fn build(&self, app: &mut App) {
        embedded_asset!(app, "aurora.wesl");
        app.add_plugins(MaterialPlugin::<AuroraMaterial>::default())
            .init_resource::<Aurora>()
            .init_resource::<AuroraShow>()
            .add_systems(Startup, hang_curtains)
            .add_systems(
                Update,
                (
                    (advance_show, show_at_night).chain(),
                    tint.run_if(
                        resource_changed::<Aurora>
                            .or_eager(resource_changed::<Stage>)
                            .or_eager(resource_changed::<SceneOptions>)
                            .or_eager(resource_changed::<AuroraShow>),
                    ),
                    bound.run_if(resource_changed::<Aurora>),
                ),
            );
    }
}

/// The direction straight ahead in the default view, on the ground plane, and
/// the one to its right: the curtains run along the first and are spaced
/// along the second.
fn ahead(opts: &SceneOptions) -> (Vec3, Vec3) {
    let forward = (Quat::from_rotation_y(opts.angle) * Vec3::NEG_Z)
        .with_y(0.0)
        .normalize_or(Vec3::NEG_Z);
    (forward, forward.cross(Vec3::Y))
}

fn hang_curtains(
    mut commands: Commands,
    aurora: Res<Aurora>,
    opts: Res<SceneOptions>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<AuroraMaterial>>,
) {
    for (index, shape) in shapes().iter().enumerate() {
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::RENDER_WORLD,
        );
        let columns = SEGMENTS + 1;
        let mut uvs = Vec::with_capacity(columns * 2);
        for i in 0..columns {
            let along = i as f32 / SEGMENTS as f32;
            uvs.push([along, 0.0]);
            uvs.push([along, 1.0]);
        }
        let mut indices = Vec::with_capacity(SEGMENTS * 6);
        for i in 0..SEGMENTS as u32 {
            let (low, high) = (i * 2, i * 2 + 1);
            let (next_low, next_high) = (low + 2, high + 2);
            indices.extend([low, next_low, high, high, next_low, next_high]);
        }
        // Placed by the vertex shader from `uv`; the positions and normals
        // are only there for the vertex layout the material pipeline expects.
        mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0f32; 3]; columns * 2]);
        mesh.insert_attribute(
            Mesh::ATTRIBUTE_NORMAL,
            vec![[0.0f32, 1.0, 0.0]; columns * 2],
        );
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
        mesh.insert_indices(Indices::U32(indices));

        commands.spawn((
            Mesh3d(meshes.add(mesh)),
            MeshMaterial3d(materials.add(AuroraMaterial::default())),
            Transform::IDENTITY,
            Visibility::Hidden,
            // Given rather than measured: measured, they would be the empty
            // ribbon's, a point at the origin, and a curtain would draw only
            // while the origin is in view. `NoAutoAabb` keeps Bevy from
            // remeasuring them, which it otherwise does on a mesh's first
            // frame.
            reach(shape, &aurora, &opts),
            NoAutoAabb,
            NotShadowCaster,
            NotShadowReceiver,
            StageMesh,
            AuroraCurtain { index },
        ));
    }
}

/// Whether the sky is one the aurora hangs in.
pub(crate) fn is_night(stage: &Stage) -> bool {
    matches!(stage.environment, Environment::Sky | Environment::StillSky)
        && stage.theme == Theme::Dark
}

/// Moves the aurora along being shown: hidden until every robot is drawn and
/// nothing moves the view, then warmed unseen, then faded up; hidden again
/// whenever the sky is not a night sky.
#[allow(clippy::too_many_arguments)]
fn advance_show(
    stage: Res<Stage>,
    time: Res<Time>,
    buttons: Option<Res<ButtonInput<MouseButton>>>,
    drawing: Query<(), With<Drawing>>,
    cameras: Query<(Has<Glide>, Option<&PanOrbitCamera>), With<OrbitCamera>>,
    mut show: ResMut<AuroraShow>,
) {
    let next = match *show {
        // Hidden afresh, so a night sky's return builds (a no-op once built)
        // and fades up again rather than showing at once.
        _ if !is_night(&stage) => AuroraShow::Hidden,
        AuroraShow::Hidden => {
            // The build lands in a frame of its own, so not one a person is
            // moving the view in, nor one a robot is still drawing in.
            let pressed = buttons.is_some_and(|b| b.get_pressed().next().is_some());
            let moving = cameras.iter().any(|(gliding, controller)| {
                gliding || controller.is_some_and(|c| c.current_motion.is_moving())
            });
            if drawing.is_empty() && !pressed && !moving {
                AuroraShow::Warming(WARM_FRAMES)
            } else {
                AuroraShow::Hidden
            }
        }
        AuroraShow::Warming(left) if left > 1 => AuroraShow::Warming(left - 1),
        AuroraShow::Warming(_) => AuroraShow::Fading(0.0),
        AuroraShow::Fading(elapsed) => {
            let elapsed = elapsed + time.delta_secs();
            if elapsed >= FADE_SECONDS {
                AuroraShow::Shown
            } else {
                AuroraShow::Fading(elapsed)
            }
        }
        AuroraShow::Shown => AuroraShow::Shown,
    };
    show.set_if_neq(next);
}

/// Draws the curtains only while the aurora is warming, fading or shown,
/// and unculled only while warming, so its pipeline is built wherever the
/// camera looks.
fn show_at_night(
    show: Res<AuroraShow>,
    mut curtains: Query<(Entity, &mut Visibility, Has<NoFrustumCulling>), With<AuroraCurtain>>,
    mut commands: Commands,
) {
    if !show.is_changed() {
        return;
    }
    let warming = matches!(*show, AuroraShow::Warming(_));
    for (curtain, mut visibility, unculled) in &mut curtains {
        visibility.set_if_neq(if show.drawn() {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
        if warming && !unculled {
            commands.entity(curtain).insert(NoFrustumCulling);
        } else if !warming && unculled {
            commands.entity(curtain).remove::<NoFrustumCulling>();
        }
    }
}

/// Gives each curtain its colours, its share of the brightness, and the shape
/// and motion the vertex shader sways it by.
fn tint(
    stage: Res<Stage>,
    aurora: Res<Aurora>,
    show: Res<AuroraShow>,
    opts: Res<SceneOptions>,
    curtains: Query<(&AuroraCurtain, &MeshMaterial3d<AuroraMaterial>)>,
    mut materials: ResMut<Assets<AuroraMaterial>>,
) {
    let shapes = shapes();
    let (forward, right) = ahead(&opts);
    for (curtain, handle) in &curtains {
        let shape = &shapes[curtain.index];
        if let Some(mut material) = materials.get_mut(&handle.0) {
            material.aurora = AuroraUniform {
                colours: aurora
                    .colours
                    .map(|colour| LinearRgba::from(colour).to_vec4()),
                brightness: aurora.brightness * shape.weight * show.level(),
                edge_fade: aurora.edge_fade,
                colour_scale: aurora.colour_scale,
                colour_speed: aurora.colour_speed,
                colour_lift: aurora.colour_lift,
                time: if stage.environment == Environment::StillSky
                    || opts.detail == crate::Detail::Reduced
                {
                    0.0
                } else {
                    -1.0
                },
                place: Vec4::new(shape.offset, shape.from, shape.to, shape.lift),
                form: Vec4::new(shape.height, shape.bend, shape.bends, shape.phase),
                motion: Vec4::new(aurora.wave, aurora.speed, aurora.altitude, 0.0),
                forward: forward.extend(0.0),
                right: right.extend(0.0),
                ..default()
            };
        }
    }
}

/// Keeps each curtain's bounds over its whole sway when the aurora is
/// retuned: a wider wave or a higher altitude moves where it can reach.
fn bound(
    aurora: Res<Aurora>,
    opts: Res<SceneOptions>,
    mut curtains: Query<(&AuroraCurtain, &mut Aabb)>,
) {
    let shapes = shapes();
    for (curtain, mut aabb) in &mut curtains {
        *aabb = reach(&shapes[curtain.index], &aurora, &opts);
    }
}

#[cfg(test)]
mod tests {
    use bevy::ecs::system::RunSystemOnce;

    use super::*;

    fn world() -> (World, Vec<Entity>) {
        let mut world = World::new();
        world.insert_resource(SceneOptions::default());
        world.insert_resource(Aurora::default());
        world.insert_resource(Stage {
            environment: Environment::Sky,
            theme: Theme::Dark,
            lighting: default(),
        });
        world.init_resource::<Assets<AuroraMaterial>>();
        world.init_resource::<Time>();
        world.init_resource::<AuroraShow>();
        let curtains = (0..shapes().len())
            .map(|index| {
                let material = world
                    .resource_mut::<Assets<AuroraMaterial>>()
                    .add(AuroraMaterial::default());
                world
                    .spawn((
                        AuroraCurtain { index },
                        MeshMaterial3d(material),
                        Visibility::Hidden,
                    ))
                    .id()
            })
            .collect();
        (world, curtains)
    }

    /// One frame of the aurora being shown.
    fn step(world: &mut World) {
        world.run_system_once(advance_show).unwrap();
        world.run_system_once(show_at_night).unwrap();
    }

    fn drawn(world: &World, curtains: &[Entity]) -> bool {
        curtains
            .iter()
            .all(|entity| world.get::<Visibility>(*entity) == Some(&Visibility::Inherited))
    }

    fn unculled(world: &World, curtains: &[Entity]) -> bool {
        curtains
            .iter()
            .all(|entity| world.get::<NoFrustumCulling>(*entity).is_some())
    }

    fn brightness(world: &World, curtains: &[Entity]) -> f32 {
        uniforms(world, curtains)
            .iter()
            .map(|uniform| uniform.brightness)
            .sum()
    }

    fn elapse(world: &mut World, seconds: f32) {
        world
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_secs_f32(seconds));
    }

    /// The aurora waits, hidden, while a robot draws or the view moves, so its
    /// pipeline is built in neither the frames a host waits on nor a drag;
    /// then it is drawn unseen and unculled to build it, and fades up.
    #[test]
    fn the_aurora_is_built_unseen_after_the_robots_and_then_fades_up() {
        let (mut world, curtains) = world();
        let robot = world.spawn(Drawing).id();
        step(&mut world);
        assert_eq!(*world.resource::<AuroraShow>(), AuroraShow::Hidden);
        assert!(!drawn(&world, &curtains), "a robot is still drawing");

        world.despawn(robot);
        let mut buttons = ButtonInput::<MouseButton>::default();
        buttons.press(MouseButton::Left);
        world.insert_resource(buttons);
        step(&mut world);
        assert!(!drawn(&world, &curtains), "a button is held");

        world
            .resource_mut::<ButtonInput<MouseButton>>()
            .release_all();
        step(&mut world);
        world.run_system_once(tint).unwrap();
        assert!(drawn(&world, &curtains) && unculled(&world, &curtains));
        assert_eq!(brightness(&world, &curtains), 0.0, "drawn without light");

        for _ in 0..WARM_FRAMES {
            step(&mut world);
        }
        assert_eq!(*world.resource::<AuroraShow>(), AuroraShow::Fading(0.0));
        assert!(!unculled(&world, &curtains), "culled again once built");

        elapse(&mut world, FADE_SECONDS / 2.0);
        step(&mut world);
        world.run_system_once(tint).unwrap();
        let half = brightness(&world, &curtains);
        elapse(&mut world, FADE_SECONDS);
        step(&mut world);
        world.run_system_once(tint).unwrap();
        let whole = brightness(&world, &curtains);
        assert!(0.0 < half && half < whole, "fades, {half} of {whole}");
        assert_eq!(*world.resource::<AuroraShow>(), AuroraShow::Shown);
    }

    /// Hidden by a light theme and shown again, it fades up rather than
    /// appearing at once.
    #[test]
    fn the_aurora_fades_up_again_when_the_night_sky_returns() {
        let (mut world, curtains) = world();
        world.insert_resource(AuroraShow::Shown);
        world.resource_mut::<Stage>().theme = Theme::Light;
        step(&mut world);
        assert!(!drawn(&world, &curtains));
        world.resource_mut::<Stage>().theme = Theme::Dark;
        step(&mut world);
        assert_eq!(
            *world.resource::<AuroraShow>(),
            AuroraShow::Warming(WARM_FRAMES)
        );
    }

    fn uniforms(world: &World, curtains: &[Entity]) -> Vec<AuroraUniform> {
        curtains
            .iter()
            .map(|entity| {
                let handle = world
                    .get::<MeshMaterial3d<AuroraMaterial>>(*entity)
                    .unwrap();
                world
                    .resource::<Assets<AuroraMaterial>>()
                    .get(&handle.0)
                    .unwrap()
                    .aurora
                    .clone()
            })
            .collect()
    }

    #[test]
    fn reduced_sky_keeps_curtains_and_reuses_the_still_sky_time() {
        let (mut world, curtains) = world();
        world.resource_mut::<Stage>().environment = Environment::StillSky;
        step(&mut world);
        world.run_system_once(tint).unwrap();
        let still = uniforms(&world, &curtains);

        world.resource_mut::<Stage>().environment = Environment::Sky;
        world.resource_mut::<SceneOptions>().detail = crate::Detail::Reduced;
        for _ in 0..3 {
            step(&mut world);
            world.run_system_once(tint).unwrap();
            assert_eq!(
                uniforms(&world, &curtains),
                still,
                "same visible sky, held clock"
            );
            assert!(curtains.iter().all(|entity| {
                world.get::<Visibility>(*entity) == Some(&Visibility::Inherited)
            }));
        }
        world.resource_mut::<SceneOptions>().detail = crate::Detail::Full;
        world.run_system_once(tint).unwrap();
        assert!(uniforms(&world, &curtains)
            .iter()
            .all(|uniform| uniform.time < 0.0));
    }

    #[test]
    fn still_sky_keeps_the_same_curtains_with_only_the_time_held() {
        let (mut world, curtains) = world();
        step(&mut world);
        world.run_system_once(tint).unwrap();
        let animated = uniforms(&world, &curtains);
        assert!(animated.iter().all(|uniform| uniform.time < 0.0));
        assert!(curtains
            .iter()
            .all(|entity| { world.get::<Visibility>(*entity) == Some(&Visibility::Inherited) }));

        world.resource_mut::<Stage>().environment = Environment::StillSky;
        step(&mut world);
        world.run_system_once(tint).unwrap();
        let held = uniforms(&world, &curtains);
        for (mut moving, fixed) in animated.into_iter().zip(&held) {
            assert_eq!(fixed.time, 0.0);
            moving.time = fixed.time;
            assert_eq!(&moving, fixed, "only the clock changes");
        }
        assert!(curtains
            .iter()
            .all(|entity| { world.get::<Visibility>(*entity) == Some(&Visibility::Inherited) }));
        world.run_system_once(tint).unwrap();
        assert_eq!(uniforms(&world, &curtains), held, "held across updates");

        world.resource_mut::<Stage>().environment = Environment::Sky;
        world.run_system_once(tint).unwrap();
        assert!(
            uniforms(&world, &curtains)
                .iter()
                .all(|uniform| uniform.time < 0.0),
            "switching back resumes the view clock"
        );
    }

    #[test]
    fn still_sky_curtains_follow_the_same_theme_as_sky() {
        let (mut world, curtains) = world();
        for environment in [Environment::Sky, Environment::StillSky, Environment::Plain] {
            for theme in [Theme::Dark, Theme::Light] {
                *world.resource_mut::<Stage>() = Stage {
                    environment,
                    theme,
                    lighting: default(),
                };
                step(&mut world);
                let expected = if environment != Environment::Plain && theme == Theme::Dark {
                    Visibility::Inherited
                } else {
                    Visibility::Hidden
                };
                assert!(
                    curtains
                        .iter()
                        .all(|entity| { world.get::<Visibility>(*entity) == Some(&expected) }),
                    "{environment:?} {theme:?}"
                );
            }
        }
    }

    /// Bevy measures a new mesh's bounds on its first frame. The curtains'
    /// meshes are empty until the vertex shader places them, so a measured
    /// box is a point at the origin, and frustum culling would hide every
    /// curtain whenever the camera looks away from it.
    #[test]
    fn curtains_keep_their_reach_through_the_engines_bounds_pass() {
        let mut app = App::new();
        app.add_plugins((
            bevy::app::TaskPoolPlugin::default(),
            bevy::asset::AssetPlugin::default(),
        ))
        .init_asset::<Mesh>()
        .init_asset::<AuroraMaterial>()
        .insert_resource(SceneOptions::default())
        .insert_resource(Aurora::default());
        let world = app.world_mut();
        world.run_system_once(hang_curtains).unwrap();
        world
            .run_system_once(bevy::camera::visibility::calculate_bounds)
            .unwrap();
        let shapes = shapes();
        let mut curtains = world.query::<(&AuroraCurtain, &Aabb)>();
        let found: Vec<_> = curtains.iter(world).collect();
        assert_eq!(found.len(), shapes.len());
        for (curtain, aabb) in found {
            let wanted = reach(
                &shapes[curtain.index],
                &Aurora::default(),
                &SceneOptions::default(),
            );
            assert_eq!(aabb.center, wanted.center);
            assert_eq!(aabb.half_extents, wanted.half_extents);
        }
    }
}
