// SPDX-License-Identifier: GPL-3.0-only

use super::{model::*, project::Error, storage, validate_trees};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashSet},
    path::Path,
    sync::Arc,
};

const ADD_ID: Id = Id::from_u128(0x7f47b50a_5ad2_4f31_8cb1_4b90fdb50001);

pub struct CoreLibrary {
    trees: TreeSet,
}

impl Default for CoreLibrary {
    fn default() -> Self {
        Self::bundled()
    }
}

impl CoreLibrary {
    pub fn bundled() -> Self {
        fn port(suffix: u128, name: &str) -> Port {
            Port {
                id: Id::from_u128(ADD_ID.as_u128() + suffix),
                name: name.into(),
                shape: PortShape::Scalar,
            }
        }

        let mut tree = NodeTree {
            id: ADD_ID,
            // Preserve the identity and serialized definition of the original Core tree.
            schema_version: 1,
            name: "Add".into(),
            description: "Adds two scalars.".into(),
            interface: Interface {
                inputs: vec![port(1, "A"), port(2, "B")],
                outputs: vec![port(3, "Sum")],
            },
            parameters: Vec::new(),
            nodes: Vec::new(),
            links: Vec::new(),
            input_values: Default::default(),
            input_defaults: Default::default(),
            node_locks: Default::default(),
            contract: OutputContract::Values,
            metadata: Metadata {
                source: Some("MengerVibes Core Library".into()),
                ..Metadata::default()
            },
            tests: Vec::new(),
        };
        let node = Id::from_u128(ADD_ID.as_u128() + 4);
        let a = port(5, "A");
        let b = port(6, "B");
        let sum = port(7, "Sum");
        tree.links = vec![
            Link {
                from: Endpoint::Input {
                    port: tree.interface.inputs[0].id,
                },
                to: Endpoint::Node { node, port: a.id },
            },
            Link {
                from: Endpoint::Input {
                    port: tree.interface.inputs[1].id,
                },
                to: Endpoint::Node { node, port: b.id },
            },
            Link {
                from: Endpoint::Node { node, port: sum.id },
                to: Endpoint::Output {
                    port: tree.interface.outputs[0].id,
                },
            },
        ];
        tree.nodes.push(Node {
            id: node,
            name: "Add".into(),
            kind: NodeKind::Operation {
                opcode: "math.add".into(),
                interface: Interface {
                    inputs: vec![a, b],
                    outputs: vec![sum],
                },
            },
        });
        Self {
            trees: [(tree.id, Arc::new(tree))].into(),
        }
    }

    pub fn trees(&self) -> &TreeSet {
        &self.trees
    }

    pub(crate) fn contains(id: Id) -> bool {
        id == ADD_ID
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UserLibrary {
    roots: BTreeSet<Id>,
    #[serde(deserialize_with = "storage::unique_map")]
    trees: TreeSet,
}

impl UserLibrary {
    pub fn roots(&self) -> &BTreeSet<Id> {
        &self.roots
    }
    pub fn trees(&self) -> &TreeSet {
        &self.trees
    }

    pub fn add(
        &mut self,
        source: Catalog<'_>,
        root: Id,
        collision: CollisionPolicy,
    ) -> Result<Id, Error> {
        let (root, trees) = import_closure(source.trees(), &self.trees, root, collision)?;
        let mut candidate = self.clone();
        candidate.trees.extend(trees);
        candidate.roots.insert(root);
        candidate.validate()?;
        *self = candidate;
        Ok(root)
    }

    pub fn replace(&mut self, mut tree: NodeTree) -> Result<(), Error> {
        if CoreLibrary::contains(tree.id) {
            return Err(Error::ReadOnlyTree(tree.id));
        }
        if !self.trees.contains_key(&tree.id) {
            return Err(Error::MissingTree(tree.id));
        }
        tree.upgrade_schema_for_edit();
        let mut candidate = self.clone();
        candidate.trees.insert(tree.id, Arc::new(tree));
        candidate.validate()?;
        *self = candidate;
        Ok(())
    }

    /// Remove a visible entry and collect dependencies that have no remaining roots.
    pub fn remove(&mut self, root: Id) -> Result<(), Error> {
        if !self.roots.contains(&root) {
            return Err(Error::MissingTree(root));
        }
        let mut candidate = self.clone();
        candidate.roots.remove(&root);
        let kept = dependency_set(&candidate.trees, candidate.roots.iter().copied())?;
        candidate.trees.retain(|id, _| kept.contains(id));
        *self = candidate;
        Ok(())
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        storage::open_library(path.as_ref())
    }

    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), Error> {
        storage::save_library(path.as_ref(), self)
    }

    pub(crate) fn validate(&self) -> Result<(), Error> {
        let diagnostics = validate_trees(&self.trees);
        if !diagnostics.is_empty() {
            return Err(Error::InvalidGraph(diagnostics));
        }
        dependency_set(&self.trees, self.roots.iter().copied())?;
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub enum Catalog<'a> {
    Core(&'a CoreLibrary),
    User(&'a UserLibrary),
    Project(&'a super::project::Project),
}

impl Catalog<'_> {
    fn trees(&self) -> &TreeSet {
        match self {
            Self::Core(library) => library.trees(),
            Self::User(library) => library.trees(),
            Self::Project(project) => project.trees(),
        }
    }

    pub(crate) fn import(
        self,
        destination: &TreeSet,
        root: Id,
        policy: CollisionPolicy,
    ) -> Result<(Id, TreeSet), Error> {
        import_closure(self.trees(), destination, root, policy)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CollisionPolicy {
    #[default]
    Reject,
    Copy,
}

fn dependency_set(
    trees: &TreeSet,
    roots: impl IntoIterator<Item = Id>,
) -> Result<HashSet<Id>, Error> {
    let mut seen = HashSet::new();
    let mut pending: Vec<_> = roots.into_iter().collect();
    while let Some(id) = pending.pop() {
        if seen.insert(id) {
            pending.extend(trees.get(&id).ok_or(Error::MissingTree(id))?.dependencies());
        }
    }
    Ok(seen)
}

fn import_closure(
    source: &TreeSet,
    destination: &TreeSet,
    root: Id,
    policy: CollisionPolicy,
) -> Result<(Id, TreeSet), Error> {
    let closure = dependency_set(source, [root])?;
    let collision = closure
        .iter()
        .copied()
        .filter(|id| destination.get(id).is_some_and(|tree| tree != &source[id]))
        .min();
    if let (CollisionPolicy::Reject, Some(id)) = (policy, collision) {
        return Err(Error::TreeCollision(id));
    }
    if collision.is_none() {
        let additions = closure
            .into_iter()
            .filter(|id| !destination.contains_key(id))
            .map(|id| (id, source[&id].clone()))
            .collect();
        return Ok((root, additions));
    }

    // Copy the closure together so all internal references select the imported revision.
    let remap: std::collections::HashMap<_, _> =
        closure.into_iter().map(|id| (id, Id::new_v4())).collect();
    let mut additions = TreeSet::new();
    for (&old, &new) in &remap {
        let mut tree = (*source[&old]).clone();
        tree.id = new;
        tree.metadata.derived_from = Some(old);
        for node in &mut tree.nodes {
            if let Some(tree) = node.kind.referenced_tree_mut() {
                *tree = remap[tree];
            }
        }
        additions.insert(new, Arc::new(tree));
    }
    Ok((remap[&root], additions))
}
