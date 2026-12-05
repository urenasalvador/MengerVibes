// SPDX-License-Identifier: GPL-3.0-only

use super::types::{MathType, Precision};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};

pub use uuid::Uuid as Id;

pub const TREE_SCHEMA_VERSION: u32 = 2;
pub type TreeSet = BTreeMap<Id, std::sync::Arc<NodeTree>>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeTree {
    pub id: Id,
    pub schema_version: u32,
    pub name: String,
    pub description: String,
    pub interface: Interface,
    pub parameters: Vec<Parameter>,
    pub nodes: Vec<Node>,
    pub links: Vec<Link>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub input_values: BTreeMap<Id, BTreeMap<Id, serde_json::Value>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub input_defaults: BTreeMap<Id, serde_json::Value>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub node_locks: BTreeSet<NodeLock>,
    pub contract: OutputContract,
    pub metadata: Metadata,
    pub tests: Vec<MathCase>,
}

impl NodeTree {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: Id::new_v4(),
            schema_version: TREE_SCHEMA_VERSION,
            name: name.into(),
            description: String::new(),
            interface: Interface::default(),
            parameters: Vec::new(),
            nodes: Vec::new(),
            links: Vec::new(),
            input_values: BTreeMap::new(),
            input_defaults: BTreeMap::new(),
            node_locks: BTreeSet::new(),
            contract: OutputContract::Values,
            metadata: Metadata::default(),
            tests: Vec::new(),
        }
    }

    pub(crate) fn dependencies(&self) -> impl Iterator<Item = Id> + '_ {
        self.nodes
            .iter()
            .filter_map(|node| node.kind.referenced_tree())
    }

    /// Nodes with a path to the tree output: those feeding an output link,
    /// directly or through other nodes.
    pub(crate) fn live_nodes(&self) -> HashSet<Id> {
        let mut live = HashSet::new();
        let mut pending: Vec<Id> = self
            .links
            .iter()
            .filter(|link| matches!(link.to, Endpoint::Output { .. }))
            .filter_map(|link| match link.from {
                Endpoint::Node { node, .. } => Some(node),
                _ => None,
            })
            .collect();
        while let Some(node) = pending.pop() {
            if !live.insert(node) {
                continue;
            }
            pending.extend(self.links.iter().filter_map(|link| match (link.from, link.to) {
                (Endpoint::Node { node: from, .. }, Endpoint::Node { node: to, .. }) if to == node => Some(from),
                _ => None,
            }));
        }
        live
    }

    /// A copy without the nodes that cannot reach the output, or `None` when
    /// every node is already live. Rendering never needs the removed nodes.
    pub fn without_dead_nodes(&self) -> Option<NodeTree> {
        let live = self.live_nodes();
        if self.nodes.iter().all(|node| live.contains(&node.id)) {
            return None;
        }
        let mut pruned = self.clone();
        pruned.nodes.retain(|node| live.contains(&node.id));
        pruned.links.retain(|link| {
            [link.from, link.to].iter().all(|end| match end {
                Endpoint::Node { node, .. } => live.contains(node),
                _ => true,
            })
        });
        pruned.input_values.retain(|node, _| live.contains(node));
        pruned.node_locks.retain(|lock| match lock {
            NodeLock::Node(node) => live.contains(node),
            _ => true,
        });
        Some(pruned)
    }

    /// Trees referenced by live nodes only.
    pub(crate) fn live_dependencies(&self) -> Vec<Id> {
        let live = self.live_nodes();
        self.nodes
            .iter()
            .filter(|node| live.contains(&node.id))
            .filter_map(|node| node.kind.referenced_tree())
            .collect()
    }

    pub(crate) fn uses_v2_features(&self) -> bool {
        !self.input_values.is_empty()
            || !self.input_defaults.is_empty()
            || self.interface.has_explicit_type()
            || self
                .parameters
                .iter()
                .any(|parameter| matches!(parameter.shape, PortShape::Typed(_)))
            || self.nodes.iter().any(|node| match &node.kind {
                NodeKind::Group { .. } => false,
                NodeKind::Operation { interface, .. } => interface.has_explicit_type(),
                _ => true,
            })
    }

    pub(crate) fn upgrade_schema_for_edit(&mut self) {
        if self.schema_version == 1 && self.uses_v2_features() {
            self.schema_version = 2;
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeLock {
    Node(Id),
    Inputs,
    Outputs,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Interface {
    pub inputs: Vec<Port>,
    pub outputs: Vec<Port>,
}

impl Interface {
    fn has_explicit_type(&self) -> bool {
        self.inputs
            .iter()
            .chain(&self.outputs)
            .any(|port| matches!(port.shape, PortShape::Typed(_)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Port {
    pub id: Id,
    pub name: String,
    pub shape: PortShape,
}

/// Structural socket shape. Operation signatures and precision rules belong to the typed IR.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortShape {
    Boolean,
    Integer,
    Scalar,
    Vector(u32),
    Matrix { rows: u32, columns: u32 },
    Named(String),
    Typed(MathType),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Parameter {
    pub id: Id,
    pub name: String,
    pub shape: PortShape,
    pub default: serde_json::Value,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    pub id: Id,
    pub name: String,
    pub kind: NodeKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NodeKind {
    Operation {
        opcode: String,
        interface: Interface,
    },
    Group {
        tree: Id,
    },
    Literal {
        output: Port,
        value: serde_json::Value,
    },
    Parameter {
        output: Port,
        parameter: Id,
    },
    Iterate {
        body: Id,
        state: Vec<LoopState>,
        stop: Option<Id>,
        max_iterations: u32,
    },
}

impl NodeKind {
    pub(crate) fn referenced_tree(&self) -> Option<Id> {
        match *self {
            Self::Group { tree } => Some(tree),
            Self::Iterate { body, .. } => Some(body),
            _ => None,
        }
    }

    pub(crate) fn referenced_tree_mut(&mut self) -> Option<&mut Id> {
        match self {
            Self::Group { tree } => Some(tree),
            Self::Iterate { body, .. } => Some(body),
            _ => None,
        }
    }
}

/// A body input updated from a body output after each iteration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopState {
    pub input: Id,
    pub next: Id,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    pub from: Endpoint,
    pub to: Endpoint,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "end", rename_all = "snake_case")]
pub enum Endpoint {
    Input { port: Id },
    Output { port: Id },
    Node { node: Id, port: Id },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OutputContract {
    Values,
    DistanceField {
        position: Id,
        distance: Id,
        signed: bool,
        guarantee: DistanceGuarantee,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DistanceGuarantee {
    Exact,
    Conservative,
    Unverified,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Metadata {
    pub authors: Vec<String>,
    pub source: Option<String>,
    pub derived_from: Option<Id>,
    pub tags: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MathCase {
    pub id: Id,
    pub name: String,
    pub inputs: BTreeMap<Id, serde_json::Value>,
    pub parameters: BTreeMap<Id, serde_json::Value>,
    pub expected: BTreeMap<Id, serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precision: Option<Precision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tolerance: Option<Tolerance>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tolerance {
    pub absolute: f64,
    pub relative: f64,
}

impl Tolerance {
    pub fn is_valid(self) -> bool {
        self.absolute.is_finite()
            && self.absolute >= 0.0
            && self.relative.is_finite()
            && self.relative >= 0.0
    }
}
