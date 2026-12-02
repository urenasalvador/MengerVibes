// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{BTreeMap, HashMap, HashSet};

use super::{
    Builtin, Constant, Diagnostic, Endpoint, ErrorCode, Id, Location, MathType, Node, NodeKind,
    NodeTree, Port, PortShape, Precision, TreeSet,
    ir::{
        Binding, Function, Instruction, InstructionKind, Iteration, ParameterInfo, Program,
        StateBinding, ValueId, ValueInfo,
    },
    validate_trees,
    validation::dependency_order,
};

type Checked<T> = Result<T, Diagnostic>;

/// Lower the entry tree and its transitive dependencies once. The chosen precision
/// specializes legacy float sockets. Explicitly typed sockets keep their precision.
pub fn lower(trees: &TreeSet, entry: Id, precision: Precision) -> Result<Program, Vec<Diagnostic>> {
    if !trees.contains_key(&entry) {
        return Err(vec![error(at(entry), ErrorCode::MissingTree)]);
    }
    let mut reachable = TreeSet::new();
    let mut pending = vec![entry];
    while let Some(id) = pending.pop() {
        if let Some(tree) = trees.get(&id)
            && !reachable.contains_key(&id)
        {
            reachable.insert(id, tree.clone());
            pending.extend(tree.dependencies());
        }
    }
    let diagnostics = validate_trees(&reachable);
    if !diagnostics.is_empty() {
        return Err(diagnostics);
    }

    let edges = reachable
        .iter()
        .map(|(&id, tree)| (id, tree.dependencies().collect()))
        .collect();
    let order = dependency_order(std::iter::once(entry), &edges)
        .map_err(|id| vec![error(at(id), ErrorCode::GroupCycle)])?;
    let mut functions = BTreeMap::new();
    for id in order {
        let function = Scope::lower(&reachable[&id], precision, &functions)
            .map_err(|diagnostic| vec![diagnostic])?;
        functions.insert(id, function);
    }
    Ok(Program { entry, functions })
}

struct Scope<'a> {
    function: Function,
    precision: Precision,
    sources: HashMap<Endpoint, ValueId>,
    producers: HashMap<Endpoint, (Endpoint, usize)>,
    parameters: HashMap<Id, usize>,
    functions: &'a BTreeMap<Id, Function>,
}

