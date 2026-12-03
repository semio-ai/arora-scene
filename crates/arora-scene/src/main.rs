//! A command line over the scene.
//!
//! One host among several. The scene itself is the library beside this; what
//! lives here is flag parsing, the window, and the parts of a run that only a
//! desktop process can do — resolving assets from a directory and writing a
//! PNG to disk. A wasm host replaces exactly this file.

use std::path::{Path, PathBuf};

use arora_scene::stage::{Environment, Lighting, Theme};
use arora_scene::toggles::{FrameStyle, Frames};
use arora_scene::{SceneOptions, ScenePlugin};
use arora_visuals::select::{Highlight, Selection};
use arora_visuals::transform_gizmo::{GizmoSpace, TransformModes};
use bevy::prelude::*;
use bevy::window::{ExitCondition, PresentMode};
use bevy::winit::WinitSettings;

/// Splits a path to an asset into the root Bevy resolves under and the name
/// within it.
///
/// Bevy has one asset root per app and every load is a name relative to it, so
/// a path typed on a command line has to be taken apart to be usable at all.
///
/// It is made absolute first, which is not tidiness. **Bevy resolves a
/// relative asset root against the crate directory under `cargo run` and
/// against the executable's directory otherwise — never against the working
/// directory the path was typed in.** A relative path would therefore mean
/// something different in each of those, and in two of the three it would mean
/// nothing. Resolving it here also turns a missing file into an error naming
/// the path, rather than an asset load that quietly never completes.
fn asset_root_and_name(path: &Path) -> anyhow::Result<(PathBuf, String)> {
    let full = path
        .canonicalize()
        .map_err(|error| anyhow::anyhow!("cannot read {}: {error}", path.display()))?;
    let name = full
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("{} names no file", path.display()))?
        .to_string_lossy()
        .into_owned();
    let root = full
        .parent()
        .ok_or_else(|| anyhow::anyhow!("{} has no directory", path.display()))?
        .to_path_buf();
    Ok((root, name))
}

#[derive(clap::Parser)]
struct Cli {
    /// The robot GLB to render.
    robot: PathBuf,

    /// Stop after this many seconds and report. Zero runs until the window is
    /// closed, so an offscreen run, having no window, must give a length.
    #[arg(long, default_value_t = 0.0)]
    seconds: f32,

    /// Hold the camera still instead of orbiting, to separate the cost of a
    /// moving view from the cost of the scene.
    #[arg(long, default_value_t = false)]
    still: bool,

    /// Where the camera starts, as a yaw in radians about the model. Defaults
    /// to looking the robot in the face.
    #[arg(long, default_value_t = 0.0)]
    angle: f32,

    /// How far above the model the camera starts, in radians.
    #[arg(long, default_value_t = 0.4)]
    pitch: f32,

    /// Drop shadows, to price them separately.
    #[arg(long, default_value_t = false)]
    no_shadows: bool,

    /// Present without waiting for vsync, so the frame time measures the work
    /// rather than the display's cadence.
    ///
    /// Note that wgpu falls back to Fifo where a platform cannot honour this —
    /// macOS among them, where it does nothing at all. Use `--offscreen`
    /// there, which runs with no window to pace.
    #[arg(long, default_value_t = false)]
    uncapped: bool,

    /// Spawn the robot this many times, in a grid.
    #[arg(long, default_value_t = 1)]
    copies: u32,

    /// Save one frame here, after the warm-up.
    #[arg(long)]
    screenshot: Option<PathBuf>,

    /// Add a reference cube at the model's centre and clear to magenta.
    #[arg(long, default_value_t = false)]
    marker: bool,

    /// Build the screen the robot declares, as a quad with its own texture.
    /// Nothing fills it yet — see `mount_screen`.
    #[arg(long, default_value_t = false)]
    screen: bool,

    /// Outline these elements, by the ids `RobotData` gives them, each
    /// optionally in a colour of its own: `ID` or `ID=#rrggbb`. Repeatable.
    #[arg(long = "select", value_parser = parse_selection)]
    select: Vec<Selection>,

    /// Print the elements the robot declares and exit.
    #[arg(long, default_value_t = false)]
    list_elements: bool,

    /// Put a limited rotation gizmo on this joint, by name. Pass `list` to see
    /// which joints the robot declares and what limits they carry.
    #[arg(long)]
    joint: Option<String>,

    /// Hold the ring in its hovered state.
    #[arg(long, default_value_t = false)]
    ring_active: bool,

    /// Drive the joint to this value instead of its authored default.
    #[arg(long)]
    joint_value: Option<f32>,

    /// Give every mesh its own material, as a renderer must when each
    /// element's colour is separately drivable.
    #[arg(long, default_value_t = false)]
    unique_materials: bool,

    /// Render into an offscreen target, with no window and nothing pacing the
    /// loop, so the frame time is the work alone.
    ///
    /// A window would be presented even with nothing drawn into it, and
    /// macOS paces a presented window to the display whatever the present
    /// mode asks, so an offscreen run with a window measures the display.
    #[arg(long, default_value_t = false)]
    offscreen: bool,

