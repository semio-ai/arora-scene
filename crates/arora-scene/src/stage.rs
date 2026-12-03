//! The stage a robot stands on: what fills the frame behind it, how it is lit,
//! and how the frame is finished.
//!
//! A host makes two independent choices, each in a light and a dark variant:
//! an [`Environment`] and a [`Lighting`] anchor. **The environment never lights
//! the scene.** It is what the robot is seen against, not a source of light on
//! it, so changing one never changes how the other reads.
//!
//! **Both environments share one ground.** Below the horizon is the theme's
//! ground colour whichever environment is showing; they differ only above it.
//! The floor is that colour wherever it is lit, and darkens only where a
//! shadow falls, so a robot stands on it rather than floating over a grid.
//!
//! **The sky is a gradient, not a simulation.** Day is a blue gradient over a
//! pale horizon, night a deep blue one with stars. The sun never moves, so a
//! physically scattered sky would spend a second camera, lookup textures and a
//! light of its own to arrive at a fixed picture — and that picture is only
//! ever as close to the intended one as the physics allows. A gradient is the
//! intended picture directly, at the cost of one dome.
//!
//! **Both lighting modes are the same lights.** A warm key, a cool fill and a
//! faint ambient — Studio's camera-relative rig — differing only in what they
//! are fixed to: the camera, so the side being looked at is the lit one, or
//! the world, so the light stays put while the viewer moves round it. The
//! world rig is frozen where the camera rig points from the scene's default
//! view, so the two read identically until the camera moves. The key casts
//! shadows under either.
//!
//! **The camera rig is the default, as it is in Studio.** It keeps the key's
//! shadow falling the same way on screen, out to the side of the content and
//! in view from every angle. Under the world rig the shadow stays put while
//! the viewer goes round, so from the side the light comes from it lies behind
//! the content and the content hides it, in part or whole.
//!
//! **What sinks below the floor can be shown through it** ([`BelowFloor`]),
//! for a host checking that a pose keeps every part above the ground. The
//! floor stays opaque wherever nothing is beneath it; where a surface lies
//! below it the floor turns see-through, and deeper than a contact allowance
//! it is tinted a warning colour, with a solid line where the surface sinks
//! past the allowance. The
//! floor finds what is beneath it in the camera's depth prepass, which
//! WebGL 2 cannot read: there the floor is instead half see-through
//! everywhere while the warning is on, with its grid kept solid.
//!
//! Every choice can change while the scene runs. [`Stage`] holds the current
//! one and the scene follows it; in a window the toggles in the corner and
//! the keys they name change it.
//!
//! # Where the numbers come from
//!
//! The rig is Studio's own, from `packages/scene`, and Studio is three.js with
//! no tone mapping. Its intensities carry across through three facts rather
//! than by eye:
//!
//! - The camera's [`Exposure`] makes Bevy's exposure factor exactly one
//!   ([`UNIT_EV100`]). Bevy scales every light by that factor; three scales by
//!   nothing.
//! - A directional light's intensity is irradiance in both engines, and both
//!   divide by π in the diffuse term, so it carries across unchanged.
//! - Ambient light goes through the diffuse 1/π in three and does not in Bevy,
//!   so it loses π.
//!
//! Camera space is the same in both engines — looking down -Z, Y up — so the
//! rig's camera-local directions need no axis change.

use std::f32::consts::PI;

use bevy::asset::{embedded_asset, embedded_path, AssetPath};
use bevy::camera::Exposure;
use bevy::core_pipeline::core_3d::DEPTH_PREPASS_TEXTURE_SUPPORTED;
use bevy::core_pipeline::prepass::DepthPrepass;
use bevy::core_pipeline::tonemapping::{DebandDither, Tonemapping};
use bevy::light::{
    CascadeShadowConfig, CascadeShadowConfigBuilder, NotShadowCaster, NotShadowReceiver,
};
use bevy::mesh::MeshVertexBufferLayoutRef;
use bevy::pbr::{Material, MaterialPipeline, MaterialPipelineKey, MaterialPlugin};
use bevy::prelude::*;
use bevy::render::render_resource::{
    AsBindGroup, RenderPipelineDescriptor, ShaderType, SpecializedMeshPipelineError,
};
use bevy::shader::ShaderRef;

use arora_visuals::outline::OutlineView;

use crate::{Framing, OrbitCamera, SceneOptions};

/// Light or dark, as the host's own theme is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
pub enum Theme {
    #[default]
    Dark,
    Light,
}

/// What fills the frame above the horizon.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
pub enum Environment {
    /// The ground colour all the way up, with nothing competing with the
    /// robot.
    #[default]
    Plain,
    /// A day sky under a light theme, a night sky with stars under a dark one.
    Sky,
    /// The same sky, with its aurora held at time zero instead of animated.
    StillSky,
}

/// What the rig is fixed to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
pub enum Lighting {
    /// Fixed in the world, so the light stays put while the viewer moves round
    /// the content.
    World,
    /// Fixed to the camera, so the side being looked at is the lit one.
    #[default]
    Camera,
}

/// The stage as it currently stands. Change it and the scene follows.
#[derive(Resource, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stage {
    pub theme: Theme,
    pub environment: Environment,
    pub lighting: Lighting,
}

