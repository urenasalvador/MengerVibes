// SPDX-License-Identifier: GPL-3.0-only

use super::{
    Builtin, DistanceGuarantee, Endpoint, Id, Interface, Link, LoopState, Node, NodeKind, NodeTree,
    OutputContract, Parameter, Port, PortShape,
};
use serde_json::{Value, json};

mod menger;
pub use menger::{MAX_MENGER_DEPTH, menger_study};
pub(crate) use menger::upgrade_saved_menger;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReferenceField {
    AmazingSurface,
    PseudoKleinian,
}

impl ReferenceField {
    pub const ALL: [Self; 2] = [Self::AmazingSurface, Self::PseudoKleinian];

    pub fn label(self) -> &'static str {
        match self {
            Self::AmazingSurface => "Amazing Surface · reference study",
            Self::PseudoKleinian => "Pseudo-Kleinian · reference study",
        }
    }

    /// Construct a new, editable pair of graphs from the fold geometry.
    /// These orbit fields have no demonstrated conservative distance bound.
    pub fn create(self) -> [NodeTree; 2] {
        let mut body = Graph::new("Fold iteration");
        let position = body.input("Orbit position", PortShape::Vector(3));
        let gain = body.input("Orbit gain", PortShape::Scalar);
        let seed = (self == Self::AmazingSurface).then(|| body.input("Seed", PortShape::Vector(3)));
        let scale_state = seed
            .as_ref()
            .map(|_| body.input("Orbit scale", PortShape::Scalar));
        let limit = body.parameter("Fold extent", PortShape::Scalar, json!(1.0));
        let negative_limit = body.unary(Builtin::Negate, &limit, PortShape::Scalar);
        let mut coords = body.operation(
            Builtin::Decompose,
            &[&position],
            &[PortShape::Scalar, PortShape::Scalar, PortShape::Scalar],
        );
        let fold_count = if self == Self::AmazingSurface { 2 } else { 3 };
        for coord in coords.iter_mut().take(fold_count) {
            // Reflection across the nearest face of the box.
            let lower = body.binary(Builtin::Max, coord, &negative_limit);
            let clamped = body.binary(Builtin::Min, &lower, &limit);
            let reflected = body.binary(Builtin::Add, &clamped, &clamped);
            *coord = body.binary(Builtin::Subtract, &reflected, coord);
        }
        let folded = body.unary_list(Builtin::Construct, &coords, PortShape::Vector(3));
        let one = body.literal("One", PortShape::Scalar, json!(1.0));
        let spherical_radius2 = body.output(Builtin::Dot, &[&folded, &folded], PortShape::Scalar);
        let radius2 = if seed.is_some() {
            let x2 = body.binary(Builtin::Multiply, &coords[0], &coords[0]);
            let y2 = body.binary(Builtin::Multiply, &coords[1], &coords[1]);
            let cylindrical_radius2 = body.binary(Builtin::Add, &x2, &y2);
            let cylinder = body.parameter("Cylindrical inversion", PortShape::Boolean, json!(true));
            body.output(
                Builtin::Select,
                &[&cylinder, &cylindrical_radius2, &spherical_radius2],
                PortShape::Scalar,
            )
        } else {
            spherical_radius2
        };
        let r2 = if seed.is_some() {
            one.clone()
        } else {
            let radius = body.parameter("Inversion radius", PortShape::Scalar, json!(1.0));
            body.binary(Builtin::Multiply, &radius, &radius)
        };
        let min2 = if self == Self::AmazingSurface {
            let small = body.parameter("Inner radius", PortShape::Scalar, json!(0.5));
            body.binary(Builtin::Multiply, &small, &small)
        } else {
            body.literal("Inversion floor", PortShape::Scalar, json!(0.0001))
        };
        let denom = body.binary(Builtin::Max, &min2, &radius2);
        let inversion = body.binary(Builtin::Divide, &r2, &denom);
        let fold_gain = body.binary(Builtin::Max, &one, &inversion);
        let mut scale_result = None;
        let (factor, translation) =
            if let Some((seed, scale)) = seed.as_ref().zip(scale_state.as_ref()) {
                let vary = body.parameter("Scale variation", PortShape::Scalar, json!(0.0));
                let absolute = body.unary(Builtin::Abs, scale, PortShape::Scalar);
                let deviation = body.binary(Builtin::Subtract, &absolute, &one);
                let variation = body.binary(Builtin::Multiply, &deviation, &vary);
                let next_scale = body.binary(Builtin::Add, scale, &variation);
                scale_result = Some(body.finish("Next scale", &next_scale));
                let translation = body.operation(
                    Builtin::Decompose,
                    &[seed],
                    &[PortShape::Scalar, PortShape::Scalar, PortShape::Scalar],
                );
                (
                    body.binary(Builtin::Multiply, &fold_gain, &next_scale),
                    body.output(
                        Builtin::Construct,
                        &[&translation[1], &translation[0], &translation[2]],
                        PortShape::Vector(3),
                    ),
                )
            } else {
                let offset = body.parameter(
                    "Translation",
                    PortShape::Vector(3),
                    json!([0.0, 0.0, 0.075]),
                );
                (fold_gain, offset)
            };
        let transformed = body.binary(Builtin::Scale, &folded, &factor);
        let next = body.binary(Builtin::Add, &transformed, &translation);
        let next = if seed.is_some() {
            body.rotate_xyz(&next)
        } else {
            next
        };
        let scale = body.unary(Builtin::Abs, &factor, PortShape::Scalar);
        let gain_scaled = body.binary(Builtin::Multiply, &gain, &scale);
        let next_gain = if self == Self::AmazingSurface {
            body.binary(Builtin::Add, &gain_scaled, &one)
        } else {
            gain_scaled
        };
        let position_result = body.finish("Next position", &next);
        let gain_result = body.finish("Next gain", &next_gain);
        let stop = if seed.is_some() {
            let escape = body.parameter("Escape radius", PortShape::Scalar, json!(20.0));
            let bound = body.binary(Builtin::Multiply, &escape, &escape);
            let squared = body.output(Builtin::Dot, &[&next, &next], PortShape::Scalar);
            let inside = body.output(Builtin::Less, &[&squared, &bound], PortShape::Boolean);
            let escaped = body.unary(Builtin::Not, &inside, PortShape::Boolean);
            Some(body.finish("Escaped", &escaped))
        } else {
            None
        };

        let mut root = Graph::new(self.label());
        root.tree.metadata.source = Some(match self {
            Self::AmazingSurface => "Kali; Luca GN (DarkBeam), Amazing Surf.m3f, Mandelbulb3D: https://github.com/thargor6/mb3d/blob/master/M3Formulas/Amazing%20Surf.m3f",
            Self::PseudoKleinian => "Torsten Stier, Hybrid Pseudo Kleinians: https://www.imaginary.org/node/2364 ; Nakamura, 2022: https://meiji.repo.nii.ac.jp/record/14727/",
        }.into());
        root.tree.metadata.tags = vec!["experimental".into(), "independent-fold-study".into()];
        root.tree.description = if seed.is_some() {
            "Independent orbit based on the published formula. Rotations use X, Y, then Z and default to zero. The terminal distance is experimental.".into()
        } else {
            "Independent orbit field derived from the fold geometry. The terminal level and gain are experimental.".into()
        };
        let p = root.input("Position", PortShape::Vector(3));
        let g = root.literal("Unit gain", PortShape::Scalar, json!(1.0));
        let node = Id::new_v4();
        let mut state = vec![
            LoopState {
                input: port_id(&position),
                next: position_result,
            },
            LoopState {
                input: port_id(&gain),
                next: gain_result,
            },
        ];
        if let Some((scale, result)) = scale_state.as_ref().zip(scale_result) {
            let initial = root.parameter("Initial scale", PortShape::Scalar, json!(1.5));
            root.connect(
                &initial,
                Endpoint::Node {
                    node,
                    port: port_id(scale),
                },
            );
            state.push(LoopState {
                input: port_id(scale),
                next: result,
            });
        }
        root.tree.nodes.push(Node {
            id: node,
            name: "Iterate folds".into(),
            kind: NodeKind::Iterate {
                body: body.tree.id,
                state,
                stop,
                max_iterations: 8,
            },
        });
        root.connect(
            &p,
            Endpoint::Node {
                node,
                port: port_id(&position),
            },
        );
        root.connect(
            &g,
            Endpoint::Node {
                node,
                port: port_id(&gain),
            },
        );
        if let Some(seed) = &seed {
            root.connect(
                &p,
                Endpoint::Node {
                    node,
                    port: port_id(seed),
                },
            );
        }
        let orbit = Pin {
            endpoint: Endpoint::Node {
                node,
                port: position_result,
            },
            shape: PortShape::Vector(3),
        };
        let stretch = Pin {
            endpoint: Endpoint::Node {
                node,
                port: gain_result,
            },
            shape: PortShape::Scalar,
        };
        let length = root.unary(Builtin::Length, &orbit, PortShape::Scalar);
        let terminal_level = root.parameter(
            "Terminal radius",
            PortShape::Scalar,
            if self == Self::AmazingSurface {
                json!(3.0)
            } else {
                json!(0.55)
            },
        );
        let numerator = root.binary(Builtin::Subtract, &length, &terminal_level);
        let stretch = root.binary(Builtin::Max, &stretch, &g);
        let field = root.binary(Builtin::Divide, &numerator, &stretch);
        let distance = root.finish("Field", &field);
        root.tree.contract = OutputContract::DistanceField {
            position: port_id(&p),
            distance,
            signed: true,
            guarantee: DistanceGuarantee::Unverified,
        };
        [root.tree, body.tree]
    }
}

