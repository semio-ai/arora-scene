//! Screen surfaces owned by each runtime robot instance.
//!
//! The declaration is read once with the robot. Once its element nodes are
//! indexed, each screen gets its own quad and drawn target. Replacing or
//! unloading the instance releases the surface and all of its owned assets.

use std::collections::{HashMap, HashSet};

use arora_visuals::instance::{ElementNode, EntityInstance, InstanceElements, InstanceSystems};
use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy::render::render_resource::{TextureFormat, TextureUsages};
use serde::Serialize;

use crate::robot::Screen;
use crate::robots::RobotAsset;
use crate::stage::{Palette, Stage};

/// A screen reported to a host, with dimensions in pixels.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ScreenInfo {
    pub element: String,
    pub width: u32,
    pub height: u32,
}

impl From<&Screen> for ScreenInfo {
    fn from(screen: &Screen) -> Self {
        let (width, height) = screen.texture_size();
        Self {
            element: screen.element.clone(),
            width,
            height,
        }
    }
}

/// A screen's runtime surface. The target is available to another renderer;
/// the scene owns its lifetime and the quad that shows it.
#[derive(Clone, Debug)]
pub struct ScreenSurface {
    pub root: Entity,
    pub node: Entity,
    pub quad: Entity,
    pub target: Handle<Image>,
    pub material: Handle<StandardMaterial>,
    mesh: Handle<Mesh>,
}

/// Surfaces keyed by the host's instance id and screen element id.
#[derive(Resource, Default)]
pub struct Screens(pub HashMap<(String, String), ScreenSurface>);

/// Targets reserved by the native seam before the first instance is indexed.
/// Only the first matching surface takes a reservation; other copies still
/// get independent targets.
#[derive(Resource, Default)]
struct ReservedTargets(HashMap<(String, String), Handle<Image>>);

pub struct ScreensPlugin;

impl Plugin for ScreensPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<Screens>()
            .init_resource::<ReservedTargets>()
            .add_systems(Update, sync_screens.in_set(InstanceSystems::Derive));
    }
}

/// Make an initially blank drawn target in the theme's ground colour, ready
/// both for a camera and for host-written pixels.
fn drawn_target(screen: &Screen, colour: Color) -> Image {
    let (width, height) = screen.texture_size();
    // Use an sRGB target itself, as the shared outline camera does. A plain
    // Rgba8Unorm camera target needs a second sRGB main-texture view, which
    // WebGL2 cannot create; an sRGB sampling view on a linear image is not
    // enough to make that camera path work.
    let mut image = Image::new_target_texture(width, height, TextureFormat::Rgba8UnormSrgb, None);
    image.texture_descriptor.usage |= TextureUsages::COPY_DST;
    let pixel = colour.to_srgba().to_u8_array();
    if let Some(data) = &mut image.data {
        for target in data.chunks_exact_mut(4) {
            target.copy_from_slice(&pixel);
        }
    }
    image
}

/// Keep the native API's early target handle, while the same runtime system
/// builds its surface after the robot is indexed.
pub(crate) fn reserve_native_target(app: &mut App, glb: String, screen: &Screen) -> Handle<Image> {
    app.init_resource::<ReservedTargets>();
    let key = (glb, screen.element.clone());
    if let Some(target) = app.world().resource::<ReservedTargets>().0.get(&key) {
        return target.clone();
    }
    let theme = app.world().resource::<crate::SceneOptions>().theme;
    let colour = app
        .world()
        .get_resource::<Palette>()
        .copied()
        .unwrap_or_default()
        .look(theme)
        .ground;
    let target = app
        .world_mut()
        .resource_mut::<Assets<Image>>()
        .add(drawn_target(screen, colour));
    app.world_mut()
        .resource_mut::<ReservedTargets>()
        .0
        .insert(key, target.clone());
    target
}

#[derive(SystemParam)]
struct SurfaceAssets<'w> {
    images: ResMut<'w, Assets<Image>>,
    meshes: ResMut<'w, Assets<Mesh>>,
    materials: ResMut<'w, Assets<StandardMaterial>>,
}

impl SurfaceAssets<'_> {
    fn remove(&mut self, surface: &ScreenSurface) {
        self.images.remove(surface.target.id());
        self.meshes.remove(surface.mesh.id());
        self.materials.remove(surface.material.id());
    }
}

