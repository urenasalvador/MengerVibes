use super::*;

pub(super) enum TreeMenuAction {
    Add,
    Reset,
    Dialog(ItemAction),
}

pub(super) const INPUT_NODE: &str = "Tree inputs";
pub(super) const OUTPUT_NODE: &str = "Tree outputs";
pub(super) struct Socket {
    pub(super) endpoint: Endpoint,
    pub(super) name: String,
    pub(super) shape: PortShape,
}

impl Socket {
    pub(super) fn from_port(endpoint: Endpoint, port: &Port) -> Self {
        Self { endpoint, name: port.name.clone(), shape: port.shape.clone() }
    }
}

pub(in crate::graph_workspace) struct NodeDrag {
    pub(super) area: Id,
    pub(super) tree: Id,
    pub(super) target: CardTarget,
    pub(super) start: [f32; 2],
    pub(super) position: [f32; 2],
    pub(super) zoom: f32,
    pub(super) continuous: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum CardTarget {
    Node(Id),
    Interface { output: bool },
}

impl CardTarget {
    pub(super) fn lock(self) -> NodeLock {
        match self {
            Self::Node(id) => NodeLock::Node(id),
            Self::Interface { output: false } => NodeLock::Inputs,
            Self::Interface { output: true } => NodeLock::Outputs,
        }
    }
}

#[derive(Clone)]
pub(super) struct LibraryNode {
    pub(super) area: Id,
    pub(super) tree: Id,
    pub(super) item: LibraryItem,
}

#[derive(Clone)]
pub(super) enum LibraryItem {
    Node(Node),
    Fractal(FractalTemplate),
}

#[derive(Clone, Copy)]
pub(in crate::graph_workspace) enum FractalTemplate {
    Menger { depth: u32, width: f32, rotation: [f32; 3] },
    Field { field: FractalField, depth: i32, settings: [f32; 4] },
    Reference(ReferenceField),
    Mutation,
}

impl FractalTemplate {
    pub(super) fn from_formula(field: FractalField, app: &crate::App) -> Self {
        Self::field_settings(field, app, None)
    }

    pub(super) fn field_settings(field: FractalField, app: &crate::App, stage: Option<&crate::MutationStage>) -> Self {
        use crate::Fractal;
        let orbit = stage.map_or(&app.orbit_depths, |stage| &stage.orbit_depths);
        let folds = stage.map_or(&app.fold_parameters, |stage| &stage.fold_parameters);
        let depth = |formula| orbit.0[crate::OrbitDepths::index(formula).unwrap()] as i32;
        let (depth, settings) = match field {
            FractalField::Mandelbulb => {
                let [polar, twist, seed] = stage.map_or(&app.mandelbulb_parameters, |stage| &stage.bulb_parameters).values();
                (depth(Fractal::Mandelbulb), [stage.map_or(app.power, |stage| stage.bulb_power), polar, twist, seed])
            }
            FractalField::Mandelbox => (depth(Fractal::Mandelbox), stage.map_or(&app.mandelbox_parameters, |stage| &stage.box_parameters).values()),
            FractalField::Kifs => {
                let [depth, scale, angle, radius] = folds.kifs;
                (depth as i32, [scale, angle, radius, 0.0])
            }
            FractalField::AmazingSurface => (depth(Fractal::AmazingSurface), folds.amazing_surface),
            FractalField::PseudoKleinian => (depth(Fractal::PseudoKleinian), folds.pseudo_kleinian),
            FractalField::Sierpinski => (stage.map_or(&app.sierpinski, |stage| &stage.sierpinski).depth as i32, [0.0; 4]),
            FractalField::FourBranch => {
                let [depth, thickness, spread, twist] = stage.map_or(app.four_branch, |stage| stage.four_branch).values();
                (depth as i32, [thickness, spread, twist, 0.0])
            }
        };
        Self::Field { field, depth, settings }
    }

    pub(in crate::graph_workspace) fn legacy_definition(formula: crate::Fractal, app: &crate::App, stage: Option<&crate::MutationStage>) -> Vec<NodeTree> {
        use crate::Fractal;
        let field = match formula {
            Fractal::Menger => {
                let menger = stage.map_or(&app.menger_parameters, |stage| &stage.menger_parameters);
                return Self::Menger { depth: menger.depth, width: menger.tunnel_width, rotation: menger.rotation }.create();
            }
            Fractal::Mandelbulb => FractalField::Mandelbulb,
            Fractal::Mandelbox => FractalField::Mandelbox,
            Fractal::Kifs => FractalField::Kifs,
            Fractal::AmazingSurface => FractalField::AmazingSurface,
            Fractal::PseudoKleinian => FractalField::PseudoKleinian,
            Fractal::Sierpinski => FractalField::Sierpinski,
            Fractal::FourBranch => FractalField::FourBranch,
        };
        Self::field_settings(field, app, stage).create()
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Menger { .. } => "Menger",
            Self::Field { field, .. } => field.name(),
            Self::Reference(field) => field.label(),
            Self::Mutation => "Mutation",
        }
    }

    pub(super) fn tag(self) -> &'static str {
        match self {
            Self::Menger { .. } => "library-menger",
            Self::Field { field, .. } => field.builtin().opcode(),
            Self::Reference(ReferenceField::AmazingSurface) => "library-amazing-surface",
            Self::Reference(ReferenceField::PseudoKleinian) => "library-pseudo-kleinian",
            Self::Mutation => Builtin::Mutation.opcode(),
        }
    }

    pub(super) fn create(self) -> Vec<NodeTree> {
        let mut trees: Vec<NodeTree> = match self {
            Self::Menger { depth, width, rotation } => mengervibes::math_graph::menger_study(depth, width, rotation).into(),
            Self::Field { field, depth, settings } => vec![field.create(Some((depth, &settings)))],
            Self::Reference(field) => field.create().into(),
            Self::Mutation => vec![mengervibes::math_graph::mutation_group()],
        };
        let root = &mut trees[0];
        root.name = self.name().into();
        root.metadata.tags.push(self.tag().into());
        let parameters: Vec<_> = root.parameters.iter().filter(|parameter| {
            !root.nodes.iter().any(|node| root.node_locks.contains(&NodeLock::Node(node.id))
                && matches!(node.kind, NodeKind::Parameter { parameter: id, .. } if id == parameter.id))
        }).map(|parameter| parameter.id).collect();
        for id in parameters {
            crate::graph_workspace::groups::expose_group_parameter(root, id);
        }
        trees
    }
}

#[derive(Clone, Copy)]
pub(in crate::graph_workspace) struct SocketDrag {
    pub(in crate::graph_workspace) tree: Id,
    pub(super) from: Endpoint,
    pub(super) original_input: Option<Endpoint>,
}

pub(in crate::graph_workspace) struct CanvasGrab {
    pub(super) area: Id,
    pub(super) origin: PhysicalPosition<f64>,
    pub(super) confined: bool,
    pub(super) mode: GrabMode,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum GrabMode { Pan, Node, Wire }