/// Whether, and how, the floor shows what has sunk below it. Change it and
/// the scene follows.
#[derive(Resource, Clone, Copy, Debug, PartialEq)]
pub struct BelowFloor {
    pub show: bool,
    /// What a sunken surface is tinted, and the line where it crosses the
    /// floor drawn, in.
    pub colour: Color,
    /// How far below the floor, in metres, a surface may go before it is
    /// flagged: a foot planted on the floor touches it, and its faces at the
    /// floor's height land a hair either side of it. A surface sunk less is
    /// still seen through the floor, untinted.
    pub tolerance: f32,
}

impl Default for BelowFloor {
    /// Off, in a red-orange that reads against either theme's ground, with
    /// five millimetres' allowance.
    fn default() -> Self {
        Self {
            show: false,
            colour: Color::srgb_u8(0xff, 0x4d, 0x2e),
            tolerance: 0.005,
        }
    }
}

/// How opaque the floor's ground is while [`BelowFloor`] is on and the floor
/// cannot read the depth prepass, so whatever is beneath it shows through.
const SEE_THROUGH: f32 = 0.5;

/// How opaque the floor stays over a sunken surface: enough to tint it, little
/// enough to show its shape.
const OVER_SUNKEN: f32 = 0.5;

/// The width of the line where a surface crosses the floor, in pixels.
const WATERLINE_WIDTH: f32 = 2.0;

/// The `ev100` at which Bevy's exposure factor, `2^-ev100 / 1.2`, is exactly
/// one: `-log2(1.2)`.
pub const UNIT_EV100: f32 = -0.263_034_4;

/// How far the main camera must see: out to the sky dome, whose ground colour
/// below the horizon carries the floor on past its edge. A flat floor meets
/// the horizon only at infinity, so at a shorter reach a band of whatever lies
/// beyond would show beneath the horizon.
pub const GROUND_REACH: f32 = 100_000.0;

/// The sky dome's radius, inside the camera's reach so it is never clipped.
const DOME_RADIUS: f32 = GROUND_REACH * 0.5;

/// The floor's height: zero, where Studio's grid lies.
pub const FLOOR_HEIGHT: f32 = 0.0;

/// How far the floor reaches from the point beneath the camera, which it is
/// kept centred on. Small enough that every triangle of it is small: the
/// floor's grid and depth are interpolated across its triangles, and across
/// ones kilometres wide that interpolation is only good to millimetres or
/// worse, so the grid shimmers and the floor's line on a robot standing in it
/// moves as the camera does. Large enough to outreach what the floor shows:
/// its grid fades out within `FloorUniform::fade_distance` of the camera, and
/// a shadow far beyond that is a speck. Past the edge the sky's ground colour
/// carries on, which is the floor's own wherever it is lit, so the edge does
/// not show.
const FLOOR_REACH: f32 = 1_000.0;

/// The light theme's ink: its grid's major lines, and what a ghost is washed
/// toward on the light ground, so a ghost reads against it as everything
/// else on it does. On the dark theme the ink is white, Studio's wash.
pub const LIGHT_INK: Color = Color::srgb(
    0x28 as f32 / 255.0,
    0x2c as f32 / 255.0,
    0x34 as f32 / 255.0,
);

/// How far a full shadow darkens the floor.
const FLOOR_SHADOW: f32 = 0.35;

/// What one theme is drawn in. Live, so a host — or the tuning panel — can
/// change any of it and the scene follows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    /// The floor, the mountains, and the plain environment top to bottom.
    pub ground: Color,
    pub zenith: Color,
    pub horizon: Color,
    /// How high above the horizon, in radians, the sky is halfway from the
    /// horizon colour to the zenith's. Lower keeps the horizon colour to a
    /// thinner band.
    pub midpoint: f32,
    /// How strongly stars show, from none to full.
    pub stars: f32,
}

/// The look of each theme.
#[derive(Resource, Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub dark: Look,
    pub light: Look,
}

impl Palette {
    pub fn look(&self, theme: Theme) -> &Look {
        match theme {
            Theme::Dark => &self.dark,
            Theme::Light => &self.light,
        }
    }

    pub fn look_mut(&mut self, theme: Theme) -> &mut Look {
        match theme {
            Theme::Dark => &mut self.dark,
            Theme::Light => &mut self.light,
        }
    }
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            // A near-black ground with the hills as a dark silhouette, a thin
            // grey glow along them, and the rest of the night the zenith's
            // near-black. Set by eye with the tuning panel. The ground must
            // stay darker than the sky just above the hills, which draws at
            // about #28 grey, or the hills and the floor's far edge vanish
            // into it.
            dark: Look {
                ground: Color::srgb_u8(0x1e, 0x1e, 0x1e),
                zenith: Color::srgb_u8(0x03, 0x05, 0x0c),
                horizon: Color::srgb_u8(0x55, 0x55, 0x55),
                midpoint: 0.017_453_3,
                stars: 1.0,
            },
            light: Look {
                ground: Color::srgb_u8(0xdd, 0xdd, 0xdd),
                zenith: Color::srgb_u8(0x4f, 0x86, 0xd6),
                horizon: Color::srgb_u8(0xd9, 0xec, 0xf7),
                midpoint: 0.2527,
                stars: 0.0,
            },
        }
    }
}

fn linear(colour: Color) -> Vec4 {
    LinearRgba::from(colour).to_vec4()
}

