// SPDX-License-Identifier: GPL-3.0-only

use mengervibes::math_graph::{
    Builtin, DistanceGuarantee, Edit, Endpoint, Id, Link, Node, NodeKind, NodeTree, OutputContract,
    PortShape, mutation_group,
};
use serde_json::json;

use super::{
    GraphWorkspace,
    canvas::{FractalTemplate, port, study_tree_edits},
};
use crate::App;

impl GraphWorkspace {
    pub(super) fn install_legacy_scene(&mut self, app: &App, keep_node_base: bool) -> bool {
        self.ensure_project();
        let existing = keep_node_base
            .then(|| self.project().render_tree())
            .flatten()
            .and_then(|id| self.project().trees().get(&id).cloned());
        let stages = std::iter::once(&app.mutation)
            .chain(&app.extra_mutations)
            .filter_map(|stage| stage.selected(app.fractal).map(|formula| (stage, formula)))
            .filter(|(stage, _)| stage.weight > 0.0)
            .collect::<Vec<_>>();
        if let Some(tree) = &existing {
            if stages.is_empty()
                || mengervibes::math_graph::lower(
                    self.project().trees(),
                    tree.id,
                    mengervibes::math_graph::Precision::Fp32,
                )
                .is_ok_and(|program| program.uses_builtin(Builtin::Mutation))
            {
                return true;
            }
        }

        let mut definitions = Vec::new();
        let mut fields = Vec::new();
        if app.base_weight > 0.0 || stages.is_empty() {
            let primary = if let Some(tree) = existing {
                (*tree).clone()
            } else {
                let trees = FractalTemplate::legacy_definition(app.fractal, app, None);
                let primary = trees[0].clone();
                definitions.extend(trees);
                primary
            };
            fields.push((primary, f64::from(app.base_weight)));
        }
        for (stage, formula) in stages {
            let mut trees = FractalTemplate::legacy_definition(formula, app, Some(stage));
            // The library should offer its canonical definition, not a legacy stage's settings.
            trees[0].metadata.tags.clear();
            fields.push((trees[0].clone(), f64::from(stage.weight)));
            definitions.extend(trees);
        }

        let name = if fields.len() > 1 {
            "Fractal scene".into()
        } else {
            format!("{} scene", fields[0].0.name)
        };
        let mut graph = NodeTree::new(name);
        let position = port("Position", PortShape::Vector(3));
        let distance = port("Distance", PortShape::Scalar);
        let source = Endpoint::Input { port: position.id };
        let output = Endpoint::Output { port: distance.id };
        let signed = fields.len() > 1
            || fields.iter().any(|(field, _)| {
                matches!(
                    field.contract,
                    OutputContract::DistanceField { signed: true, .. }
                )
            });
        graph.contract = OutputContract::DistanceField {
            position: position.id,
            distance: distance.id,
            signed,
            guarantee: DistanceGuarantee::Conservative,
        };
        graph.interface.inputs.push(position);
        graph.interface.outputs.push(distance);

        let mutation = (fields.len() > 1).then(mutation_group);
        let mut samples = Vec::new();
        for (field, weight) in fields {
            let OutputContract::DistanceField {
                position, distance, ..
            } = field.contract
            else {
                unreachable!()
            };
            let node = instance(&mut graph, &field);
            graph.links.push(Link {
                from: source,
                to: Endpoint::Node {
                    node,
                    port: position,
                },
            });
            samples.push((
                Endpoint::Node {
                    node,
                    port: distance,
                },
                weight,
            ));
        }
        let (mut current, mut total) = samples[0];
        if let Some(mutation) = mutation {
            for (sample, weight) in samples.into_iter().skip(1) {
                let node = instance(&mut graph, &mutation);
                for (sample, port) in [current, sample]
                    .into_iter()
                    .zip(&mutation.interface.inputs[..2])
                {
                    graph.links.push(Link {
                        from: sample,
                        to: Endpoint::Node {
                            node,
                            port: port.id,
                        },
                    });
                }
                total += weight;
                graph
                    .input_values
                    .entry(node)
                    .or_default()
                    .insert(mutation.interface.inputs[2].id, json!(weight / total));
                current = Endpoint::Node {
                    node,
                    port: mutation.interface.outputs[0].id,
                };
            }
            definitions.push(mutation);
        }
        graph.links.push(Link {
            from: current,
            to: output,
        });
        let id = graph.id;
        definitions.push(graph);
        if !self.apply(
            definitions
                .into_iter()
                .flat_map(study_tree_edits)
                .chain([Edit::SelectRenderTree(Some(id))]),
        ) {
            return false;
        }
        self.active_tree = Some(id);
        true
    }
}

fn instance(parent: &mut NodeTree, definition: &NodeTree) -> Id {
    let id = Id::new_v4();
    parent.nodes.push(Node {
        id,
        name: definition.name.clone(),
        kind: NodeKind::Group {
            tree: definition.id,
        },
    });
    id
}