#[allow(clippy::too_many_arguments)]
fn sync_screens(
    roots: Query<(Entity, &EntityInstance, &InstanceElements, &RobotAsset)>,
    elements: Query<&ElementNode>,
    all_assets: Query<&RobotAsset>,
    mut screens: ResMut<Screens>,
    mut reserved: ResMut<ReservedTargets>,
    mut assets: SurfaceAssets,
    stage: Res<Stage>,
    palette: Res<Palette>,
    mut commands: Commands,
) {
    let mut wanted = HashMap::new();
    for (root, instance, members, asset) in &roots {
        for screen in &asset.screens {
            let node = members.nodes().iter().copied().find(|node| {
                elements
                    .get(*node)
                    .is_ok_and(|element| element.id == screen.element)
            });
            if let Some(node) = node {
                wanted.insert(
                    (instance.id.clone(), screen.element.clone()),
                    (root, node, &asset.glb, screen),
                );
            }
        }
    }

    let gone: Vec<_> = screens
        .0
        .iter()
        .filter(|(key, surface)| {
            wanted
                .get(*key)
                .is_none_or(|(root, node, ..)| surface.root != *root || surface.node != *node)
        })
        .map(|(key, _)| key.clone())
        .collect();
    for key in gone {
        let surface = screens
            .0
            .remove(&key)
            .expect("the surface was listed above");
        if let Ok(mut quad) = commands.get_entity(surface.quad) {
            quad.despawn();
        }
        assets.remove(&surface);
    }

    for (key, (root, node, glb, screen)) in wanted {
        if screens.0.contains_key(&key) {
            continue;
        }
        let target = reserved
            .0
            .remove(&(glb.clone(), screen.element.clone()))
            .unwrap_or_else(|| {
                assets
                    .images
                    .add(drawn_target(screen, palette.look(stage.theme).ground))
            });
        let mesh = assets
            .meshes
            .add(Rectangle::new(screen.width, screen.height));
        let material = assets.materials.add(StandardMaterial {
            base_color_texture: Some(target.clone()),
            // The content has already been lit by whatever draws it.
            unlit: true,
            ..default()
        });
        let quad = commands
            .spawn((
                Mesh3d(mesh.clone()),
                MeshMaterial3d(material.clone()),
                Transform::IDENTITY,
                ChildOf(node),
            ))
            .id();
        screens.0.insert(
            key,
            ScreenSurface {
                root,
                node,
                quad,
                target,
                material,
                mesh,
            },
        );
    }

    // A failed or unloaded native load must not leave its unused reservation.
    let live: HashSet<_> = all_assets.iter().map(|asset| &asset.glb).collect();
    reserved.0.retain(|(glb, _), image| {
        if live.contains(glb) {
            true
        } else {
            assets.images.remove(image.id());
            false
        }
    });
}

#[cfg(test)]
mod tests {
    use arora_visuals::instance::InstancePlugin;
    use bevy::world_serialization::WorldAsset;
    use serde_json::json;

    use super::*;
    use crate::robots::RobotLoad;
    use crate::stage::{Environment, Lighting, Theme};

    /// A generated declaration, without any project mesh or external file.
    fn glb(width: f32) -> Vec<u8> {
        let mut json = serde_json::to_vec(&json!({
            "asset": { "version": "2.0" },
            "nodes": [
                { "name": "Display", "extensions": { "RobotData": {
                    "id": "named", "type": "screen", "width": width, "height": 0.5
                } } },
                { "extensions": { "RobotData": {
                    "id": "unnamed", "type": "screen", "width": 0.4, "height": 0.2,
                    "resolution": 100.0
                } } }
            ]
        }))
        .unwrap();
        while !json.len().is_multiple_of(4) {
            json.push(b' ');
        }
        let mut bytes = Vec::from(*b"glTF");
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&(20 + json.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&(json.len() as u32).to_le_bytes());
        bytes.extend_from_slice(b"JSON");
        bytes.extend_from_slice(&json);
        bytes
    }