/// The dome's colours for an environment. Plain is the ground colour
/// throughout, so the dome is invisible against the clear and the floor.
fn sky_for(environment: Environment, look: &Look) -> SkyUniform {
    let ground = linear(look.ground);
    match environment {
        Environment::Plain => SkyUniform {
            zenith: ground,
            horizon: ground,
            ground,
            midpoint: 0.5,
            ..default()
        },
        Environment::Sky | Environment::StillSky => SkyUniform {
            zenith: linear(look.zenith),
            horizon: linear(look.horizon),
            ground,
            stars: look.stars,
            // The shader compares against the height of the view direction,
            // which is the sine of its elevation.
            midpoint: look.midpoint.sin(),
            ..default()
        },
    }
}

/// One directional light of the rig: its colour, its illuminance, and where
/// Studio places it in camera space.
struct RigLamp {
    colour: Color,
    lux: f32,
    from: Vec3,
    /// Whether it casts shadows.
    shadows: bool,
}

/// Studio's camera-relative rig: a warm key above and to the left, a cool fill
/// low and to the right, both aimed one unit ahead of the camera. Only the key
/// casts: one shadow reads as the scene's light, two read as staging.
fn rig() -> [RigLamp; 2] {
    [
        RigLamp {
            colour: Color::srgb_u8(0xff, 0xf1, 0xdf),
            lux: 2.0,
            from: Vec3::new(-3.0, 4.0, 5.0),
            shadows: true,
        },
        RigLamp {
            colour: Color::srgb_u8(0xe3, 0xed, 0xff),
            lux: 1.0,
            from: Vec3::new(4.0, 1.0, 3.0),
            shadows: false,
        },
    ]
}

/// The rig's ambient term, the same under either anchor.
fn rig_ambient() -> AmbientLight {
    AmbientLight {
        color: Color::srgb_u8(0xf5, 0xf5, 0xff),
        brightness: 0.35 / PI,
        ..default()
    }
}

/// A light at camera-space `from`, aimed at Studio's rig target one unit ahead
/// of the camera. Only the rotation matters to a directional light: three aims
/// it from a position at a target, and the direction between the two is what
/// survives.
fn aimed(from: Vec3) -> Transform {
    Transform::IDENTITY.looking_to(Vec3::new(0.0, 0.0, -1.0) - from, Vec3::Y)
}

/// The camera's orientation at the scene's default view: the yaw and pitch the
/// orbit starts from, composed as the orbit controller composes them.
fn default_view(opts: &SceneOptions) -> Quat {
    Quat::from_rotation_y(opts.angle) * Quat::from_rotation_x(-opts.pitch)
}

/// The floor for a theme: its ground colour, Studio's grid drawn into it —
/// one-metre cells and ten-metre sections, 1 and 1.5 pixels wide, fading
/// over 100 metres raised to the third power — how dark a shadow falls, and
/// what it shows of what has sunk below it.
fn floor_for(theme: Theme, look: &Look, below: &BelowFloor) -> FloorUniform {
    let (minor, major) = match theme {
        Theme::Dark => (
            Color::srgb_u8(0xa0, 0xa0, 0xa0),
            Color::srgb_u8(0xdc, 0xe0, 0xe8),
        ),
        Theme::Light => (Color::srgb_u8(0x66, 0x66, 0x66), LIGHT_INK),
    };
    FloorUniform {
        colour: linear(look.ground),
        minor_colour: linear(minor),
        major_colour: linear(major),
        shadow: FLOOR_SHADOW,
        cell: 1.0,
        section: 10.0,
        minor_width: 1.0,
        major_width: 1.5,
        fade_distance: 100.0,
        fade_strength: 3.0,
        opacity: if below.show && !DEPTH_PREPASS_TEXTURE_SUPPORTED {
            SEE_THROUGH
        } else {
            1.0
        },
        warning: linear(below.colour),
        below: if below.show { 1.0 } else { 0.0 },
        tolerance: below.tolerance,
        waterline: WATERLINE_WIDTH,
        over_sunken: OVER_SUNKEN,
    }
}

#[derive(ShaderType, Clone, Debug, Default)]
pub struct SkyUniform {
    pub zenith: Vec4,
    pub horizon: Vec4,
    pub ground: Vec4,
    /// How strongly stars show, from none to full.
    pub stars: f32,
    /// The height of a unit direction — the sine of its elevation — at which
    /// the sky is halfway from the horizon colour to the zenith's.
    pub midpoint: f32,
    pub _padding: Vec2,
}

/// The sky dome's material; see `sky.wesl`.
#[derive(Asset, TypePath, AsBindGroup, Clone, Debug, Default)]
pub struct SkyMaterial {
    #[uniform(0)]
    pub sky: SkyUniform,
}

impl Material for SkyMaterial {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Path(
            AssetPath::from_path_buf(embedded_path!("sky.wesl")).with_source("embedded"),
        )
    }

    /// Kept out of the depth prepass, where the floor looks for what lies
    /// beneath it: the dome's lower half is beneath every part of the floor.
    fn enable_prepass() -> bool {
        false
    }
}

