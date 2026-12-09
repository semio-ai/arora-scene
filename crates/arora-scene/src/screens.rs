//! Screen surfaces owned by each runtime robot instance.
//!
//! The declaration is read once with the robot. Once its element nodes are
//! indexed, each screen gets its own quad and drawn target. Replacing or
//! unloading the instance releases the surface and all of its owned assets.

use std::collections::{HashMap, HashSet};

use arora_visuals::instance::{ElementNode, EntityInstance, InstanceElements, InstanceSystems};
use bevy::asset::RenderAssetUsages;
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
    previous_mesh: Option<Entity>,
}

/// Surfaces keyed by the host's instance id and screen element id.
#[derive(Resource, Default)]
pub struct Screens(pub HashMap<(String, String), ScreenSurface>);

/// An RGBA image supplied by a host. Dimensions may differ from the screen;
/// the quad stretches the image without changing its physical dimensions.
#[derive(Debug)]
pub struct ScreenImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl ScreenImage {
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, String> {
        let bytes = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4));
        if width == 0 || height == 0 || bytes != Some(rgba.len()) {
            return Err(
                "a screen image needs nonzero dimensions and exactly width × height × 4 RGBA bytes"
                    .into(),
            );
        }
        Ok(Self {
            width,
            height,
            rgba,
        })
    }
}

/// Host image changes, applied after current screen surfaces are derived.
#[derive(Debug)]
pub enum ScreenImageRequest {
    Set(String, String, ScreenImage),
    Clear(String, String),
    /// Keeps page calls ordered around an explicit unload in the same frame.
    Forget(String),
}

/// Supplied images belong to a logical instance and element, independently
/// of a model's current quad and drawn target. A swap keeps these handles.
#[derive(Resource, Default)]
pub struct ScreenImages {
    pub requests: Vec<ScreenImageRequest>,
    supplied: HashMap<(String, String), Handle<Image>>,
    retired: Vec<Handle<Image>>,
}

impl ScreenImages {
    /// An explicit unload drops page content; replacing a model does not.
    pub fn forget_instance(&mut self, instance: &str) {
        self.supplied.retain(|(id, _), image| {
            if id == instance {
                self.retired.push(image.clone());
                false
            } else {
                true
            }
        });
    }

    /// The page's image, if one is held for this logical screen.
    pub fn supplied(&self, instance: &str, element: &str) -> Option<&Handle<Image>> {
        self.supplied
            .get(&(instance.to_string(), element.to_string()))
    }

    /// State confirmed by a current surface, rather than a queued page call.
    pub fn state(&self, screens: &Screens, instance: &str, element: &str) -> Option<ScreenState> {
        screens
            .0
            .contains_key(&(instance.to_string(), element.to_string()))
            .then(|| ScreenState {
                source: if self.supplied(instance, element).is_some() {
                    ScreenSource::Image
                } else {
                    ScreenSource::None
                },
                face: None,
            })
    }
}

/// What currently supplies a screen's pixels. A mounted renderer may add its
/// own confirmed source when no page image is held.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ScreenSource {
    Face,
    Image,
    None,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ScreenState {
    pub source: ScreenSource,
    pub face: Option<String>,
}

/// Target pixels per pixel of a screen's declared size.
///
/// A screen's declared size (metres times its pixels per metre) is the size of
/// the image it shows, not of the patch of display it covers. A target drawn at
/// that size and stretched over the quad shows each of its pixels as a block
/// on a high-density display, so a host sets this to its device pixel ratio,
/// the factor Studio's three.js screens draw at too. It is read when a
/// surface's target is made. The scale is clamped to
/// `1..=`[`Self::MAX`], which bounds a target's memory.
#[derive(Resource, Clone, Copy, Debug, PartialEq)]
pub struct ScreenPixelScale(pub f32);

impl Default for ScreenPixelScale {
    fn default() -> Self {
        Self(1.0)
    }
}

impl ScreenPixelScale {
    /// Past this, a target costs more memory than it adds detail.
    pub const MAX: f32 = 3.0;

