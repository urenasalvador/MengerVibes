// SPDX-License-Identifier: GPL-3.0-only

use super::*;

impl App {
    pub(crate) fn camera_locked_to_view(&self) -> bool {
        self.scene_frame.view_camera
            && self.scene_frame.camera.as_ref().is_some_and(|camera| camera.lock_camera_to_view)
    }

    pub(crate) fn toggle_camera_view(&mut self) {
        self.scene_frame.view_camera = !self.scene_frame.view_camera;
        self.camera.velocity = [0.0; 3];
    }

    pub(crate) fn edit_navigation<T>(&mut self, edit: impl FnOnce(&mut Camera) -> T) -> (T, Option<Camera>) {
        let shot_view = self.camera_locked_to_view();
        let mut view = self.camera.clone();
        if shot_view && let Some(shot) = &self.scene_frame.camera {
            view.copy_pose_from(&shot.camera);
        }
        let mut previous = view.clone();
        let result = edit(&mut view);
        previous.speed = view.speed;
        previous.velocity = view.velocity;

        if shot_view {
            self.camera.speed = view.speed;
            self.camera.velocity = view.velocity;
        } else {
            self.camera = view.clone();
        }
        if shot_view && view != previous && let Some(shot) = &mut self.scene_frame.camera {
            shot.camera.copy_pose_from(&view);
            return (result, Some(view));
        }
        (result, None)
    }

    pub(crate) fn navigate_view<T>(&mut self, edit: impl FnOnce(&mut Camera) -> T) -> T {
        let (result, pose) = self.edit_navigation(edit);
        if let Some(view) = pose {
            self.graph_workspace.update_locked_camera_pose(&view);
        }
        result
    }

    pub(crate) fn viewport_focus(&self, uniforms: [f32; CAMERA_UNIFORM_FLOATS], uv: [f32; 2]) -> Option<f32> {
        if self.uses_cpu_viewport() {
            let project = self.graph_workspace.snapshot()?;
            return cpu_render::focus(&project, &uniforms, uv);
        }
        self.renderer.as_ref()?.viewport.pick_active_field(uniforms, uv)
    }

    pub(crate) fn reset_framing(&mut self) {
        let framed = Camera::framed_view(self.fractal);
        self.navigate_view(|view| {
            view.copy_pose_from(&framed);
            view.velocity = [0.0; 3];
        });
        self.effects.set_focal(STARTING_FOCAL_MM);
    }

    pub(crate) fn pointer_in_graph_viewport(&self) -> bool {
        self.graph_workspace.viewport.is_some_and(|rect| {
            self.egui_ctx.input(|state| state.pointer.hover_pos()).is_some_and(|p| rect.contains(p))
        }) && !self.egui_ctx.is_using_pointer()
    }
}