#[derive(ShaderType, Clone, Debug, Default)]
pub struct FloorUniform {
    pub colour: Vec4,
    pub minor_colour: Vec4,
    pub major_colour: Vec4,
    /// How far a full shadow darkens the floor.
    pub shadow: f32,
    /// Minor and major line spacing, in metres.
    pub cell: f32,
    pub section: f32,
    /// Line widths, in pixels.
    pub minor_width: f32,
    pub major_width: f32,
    /// The grid fades as `(1 - distance / fade_distance) ^ fade_strength`.
    pub fade_distance: f32,
    pub fade_strength: f32,
    /// How opaque the ground between the grid's lines is.
    pub opacity: f32,
    /// What a sunken surface is tinted in; see [`BelowFloor`].
    pub warning: Vec4,
    /// One to show what has sunk below the floor, zero not to.
    pub below: f32,
    /// How far below the floor a surface may go unshown, in metres.
    pub tolerance: f32,
    /// The width of the line where a surface crosses the floor, in pixels.
    pub waterline: f32,
    /// How opaque the floor stays over a sunken surface.
    pub over_sunken: f32,
}

/// The floor's material; see `floor.wesl`.
#[derive(Asset, TypePath, AsBindGroup, Clone, Debug, Default)]
#[bind_group_data(FloorMaterialKey)]
pub struct FloorMaterial {
    #[uniform(0)]
    pub surface: FloorUniform,
    /// Reduced skips floor shadow sampling while keeping the grid and warnings.
    pub reduced: bool,
}

/// The fixed floor shader variant; uniform colours and warning controls stay shared.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FloorMaterialKey {
    reduced: bool,
}

impl From<&FloorMaterial> for FloorMaterialKey {
    fn from(material: &FloorMaterial) -> Self {
        Self {
            reduced: material.reduced,
        }
    }
}

impl FloorMaterial {
    /// Whether anything may show through the floor: once it reads what lies
    /// beneath it, or while it is see-through.
    fn blends(&self) -> bool {
        self.surface.below > 0.0 || self.surface.opacity < 1.0
    }
}

impl Material for FloorMaterial {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Path(
            AssetPath::from_path_buf(embedded_path!("floor.wesl")).with_source("embedded"),
        )
    }

    fn alpha_mode(&self) -> AlphaMode {
        if self.blends() {
            AlphaMode::Blend
        } else {
            AlphaMode::Opaque
        }
    }

    /// First of whatever is blended, so a blended floor is drawn as an opaque
    /// one is, beneath everything else that blends.
    fn depth_bias(&self) -> f32 {
        -1.0e9
    }

    /// Writes depth even when blended, so whatever is drawn after it is
    /// hidden below it exactly as behind an opaque floor.
    fn specialize(
        _pipeline: &MaterialPipeline,
        descriptor: &mut RenderPipelineDescriptor,
        _layout: &MeshVertexBufferLayoutRef,
        key: MaterialPipelineKey<Self>,
    ) -> Result<(), SpecializedMeshPipelineError> {
        if key.bind_group_data.reduced {
            if let Some(fragment) = descriptor.fragment.as_mut() {
                fragment.shader_defs.push("REDUCED_FLOOR".into());
            }
        }
        if let Some(depth) = descriptor.depth_stencil.as_mut() {
            depth.depth_write_enabled = Some(true);
        }
        Ok(())
    }
}

/// Marks a mesh that is part of the stage rather than the content on it, which
/// framing and the scene's census leave out.
#[derive(Component)]
pub struct StageMesh;

/// Marks the sky dome.
#[derive(Component)]
struct Dome;

/// Marks the floor.
#[derive(Component)]
struct Floor;

/// The world-fixed frame the rig hangs from under [`Lighting::World`]: the
/// camera's orientation at the default view, so the rig starts where the
/// camera rig would be and then stays.
#[derive(Component)]
struct RigAnchor;

/// Marks a light belonging to the current rig, so a change of anchor can take
/// it away.
#[derive(Component)]
struct RigLight;

pub struct StagePlugin;

impl Plugin for StagePlugin {
    fn build(&self, app: &mut App) {
        // Carried in the binary rather than loaded from the asset root, which
        // here is wherever the robot happens to live.
        // Imported by the sky and the aurora rather than used as a material,
        // so it has to be loaded and kept alive by hand.
        bevy::shader::load_shader_library!(app, "horizon.wesl");
        embedded_asset!(app, "sky.wesl");
        embedded_asset!(app, "floor.wesl");
        app.add_plugins((
            MaterialPlugin::<SkyMaterial>::default(),
            MaterialPlugin::<FloorMaterial>::default(),
        ))
        .init_resource::<Palette>()
        .init_resource::<BelowFloor>()
        .add_systems(Startup, build_stage.after(crate::setup))
        .add_systems(
            Update,
            (
                stage_keys,
                apply_look.run_if(
                    resource_changed::<Stage>
                        .or_else(resource_changed::<Palette>)
                        .or_else(resource_changed::<BelowFloor>)
                        .or_else(resource_changed::<SceneOptions>),
                ),
                look_below_floor.run_if(resource_changed::<BelowFloor>),
                apply_lighting.run_if(resource_changed::<Stage>),
                reach_shadows,
            )
                .chain(),
        )
        .add_systems(
            PostUpdate,
            keep_floor_under_camera.before(bevy::transform::TransformSystems::Propagate),
        );
    }
}

