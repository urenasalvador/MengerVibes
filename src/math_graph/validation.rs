// SPDX-License-Identifier: GPL-3.0-only

use super::model::*;
use super::types::{MathType, Precision};
use serde::Serialize;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidId,
    DuplicateId,
    TreeVersion,
    InvalidShape,
    InvalidContract,
    MissingTree,
    MissingEndpoint,
    InvalidDirection,
    MultipleProducers,
    IncompatiblePorts,
    LocalCycle,
    GroupCycle,
    InvalidCase,
    UnknownType,
    UnknownOperation,
    InvalidSignature,
    InvalidValue,
    MissingProducer,
    InvalidIteration,
    UnknownParameter,
    CostOverflow,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct Location {
    pub tree: Id,
    pub node: Option<Id>,
    pub port: Option<Id>,
    pub link: Option<usize>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Diagnostic {
    pub code: ErrorCode,
    pub location: Location,
}

impl Location {
    fn report(self, code: ErrorCode, diagnostics: &mut Vec<Diagnostic>) {
        diagnostics.push(Diagnostic {
            code,
            location: self,
        });
    }
}

#[derive(Default)]
struct Ports<'a> {
    inputs: HashMap<Id, &'a PortShape>,
    outputs: HashMap<Id, &'a PortShape>,
}

impl<'a> Ports<'a> {
    fn new(
        interface: &'a Interface,
        location: Location,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> Self {
        let mut ports = Self::default();
        let mut ids = HashSet::new();
        for (list, index) in [
            (&interface.inputs, &mut ports.inputs),
            (&interface.outputs, &mut ports.outputs),
        ] {
            for port in list {
                let location = Location {
                    port: Some(port.id),
                    ..location
                };
                check_id(port.id, &mut ids, location, diagnostics);
                if !valid_shape(&port.shape) {
                    location.report(ErrorCode::InvalidShape, diagnostics);
                }
                index.insert(port.id, &port.shape);
            }
        }
        ports
    }

    fn get(&self, port: Id, outbound: bool) -> Result<&'a PortShape, ErrorCode> {
        let (expected, opposite) = if outbound {
            (&self.outputs, &self.inputs)
        } else {
            (&self.inputs, &self.outputs)
        };
        expected.get(&port).copied().ok_or_else(|| {
            if opposite.contains_key(&port) {
                ErrorCode::InvalidDirection
            } else {
                ErrorCode::MissingEndpoint
            }
        })
    }
}

fn valid_shape(shape: &PortShape) -> bool {
    match shape {
        PortShape::Vector(size) => *size != 0,
        PortShape::Matrix { rows, columns } => *rows != 0 && *columns != 0,
        PortShape::Named(name) => !name.trim().is_empty(),
        PortShape::Typed(ty) => ty.is_well_formed(),
        _ => true,
    }
}

fn check_id(id: Id, ids: &mut HashSet<Id>, location: Location, diagnostics: &mut Vec<Diagnostic>) {
    if id.is_nil() {
        location.report(ErrorCode::InvalidId, diagnostics);
    } else if !ids.insert(id) {
        location.report(ErrorCode::DuplicateId, diagnostics);
    }
}

/// Validate structure without inspecting operation semantics or executing the graph.
pub fn validate_trees(trees: &TreeSet) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    let mut interfaces = HashMap::new();
    let mut ids = HashSet::new();
    for (&key, tree) in trees {
        let location = Location {
            tree: key,
            ..Location::default()
        };
        check_id(tree.id, &mut ids, location, &mut diagnostics);
        if key != tree.id {
            location.report(ErrorCode::InvalidId, &mut diagnostics);
        }
        if !(1..=TREE_SCHEMA_VERSION).contains(&tree.schema_version)
            || (tree.schema_version == 1 && tree.uses_v2_features())
        {
            location.report(ErrorCode::TreeVersion, &mut diagnostics);
        }
        interfaces.insert(key, Ports::new(&tree.interface, location, &mut diagnostics));
    }
    for (&key, tree) in trees {
        validate_tree(key, tree, &interfaces, &mut diagnostics);
    }
    let dependencies: HashMap<_, _> = trees
        .iter()
        .map(|(&key, tree)| {
            (
                key,
                tree.dependencies()
                    .filter(|id| trees.contains_key(id))
                    .collect(),
            )
        })
        .collect();
    if let Err(tree) = dependency_order(trees.keys().copied(), &dependencies) {
        Location {
            tree,
            ..Location::default()
        }
        .report(ErrorCode::GroupCycle, &mut diagnostics);
    }
    diagnostics
}