impl Scope<'_> {
    fn lower(
        tree: &NodeTree,
        precision: Precision,
        functions: &BTreeMap<Id, Function>,
    ) -> Checked<Function> {
        let origin = at(tree.id);
        let mut scope = Scope {
            function: Function {
                tree: tree.id,
                contract: tree.contract.clone(),
                inputs: Vec::new(),
                input_defaults: BTreeMap::new(),
                outputs: Vec::new(),
                parameters: Vec::new(),
                values: Vec::new(),
                instructions: Vec::new(),
                worst_case_cost: 0,
            },
            precision,
            sources: HashMap::new(),
            producers: tree
                .links
                .iter()
                .enumerate()
                .map(|(index, link)| (link.to, (link.from, index)))
                .collect(),
            parameters: HashMap::new(),
            functions,
        };
        for port in &tree.interface.inputs {
            let location = port_at(origin, port.id);
            let ty = scope.resolve_type(&port.shape, location)?;
            if let Some(json) = tree.input_defaults.get(&port.id) {
                let value = Constant::from_json(&ty, json)
                    .ok_or_else(|| error(location, ErrorCode::InvalidValue))?;
                scope.function.input_defaults.insert(port.id, value);
            }
            let value = scope.add_value(ty, location);
            scope
                .sources
                .insert(Endpoint::Input { port: port.id }, value);
            scope.function.inputs.push(Binding {
                port: port.id,
                value,
            });
        }
        for parameter in &tree.parameters {
            let location = port_at(origin, parameter.id);
            let ty = scope.resolve_type(&parameter.shape, location)?;
            let default = Constant::from_json(&ty, &parameter.default)
                .ok_or_else(|| error(location, ErrorCode::InvalidValue))?;
            scope
                .parameters
                .insert(parameter.id, scope.function.parameters.len());
            scope.function.parameters.push(ParameterInfo {
                id: parameter.id,
                ty,
                default,
                instance_input: None,
            });
        }

        let nodes: HashMap<_, _> = tree.nodes.iter().map(|node| (node.id, node)).collect();
        let mut dependencies: HashMap<_, Vec<_>> = HashMap::new();
        for link in &tree.links {
            if let (Endpoint::Node { node: producer, .. }, Endpoint::Node { node: consumer, .. }) =
                (link.from, link.to)
            {
                dependencies.entry(consumer).or_default().push(producer);
            }
        }
        let order = dependency_order(tree.nodes.iter().map(|node| node.id), &dependencies)
            .map_err(|node| {
                error(
                    Location {
                        node: Some(node),
                        ..origin
                    },
                    ErrorCode::LocalCycle,
                )
            })?;
        for id in order {
            scope.lower_node(nodes[&id], tree.input_values.get(&id))?;
        }

        for port in &tree.interface.outputs {
            let location = port_at(origin, port.id);
            let ty = scope.resolve_type(&port.shape, location)?;
            let value = scope.argument(Endpoint::Output { port: port.id }, &ty, location)?;
            scope.function.outputs.push(Binding {
                port: port.id,
                value,
            });
        }
        scope.validate_cases(tree)?;
        Ok(scope.function)
    }

    fn lower_node(
        &mut self, node: &Node, defaults: Option<&BTreeMap<Id, serde_json::Value>>,
    ) -> Checked<()> {
        let origin = Location {
            node: Some(node.id),
            ..at(self.function.tree)
        };
        let (kind, outputs, work) = match &node.kind {
            NodeKind::Operation { opcode, interface } => {
                let op = Builtin::from_opcode(opcode)
                    .ok_or_else(|| error(origin, ErrorCode::UnknownOperation))?;
                let inputs = self.sockets(&interface.inputs, origin)?;
                let outputs = self.sockets(&interface.outputs, origin)?;
                let input_types: Vec<_> = inputs.iter().map(|(_, ty)| ty.clone()).collect();
                let output_types: Vec<_> = outputs.iter().map(|(_, ty)| ty.clone()).collect();
                if !op.accepts(&input_types, &output_types) {
                    return Err(error(origin, ErrorCode::InvalidSignature));
                }
                let args = self.arguments(&inputs, origin, defaults, None)?;
                let scalar_work = || inputs
                    .iter()
                    .chain(&outputs)
                    .map(|(_, ty)| ty.lanes().unwrap())
                    .max()
                    .unwrap_or(1);
                let work = super::FractalField::from_builtin(op).map_or_else(scalar_work, |field| field.work());
                (InstructionKind::Builtin { op, args }, outputs, work)
            }
            NodeKind::Literal { output, value } => {
                let location = port_at(origin, output.id);
                let ty = self.resolve_type(&output.shape, location)?;
                let literal = Constant::from_json(&ty, value)
                    .ok_or_else(|| error(location, ErrorCode::InvalidValue))?;
                let work = ty.lanes().unwrap();
                (
                    InstructionKind::Literal(literal),
                    vec![(output.id, ty)],
                    work,
                )
            }
            NodeKind::Parameter { output, parameter } => {
                let location = port_at(origin, output.id);
                let ty = self.resolve_type(&output.shape, location)?;
                let &index = self
                    .parameters
                    .get(parameter)
                    .ok_or_else(|| error(location, ErrorCode::UnknownParameter))?;
                if self.function.parameters[index].ty != ty {
                    return Err(error(location, ErrorCode::InvalidSignature));
                }
                let work = ty.lanes().unwrap();
                (
                    InstructionKind::Parameter { index },
                    vec![(output.id, ty)],
                    work,
                )
            }
            NodeKind::Group { tree } => {
                let function = &self.functions[tree];
                let args = self.arguments(
                    &bindings(function, &function.inputs), origin, defaults, Some(&function.input_defaults),
                )?;
                let outputs = bindings(function, &function.outputs);
                let work = cost(origin, function.worst_case_cost.checked_add(1))?;
                (InstructionKind::Call { tree: *tree, args }, outputs, work)
            }
            NodeKind::Iterate {
                body,
                state,
                stop,
                max_iterations,
            } => {
                let function = &self.functions[body];
                let inputs = bindings(function, &function.inputs);
                let results = bindings(function, &function.outputs);
                let args = self.arguments(&inputs, origin, defaults, Some(&function.input_defaults))?;
                let mut outputs = Vec::new();
                let mut mappings = Vec::new();
                let mut used_inputs = HashSet::new();
                let mut used_results = HashSet::new();
                let invalid = |port| error(port_at(origin, port), ErrorCode::InvalidIteration);
                for binding in state {
                    let argument =
                        index_of(&inputs, binding.input).ok_or_else(|| invalid(binding.input))?;
                    let result =
                        index_of(&results, binding.next).ok_or_else(|| invalid(binding.next))?;
                    if inputs[argument].1 != results[result].1
                        || !used_inputs.insert(argument)
                        || !used_results.insert(result)
                    {
                        return Err(invalid(binding.next));
                    }
                    mappings.push(StateBinding { argument, result });
                    outputs.push(results[result].clone());
                }
                let stop_result = if let Some(stop) = stop {
                    let index = index_of(&results, *stop).ok_or_else(|| invalid(*stop))?;
                    if results[index].1 != MathType::Bool || !used_results.insert(index) {
                        return Err(invalid(*stop));
                    }
                    Some(index)
                } else {
                    None
                };
                if state.is_empty() || used_results.len() != results.len() {
                    return Err(error(origin, ErrorCode::InvalidIteration));
                }
                let update_cost = if *max_iterations == 0 {
                    0
                } else {
                    cost(
                        origin,
                        outputs
                            .iter()
                            .try_fold(1u64, |work, (_, ty)| work.checked_add(ty.lanes()?)),
                    )?
                };
                let work = if *max_iterations == 0 {
                    1
                } else {
                    cost(
                        origin,
                        function
                            .worst_case_cost
                            .checked_add(update_cost)
                            .and_then(|work| work.checked_mul(u64::from(*max_iterations)))
                            .and_then(|work| work.checked_add(1)),
                    )?
                };
                (
                    InstructionKind::Iterate(Iteration {
                        body: *body,
                        args,
                        state: mappings,
                        stop_result,
                        max_iterations: *max_iterations,
                        update_cost,
                    }),
                    outputs,
                    work,
                )
            }
        };
        self.function.worst_case_cost =
            cost(origin, self.function.worst_case_cost.checked_add(work))?;
        let outputs = outputs
            .into_iter()
            .map(|(port, ty)| {
                let value = self.add_value(ty, port_at(origin, port));
                self.sources.insert(
                    Endpoint::Node {
                        node: node.id,
                        port,
                    },
                    value,
                );
                value
            })
            .collect();
        let local_cost = match kind {
            InstructionKind::Call { .. } | InstructionKind::Iterate(_) => 1,
            _ => work,
        };
        self.function.instructions.push(Instruction {
            origin,
            kind,
            outputs,
            local_cost,
        });
        Ok(())
    }

    fn resolve_type(&self, shape: &PortShape, origin: Location) -> Checked<MathType> {
        let ty = MathType::from_shape(shape, self.precision)
            .ok_or_else(|| error(origin, ErrorCode::UnknownType))?;
        cost(origin, ty.lanes())?;
        Ok(ty)
    }

    fn sockets(&self, ports: &[Port], origin: Location) -> Checked<Vec<(Id, MathType)>> {
        ports
            .iter()
            .map(|port| {
                Ok((
                    port.id,
                    self.resolve_type(&port.shape, port_at(origin, port.id))?,
                ))
            })
            .collect()
    }

    fn arguments(
        &mut self, sockets: &[(Id, MathType)], origin: Location,
        defaults: Option<&BTreeMap<Id, serde_json::Value>>,
        interface: Option<&BTreeMap<Id, Constant>>,
    ) -> Checked<Vec<ValueId>> {
        let node = origin.node.expect("instruction origin provides a node");
        sockets
            .iter()
            .map(|(port, ty)| {
                let destination = Endpoint::Node { node, port: *port };
                let location = port_at(origin, *port);
                let fallback = || -> Checked<Option<Constant>> {
                    if let Some(json) = defaults.and_then(|values| values.get(port)) {
                        return Constant::from_json(ty, json).map(Some)
                            .ok_or_else(|| error(location, ErrorCode::InvalidValue));
                    }
                    Ok(interface.and_then(|values| values.get(port)).cloned())
                };
                if !self.producers.contains_key(&destination) && let Some(literal) = fallback()? {
                    let work = ty.lanes().unwrap();
                    self.function.worst_case_cost =
                        cost(location, self.function.worst_case_cost.checked_add(work))?;
                    // Keep the synthetic instruction out of selected-node output lookup.
                    let source = Location { node: None, ..location };
                    let value = self.add_value(ty.clone(), source);
                    let kind = if interface.is_some() && matches!(literal, Constant::Fp32(_) | Constant::I32(_)) {
                        let index = self.function.parameters.len();
                        let mut id = Id::from_u128(node.as_u128() ^ port.as_u128());
                        while id.is_nil() || self.function.parameters.iter().any(|entry| entry.id == id) {
                            id = Id::from_u128(id.as_u128().wrapping_add(1));
                        }
                        self.function.parameters.push(ParameterInfo {
                            id, ty: ty.clone(), default: literal, instance_input: Some((node, *port)),
                        });
                        InstructionKind::Parameter { index }
                    } else {
                        InstructionKind::Literal(literal)
                    };
                    self.function.instructions.push(Instruction {
                        origin: source,
                        kind,
                        outputs: vec![value],
                        local_cost: work,
                    });
                    Ok(value)
                } else {
                    self.argument(destination, ty, location)
                }
            })
            .collect()
    }

    fn argument(
        &self,
        destination: Endpoint,
        expected: &MathType,
        mut origin: Location,
    ) -> Checked<ValueId> {
        let (source, link) = self
            .producers
            .get(&destination)
            .ok_or_else(|| error(origin, ErrorCode::MissingProducer))?;
        origin.link = Some(*link);
        let value = self
            .sources
            .get(source)
            .ok_or_else(|| error(origin, ErrorCode::MissingProducer))?;
        if self.function.values[value.0].ty != *expected {
            return Err(error(origin, ErrorCode::IncompatiblePorts));
        }
        Ok(*value)
    }

    fn add_value(&mut self, ty: MathType, origin: Location) -> ValueId {
        let id = ValueId(self.function.values.len());
        self.function.values.push(ValueInfo { ty, origin });
        id
    }

    fn validate_cases(&self, tree: &NodeTree) -> Checked<()> {
        if tree.tests.is_empty() {
            return Ok(());
        }
        let input_types: HashMap<_, _> = self
            .function
            .inputs
            .iter()
            .map(|binding| (binding.port, &self.function.values[binding.value.0].ty))
            .collect();
        let output_types: HashMap<_, _> = self
            .function
            .outputs
            .iter()
            .map(|binding| (binding.port, &self.function.values[binding.value.0].ty))
            .collect();
        for case in &tree.tests {
            if case
                .precision
                .is_some_and(|precision| precision != self.precision)
            {
                continue;
            }
            for (values, types) in [
                (&case.inputs, &input_types),
                (&case.expected, &output_types),
            ] {
                for (id, value) in values {
                    if Constant::from_json(types[id], value).is_none() {
                        return Err(error(port_at(at(tree.id), *id), ErrorCode::InvalidCase));
                    }
                }
            }
            for (id, value) in &case.parameters {
                let ty = &self.function.parameters[self.parameters[id]].ty;
                if Constant::from_json(ty, value).is_none() {
                    return Err(error(port_at(at(tree.id), *id), ErrorCode::InvalidCase));
                }
            }
        }
        Ok(())
    }
}

fn bindings(function: &Function, bindings: &[Binding]) -> Vec<(Id, MathType)> {
    bindings
        .iter()
        .map(|binding| (binding.port, function.values[binding.value.0].ty.clone()))
        .collect()
}

fn index_of(items: &[(Id, MathType)], id: Id) -> Option<usize> {
    items.iter().position(|(port, _)| *port == id)
}

fn at(tree: Id) -> Location {
    Location {
        tree,
        ..Location::default()
    }
}

fn port_at(origin: Location, port: Id) -> Location {
    Location {
        port: Some(port),
        ..origin
    }
}

fn error(location: Location, code: ErrorCode) -> Diagnostic {
    Diagnostic { code, location }
}

fn cost(origin: Location, work: Option<u64>) -> Checked<u64> {
    work.ok_or_else(|| error(origin, ErrorCode::CostOverflow))
}