    /// The drawn target's size for `screen`, in pixels.
    pub fn target_size(self, screen: &Screen) -> (u32, u32) {
        let scale = if self.0.is_finite() {
            self.0.clamp(1.0, Self::MAX)
        } else {
            1.0
        };
        let (width, height) = screen.texture_size();
        (
            (width as f32 * scale).round().max(1.0) as u32,
            (height as f32 * scale).round().max(1.0) as u32,
        )
    }
}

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
            .init_resource::<ScreenImages>()
            .init_resource::<ScreenPixelScale>()
            .add_systems(
                Update,
                (sync_screens, apply_screen_images)
                    .chain()
                    .in_set(InstanceSystems::Derive),
            );
    }
}

/// Make an initially blank drawn target in the theme's ground colour, ready
/// both for a camera and for host-written pixels.
fn drawn_target(screen: &Screen, colour: Color, scale: ScreenPixelScale) -> Image {
    let (width, height) = scale.target_size(screen);
    // Use an sRGB target itself, as the shared outline camera does. A plain
    // Rgba8Unorm camera target needs a second sRGB main-texture view, which
    // WebGL2 cannot create; an sRGB sampling view on a linear image is not
    // enough to make that camera path work.
    let mut image = Image::new_target_texture(width, height, TextureFormat::Rgba8UnormSrgb, None);
    image.texture_descriptor.usage |= TextureUsages::COPY_DST;
    let pixel = colour.to_srgba().to_u8_array();
    if let Some(data) = &mut image.data {
        for target in data.as_chunks_mut::<4>().0 {
            *target = pixel;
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
    let scale = app
        .world()
        .get_resource::<ScreenPixelScale>()
        .copied()
        .unwrap_or_default();
    let target = app
        .world_mut()
        .resource_mut::<Assets<Image>>()
        .add(drawn_target(screen, colour, scale));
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
    scale: Res<ScreenPixelScale>,
    mut commands: Commands,
) {
    let mut wanted = HashMap::new();
    for (root, instance, members, asset) in &roots {
        for screen in asset.screens.iter() {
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
        let element = key.1;
        let old = surface.clone();
        commands.queue(move |world: &mut World| {
            let previous = old
                .previous_mesh
                .filter(|mesh| world.get_entity(*mesh).is_ok());
            let Some(mut instance) = world.get_mut::<EntityInstance>(old.root) else {
                return;
            };
            let Some(targets) = instance.bindings.elements.get_mut(&element) else {
                return;
            };
            if targets.node == old.node && targets.mesh == Some(old.quad) {
                targets.mesh = previous;
            }
        });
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
                assets.images.add(drawn_target(
                    screen,
                    palette.look(stage.theme).ground,
                    *scale,
                ))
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
        let previous_mesh = roots
            .get(root)
            .ok()
            .and_then(|(_, instance, ..)| instance.bindings.elements.get(&key.1))
            .and_then(|targets| targets.mesh);
        let element = key.1.clone();
        // Indexing precedes derived geometry. Picks and outlines must address
        // the screen's actual quad, including screens with no imported mesh.
        commands.queue(move |world: &mut World| {
            let Some(mut instance) = world.get_mut::<EntityInstance>(root) else {
                return;
            };
            let Some(targets) = instance.bindings.elements.get_mut(&element) else {
                return;
            };
            if targets.node == node {
                targets.mesh = Some(quad);
            }
        });
        screens.0.insert(
            key,
            ScreenSurface {
                root,
                node,
                quad,
                target,
                material,
                mesh,
                previous_mesh,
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

/// Mutating the original material also updates a ghost's derived material;
/// no material component is replaced on its quad.
fn apply_screen_images(
    screens: Res<Screens>,
    roots: Query<&RobotAsset>,
    mut supplied: ResMut<ScreenImages>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    for request in std::mem::take(&mut supplied.requests) {
        let (instance, element, image) = match request {
            ScreenImageRequest::Forget(instance) => {
                supplied.forget_instance(&instance);
                continue;
            }
            ScreenImageRequest::Set(instance, element, image) => (instance, element, Some(image)),
            ScreenImageRequest::Clear(instance, element) => (instance, element, None),
        };
        let key = (instance, element);
        if !screens.0.contains_key(&key) {
            log::warn!(
                "screen image ignored: no screen {} in instance {}",
                key.1,
                key.0
            );
            continue;
        }
        if let Some(image) = image {
            let held = supplied
                .supplied
                .get(&key)
                .filter(|handle| {
                    images.get(*handle).is_some_and(|asset| {
                        asset.width() == image.width && asset.height() == image.height
                    })
                })
                .cloned();
            if let Some(handle) = held {
                let mut existing = images
                    .get_mut(&handle)
                    .expect("the supplied asset is present");
                // Replaced whole, whatever the asset holds now: the write
                // marks it changed, and the next extraction uploads it into
                // the existing texture.
                existing.data = Some(image.rgba);
            } else {
                let mut asset = Image::new_target_texture(
                    image.width,
                    image.height,
                    TextureFormat::Rgba8UnormSrgb,
                    None,
                );
                asset.texture_descriptor.usage |= TextureUsages::COPY_DST;
                asset.data = Some(image.rgba);
                // Kept in the main world as well as uploaded: a rebuilt
                // renderer re-extracts every image from the main world, and
                // one whose pixels went to the GPU alone would come back
                // blank. That is the one CPU copy of the page's pixels.
                asset.asset_usage = RenderAssetUsages::default();
                // A resized image gets a new GPU texture view. Giving both
                // solid and ghost materials a new handle makes them rebind
                // that view instead of keeping the previous texture alive.
                if let Some(old) = supplied.supplied.insert(key, images.add(asset)) {
                    supplied.retired.push(old);
                }
            }
        } else if let Some(image) = supplied.supplied.remove(&key) {
            supplied.retired.push(image);
        }
    }
    let live: HashSet<_> = roots.iter().map(|asset| asset.instance.as_str()).collect();
    let gone: Vec<_> = supplied
        .supplied
        .keys()
        .filter(|(id, _)| !live.contains(id.as_str()))
        .map(|(id, _)| id.clone())
        .collect();
    for instance in gone {
        supplied.forget_instance(&instance);
    }
    for image in std::mem::take(&mut supplied.retired) {
        images.remove(image.id());
    }
    for (key, surface) in &screens.0 {
        let desired = supplied.supplied.get(key).unwrap_or(&surface.target);
        if let Some(material) = materials.get(&surface.material) {
            if material.base_color_texture.as_ref() != Some(desired) {
                materials
                    .get_mut(&surface.material)
                    .unwrap()
                    .base_color_texture = Some(desired.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use arora_visuals::binding::ElementTargets;
    use arora_visuals::instance::InstancePlugin;
    use arora_visuals::pick::ElementMeshes;
    use bevy::ecs::system::SystemState;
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

    #[test]
    fn a_pixel_scale_multiplies_each_drawn_target_within_its_bounds() {
        for (scale, named, unnamed) in [
            (2.0, (540, 1080), (80, 40)),
            (10.0, (810, 1620), (120, 60)),
            (0.5, (270, 540), (40, 20)),
            (f32::NAN, (270, 540), (40, 20)),
        ] {
            let mut app = app();
            app.insert_resource(ScreenPixelScale(scale));
            robot(&mut app, "a", 0.25);
            app.update();
            let images = app.world().resource::<Assets<Image>>();
            let size = |element| {
                let image = images.get(&surface(&app, "a", element).target).unwrap();
                (image.width(), image.height())
            };
            assert_eq!(size("named"), named, "named screen at scale {scale}");
            assert_eq!(size("unnamed"), unnamed, "unnamed screen at scale {scale}");
        }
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
        // A screen starts filled with the dark theme's floor colour.
        let floor = Palette::default().dark.ground.to_srgba().to_u8_array();
        assert_eq!(image.data.as_ref().unwrap()[..4], floor);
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

    fn screen_targets(app: &App, root: Entity, element: &str) -> ElementTargets {
        app.world()
            .get::<EntityInstance>(root)
            .unwrap()
            .bindings
            .elements[element]
    }

    fn cast(app: &mut App, targets: &ElementTargets, ray: Ray3d) -> Option<f32> {
        let mut state = SystemState::<ElementMeshes>::new(app.world_mut());
        state
            .get(app.world())
            .expect("screen mesh queries are available")
            .cast(targets, ray)
    }

    #[test]
    fn generated_screens_are_pickable_and_selected_at_their_current_transform() {
        let mut app = app();
        app.add_plugins(bevy::transform::TransformPlugin);
        let a = robot(&mut app, "a", 0.25);
        let b = robot(&mut app, "b", 0.25);
        app.world_mut()
            .get_mut::<Transform>(b)
            .unwrap()
            .translation
            .x = 4.0;
        app.update();
        let screen = surface(&app, "a", "named");
        let a_targets = screen_targets(&app, a, "named");
        let b_targets = screen_targets(&app, b, "named");
        assert_eq!(a_targets.node, screen.node);
        assert_eq!(a_targets.mesh, Some(screen.quad));
        assert_eq!(b_targets.mesh, Some(surface(&app, "b", "named").quad));
        assert_ne!(a_targets.mesh, b_targets.mesh);
        let ray = Ray3d::new(Vec3::Z * 2.0, Dir3::NEG_Z);
        assert!((cast(&mut app, &a_targets, ray).unwrap() - 2.0).abs() < 1e-5);
        assert!(cast(&mut app, &b_targets, ray).is_none());
        let mut state = SystemState::<Query<&ChildOf>>::new(app.world_mut());
        let parents = state
            .get(app.world())
            .expect("parent queries are available");
        let instance = app.world().get::<EntityInstance>(a).unwrap();
        let covered = arora_visuals::select::covered(instance, "named", &parents);
        assert_eq!(covered.len(), 1);
        assert_eq!(covered[0].mesh, Some(screen.quad));

        // The indexed mesh follows a moved, rotated, nonuniformly scaled node;
        // a pick must use its current world transform, not the load-time box.
        app.world_mut().entity_mut(screen.node).insert(Transform {
            translation: Vec3::new(1.0, 0.5, 0.0),
            rotation: Quat::from_rotation_y(0.7),
            scale: Vec3::new(1.5, 0.75, 1.0),
        });
        app.update();
        assert!(cast(&mut app, &a_targets, ray).is_none());
        let transform = app.world().get::<GlobalTransform>(screen.quad).unwrap();
        let centre = transform.translation();
        let normal = Dir3::new(transform.affine().transform_vector3(Vec3::Z)).unwrap();
        let moved = Ray3d::new(centre + normal * 2.0, -normal);
        assert!((cast(&mut app, &a_targets, moved).unwrap() - 2.0).abs() < 1e-5);
        assert!(cast(&mut app, &b_targets, moved).is_none());
    }

    #[test]
    fn swapping_and_unloading_retire_only_the_instances_screen_pick_targets() {
        let mut app = app();
        app.add_plugins(bevy::transform::TransformPlugin);
        let root = robot(&mut app, "a", 0.25);
        let other = robot(&mut app, "b", 0.25);
        app.world_mut()
            .get_mut::<Transform>(other)
            .unwrap()
            .translation
            .x = 4.0;
        app.update();
        let retired = screen_targets(&app, root, "named");
        let unaffected = screen_targets(&app, other, "named").mesh;
        let ray = Ray3d::new(Vec3::Z * 2.0, Dir3::NEG_Z);
        assert!(cast(&mut app, &retired, ray).is_some());
        app.world_mut().entity_mut(root).despawn();
        let replacement = robot(&mut app, "a", 0.5);
        app.update();
        assert!(cast(&mut app, &retired, ray).is_none());
        let current = screen_targets(&app, replacement, "named");
        assert_ne!(current.mesh, retired.mesh);
        assert_eq!(current.mesh, Some(surface(&app, "a", "named").quad));
        assert!(cast(&mut app, &current, ray).is_some());
        assert_eq!(screen_targets(&app, other, "named").mesh, unaffected);
        app.world_mut().entity_mut(replacement).despawn();
        app.update();
        assert!(cast(&mut app, &current, ray).is_none());
        assert_eq!(screen_targets(&app, other, "named").mesh, unaffected);
    }

    #[test]
    fn retiring_a_surface_restores_its_authored_mesh_without_overwriting_a_new_join() {
        let mut app = app();
        let root = robot(&mut app, "a", 0.25);
        let name = app
            .world()
            .get::<RobotAsset>(root)
            .unwrap()
            .meta
            .elements
            .iter()
            .find(|element| element.id == "named")
            .unwrap()
            .node_name
            .clone();
        let mut nodes = app.world_mut().query::<(Entity, &Name)>();
        let node = nodes
            .iter(app.world())
            .find(|(_, n)| n.as_str() == name)
            .unwrap()
            .0;
        let mesh = app
            .world_mut()
            .resource_mut::<Assets<Mesh>>()
            .add(Cuboid::default());
        let authored = app
            .world_mut()
            .spawn((Mesh3d(mesh), Transform::IDENTITY, ChildOf(node)))
            .id();
        app.update();
        let old = surface(&app, "a", "named");
        assert_eq!(old.previous_mesh, Some(authored));
        assert_eq!(screen_targets(&app, root, "named").mesh, Some(old.quad));
        app.world_mut().get_mut::<RobotAsset>(root).unwrap().screens = Vec::new().into();
        app.update();
        assert_eq!(screen_targets(&app, root, "named").mesh, Some(authored));
        assert!(app.world().get_entity(old.quad).is_err());

        // A replacement index belongs to its new join, even while the old
        // surface is being retired in this frame.
        let screens = RobotLoad::read("a".into(), None, "test.glb".into(), &glb(0.25))
            .unwrap()
            .asset
            .screens;
        app.world_mut().get_mut::<RobotAsset>(root).unwrap().screens = screens;
        app.update();
        let old = surface(&app, "a", "named");
        let replacement = app.world_mut().spawn(Transform::IDENTITY).id();
        app.world_mut()
            .get_mut::<EntityInstance>(root)
            .unwrap()
            .bindings
            .elements
            .get_mut("named")
            .unwrap()
            .mesh = Some(replacement);
        app.world_mut().get_mut::<RobotAsset>(root).unwrap().screens = Vec::new().into();
        app.update();
        assert!(app.world().get_entity(old.quad).is_err());
        assert_eq!(screen_targets(&app, root, "named").mesh, Some(replacement));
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
    fn set_image(app: &mut App, instance: &str, element: &str, width: u32, height: u32, byte: u8) {
        app.world_mut()
            .resource_mut::<ScreenImages>()
            .requests
            .push(ScreenImageRequest::Set(
                instance.into(),
                element.into(),
                ScreenImage::new(width, height, vec![byte; (width * height * 4) as usize]).unwrap(),
            ));
    }

    fn state(app: &App, instance: &str, element: &str) -> Option<ScreenState> {
        app.world().resource::<ScreenImages>().state(
            app.world().resource::<Screens>(),
            instance,
            element,
        )
    }

    #[test]
    fn supplied_pixels_replace_after_gpu_extraction_and_rebind_after_resize() {
        let mut app = app();
        robot(&mut app, "a", 0.25);
        app.update();
        assert_eq!(
            state(&app, "a", "named").unwrap().source,
            ScreenSource::None
        );
        set_image(&mut app, "a", "named", 2, 3, 40);
        app.update();
        let image = app
            .world()
            .resource::<ScreenImages>()
            .supplied("a", "named")
            .unwrap()
            .clone();
        let screen = surface(&app, "a", "named");
        assert_ne!(
            image, screen.target,
            "the drawn renderer target is independent"
        );
        assert_eq!(
            app.world()
                .resource::<Assets<StandardMaterial>>()
                .get(&screen.material)
                .unwrap()
                .base_color_texture,
            Some(image.clone())
        );
        app.world_mut()
            .resource_mut::<Assets<Image>>()
            .get_mut(&image)
            .unwrap()
            .data = None;
        set_image(&mut app, "a", "named", 2, 3, 100);
        app.update();
        assert_eq!(
            app.world()
                .resource::<ScreenImages>()
                .supplied("a", "named"),
            Some(&image),
            "equal-sized live frames reuse the uploaded texture"
        );
        assert_eq!(
            app.world()
                .resource::<Assets<Image>>()
                .get(&image)
                .unwrap()
                .data
                .as_ref()
                .unwrap()
                .as_slice(),
            &[100; 24]
        );
        app.world_mut()
            .resource_mut::<Assets<Image>>()
            .get_mut(&image)
            .unwrap()
            .data = None;
        set_image(&mut app, "a", "named", 3, 1, 201);
        app.update();
        let resized = app
            .world()
            .resource::<ScreenImages>()
            .supplied("a", "named")
            .unwrap()
            .clone();
        assert_ne!(
            resized, image,
            "a resized GPU view requires new solid and ghost bindings"
        );
        assert!(
            app.world()
                .resource::<Assets<Image>>()
                .get(&image)
                .is_none(),
            "old upload retired once"
        );
        assert_eq!(
            app.world()
                .resource::<Assets<StandardMaterial>>()
                .get(&screen.material)
                .unwrap()
                .base_color_texture,
            Some(resized.clone())
        );
        let images = app.world().resource::<Assets<Image>>();
        let asset = images.get(&resized).unwrap();
        assert_eq!((asset.width(), asset.height()), (3, 1));
        assert_eq!(asset.data.as_ref().unwrap().as_slice(), &[201; 12]);
        assert_eq!(
            serde_json::to_value(state(&app, "a", "named")).unwrap(),
            json!({"source":"image","face":null})
        );
        assert_eq!(
            state(&app, "a", "unnamed").unwrap().source,
            ScreenSource::None
        );
    }

    /// A rebuilt renderer re-extracts every image from the main world, and
    /// Bevy moves an image's pixels out to the GPU, leaving none behind, only
    /// when the image is for the render world alone.
    #[test]
    fn supplied_pixels_stay_in_the_main_world_for_a_rebuilt_renderer() {
        let mut app = app();
        robot(&mut app, "a", 0.25);
        app.update();
        set_image(&mut app, "a", "named", 2, 3, 40);
        app.update();
        set_image(&mut app, "a", "named", 2, 3, 90);
        app.update();
        let image = app
            .world()
            .resource::<ScreenImages>()
            .supplied("a", "named")
            .unwrap()
            .clone();
        let images = app.world().resource::<Assets<Image>>();
        let asset = images.get(&image).unwrap();
        assert!(asset.asset_usage.contains(RenderAssetUsages::MAIN_WORLD));
        assert!(asset.asset_usage.contains(RenderAssetUsages::RENDER_WORLD));
        assert_eq!(asset.data.as_deref(), Some(&[90; 24][..]));
    }

    #[test]
    fn clearing_supplied_pixels_restores_the_drawn_target_and_releases_the_image() {
        let mut app = app();
        robot(&mut app, "a", 0.25);
        app.update();
        set_image(&mut app, "a", "named", 1, 1, 20);
        app.update();
        let image = app
            .world()
            .resource::<ScreenImages>()
            .supplied("a", "named")
            .unwrap()
            .clone();
        app.world_mut()
            .resource_mut::<ScreenImages>()
            .requests
            .push(ScreenImageRequest::Clear("a".into(), "named".into()));
        app.update();
        let screen = surface(&app, "a", "named");
        assert_eq!(
            app.world()
                .resource::<Assets<StandardMaterial>>()
                .get(&screen.material)
                .unwrap()
                .base_color_texture,
            Some(screen.target)
        );
        assert!(app
            .world()
            .resource::<Assets<Image>>()
            .get(&image)
            .is_none());
        assert_eq!(
            state(&app, "a", "named").unwrap().source,
            ScreenSource::None
        );
    }

    #[test]
    fn supplied_pixels_survive_a_model_swap_with_a_new_drawn_target() {
        let mut app = app();
        let old = robot(&mut app, "a", 0.25);
        app.update();
        set_image(&mut app, "a", "named", 1, 1, 20);
        app.update();
        let image = app
            .world()
            .resource::<ScreenImages>()
            .supplied("a", "named")
            .unwrap()
            .clone();
        let target = surface(&app, "a", "named").target;
        app.world_mut().entity_mut(old).despawn();
        robot(&mut app, "a", 0.5);
        app.update();
        let screen = surface(&app, "a", "named");
        assert_ne!(screen.target, target);
        assert_eq!(
            app.world()
                .resource::<ScreenImages>()
                .supplied("a", "named"),
            Some(&image)
        );
        assert_eq!(
            app.world()
                .resource::<Assets<StandardMaterial>>()
                .get(&screen.material)
                .unwrap()
                .base_color_texture,
            Some(image)
        );
        assert_eq!(
            state(&app, "a", "named").unwrap().source,
            ScreenSource::Image
        );
    }

    #[test]
    fn an_unloaded_instance_releases_supplied_pixels_and_has_no_screen_state() {
        let mut app = app();
        let root = robot(&mut app, "a", 0.25);
        app.update();
        set_image(&mut app, "a", "named", 1, 1, 20);
        app.update();
        app.world_mut().entity_mut(root).despawn();
        app.update();
        assert!(app
            .world()
            .resource::<ScreenImages>()
            .supplied("a", "named")
            .is_none());
        assert_eq!(state(&app, "a", "named"), None);
        assert!(app.world().resource::<Assets<Image>>().is_empty());
    }

    #[test]
    fn explicit_unload_then_load_in_one_frame_forgets_the_old_pixels() {
        let mut app = app();
        app.add_plugins(AssetPlugin::default())
            .init_asset::<WorldAsset>()
            .init_resource::<crate::robots::RobotRequests>()
            .init_resource::<crate::mounts::Mounts>()
            .init_resource::<crate::robots::RobotOutcomes>()
            .init_resource::<arora_visuals::select::Selections>()
            .init_resource::<crate::ghosts::GhostedInstances>()
            .init_resource::<crate::values::ValueWrites>()
            .init_resource::<crate::controls::ControlCommands>()
            .init_resource::<crate::controls::Controls>()
            .add_systems(PreUpdate, crate::robots::take_requests);
        robot(&mut app, "a", 0.25);
        app.update();
        set_image(&mut app, "a", "named", 1, 1, 20);
        app.update();
        let image = app
            .world()
            .resource::<ScreenImages>()
            .supplied("a", "named")
            .unwrap()
            .clone();
        let load = RobotLoad::read("a".into(), None, "new.glb".into(), &glb(0.5)).unwrap();
        app.world_mut()
            .resource_mut::<crate::robots::RobotRequests>()
            .robots
            .extend([
                crate::robots::RobotRequest::Unload("a".into()),
                crate::robots::RobotRequest::Load(load),
            ]);
        app.update();
        assert!(app
            .world()
            .resource::<ScreenImages>()
            .supplied("a", "named")
            .is_none());
        assert!(app
            .world()
            .resource::<Assets<Image>>()
            .get(&image)
            .is_none());
    }

    #[test]
    fn page_image_actions_keep_their_order_around_an_explicit_unload() {
        let mut app = app();
        robot(&mut app, "a", 0.25);
        app.update();
        set_image(&mut app, "a", "named", 1, 1, 20);
        app.world_mut()
            .resource_mut::<ScreenImages>()
            .requests
            .push(ScreenImageRequest::Forget("a".into()));
        app.update();
        assert_eq!(
            state(&app, "a", "named").unwrap().source,
            ScreenSource::None
        );
        app.world_mut()
            .resource_mut::<ScreenImages>()
            .requests
            .push(ScreenImageRequest::Forget("a".into()));
        set_image(&mut app, "a", "named", 1, 1, 80);
        app.update();
        assert_eq!(
            state(&app, "a", "named").unwrap().source,
            ScreenSource::Image
        );
    }

    #[test]
    fn unknown_screen_images_are_ignored_and_invalid_bytes_are_refused() {
        let mut app = app();
        robot(&mut app, "a", 0.25);
        app.update();
        set_image(&mut app, "missing", "named", 1, 1, 20);
        set_image(&mut app, "a", "missing", 1, 1, 20);
        app.update();
        assert!(app.world().resource::<ScreenImages>().supplied.is_empty());
        assert_eq!(state(&app, "a", "missing"), None);
        assert_eq!(state(&app, "missing", "named"), None);
        assert!(ScreenImage::new(1, 2, vec![0; 4]).is_err());
        assert!(ScreenImage::new(0, 1, vec![]).is_err());
        assert!(ScreenImage::new(u32::MAX, u32::MAX, vec![]).is_err());
    }

    #[test]
    fn supplied_images_reach_the_ghosts_original_material_with_its_style() {
        use arora_visuals::ghost::{
            Ghost, GhostDepth, GhostMaterial, GhostOf, GhostPlugin, GhostStyle,
        };
        let mut app = app();
        app.add_plugins(AssetPlugin::default())
            .init_asset::<StandardMaterial>()
            .add_plugins(GhostPlugin);
        let root = robot(&mut app, "a", 0.25);
        app.world_mut().entity_mut(root).insert((
            Ghost,
            GhostStyle {
                opacity: 0.3,
                depth: GhostDepth::Tested,
                ..default()
            },
        ));
        app.update();
        set_image(&mut app, "a", "named", 2, 1, 20);
        app.update();
        let screen = surface(&app, "a", "named");
        let ghost_of = app
            .world()
            .get::<GhostOf>(screen.quad)
            .expect("the actual descendant was ghosted");
        assert_eq!(ghost_of.original, screen.material);
        assert!(app
            .world()
            .get::<MeshMaterial3d<StandardMaterial>>(screen.quad)
            .is_none());
        let ghost_handle = app
            .world()
            .get::<MeshMaterial3d<GhostMaterial>>(screen.quad)
            .unwrap()
            .0
            .clone();
        let ghost = app
            .world()
            .resource::<Assets<GhostMaterial>>()
            .get(&ghost_handle)
            .unwrap();
        assert_eq!(
            ghost.image.as_ref(),
            app.world()
                .resource::<ScreenImages>()
                .supplied("a", "named")
        );
        assert_eq!(ghost.ghost.opacity, 0.3);
        assert_eq!(ghost.depth, GhostDepth::Tested);
        set_image(&mut app, "a", "named", 1, 2, 80);
        app.update();
        let ghost = app
            .world()
            .resource::<Assets<GhostMaterial>>()
            .get(&ghost_handle)
            .unwrap();
        assert_eq!(
            ghost.image.as_ref(),
            app.world()
                .resource::<ScreenImages>()
                .supplied("a", "named")
        );
        app.world_mut()
            .resource_mut::<ScreenImages>()
            .requests
            .push(ScreenImageRequest::Clear("a".into(), "named".into()));
        app.update();
        let ghost = app
            .world()
            .resource::<Assets<GhostMaterial>>()
            .get(&ghost_handle)
            .unwrap();
        assert_eq!(
            ghost.image.as_ref(),
            Some(&screen.target),
            "clearing reaches the real ghost material"
        );
        app.world_mut().entity_mut(root).remove::<Ghost>();
        app.update();
        assert_eq!(
            app.world()
                .get::<MeshMaterial3d<StandardMaterial>>(screen.quad)
                .unwrap()
                .0,
            screen.material
        );
    }
}
