//! Shape keys that draw from a mesh's first frame on WebGPU.
//!
//! Where storage buffers are available (WebGPU, and native), Bevy 0.20 finds
//! a morphed mesh's weights through a morph descriptor, and the descriptor's
//! index is written into the mesh instance's GPU input. That input is written
//! when the instance is extracted: on the frame the mesh appears, and after
//! that only when the instance changes (a transform, a material, becoming
//! visible). `prepare_morph_descriptors` makes a descriptor only for an
//! instance already in `RenderMeshInstances`, and
//! `collect_meshes_for_gpu_building`, which puts it there, runs after it. So
//! a mesh is collected on its first frame with no descriptor, its input says
//! it has no shape keys, and a weight write alone never rewrites the input:
//! the mesh draws at rest until something moves it.
//!
//! A face shows this most. Its mouth and lids draw once their nodes move;
//! its brows, on meshes nothing moves, never do.
//!
//! [`MorphDescriptorsPlugin`] queues each such instance for re-extraction, as
//! Bevy does for a mesh whose material is not ready yet. On the next frame
//! the instance is in `RenderMeshInstances`, so it gets its descriptor before
//! it is collected again. Bevy tracks the bug as bevyengine/bevy#25966, and
//! bevyengine/bevy#26504 fixes it in `bevy_pbr`; drop this plugin once the
//! Bevy the scene builds with has that fix.

use bevy::pbr::{
    collect_meshes_for_gpu_building, MeshesToReextractNextFrame, MorphIndices, RenderMeshInstances,
};
use bevy::prelude::*;
use bevy::render::mesh::RenderMesh;
use bevy::render::render_asset::RenderAssets;
use bevy::render::{Render, RenderApp, RenderSystems};

/// Re-extracts a morphed mesh instance until it has a morph descriptor.
pub struct MorphDescriptorsPlugin;

impl Plugin for MorphDescriptorsPlugin {
    fn build(&self, app: &mut App) {
        if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
            render_app.add_systems(
                Render,
                reextract_undescribed_morphs
                    .in_set(RenderSystems::PrepareMeshes)
                    .after(collect_meshes_for_gpu_building),
            );
        }
    }
}

/// Queues every instance collected this frame whose shape keys have no
/// descriptor yet.
///
/// It runs after collection because collection empties the queue first. An
/// instance whose mesh is not on the GPU yet is queued frame after frame
/// until it is, which is how Bevy waits for a material too. The re-extraction
/// is what makes Bevy write the input again, so the frame its descriptor
/// first exists is a frame it is collected in.
fn reextract_undescribed_morphs(
    morph_indices: Res<MorphIndices>,
    render_mesh_instances: Res<RenderMeshInstances>,
    meshes: Res<RenderAssets<RenderMesh>>,
    // Present only when Bevy builds mesh inputs on the GPU, the one path
    // that writes an input once rather than every frame.
    reextract: Option<ResMut<MeshesToReextractNextFrame>>,
) {
    // Without storage buffers, weights are bound per mesh every frame and
    // there is no descriptor to wait for.
    let MorphIndices::Storage {
        morph_weights_info,
        gpu_descriptor_indices,
        ..
    } = &*morph_indices
    else {
        return;
    };
    let Some(mut reextract) = reextract else {
        return;
    };
    // The weights this frame are those of visible meshes only, so a hidden
    // mesh is not held for re-extraction.
    for &entity in morph_weights_info.keys() {
        if gpu_descriptor_indices.contains_key(&entity) {
            continue;
        }
        let Some(mesh_id) = render_mesh_instances.mesh_asset_id(entity) else {
            continue;
        };
        // A mesh given weights but no shape keys never gets a descriptor, and
        // would otherwise be re-extracted every frame for nothing.
        if meshes
            .get(mesh_id)
            .is_some_and(|mesh| !mesh.has_morph_targets())
        {
            continue;
        }
        reextract.insert(entity);
    }
}