    fn app() -> App {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, InstancePlugin, ScreensPlugin))
            .init_resource::<Assets<Image>>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .insert_resource(crate::SceneOptions::default())
            .insert_resource(Palette::default())
            .insert_resource(Stage {
                theme: Theme::Dark,
                environment: Environment::Plain,
                lighting: Lighting::World,
            })
            .add_systems(
                Update,
                crate::instance::index_instances.in_set(InstanceSystems::Index),
            );
        app.world_mut().spawn(crate::OrbitCamera);
        app
    }

    fn robot(app: &mut App, instance: &str, width: f32) -> Entity {
        let load = RobotLoad::read(instance.into(), None, "test.glb".into(), &glb(width)).unwrap();
        let nodes: Vec<_> = load
            .asset
            .meta
            .elements
            .iter()
            .map(|element| element.node_name.clone())
            .collect();
        let root = app
            .world_mut()
            .spawn((
                load.asset,
                WorldAssetRoot(Handle::<WorldAsset>::default()),
                Transform::IDENTITY,
            ))
            .id();
        for name in nodes {
            app.world_mut()
                .spawn((Name::new(name), Transform::IDENTITY, ChildOf(root)));
        }
        root
    }

    fn surface(app: &App, instance: &str, element: &str) -> ScreenSurface {
        app.world().resource::<Screens>().0[&(instance.into(), element.into())].clone()
    }

    #[test]
    fn each_named_or_unnamed_screen_has_its_own_quad_and_writable_target() {
        let mut app = app();
        let a = robot(&mut app, "a", 0.25);
        robot(&mut app, "b", 0.25);
        app.update();
        let screens = &app.world().resource::<Screens>().0;
        assert_eq!(screens.len(), 4);
        let first = surface(&app, "a", "named");
        let second = surface(&app, "a", "unnamed");
        assert_eq!(first.root, a);
        assert_ne!(first.target, second.target);
        assert_ne!(first.target, surface(&app, "b", "named").target);
        assert_eq!(
            app.world().get::<ChildOf>(first.quad).unwrap().parent(),
            first.node
        );
        let images = app.world().resource::<Assets<Image>>();
        let image = images.get(&first.target).unwrap();
        assert_eq!((image.width(), image.height()), (270, 540));
        assert_eq!(
            image.texture_descriptor.format,
            TextureFormat::Rgba8UnormSrgb
        );
        assert!(
            image.texture_descriptor.view_formats.is_empty(),
            "a screen camera must not need an alternate sRGB texture view on WebGL2"
        );
        assert!(image
            .texture_descriptor
            .usage
            .contains(TextureUsages::COPY_DST));
        assert!(image
            .texture_descriptor
            .usage
            .contains(TextureUsages::RENDER_ATTACHMENT));
        assert_eq!(image.data.as_ref().unwrap()[..4], [0x17, 0x17, 0x17, 0xff]);
        let image = images.get(&second.target).unwrap();
        assert_eq!((image.width(), image.height()), (40, 20));
        assert!(app.world().get::<Mesh3d>(first.quad).is_some());
        let material = app
            .world()
            .resource::<Assets<StandardMaterial>>()
            .get(&first.material)
            .unwrap();
        assert!(material.unlit);
        assert_eq!(material.base_color_texture.as_ref(), Some(&first.target));
    }

    #[test]
    fn unloading_removes_every_quad_and_its_owned_assets() {
        let mut app = app();
        let root = robot(&mut app, "a", 0.25);
        app.update();
        let old = surface(&app, "a", "named");
        app.world_mut().entity_mut(root).despawn();
        app.update();
        assert!(app.world().resource::<Screens>().0.is_empty());
        assert!(app.world().get_entity(old.quad).is_err());
        assert!(app.world().resource::<Assets<Image>>().is_empty());
        assert!(app.world().resource::<Assets<Mesh>>().is_empty());
        assert!(app
            .world()
            .resource::<Assets<StandardMaterial>>()
            .is_empty());
    }

    #[test]
    fn a_swap_rebuilds_screens_from_the_new_declaration() {
        let mut app = app();
        let root = robot(&mut app, "a", 0.25);
        app.update();
        let old = surface(&app, "a", "named");
        app.world_mut().entity_mut(root).despawn();
        let new = robot(&mut app, "a", 0.5);
        app.update();
        let screen = surface(&app, "a", "named");
        assert_eq!(screen.root, new);
        assert_ne!(screen.target, old.target);
        assert!(app.world().get_entity(old.quad).is_err());
        let images = app.world().resource::<Assets<Image>>();
        assert!(images.get(&old.target).is_none());
        let image = images.get(&screen.target).unwrap();
        assert_eq!((image.width(), image.height()), (540, 540));
        assert_eq!(images.len(), 2);
    }

    #[test]
    fn a_native_reservation_uses_the_same_runtime_surface_once() {
        let mut app = app();
        let screen = crate::robot::find_screen(&glb(0.25)).unwrap();
        let target = reserve_native_target(&mut app, "test.glb".into(), &screen);
        robot(&mut app, "a", 0.25);
        app.update();
        assert_eq!(surface(&app, "a", "named").target, target);
        assert_eq!(app.world().resource::<Assets<Image>>().len(), 2);
        robot(&mut app, "b", 0.25);
        app.update();
        assert_ne!(surface(&app, "b", "named").target, target);
    }

    #[test]
    fn a_finished_load_reports_every_screen_in_declaration_order() {
        let mut app = app();
        app.add_plugins(AssetPlugin::default())
            .init_asset::<WorldAsset>()
            .init_resource::<crate::robots::RobotOutcomes>()
            .add_message::<crate::robots::RobotLoaded>()
            .add_systems(PreUpdate, crate::robots::finish_loads);
        let root = robot(&mut app, "a", 0.25);
        app.world_mut()
            .entity_mut(root)
            .insert(crate::robots::Incoming);
        app.update();
        let outcomes = &app.world().resource::<crate::robots::RobotOutcomes>().0;
        let [crate::robots::Outcome::Loaded { screens, .. }] = outcomes.as_slice() else {
            panic!("the completed load was not reported: {outcomes:?}");
        };
        assert_eq!(
            serde_json::to_value(screens).unwrap(),
            json!([
                { "element": "named", "width": 270, "height": 540 },
                { "element": "unnamed", "width": 40, "height": 20 }
            ])
        );
        assert_eq!(app.world().resource::<Screens>().0.len(), 2);
    }

    #[test]
    fn screen_load_reports_follow_the_declarations_pixel_sizes() {
        let load = RobotLoad::read("a".into(), None, "test.glb".into(), &glb(0.25)).unwrap();
        let screens: Vec<_> = load.asset.screens.iter().map(ScreenInfo::from).collect();
        assert_eq!(
            serde_json::to_value(&screens).unwrap(),
            json!([
                { "element": "named", "width": 270, "height": 540 },
                { "element": "unnamed", "width": 40, "height": 20 }
            ])
        );
    }
}