fn port_id(pin: &Pin) -> Id {
    match pin.endpoint {
        Endpoint::Input { port } | Endpoint::Output { port } | Endpoint::Node { port, .. } => port,
    }
}

#[derive(Clone)]
struct Pin {
    endpoint: Endpoint,
    shape: PortShape,
}

struct Graph {
    tree: NodeTree,
}

impl Graph {
    fn new(name: &str) -> Self {
        Self {
            tree: NodeTree::new(name),
        }
    }

    fn input(&mut self, name: &str, shape: PortShape) -> Pin {
        let id = Id::new_v4();
        self.tree.interface.inputs.push(Port {
            id,
            name: name.into(),
            shape: shape.clone(),
        });
        Pin {
            endpoint: Endpoint::Input { port: id },
            shape,
        }
    }

    fn rotate_xyz(&mut self, point: &Pin) -> Pin {
        let mut coordinates = self.operation(
            Builtin::Decompose,
            &[point],
            &[PortShape::Scalar, PortShape::Scalar, PortShape::Scalar],
        );
        let degrees_to_radians = self.literal(
            "Radians per degree",
            PortShape::Scalar,
            json!(std::f64::consts::PI / 180.0),
        );
        for (axis, a, b) in [("X", 1, 2), ("Y", 2, 0), ("Z", 0, 1)] {
            let degrees = self.parameter(
                &format!("Rotation {axis} (degrees)"),
                PortShape::Scalar,
                json!(0.0),
            );
            let radians = self.binary(Builtin::Multiply, &degrees, &degrees_to_radians);
            let cosine = self.unary(Builtin::Cos, &radians, PortShape::Scalar);
            let sine = self.unary(Builtin::Sin, &radians, PortShape::Scalar);
            let ac = self.binary(Builtin::Multiply, &coordinates[a], &cosine);
            let bs = self.binary(Builtin::Multiply, &coordinates[b], &sine);
            let as_ = self.binary(Builtin::Multiply, &coordinates[a], &sine);
            let bc = self.binary(Builtin::Multiply, &coordinates[b], &cosine);
            coordinates[a] = self.binary(Builtin::Subtract, &ac, &bs);
            coordinates[b] = self.binary(Builtin::Add, &as_, &bc);
        }
        self.unary_list(Builtin::Construct, &coordinates, PortShape::Vector(3))
    }