/// Keeps the floor centred beneath the camera, at its height, wherever the
/// camera goes ([`FLOOR_REACH`]). The grid is drawn from world positions, so
/// it stays put on the ground as the floor moves under it.
fn keep_floor_under_camera(
    cameras: Query<&Transform, (With<OrbitCamera>, Without<Floor>)>,
    mut floors: Query<&mut Transform, With<Floor>>,
) {
    let Some(camera) = cameras.iter().next() else {
        return;
    };
    let under = Vec3::new(camera.translation.x, FLOOR_HEIGHT, camera.translation.z);
    for mut floor in &mut floors {
        if floor.translation != under {
            floor.translation = under;
        }
    }
}

/// Builds everything the stage keeps for the whole run, whichever choices are
/// current: the camera's finish, the sky dome, the floor and the world rig's
/// anchor. What the choices change is applied separately, so a
/// change at runtime takes the same path as the first frame.
fn build_stage(
    mut commands: Commands,
    opts: Res<SceneOptions>,
    cameras: Query<Entity, With<OrbitCamera>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut skies: ResMut<Assets<SkyMaterial>>,
    mut floors: ResMut<Assets<FloorMaterial>>,
) {
    let Ok(main) = cameras.single() else {
        log::error!("no scene camera to dress");
        return;
    };

    commands.entity(main).insert((
        Exposure { ev100: UNIT_EV100 },
        // Studio sets no tone mapping, so three's default — none — is the
        // look being matched. Dither off as well: 0.20 warns when the two are
        // combined, and three does not dither either.
        Tonemapping::None,
        DebandDither::Disabled,
        rig_ambient(),
        // Studio's selection outline: one line around what is selected, white
        // unless the selection brings a colour of its own.
        OutlineView {
            fill: opts.outline_fill,
            ..default()
        },
    ));

    // Riding the camera, so it surrounds the camera wherever the orbit takes
    // it. Turned inside out, because it is only ever seen from within.
    let dome = Mesh::from(Sphere::new(DOME_RADIUS))
        .with_inverted_winding()
        .expect("a sphere is an indexed triangle list");
    commands.spawn((
        Mesh3d(meshes.add(dome)),
        MeshMaterial3d(skies.add(SkyMaterial::default())),
        Transform::IDENTITY,
        ChildOf(main),
        NotShadowCaster,
        NotShadowReceiver,
        StageMesh,
        Dome,
    ));

    commands.spawn((
        Mesh3d(
            meshes.add(
                Plane3d::default()
                    .mesh()
                    .size(2.0 * FLOOR_REACH, 2.0 * FLOOR_REACH),
            ),
        ),
        MeshMaterial3d(floors.add(FloorMaterial::default())),
        Transform::from_xyz(0.0, FLOOR_HEIGHT, 0.0),
        NotShadowCaster,
        StageMesh,
        Floor,
    ));

    commands.spawn((
        Transform::from_rotation(default_view(&opts)),
        Visibility::default(),
        RigAnchor,
    ));

    commands.insert_resource(Stage {
        theme: opts.theme,
        environment: opts.environment,
        lighting: opts.lighting,
    });
}

/// Gives the camera a depth prepass while the floor shows what has sunk below
/// it and can read one, and takes it away otherwise: the prepass draws every
/// opaque mesh a second time.
fn look_below_floor(
    below: Res<BelowFloor>,
    mut commands: Commands,
    cameras: Query<(Entity, Has<DepthPrepass>), With<OrbitCamera>>,
) {
    let wanted = below.show && DEPTH_PREPASS_TEXTURE_SUPPORTED;
    for (camera, has) in &cameras {
        if wanted && !has {
            commands.entity(camera).insert(DepthPrepass);
        } else if !wanted && has {
            commands.entity(camera).remove::<DepthPrepass>();
        }
    }
}

/// `E` environment, `L` lighting, `T` theme.
fn stage_keys(keys: Res<ButtonInput<KeyCode>>, mut stage: ResMut<Stage>) {
    if keys.just_pressed(KeyCode::KeyE) {
        stage.environment = match stage.environment {
            Environment::Plain => Environment::Sky,
            Environment::Sky | Environment::StillSky => Environment::Plain,
        };
    }
    if keys.just_pressed(KeyCode::KeyL) {
        stage.lighting = match stage.lighting {
            Lighting::World => Lighting::Camera,
            Lighting::Camera => Lighting::World,
        };
    }
    if keys.just_pressed(KeyCode::KeyT) {
        stage.theme = match stage.theme {
            Theme::Dark => Theme::Light,
            Theme::Light => Theme::Dark,
        };
    }
}

/// Colours everything the environment and theme touch: the clear, the dome
/// and the floor with its grid.
#[allow(clippy::too_many_arguments)]
fn apply_look(
    opts: Res<SceneOptions>,
    stage: Res<Stage>,
    palette: Res<Palette>,
    below: Res<BelowFloor>,
    mut cameras: Query<&mut Camera, With<OrbitCamera>>,
    mut skies: ResMut<Assets<SkyMaterial>>,
    domes: Query<&MeshMaterial3d<SkyMaterial>, With<Dome>>,
    mut floors: ResMut<Assets<FloorMaterial>>,
    floor: Query<&MeshMaterial3d<FloorMaterial>, With<Floor>>,
) {
    let look = palette.look(stage.theme);
    // Behind the dome, so only ever seen at its seams; the ground colour is
    // what every seam should show.
    for mut camera in &mut cameras {
        camera.clear_color = ClearColorConfig::Custom(look.ground);
    }
    for handle in &domes {
        if let Some(mut material) = skies.get_mut(&handle.0) {
            material.sky = sky_for(stage.environment, look);
        }
    }
    for handle in &floor {
        if let Some(mut material) = floors.get_mut(&handle.0) {
            material.surface = floor_for(stage.theme, look, &below);
            material.reduced = opts.detail == crate::Detail::Reduced;
        }
    }
}

