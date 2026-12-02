// SPDX-License-Identifier: GPL-3.0-only

use super::{
    Builtin, DistanceGuarantee, Endpoint, Id, Interface, Link, MathType, Node, NodeKind, NodeTree,
    OutputContract, Port, PortShape,
};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FractalField {
    Mandelbulb,
    Mandelbox,
    Kifs,
    AmazingSurface,
    PseudoKleinian,
    Sierpinski,
    FourBranch,
}

impl FractalField {
    pub const ALL: [Self; 7] = [
        Self::Mandelbulb,
        Self::Mandelbox,
        Self::Kifs,
        Self::AmazingSurface,
        Self::PseudoKleinian,
        Self::Sierpinski,
        Self::FourBranch,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Mandelbulb => "Mandelbulb",
            Self::Mandelbox => "Mandelbox",
            Self::Kifs => "KIFS",
            Self::AmazingSurface => "Amazing Surface",
            Self::PseudoKleinian => "Pseudo-Kleinian",
            Self::Sierpinski => "Sierpinski Tetrahedron",
            Self::FourBranch => "Four-Branch Knot",
        }
    }

    pub fn builtin(self) -> Builtin {
        match self {
            Self::Mandelbulb => Builtin::Mandelbulb,
            Self::Mandelbox => Builtin::Mandelbox,
            Self::Kifs => Builtin::Kifs,
            Self::AmazingSurface => Builtin::AmazingSurface,
            Self::PseudoKleinian => Builtin::PseudoKleinian,
            Self::Sierpinski => Builtin::Sierpinski,
            Self::FourBranch => Builtin::FourBranch,
        }
    }

    pub fn from_builtin(op: Builtin) -> Option<Self> {
        Self::ALL.into_iter().find(|field| field.builtin() == op)
    }

    pub(super) fn supports_adaptive_detail(self) -> bool {
        matches!(self, Self::Mandelbulb | Self::Mandelbox | Self::AmazingSurface | Self::PseudoKleinian)
    }

    /// Number of float controls that follow the position and depth inputs.
    pub(super) fn control_count(self) -> usize {
        self.controls().2.len()
    }

    pub fn kernel_name(self) -> &'static str {
        self.builtin().opcode().strip_prefix("fractal.").unwrap()
    }

    // Bound a fractal instruction like a loop rather than a scalar math operation.
    pub(super) fn work(self) -> u64 {
        match self {
            Self::Mandelbulb | Self::Mandelbox => 1024,
            _ => 768,
        }
    }

    fn controls(self) -> (&'static str, i32, &'static [(&'static str, f32)]) {
        match self {
            Self::Mandelbulb => (
                "Base depth",
                11,
                &[
                    ("Power", 8.0),
                    ("Polar offset", 0.0),
                    ("Azimuth twist", 0.0),
                    ("Seed offset X", 0.0),
                ],
            ),
            Self::Mandelbox => (
                "Base depth",
                11,
                &[
                    ("Scale", -1.8),
                    ("Box fold limit", 1.0),
                    ("Inner radius", 0.5),
                    ("Outer radius", 1.0),
                ],
            ),
            Self::Kifs => (
                "Depth",
                7,
                &[
                    ("Scale", 2.45),
                    ("Fold rotation Y", 12.0),
                    ("Seed radius", 1.0),
                ],
            ),
            Self::AmazingSurface => (
                "Base depth",
                11,
                &[
                    ("Scale", -2.5),
                    ("Fold limit", 1.0),
                    ("Inner radius", 0.65),
                    ("Scale variation", 0.0),
                ],
            ),
            Self::PseudoKleinian => (
                "Base depth",
                11,
                &[
                    ("Fold limit", 1.0),
                    ("Inversion radius", 0.88),
                    ("Wall thickness", 0.08),
                    ("Offset Z", 0.16),
                ],
            ),
            Self::Sierpinski => ("Depth", 5, &[]),
            Self::FourBranch => (
                "Depth",
                5,
                &[("Thickness", 0.16), ("Spread", 1.05), ("Twist", 32.0)],
            ),
        }
    }

    pub(super) fn accepts(self, inputs: &[MathType], outputs: &[MathType]) -> bool {
        let (
            [
                MathType::Vector { size: 3, precision },
                MathType::I32,
                controls @ ..,
            ],
            [MathType::Float { precision: result }],
        ) = (inputs, outputs)
        else {
            return false;
        };
        precision == result
            && controls.len() == self.controls().2.len()
            && controls.iter().all(|ty| {
                *ty == (MathType::Float {
                    precision: *precision,
                })
            })
    }

    pub fn create(self, settings: Option<(i32, &[f32])>) -> NodeTree {
        let (depth_name, depth, controls) = self.controls();
        let mut tree = operation_group(
            self.name(),
            self.builtin(),
            std::iter::once(("Position", PortShape::Vector(3), None))
                .chain(std::iter::once((
                    depth_name,
                    PortShape::Integer,
                    Some(json!(settings.map_or(depth, |s| s.0))),
                )))
                .chain(
                    controls
                        .iter()
                        .enumerate()
                        .map(|(index, &(name, default))| {
                            (
                                name,
                                PortShape::Scalar,
                                Some(json!(
                                    settings
                                        .and_then(|s| s.1.get(index))
                                        .copied()
                                        .unwrap_or(default)
                                )),
                            )
                        }),
                ),
        );
        tree.contract = OutputContract::DistanceField {
            position: tree.interface.inputs[0].id,
            distance: tree.interface.outputs[0].id,
            signed: !matches!(
                self,
                Self::Mandelbulb | Self::Mandelbox | Self::AmazingSurface
            ),
            guarantee: DistanceGuarantee::Conservative,
        };
        tree
    }
}

pub fn mutation_group() -> NodeTree {
    operation_group(
        "Mutation",
        Builtin::Mutation,
        [
            ("Base", PortShape::Scalar, None),
            ("Mutation", PortShape::Scalar, None),
            ("Factor", PortShape::Scalar, Some(json!(0.5))),
        ],
    )
}

fn operation_group(
    name: &str,
    op: Builtin,
    inputs: impl IntoIterator<Item = (&'static str, PortShape, Option<Value>)>,
) -> NodeTree {
    let mut tree = NodeTree::new(name);
    let node = Id::new_v4();
    let mut sockets = Interface::default();
    for (name, shape, default) in inputs {
        let port = Port {
            id: Id::new_v4(),
            name: name.into(),
            shape,
        };
        let socket = Port {
            id: Id::new_v4(),
            ..port.clone()
        };
        tree.links.push(Link {
            from: Endpoint::Input { port: port.id },
            to: Endpoint::Node {
                node,
                port: socket.id,
            },
        });
        if let Some(default) = default {
            tree.input_defaults.insert(port.id, default);
        }
        tree.interface.inputs.push(port);
        sockets.inputs.push(socket);
    }
    let output = Port {
        id: Id::new_v4(),
        name: "Distance".into(),
        shape: PortShape::Scalar,
    };
    let socket = Port {
        id: Id::new_v4(),
        ..output.clone()
    };
    tree.links.push(Link {
        from: Endpoint::Node {
            node,
            port: socket.id,
        },
        to: Endpoint::Output { port: output.id },
    });
    sockets.outputs.push(socket);
    tree.interface.outputs.push(output);
    tree.nodes.push(Node {
        id: node,
        name: name.into(),
        kind: NodeKind::Operation {
            opcode: op.opcode().into(),
            interface: sockets,
        },
    });
    tree
}