    fn connect(&mut self, from: &Pin, to: Endpoint) {
        self.tree.links.push(Link {
            from: from.endpoint,
            to,
        });
    }

    fn finish(&mut self, name: &str, from: &Pin) -> Id {
        let id = Id::new_v4();
        self.tree.interface.outputs.push(Port {
            id,
            name: name.into(),
            shape: from.shape.clone(),
        });
        self.connect(from, Endpoint::Output { port: id });
        id
    }

    fn constant_like(
        &mut self,
        name: &str,
        shape: PortShape,
        make: impl FnOnce(Port) -> NodeKind,
    ) -> Pin {
        let id = Id::new_v4();
        let port = Id::new_v4();
        let output = Port {
            id: port,
            name: "Value".into(),
            shape: shape.clone(),
        };
        self.tree.nodes.push(Node {
            id,
            name: name.into(),
            kind: make(output),
        });
        Pin {
            endpoint: Endpoint::Node { node: id, port },
            shape,
        }
    }

    fn literal(&mut self, name: &str, shape: PortShape, value: Value) -> Pin {
        self.constant_like(name, shape, |output| NodeKind::Literal { output, value })
    }

    fn parameter(&mut self, name: &str, shape: PortShape, default: Value) -> Pin {
        let parameter = Id::new_v4();
        self.tree.parameters.push(Parameter {
            id: parameter,
            name: name.into(),
            shape: shape.clone(),
            default,
            description: String::new(),
        });
        self.constant_like(name, shape, |output| NodeKind::Parameter {
            output,
            parameter,
        })
    }

    fn unary(&mut self, op: Builtin, a: &Pin, output: PortShape) -> Pin {
        self.output(op, &[a], output)
    }

    fn unary_list(&mut self, op: Builtin, inputs: &[Pin], output: PortShape) -> Pin {
        self.output(op, &inputs.iter().collect::<Vec<_>>(), output)
    }

    fn binary(&mut self, op: Builtin, a: &Pin, b: &Pin) -> Pin {
        self.output(op, &[a, b], a.shape.clone())
    }