/// Hangs the rig from the camera or from the world anchor, replacing whatever
/// hung there before.
fn apply_lighting(
    stage: Res<Stage>,
    opts: Res<SceneOptions>,
    mut commands: Commands,
    main: Query<Entity, With<OrbitCamera>>,
    anchor: Query<Entity, With<RigAnchor>>,
    old: Query<Entity, With<RigLight>>,
) {
    let parent = match stage.lighting {
        Lighting::Camera => main.single(),
        Lighting::World => anchor.single(),
    };
    let Ok(parent) = parent else {
        return;
    };
    for light in &old {
        commands.entity(light).despawn();
    }

    commands.entity(parent).with_children(|hanging| {
        for lamp in rig() {
            hanging.spawn((
                DirectionalLight {
                    color: lamp.colour,
                    illuminance: lamp.lux,
                    shadow_maps_enabled: lamp.shadows && opts.shadows,
                    ..default()
                },
                one_cascade(SHADOW_REACH_UNFRAMED),
                aimed(lamp.from),
                RigLight,
            ));
        }
    });
}

/// How far shadows reach before the robot is framed.
const SHADOW_REACH_UNFRAMED: f32 = 10.0;

/// A rig light's shadows as a single cascade out to `reach` from the camera.
///
/// One cascade, not Bevy's four: a scene holding one robot, or a few, spans a
/// narrow band of depth, which one map covers at full resolution. On WebGPU
/// four cascades are each a shadow pass recorded and submitted every frame,
/// and with many robots on screen the browser's command stream falls behind
/// and stalls the frame; a single cascade removes that. Its reach follows the
/// camera, so the robot and the floor around it stay inside it however far
/// the view zooms.
fn one_cascade(reach: f32) -> CascadeShadowConfig {
    CascadeShadowConfigBuilder {
        num_cascades: 1,
        minimum_distance: 0.0,
        maximum_distance: reach,
        ..default()
    }
    .build()
}

/// Keeps each rig light's single cascade reaching just past the framed robot
/// from wherever the camera stands, rebuilt only when that reach moves by
/// more than a twentieth, so a still camera writes nothing.
fn reach_shadows(
    framing: Res<Framing>,
    cameras: Query<&GlobalTransform, With<OrbitCamera>>,
    mut lights: Query<&mut CascadeShadowConfig, With<RigLight>>,
) {
    if !framing.fitted {
        return;
    }
    let Ok(camera) = cameras.single() else {
        return;
    };
    let reach = (camera.translation().distance(framing.center) + 2.0 * framing.radius).max(1.0);
    for mut config in &mut lights {
        let current = config.bounds.last().copied().unwrap_or(0.0);
        if (current - reach).abs() > reach * 0.05 {
            *config = one_cascade(reach);
        }
    }
}

#[cfg(test)]
mod tests {
    use bevy::ecs::system::RunSystemOnce;

    use super::*;

    /// A world holding what the stage dresses — the camera, the dome, the
    /// floor and the anchor — with nothing rendering.
    fn world(stage: Stage) -> (World, Entity, Entity) {
        let mut world = World::new();
        world.insert_resource(SceneOptions::default());
        world.insert_resource(Palette::default());
        world.insert_resource(BelowFloor::default());
        world.insert_resource(stage);
        let main = world.spawn((Camera::default(), OrbitCamera)).id();
        let anchor = world.spawn((Transform::IDENTITY, RigAnchor)).id();

        let mut skies = Assets::<SkyMaterial>::default();
        let sky = skies.add(SkyMaterial::default());
        let mut floors = Assets::<FloorMaterial>::default();
        let floor = floors.add(FloorMaterial::default());
        world.insert_resource(skies);
        world.insert_resource(floors);
        world.spawn((MeshMaterial3d(sky), Dome));
        world.spawn((MeshMaterial3d(floor), Floor));
        (world, main, anchor)
    }

    #[test]
    fn reduced_floor_keeps_grid_and_below_floor_controls_in_both_themes() {
        for theme in [Theme::Dark, Theme::Light] {
            let (mut world, ..) = world(stage(Environment::Plain, Lighting::World, theme));
            world.resource_mut::<SceneOptions>().detail = crate::Detail::Reduced;
            for below in [false, true] {
                world.resource_mut::<BelowFloor>().show = below;
                world.run_system_once(apply_look).unwrap();
                let shown = floor(&mut world);
                assert_eq!(shown.cell, 1.0);
                assert_eq!(shown.section, 10.0);
                assert_eq!(shown.minor_width, 1.0);
                assert_eq!(shown.major_width, 1.5);
                assert_eq!(shown.below, if below { 1.0 } else { 0.0 });
                assert!(shown.fade_distance > 0.0);
                assert_ne!(shown.colour, shown.minor_colour);
                let handle = world
                    .query_filtered::<&MeshMaterial3d<FloorMaterial>, With<Floor>>()
                    .single(&world)
                    .unwrap();
                let material = world
                    .resource::<Assets<FloorMaterial>>()
                    .get(&handle.0)
                    .unwrap();
                assert!(FloorMaterialKey::from(material).reduced);
                assert_eq!(material.blends(), below);
            }
        }
    }

