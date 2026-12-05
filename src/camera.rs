// SPDX-License-Identifier: GPL-3.0-only

use super::*;

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Camera {
    pub(crate) position: [f32; 3],
    pub(crate) velocity: [f32; 3],
    pub(crate) yaw: f32,
    pub(crate) pitch: f32,
    pub(crate) roll: f32,
    // Offset between the transported view frame and the world-up frame.
    pub(crate) look_roll: f32,
    pub(crate) speed: f32,
}
impl Default for Camera {
    fn default() -> Self { Self { position: [0.0, 0.0, 3.2], velocity: [0.0; 3], yaw: 0.0, pitch: 0.0, roll: 0.0, look_roll: 0.0, speed: 1.0 } }
}
impl Camera {
    pub(crate) fn starting_view() -> Self {
        // Equal offsets along the three axes frame the Menger like the app icon.
        Self {
            position: [6.0; 3],
            yaw: -std::f32::consts::FRAC_PI_4,
            pitch: -(1.0 / 2.0_f32.sqrt()).atan(),
            ..Self::default()
        }
    }

    pub(crate) fn framed_view(fractal: Fractal) -> Self {
        let position: [f32; 3] = match fractal {
            Fractal::Mandelbulb => [4.0; 3],
            Fractal::Mandelbox => [12.0; 3],
            Fractal::AmazingSurface => [2.8, 1.0, 4.9],
            Fractal::PseudoKleinian => [1.1, 0.6, 3.4],
            Fractal::FourBranch => [2.8, 1.8, 4.2],
            _ => return Self::starting_view(),
        };
        let [x, y, z] = position;
        Self { position, yaw: (-x).atan2(z), pitch: (-y).atan2(x.hypot(z)), ..Self::default() }
    }

    pub(crate) fn view_roll(&self) -> f32 {
        self.roll + self.look_roll
    }

    pub(crate) fn copy_pose_from(&mut self, view: &Self) {
        self.position = view.position;
        self.yaw = view.yaw;
        self.pitch = view.pitch;
        self.roll = view.roll;
        self.look_roll = view.look_roll;
    }

    pub(crate) fn basis(&self, roll: f32) -> [[f32; 3]; 3] {
        basis(self.yaw, self.pitch, roll)
    }

    pub(crate) fn look(&mut self, dx: f32, dy: f32) {
        if self.roll == 0.0 {
            self.yaw += dx / self.pitch.cos().abs().max(0.1);
            self.pitch = (self.pitch - dy).clamp(-1.55, 1.55);
            return;
        }
        let angle = dx.hypot(dy);
        if angle == 0.0 { return; }
        let [forward, right, up] = self.basis(self.view_roll());
        let (sin, cos) = angle.sin_cos();
        let horizontal = dx / angle;
        let tangent = std::array::from_fn::<_, 3, _>(|i| horizontal * right[i] - (dy / angle) * up[i]);
        // Rotate the whole view frame in the plane of the pointer motion.
        let [x, y, z] = std::array::from_fn(|i| forward[i] * cos + tangent[i] * sin);
        let rotated_right: [f32; 3] = std::array::from_fn(|i| {
            right[i] + horizontal * (tangent[i] * (cos - 1.0) - forward[i] * sin)
        });
        let horizontal_length = x.hypot(z);
        if horizontal_length > 1.0e-7 { self.yaw = x.atan2(-z); }
        self.pitch = y.atan2(horizontal_length);
        let [_, base_right, base_up] = self.basis(0.0);
        let project = |axis: [f32; 3]| rotated_right.iter().zip(axis).map(|(r, a)| r * a).sum::<f32>();
        self.look_roll = project(base_up).atan2(project(base_right)) - self.roll;
    }

    pub(crate) fn update(&mut self, keys: &HashSet<KeyCode>, dt: f32) -> bool {
        let [forward, right, up] = self.basis(self.view_roll());
        let axis = |positive, negative| (keys.contains(&positive) as i32 - keys.contains(&negative) as i32) as f32;
        let f = axis(KeyCode::KeyW, KeyCode::KeyS);
        let r = axis(KeyCode::KeyD, KeyCode::KeyA);
        let u = axis(KeyCode::KeyE, KeyCode::KeyQ);
        let direction = std::array::from_fn::<_, 3, _>(|i| forward[i] * f + right[i] * r + up[i] * u);
        let length = direction.iter().map(|v| v * v).sum::<f32>().sqrt().max(1.0);
        let blend = 1.0 - (-5.0 * dt).exp();
        for i in 0..3 {
            self.velocity[i] += (direction[i] / length * self.speed - self.velocity[i]) * blend;
            self.position[i] += self.velocity[i] * dt;
        }
        let moving = self.velocity.iter().any(|v| v.abs() > 0.0001) || f != 0.0 || r != 0.0 || u != 0.0;
        if !moving { self.velocity = [0.0; 3]; }
        moving
    }
}