    /// Light or dark.
    #[arg(long, value_enum, default_value_t)]
    theme: Theme,

    /// What fills the frame above the horizon.
    #[arg(long, value_enum, default_value_t)]
    environment: Environment,

    /// What the rig is fixed to.
    #[arg(long, value_enum, default_value_t)]
    lighting: Lighting,

    /// How strongly a selection is filled with its outline colour, from 0 to 1.
    #[arg(long, default_value_t = 0.0)]
    outline_fill: f32,

    /// Show sliders for tuning the current theme's floor and sky by eye.
    #[arg(long, default_value_t = false)]
    tune: bool,

    /// Put a transform gizmo on the robot, offering these modes: `all`, or any
    /// of `move`, `turn` and `scale` joined by commas. Hold M, R or S to show
    /// only one.
    #[arg(long, value_parser = parse_modes)]
    gizmo: Option<TransformModes>,

    /// Move and turn the gizmo along the robot's own axes rather than the
    /// world's.
    #[arg(long, default_value_t = false)]
    gizmo_local: bool,

    /// Draw the robot as a ghost, as Studio draws a robot's measured state.
    #[arg(long, default_value_t = false)]
    ghost: bool,

    /// What a ghost is washed toward: `theme`, the theme's ink, so a ghost
    /// reads on the light ground too, or `white`, as Studio has it.
    #[arg(long, default_value = "theme", value_parser = ["white", "theme"])]
    ghost_wash: String,

    /// How strong a ghost's rim is against Studio's on the light theme, when
    /// washing toward the theme.
    #[arg(long, default_value_t = 2.0)]
    ghost_rim: f32,

    /// Frame the view beside a panel covering its right side, as Studio does
    /// beside its sidebar.
    #[arg(long, default_value_t = false)]
    panel: bool,

    /// Show reference-frame axes: on the robot, or on every element.
    #[arg(long, default_value = "off", value_parser = ["off", "robot", "elements"])]
    frames: String,

    /// How shown frames are drawn: arrows, dashed lines, or both.
    #[arg(long, default_value = "arrows", value_parser = ["arrows", "lines", "both"])]
    frame_style: String,

    /// Show what sinks below the floor through it, in this CSS hex colour, or
    /// the default warning colour for `default`.
    #[arg(long)]
    below_floor: Option<String>,

    /// Stand each robot this many metres lower, to put part of it below the
    /// floor.
    #[arg(long, default_value_t = 0.0)]
    sink: f32,

    /// The aurora's three colours from its lower edge up, as
    /// `#rrggbb,#rrggbb,#rrggbb`.
    #[arg(long, value_parser = parse_colours)]
    aurora_colours: Option<[Color; 3]>,
}

fn parse_modes(arg: &str) -> Result<TransformModes, String> {
    if arg == "all" {
        return Ok(TransformModes::ALL);
    }
    let mut modes = TransformModes {
        translate: false,
        rotate: false,
        scale: false,
    };
    for mode in arg.split(',') {
        match mode.trim() {
            "move" => modes.translate = true,
            "turn" => modes.rotate = true,
            "scale" => modes.scale = true,
            other => return Err(format!("{other} is not a mode: use move, turn or scale")),
        }
    }
    Ok(modes)
}