    #[test]
    fn full_floor_retains_original_shader_and_grid() {
        let (mut world, ..) = world(stage(Environment::Plain, Lighting::World, Theme::Dark));
        world.run_system_once(apply_look).unwrap();
        let handle = world
            .query_filtered::<&MeshMaterial3d<FloorMaterial>, With<Floor>>()
            .single(&world)
            .unwrap();
        let material = world
            .resource::<Assets<FloorMaterial>>()
            .get(&handle.0)
            .unwrap();
        assert!(!FloorMaterialKey::from(material).reduced);
        assert_eq!(material.surface.cell, 1.0);
        assert!(!material.blends());
    }

    /// The floor stays beneath the camera at its own height, wherever the
    /// camera goes, so the camera never looks past its edge nearby.
    #[test]
    fn the_floor_follows_the_camera_across_the_ground() {
        let mut world = World::new();
        let camera = world
            .spawn((Transform::from_xyz(3000.0, 40.0, -2500.0), OrbitCamera))
            .id();
        let floor = world.spawn((Transform::default(), Floor)).id();
        world.run_system_once(keep_floor_under_camera).unwrap();
        assert_eq!(
            world.get::<Transform>(floor).unwrap().translation,
            Vec3::new(3000.0, FLOOR_HEIGHT, -2500.0)
        );
        world.get_mut::<Transform>(camera).unwrap().translation = Vec3::new(-7.0, 2.0, 5.0);
        world.run_system_once(keep_floor_under_camera).unwrap();
        assert_eq!(
            world.get::<Transform>(floor).unwrap().translation,
            Vec3::new(-7.0, FLOOR_HEIGHT, 5.0)
        );
    }

    fn stage(environment: Environment, lighting: Lighting, theme: Theme) -> Stage {
        Stage {
            theme,
            environment,
            lighting,
        }
    }

    fn dome(world: &mut World) -> SkyUniform {
        let handle = world
            .query_filtered::<&MeshMaterial3d<SkyMaterial>, With<Dome>>()
            .single(world)
            .unwrap()
            .0
            .clone();
        world
            .resource::<Assets<SkyMaterial>>()
            .get(&handle)
            .unwrap()
            .sky
            .clone()
    }

    fn floor(world: &mut World) -> FloorUniform {
        let handle = world
            .query_filtered::<&MeshMaterial3d<FloorMaterial>, With<Floor>>()
            .single(world)
            .unwrap()
            .0
            .clone();
        world
            .resource::<Assets<FloorMaterial>>()
            .get(&handle)
            .unwrap()
            .surface
            .clone()
    }

    fn hung(world: &mut World) -> Vec<(Option<Entity>, DirectionalLight, Transform)> {
        let mut query = world
            .query_filtered::<(Option<&ChildOf>, &DirectionalLight, &Transform), With<RigLight>>();
        query
            .iter(world)
            .map(|(parent, light, transform)| (parent.map(ChildOf::parent), *light, *transform))
            .collect()
    }

    /// The floor stays opaque and leaves the camera without a prepass until
    /// it is asked to show what has sunk below it, and goes back to both when
    /// asked to stop.
    #[test]
    fn showing_what_sank_turns_the_floor_blended_and_the_prepass_on() {
        let (mut world, main, _) = world(stage(Environment::Plain, Lighting::World, Theme::Dark));
        world.run_system_once(apply_look).unwrap();
        world.run_system_once(look_below_floor).unwrap();
        let material = |world: &mut World| {
            let handle = world
                .query_filtered::<&MeshMaterial3d<FloorMaterial>, With<Floor>>()
                .single(world)
                .unwrap()
                .0
                .clone();
            world
                .resource::<Assets<FloorMaterial>>()
                .get(&handle)
                .unwrap()
                .clone()
        };
        assert_eq!(material(&mut world).alpha_mode(), AlphaMode::Opaque);
        assert_eq!(floor(&mut world).opacity, 1.0);
        assert!(world.get::<DepthPrepass>(main).is_none());

        world.resource_mut::<BelowFloor>().show = true;
        world.run_system_once(apply_look).unwrap();
        world.run_system_once(look_below_floor).unwrap();
        assert_eq!(material(&mut world).alpha_mode(), AlphaMode::Blend);
        assert_eq!(floor(&mut world).below, 1.0);
        assert_eq!(
            world.get::<DepthPrepass>(main).is_some(),
            DEPTH_PREPASS_TEXTURE_SUPPORTED
        );
        assert_eq!(
            floor(&mut world).opacity,
            if DEPTH_PREPASS_TEXTURE_SUPPORTED {
                1.0
            } else {
                SEE_THROUGH
            }
        );

        world.resource_mut::<BelowFloor>().show = false;
        world.run_system_once(apply_look).unwrap();
        world.run_system_once(look_below_floor).unwrap();
        assert_eq!(material(&mut world).alpha_mode(), AlphaMode::Opaque);
        assert!(world.get::<DepthPrepass>(main).is_none());
    }