fn validate_tree(
    key: Id,
    tree: &NodeTree,
    interfaces: &HashMap<Id, Ports<'_>>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let location = Location {
        tree: key,
        ..Location::default()
    };
    let boundary = &interfaces[&key];
    for (&port, value) in &tree.input_defaults {
        let location = Location { port: Some(port), ..location };
        match boundary.inputs.get(&port) {
            None => location.report(ErrorCode::MissingEndpoint, diagnostics),
            Some(shape) if MathType::from_shape(shape, Precision::Fp64)
                .is_some_and(|ty| super::Constant::from_json(&ty, value).is_none()) =>
            {
                location.report(ErrorCode::InvalidValue, diagnostics);
            }
            _ => {}
        }
    }
    let mut ids = HashSet::new();
    let mut operations = HashMap::new();
    for node in &tree.nodes {
        let location = Location {
            node: Some(node.id),
            ..location
        };
        check_id(node.id, &mut ids, location, diagnostics);
        match &node.kind {
            NodeKind::Operation { interface, .. } => {
                operations.insert(node.id, Ports::new(interface, location, diagnostics));
            }
            NodeKind::Literal { output, .. } | NodeKind::Parameter { output, .. } => {
                check_id(output.id, &mut HashSet::new(), location, diagnostics);
                if !valid_shape(&output.shape) {
                    Location {
                        port: Some(output.id),
                        ..location
                    }
                    .report(ErrorCode::InvalidShape, diagnostics);
                }
                operations.insert(
                    node.id,
                    Ports {
                        inputs: HashMap::new(),
                        outputs: [(output.id, &output.shape)].into(),
                    },
                );
            }
            NodeKind::Iterate { body, state, .. } => {
                if let Some(ports) = interfaces.get(body) {
                    operations.insert(
                        node.id,
                        Ports {
                            inputs: ports.inputs.clone(),
                            outputs: state
                                .iter()
                                .filter_map(|binding| {
                                    Some((binding.next, *ports.outputs.get(&binding.next)?))
                                })
                                .collect(),
                        },
                    );
                } else {
                    location.report(ErrorCode::MissingTree, diagnostics);
                }
            }
            NodeKind::Group { tree } => {
                if !interfaces.contains_key(tree) {
                    location.report(ErrorCode::MissingTree, diagnostics);
                }
            }
        }
    }
    let sockets: HashMap<_, _> = tree
        .nodes
        .iter()
        .filter_map(|node| {
            let ports = match &node.kind {
                NodeKind::Group { tree } => interfaces.get(tree),
                _ => operations.get(&node.id),
            };
            ports.map(|ports| (node.id, ports))
        })
        .collect();
    for (&node, values) in &tree.input_values {
        for (&port, value) in values {
            if let Some(shape) = resolve(Endpoint::Node { node, port }, false, boundary, &sockets, location, diagnostics)
                && let Some(ty) = MathType::from_shape(shape, super::Precision::Fp64)
                && super::Constant::from_json(&ty, value).is_none()
            {
                Location { node: Some(node), port: Some(port), ..location }
                    .report(ErrorCode::InvalidValue, diagnostics);
            }
        }
    }
    let mut producers = HashSet::new();
    let mut edges: HashMap<Id, Vec<Id>> = HashMap::new();
    for (index, link) in tree.links.iter().enumerate() {
        let location = Location {
            link: Some(index),
            ..location
        };
        let from = resolve(link.from, true, boundary, &sockets, location, diagnostics);
        let to = resolve(link.to, false, boundary, &sockets, location, diagnostics);
        if to.is_some() && !producers.insert(link.to) {
            endpoint_location(location, link.to).report(ErrorCode::MultipleProducers, diagnostics);
        }
        if let (Some(from), Some(to)) = (from, to) {
            if !compatible_shape(from, to) {
                endpoint_location(location, link.to)
                    .report(ErrorCode::IncompatiblePorts, diagnostics);
            }
            if let (Endpoint::Node { node: a, .. }, Endpoint::Node { node: b, .. }) =
                (link.from, link.to)
            {
                edges.entry(a).or_default().push(b);
            }
        }
    }
    if let Err(node) = dependency_order(tree.nodes.iter().map(|node| node.id), &edges) {
        Location {
            node: Some(node),
            ..location
        }
        .report(ErrorCode::LocalCycle, diagnostics);
    }
    if let OutputContract::DistanceField {
        position, distance, ..
    } = tree.contract
        && (!matches!(
            boundary
                .inputs
                .get(&position)
                .and_then(|ty| MathType::from_shape(ty, Precision::Fp32)),
            Some(MathType::Vector { size: 3, .. })
        ) || !matches!(
            boundary
                .outputs
                .get(&distance)
                .and_then(|ty| MathType::from_shape(ty, Precision::Fp32)),
            Some(MathType::Float { .. })
        ))
    {
        location.report(ErrorCode::InvalidContract, diagnostics);
    }
    let mut parameter_ids = HashSet::new();
    for parameter in &tree.parameters {
        let location = Location {
            port: Some(parameter.id),
            ..location
        };
        check_id(parameter.id, &mut parameter_ids, location, diagnostics);
        if !valid_shape(&parameter.shape) {
            location.report(ErrorCode::InvalidShape, diagnostics);
        }
    }
    let mut case_ids = HashSet::new();
    for case in &tree.tests {
        check_id(case.id, &mut case_ids, location, diagnostics);
        if case
            .inputs
            .keys()
            .any(|id| !boundary.inputs.contains_key(id))
            || case
                .expected
                .keys()
                .any(|id| !boundary.outputs.contains_key(id))
            || case.parameters.keys().any(|id| !parameter_ids.contains(id))
            || case
                .tolerance
                .is_some_and(|tolerance| !tolerance.is_valid())
        {
            location.report(ErrorCode::InvalidCase, diagnostics);
        }
    }
}