fn parse_colours(arg: &str) -> Result<[Color; 3], String> {
    let colours = arg
        .split(',')
        .map(|hex| {
            Srgba::hex(hex.trim())
                .map(Color::from)
                .map_err(|error| format!("{hex} is not a colour: {error}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    colours
        .try_into()
        .map_err(|found: Vec<Color>| format!("expected three colours, found {}", found.len()))
}

/// `ID` or `ID=#rrggbb`.
fn parse_selection(arg: &str) -> Result<Selection, String> {
    let Some((element, hex)) = arg.split_once('=') else {
        return Ok(Selection::of(arg));
    };
    let colour = Srgba::hex(hex).map_err(|error| format!("{hex} is not a colour: {error}"))?;
    Ok(Selection {
        element: element.to_string(),
        highlight: Some(Highlight {
            colour: Some(colour.into()),
            ..default()
        }),
    })
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let cli = <Cli as clap::Parser>::parse();
    // A length that never comes to pass — zero, infinite, or not a number,
    // which no elapsed time is ever past — would leave a run with no window
    // going for good.
    if cli.offscreen && !(cli.seconds.is_finite() && cli.seconds > 0.0) {
        log::error!("--offscreen needs a finite, positive --seconds: with no window, nothing else ends the run");
        std::process::exit(2);
    }

    let (assets, glb) = match asset_root_and_name(&cli.robot) {
        Ok(split) => split,
        Err(error) => {
            log::error!("{error:#}");
            std::process::exit(2);
        }
    };

    let mut app = App::new();
    app.add_plugins(
        DefaultPlugins
            .set(WindowPlugin {
                primary_window: (!cli.offscreen).then(|| Window {
                    title: "arora-scene".into(),
                    resolution: (1280u32, 800u32).into(),
                    present_mode: if cli.uncapped {
                        PresentMode::AutoNoVsync
                    } else {
                        PresentMode::AutoVsync
                    },
                    ..default()
                }),
                // A headless run ends when its seconds are up, not when its
                // last window closes, since it has none.
                exit_condition: if cli.offscreen {
                    ExitCondition::DontExit
                } else {
                    ExitCondition::OnAllClosed
                },
                ..default()
            })
            .set(AssetPlugin {
                file_path: assets.to_string_lossy().into_owned(),
                ..default()
            })
            .build()
            // The process installs its own logger before Bevy starts.
            .disable::<bevy::log::LogPlugin>(),
    )
    // Bevy's default loop drops to 60 Hz whenever no window has focus, which
    // is how a run started from a terminal begins, and always the case with no
    // window; a run measuring the work must not be paced by it.
    .insert_resource(if cli.uncapped || cli.offscreen {
        WinitSettings::continuous()
    } else {
        WinitSettings::game()
    })
    .add_plugins(ScenePlugin)
    .insert_resource(SceneOptions {
        detail: arora_scene::Detail::Full,
        still: cli.still,
        angle: cli.angle,
        pitch: cli.pitch,
        inertia: false,
        readout: true,
        shadows: !cli.no_shadows,
        marker: cli.marker,
        unique_materials: cli.unique_materials,
        ring_active: cli.ring_active,
        offscreen: cli.offscreen,
        seconds: cli.seconds,
        screenshot: cli.screenshot.clone(),
        uncapped: cli.uncapped,
        theme: cli.theme,
        environment: cli.environment,
        lighting: cli.lighting,
        outline_fill: cli.outline_fill,
        gizmo: cli.gizmo,
        ghost: cli.ghost,
        ghost_wash_theme: cli.ghost_wash == "theme",
        ghost_rim: cli.ghost_rim,
        panel: cli.panel,
        frames: match cli.frames.as_str() {
            "robot" => Frames::Robot,
            "elements" => Frames::Elements,
            _ => Frames::Off,
        },
        frame_style: match cli.frame_style.as_str() {
            "lines" => FrameStyle::Lines,
            "both" => FrameStyle::Both,
            _ => FrameStyle::Arrows,
        },
        gizmo_space: if cli.gizmo_local {
            GizmoSpace::Local
        } else {
            GizmoSpace::World
        },
    });
    if let Some(colour) = &cli.below_floor {
        let mut below = arora_scene::stage::BelowFloor {
            show: true,
            ..default()
        };
        if colour != "default" {
            match Srgba::hex(colour) {
                Ok(colour) => below.colour = colour.into(),
                Err(error) => {
                    log::error!("{colour} is not a colour: {error}");
                    return;
                }
            }
        }
        app.insert_resource(below);
    }
    if let Some(colours) = cli.aurora_colours {
        app.insert_resource(arora_scene::aurora::Aurora {
            colours,
            ..default()
        });
    }

    // Both read the GLB from disk before the app runs, which is why they are
    // the CLI's to call rather than the scene's to do: a wasm host has no
    // filesystem, and an editor loads its assets after startup. Making these
    // asset-driven loads is what would let either happen, and it is the same
    // change that lets a running scene gain and lose assets.
    if cli.list_elements {
        match std::fs::read(assets.join(&glb))
            .map_err(anyhow::Error::from)
            .and_then(|bytes| arora_visuals::meta::AssetMeta::from_glb_bytes(&bytes))
        {
            Ok(meta) => {
                log::info!("{} elements:", meta.elements.len());
                for element in &meta.elements {
                    log::info!(
                        "  {:38} {:10} node {}",
                        element.id,
                        element.kind,
                        element.node_name
                    );
                }
            }
            Err(error) => log::error!("{error:#}"),
        }
        return;
    }

    // Each copy is an instance of its own, `robot-0` upward, standing on a
    // square-ish grid spaced by roughly a robot's width. The exact spacing
    // does not matter: the camera frames every robot present at the start.
    let stride = (cli.copies as f32).sqrt().ceil().max(1.0) as u32;
    let copies: Vec<_> = (0..cli.copies.max(1))
        .map(|copy| {
            let (x, y) = ((copy % stride) as f32, (copy / stride) as f32);
            let pose = arora_scene::controls::Pose {
                position: [(x - (stride - 1) as f32 * 0.5) * 0.8, -y * 0.8, -cli.sink],
                rotation: [0.0, 0.0, 0.0, 1.0],
            };
            (format!("robot-{copy}"), Some(pose))
        })
        .collect();
    arora_scene::load_from_file(&mut app, &assets, &glb, &copies, cli.select.clone());
    if cli.screen {
        arora_scene::mount_screen(&mut app, &assets, &glb);
    }
    // The test window's panels: clickable toggles for every option, and a
    // stand-in for a sidebar. The binary's, not the scene's, so a host
    // embedding the scene keeps its own controls and framing.
    app.add_plugins(arora_scene::toggles::TogglesPlugin);
    if cli.tune {
        app.add_plugins(arora_scene::tune::TunePlugin);
    }
    if let Some(joint) = &cli.joint {
        arora_scene::mount_joint(&mut app, &assets, &glb, joint, cli.joint_value);
    }
    app.run();
}