    fn output(&mut self, op: Builtin, inputs: &[&Pin], shape: PortShape) -> Pin {
        self.operation(op, inputs, &[shape]).pop().unwrap()
    }

    fn operation(&mut self, op: Builtin, inputs: &[&Pin], outputs: &[PortShape]) -> Vec<Pin> {
        let node = Id::new_v4();
        let ports = |shapes: &[PortShape], prefix: &str| {
            shapes
                .iter()
                .enumerate()
                .map(|(i, shape)| Port {
                    id: Id::new_v4(),
                    name: format!("{prefix} {}", i + 1),
                    shape: shape.clone(),
                })
                .collect::<Vec<_>>()
        };
        let arguments = ports(
            &inputs
                .iter()
                .map(|input| input.shape.clone())
                .collect::<Vec<_>>(),
            "Input",
        );
        let results = ports(outputs, "Value");
        for (input, target) in inputs.iter().zip(&arguments) {
            self.connect(
                input,
                Endpoint::Node {
                    node,
                    port: target.id,
                },
            );
        }
        let output_pins = results
            .iter()
            .map(|out| Pin {
                endpoint: Endpoint::Node { node, port: out.id },
                shape: out.shape.clone(),
            })
            .collect();
        self.tree.nodes.push(Node {
            id: node,
            name: op.opcode().trim_start_matches("math.").into(),
            kind: NodeKind::Operation {
                opcode: op.opcode().into(),
                interface: Interface {
                    inputs: arguments,
                    outputs: results,
                },
            },
        });
        output_pins
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math_graph::{
        Constant, Precision, TreeSet,
        cpu::{EvaluationOptions, Inputs, Target, evaluate},
        lower,
    };
    use std::sync::Arc;

    fn step(
        position: [f64; 3],
        seed: [f64; 3],
        scale: f64,
        overrides: &[(&str, Value)],
    ) -> ([f64; 3], f64, bool) {
        let [_, body] = ReferenceField::AmazingSurface.create();
        let id = body.id;
        let input_values = [json!(position), json!(1.0), json!(seed), json!(scale)];
        let inputs = body
            .interface
            .inputs
            .iter()
            .map(|port| port.id)
            .zip(input_values)
            .collect();
        let parameters: Inputs = overrides
            .iter()
            .map(|(name, value)| {
                let param = body
                    .parameters
                    .iter()
                    .find(|param| param.name == *name)
                    .unwrap();
                (param.id, value.clone())
            })
            .collect();
        let output = |name| {
            body.interface
                .outputs
                .iter()
                .find(|port| port.name == name)
                .unwrap()
                .id
        };
        let (point, next_scale, escaped) = (
            output("Next position"),
            output("Next scale"),
            output("Escaped"),
        );
        let trees: TreeSet = [(id, Arc::new(body))].into();
        let program = lower(&trees, id, Precision::Fp64).unwrap();
        let result = evaluate(
            &program,
            &inputs,
            &[(id, parameters)].into(),
            Target::Outputs,
            EvaluationOptions::default(),
        )
        .result
        .unwrap();
        let Constant::Aggregate(coords) = &*result[&point] else {
            panic!("position vector")
        };
        let scalar = |value: &Constant| {
            let Constant::Fp64(value) = value else {
                panic!("FP64 scalar")
            };
            *value
        };
        let Constant::Bool(escaped) = *result[&escaped] else {
            panic!("escape flag")
        };
        (
            std::array::from_fn(|i| scalar(&coords[i])),
            scalar(&result[&next_scale]),
            escaped,
        )
    }

    #[test]
    fn published_orbit_swaps_seed_axes_and_carries_scale_through_the_fold() {
        let (point, scale, escaped) = step(
            [1.0, 0.0, 0.0],
            [2.0, 3.0, 4.0],
            2.0,
            &[
                ("Scale variation", json!(0.5)),
                ("Rotation Z (degrees)", json!(90.0)),
                ("Escape radius", json!(3.0)),
            ],
        );
        let expected = [-2.0, 5.5, 4.0];
        for (actual, expected) in point.into_iter().zip(expected) {
            assert!((actual - expected).abs() < 1e-12);
        }
        assert_eq!(scale, 2.5);
        assert!(escaped);
    }

    #[test]
    fn cylindrical_and_spherical_inversions_use_different_radii() {
        let (cylinder, _, _) = step([0.5, 0.0, 1.0], [0.0; 3], 1.5, &[]);
        let (sphere, _, _) = step(
            [0.5, 0.0, 1.0],
            [0.0; 3],
            1.5,
            &[("Cylindrical inversion", json!(false))],
        );
        assert_eq!(cylinder, [3.0, 0.0, 6.0]);
        assert_eq!(sphere, [0.75, 0.0, 1.5]);
    }
}