fn compatible_shape(a: &PortShape, b: &PortShape) -> bool {
    if a == b {
        return true;
    }
    match (a, b) {
        (PortShape::Typed(explicit), generic) | (generic, PortShape::Typed(explicit))
            if !matches!(generic, PortShape::Typed(_)) =>
        {
            MathType::from_shape(generic, explicit.precision().unwrap_or_default()).as_ref()
                == Some(explicit)
        }
        _ => false,
    }
}

fn endpoint_location(location: Location, endpoint: Endpoint) -> Location {
    match endpoint {
        Endpoint::Input { port } | Endpoint::Output { port } => Location {
            port: Some(port),
            ..location
        },
        Endpoint::Node { node, port } => Location {
            node: Some(node),
            port: Some(port),
            ..location
        },
    }
}

fn resolve<'a>(
    endpoint: Endpoint,
    outbound: bool,
    boundary: &Ports<'a>,
    sockets: &HashMap<Id, &Ports<'a>>,
    location: Location,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<&'a PortShape> {
    let result = match endpoint {
        Endpoint::Input { port } if outbound => boundary.get(port, false),
        Endpoint::Output { port } if !outbound => boundary.get(port, true),
        Endpoint::Input { .. } | Endpoint::Output { .. } => Err(ErrorCode::InvalidDirection),
        Endpoint::Node { node, port } => sockets
            .get(&node)
            .ok_or(ErrorCode::MissingEndpoint)
            .and_then(|sockets| sockets.get(port, outbound)),
    };
    result
        .map_err(|code| endpoint_location(location, endpoint).report(code, diagnostics))
        .ok()
}

/// Iterative DFS keeps the call stack independent of graph depth.
pub(crate) fn dependency_order(
    roots: impl Iterator<Item = Id>,
    edges: &HashMap<Id, Vec<Id>>,
) -> Result<Vec<Id>, Id> {
    let mut visited = HashSet::new();
    let mut active = HashSet::new();
    let mut order = Vec::new();
    for root in roots {
        if visited.contains(&root) {
            continue;
        }
        let mut stack = vec![(root, false)];
        while let Some((node, exiting)) = stack.pop() {
            if exiting {
                active.remove(&node);
                visited.insert(node);
                order.push(node);
            } else if active.contains(&node) {
                return Err(node);
            } else if !visited.contains(&node) {
                active.insert(node);
                stack.push((node, true));
                if let Some(children) = edges.get(&node) {
                    stack.extend(children.iter().rev().map(|&child| (child, false)));
                }
            }
        }
    }
    Ok(order)
}