    /// Below the horizon every view shows the same ground, whatever is above
    /// it: the clear, the dome's lower half and the floor all agree.
    #[test]
    fn every_look_shares_one_ground() {
        for environment in [Environment::Plain, Environment::Sky, Environment::StillSky] {
            for theme in [Theme::Dark, Theme::Light] {
                let (mut world, main, _) = world(stage(environment, Lighting::World, theme));
                world.run_system_once(apply_look).unwrap();
                let ground = Palette::default().look(theme).ground;
                let expected = linear(ground);
                assert!(matches!(world.get::<Camera>(main).unwrap().clear_color,
                    ClearColorConfig::Custom(colour) if colour == ground));
                assert_eq!(
                    dome(&mut world).ground,
                    expected,
                    "{environment:?} {theme:?}"
                );
                assert_eq!(
                    floor(&mut world).colour,
                    expected,
                    "{environment:?} {theme:?}"
                );
            }
        }
    }

    #[test]
    fn still_sky_uses_the_same_sky_as_sky() {
        let palette = Palette::default();
        for theme in [Theme::Dark, Theme::Light] {
            let look = palette.look(theme);
            let moving = sky_for(Environment::Sky, look);
            let held = sky_for(Environment::StillSky, look);
            assert_eq!(held.zenith, moving.zenith);
            assert_eq!(held.horizon, moving.horizon);
            assert_eq!(held.ground, moving.ground);
            assert_eq!(held.stars, moving.stars);
            assert_eq!(held.midpoint, moving.midpoint);
        }
    }

    #[test]
    fn plain_is_the_ground_all_the_way_up_and_only_night_has_stars() {
        let look = |environment, theme| {
            let (mut world, ..) = world(stage(environment, Lighting::World, theme));
            world.run_system_once(apply_look).unwrap();
            dome(&mut world)
        };
        let plain = look(Environment::Plain, Theme::Light);
        assert_eq!(plain.zenith, plain.ground);
        assert_eq!(plain.horizon, plain.ground);
        assert_eq!(plain.stars, 0.0);

        let day = look(Environment::Sky, Theme::Light);
        assert_ne!(day.zenith, day.ground);
        assert_eq!(day.stars, 0.0, "no stars by day");

        let night = look(Environment::Sky, Theme::Dark);
        assert!(night.stars > 0.0);
    }

    /// A rig left behind by a switch keeps lighting the robot, so the count is
    /// asserted after every change rather than only the new lights' presence.
    #[test]
    fn switching_anchor_moves_the_whole_rig() {
        let (mut world, main, anchor) =
            world(stage(Environment::Plain, Lighting::World, Theme::Dark));

        world.run_system_once(apply_lighting).unwrap();
        let fixed = hung(&mut world);
        assert_eq!(fixed.len(), 2, "a key and a fill");
        assert!(fixed.iter().all(|(parent, ..)| *parent == Some(anchor)));

        world.resource_mut::<Stage>().lighting = Lighting::Camera;
        world.run_system_once(apply_lighting).unwrap();
        let riding = hung(&mut world);
        assert_eq!(riding.len(), 2, "the world rig is gone, not added to");
        assert!(riding.iter().all(|(parent, ..)| *parent == Some(main)));

        world.resource_mut::<Stage>().lighting = Lighting::World;
        world.run_system_once(apply_lighting).unwrap();
        let back = hung(&mut world);
        assert_eq!(back.len(), 2);
        assert!(
            back.iter().all(|(parent, ..)| *parent == Some(anchor)),
            "nothing is left hanging off the camera",
        );
    }

    /// With shadows off, no light casts one; with them on, the key does.
    #[test]
    fn shadows_off_leaves_no_light_casting() {
        let casting = |shadows: bool| {
            let (mut world, ..) = world(stage(Environment::Plain, Lighting::World, Theme::Dark));
            world.resource_mut::<SceneOptions>().shadows = shadows;
            world.run_system_once(apply_lighting).unwrap();
            world
                .query::<&DirectionalLight>()
                .iter(&world)
                .filter(|light| light.shadow_maps_enabled)
                .count()
        };
        assert_eq!(casting(true), 1, "the key casts");
        assert_eq!(casting(false), 0, "nothing casts");
    }

    /// The two anchors hold the same lights: same colours, same strengths, same
    /// directions relative to what they hang from, and the key casts under
    /// both.
    #[test]
    fn both_anchors_carry_the_same_lights() {
        let lamps = |lighting| {
            let (mut world, ..) = world(stage(Environment::Plain, lighting, Theme::Dark));
            world.run_system_once(apply_lighting).unwrap();
            let mut lamps = hung(&mut world);
            lamps.sort_by(|a, b| b.1.illuminance.total_cmp(&a.1.illuminance));
            lamps
        };
        let fixed = lamps(Lighting::World);
        let riding = lamps(Lighting::Camera);
        for ((_, world_lamp, world_turn), (_, camera_lamp, camera_turn)) in
            fixed.iter().zip(&riding)
        {
            assert_eq!(world_lamp.color, camera_lamp.color);
            assert_eq!(world_lamp.illuminance, camera_lamp.illuminance);
            assert_eq!(
                world_lamp.shadow_maps_enabled,
                camera_lamp.shadow_maps_enabled
            );
            assert_eq!(world_turn.rotation, camera_turn.rotation);
        }
        assert!(fixed[0].1.shadow_maps_enabled, "the key casts");
        assert!(!fixed[1].1.shadow_maps_enabled, "the fill does not");
    }
}
