// SPDX-License-Identifier: GPL-3.0-only

use egui::Ui;
use mengervibes::math_graph::{
    Area, Constant, Edit, Id, MathCase, MathType, NodeTree, PortShape, Precision,
    cpu::{self, Evaluation, EvaluationOptions, Inputs, Target},
    gpu,
};

use super::GraphWorkspace;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(super) struct Panel {
    pub tree: Option<Id>,
    pub inputs: BTreeMap<Id, String>,
    parameters: BTreeMap<Id, String>,
    precision: Precision,
    device: Device,
    #[serde(skip)]
    kernel: Option<((Id, u64), gpu::Kernel)>,
    show_trace: bool,
    selected_only: bool,
    #[serde(skip)]
    latest: Option<Report>,
    #[serde(skip)]
    status: String,
}

impl Panel {
    pub(super) fn saved_settings(
        &self,
        project: &mengervibes::math_graph::Project,
        active_tree: Option<Id>,
    ) -> Result<Option<Value>, serde_json::Error> {
        let tree = self.tree.or(active_tree).and_then(|id| project.trees().get(&id));
        let inputs: BTreeMap<_, _> = self.inputs.iter().filter(|(id, text)| {
            !tree.and_then(|tree| tree.interface.inputs.iter().find(|port| port.id == **id))
                .is_some_and(|port| tree.and_then(|tree| tree.input_defaults.get(id))
                    .cloned().unwrap_or_else(|| input_default(&port.shape)).to_string() == text.as_str())
        }).collect();
        let parameters: BTreeMap<_, _> = self.parameters.iter()
            .filter(|(_, text)| !text.is_empty())
            .collect();
        let has_settings = self.tree.is_some_and(|id| Some(id) != active_tree)
            || !inputs.is_empty()
            || !parameters.is_empty()
            || self.precision != Precision::default()
            || self.device != Device::default()
            || self.show_trace
            || self.selected_only;
        if !has_settings {
            return Ok(None);
        }
        let mut settings = serde_json::to_value(self)?;
        settings["inputs"] = serde_json::to_value(inputs)?;
        settings["parameters"] = serde_json::to_value(parameters)?;
        Ok(Some(settings))
    }
}

#[derive(Clone, Copy, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Device {
    #[default]
    Auto,
    Cpu,
    Gpu,
}

type Graphics<'a> = Option<(&'a wgpu::Device, &'a wgpu::Queue)>;

struct Report {
    run: Evaluation,
    inputs: Inputs,
    params: Inputs,
    revision: u64,
    precision: Precision,
    device: Device,
    target: Target,
    output_types: BTreeMap<Id, MathType>,
}

impl GraphWorkspace {
    pub(super) fn evaluation_panel(&mut self, area: &Area, ui: &mut Ui, graphics: Graphics<'_>) {
        let mut panel = self.editors.remove(&area.id).unwrap_or_default();
        egui::ScrollArea::both()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.visuals_mut().text_cursor.blink = false;
                self.evaluate_panel(ui, &mut panel, area.id, graphics)
            });
        self.editors.insert(area.id, panel);
    }

    fn evaluate_panel(&mut self, ui: &mut Ui, panel: &mut Panel, area: Id, graphics: Graphics<'_>) {
        let mut selected = panel
            .tree
            .filter(|id| self.project().trees().contains_key(id))
            .or(self.active_tree);
        let previous = selected;
        ui.horizontal(|ui| {
            self.tree_selector(ui, "evaluate_tree", &mut selected);
            egui::ComboBox::from_id_salt("execution_device")
                .selected_text(match panel.device {
                    Device::Auto => "Auto",
                    Device::Cpu => "CPU",
                    Device::Gpu => "GPU",
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut panel.device, Device::Auto, "Auto");
                    ui.selectable_value(&mut panel.device, Device::Cpu, "CPU");
                    ui.add_enabled_ui(graphics.is_some(), |ui| {
                        ui.selectable_value(&mut panel.device, Device::Gpu, "GPU")
                    });
                });

            egui::ComboBox::from_id_salt("precision")
                .selected_text(match panel.precision {
                    Precision::Fp32 => "FP32",
                    Precision::Fp64 => "FP64",
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut panel.precision, Precision::Fp32, "FP32");
                    ui.selectable_value(&mut panel.precision, Precision::Fp64, "FP64");
                });
        });
        if previous != selected {
            panel.inputs.clear();
            panel.parameters.clear();
            panel.latest = None;
            panel.status.clear();
        }
        panel.tree = selected;
        let Some(tree) = selected.and_then(|id| self.project().trees().get(&id).cloned()) else {
            return;
        };
        let node = self
            .selected_node
            .filter(|(owner, _)| *owner == tree.id)
            .map(|(_, node)| node);
        for port in &tree.interface.inputs {
            let field_id = ui.make_persistent_id(("evaluation_input", tree.id, port.id));
            ui.horizontal(|ui| {
                ui.label(&port.name);
                let draft = panel.inputs.entry(port.id)
                    .or_insert_with(|| tree.input_defaults.get(&port.id).cloned()
                        .unwrap_or_else(|| input_default(&port.shape)).to_string());
                let response = ui.add(egui::TextEdit::singleline(draft).id(field_id));
                crate::numeric_wheel::json_step(ui, &response, draft, &port.shape, None);
            });
        }
        if !tree.parameters.is_empty() {
            ui.collapsing("Parameters", |ui| {
                for parameter in &tree.parameters {
                    ui.horizontal(|ui| {
                        ui.label(&parameter.name);
                        let draft = panel.parameters.entry(parameter.id).or_default();
                        let response = ui.text_edit_singleline(draft)
                            .on_hover_text(format!("Default {}", parameter.default));
                        crate::numeric_wheel::json_step(ui, &response, draft, &parameter.shape, Some(&parameter.default));
                    });
                }
            });
        }
        if node.is_none() {
            panel.selected_only = false;
        }
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut panel.show_trace, "Trace");
            ui.add_enabled(
                node.is_some(),
                egui::Checkbox::new(&mut panel.selected_only, "Selected node"),
            );
            if ui.button("Evaluate").clicked() {
                let target = if panel.selected_only {
                    Target::Node(node.unwrap())
                } else {
                    Target::Outputs
                };
                self.run(panel, &tree, target, graphics);
            }
            if ui.button("Pick viewport point").clicked() {
                self.pick_area = Some(area);
            }
        });
        ui.collapsing("Saved cases", |ui| {
            for case in &tree.tests {
                if ui.button(&case.name).clicked() {
                    let options = EvaluationOptions {
                        trace_limit: if panel.show_trace { 128 } else { 0 },
                        ..EvaluationOptions::default()
                    };
                    panel.status = match cpu::run_case(
                        self.project().trees(),
                        tree.id,
                        case.id,
                        panel.precision,
                        options,
                    ) {
                        Ok(result) if result.passed() => format!("{} passed", case.name),
                        Ok(result) => match result.evaluation.result {
                            Ok(_) => format!("{} differs at {:?}", case.name, result.mismatches),
                            Err(error) => error.to_string(),
                        },
                        Err(cpu::CaseError::Diagnostics(issues)) => format!("{issues:?}"),
                        Err(error) => error.to_string(),
                    };
                }
            }
        });
        if !panel.status.is_empty() {
            ui.label(&panel.status);
        }
        if let Some(report) = &panel.latest {
            let current = self
                .session
                .as_ref()
                .is_some_and(|session| session.revision() == report.revision);
            if !current {
                ui.label("Result from an earlier revision");
            }
            match &report.run.result {
                Ok(outputs) => {
                    for (&port, value) in outputs {
                        let name = tree
                            .interface
                            .outputs
                            .iter()
                            .find(|item| item.id == port)
                            .map(|item| item.name.as_str())
                            .unwrap_or("Value");
                        ui.monospace(format!("{name}  {}", plain(value)));
                    }
                    if current
                        && report.target == Target::Outputs
                        && !outputs.is_empty()
                        && ui.button("Save as case").clicked()
                    {
                        let mut edited = (*tree).clone();
                        edited.tests.push(MathCase {
                            id: Id::new_v4(),
                            name: format!("Case {}", tree.tests.len() + 1),
                            inputs: report.inputs.clone(),
                            parameters: report.params.clone(),
                            expected: outputs
                                .iter()
                                .map(|(&port, value)| {
                                    (port, typed_json(value, &report.output_types[&port]))
                                })
                                .collect(),
                            precision: Some(report.precision),
                            tolerance: None,
                        });
                        self.apply([Edit::PutTree(edited)]);
                    }
                }
                Err(error) => {
                    ui.colored_label(egui::Color32::LIGHT_RED, error.to_string());
                    if !error.scope.is_empty() {
                        ui.monospace(scope_description(&error.scope));
                    }
                }
            }
            ui.label(format!(
                "{} · {:?} · {} work units",
                if report.device == Device::Gpu {
                    "GPU"
                } else {
                    "CPU"
                },
                report.precision,
                report.run.work
            ));
            if !report.run.trace.is_empty() {
                ui.collapsing("Execution trace", |ui| {
                    for event in &report.run.trace {
                        let values = event
                            .values
                            .values()
                            .map(|value| plain(value).to_string())
                            .collect::<Vec<_>>()
                            .join(", ");
                        let node = event.location.node.map_or_else(
                            || "Inputs".to_owned(),
                            |node| {
                                self.project()
                                    .trees()
                                    .get(&event.location.tree)
                                    .and_then(|tree| tree.nodes.iter().find(|item| item.id == node))
                                    .map_or_else(|| node.to_string(), |item| item.name.clone())
                            },
                        );
                        ui.monospace(format!(
                            "{} {node}  {values}",
                            scope_description(&event.scope)
                        ));
                    }
                    if report.run.trace_truncated {
                        ui.label("Trace limited to 128 events");
                    }
                });
            }
        }
    }

    fn run(&self, panel: &mut Panel, tree: &NodeTree, target: Target, graphics: Graphics<'_>) {
        panel.latest = None;
        panel.status.clear();
        let inputs = parse(
            &panel.inputs,
            tree.interface.inputs.iter().map(|port| port.id),
        );
        let parameters = parse(
            &panel.parameters,
            tree.parameters.iter().map(|port| port.id),
        );
        let (inputs, params) = match (inputs, parameters) {
            (Ok(inputs), Ok(params)) => (inputs, params),
            (Err(error), _) | (_, Err(error)) => {
                panel.status = error;
                return;
            }
        };
        let program = match mengervibes::math_graph::lower(
            self.project().trees(),
            tree.id,
            panel.precision,
        ) {
            Ok(program) => program,
            Err(issues) => {
                panel.status = format!("{issues:?}");
                return;
            }
        };
        let options = EvaluationOptions {
            trace_limit: if panel.show_trace { 128 } else { 0 },
            ..EvaluationOptions::default()
        };
        let overrides = [(tree.id, params.clone())].into();
        let revision = self
            .session
            .as_ref()
            .map_or(0, |session| session.revision());
        let gpu_ready = graphics.is_some()
            && panel.precision == Precision::Fp32
            && !panel.show_trace
            && target == Target::Outputs;
        if panel.device == Device::Gpu && !gpu_ready {
            panel.status = if graphics.is_none() {
                "GPU evaluation is unavailable. Select CPU or Auto in this panel."
            } else {
                "GPU evaluation requires FP32, tree outputs and tracing off."
            }.into();
            return;
        }
        let mut device = Device::Cpu;
        let mut run = None;
        if gpu_ready && panel.device != Device::Cpu {
            let (gpu_device, queue) = graphics.unwrap();
            let key = (tree.id, revision);
            let outcome = (|| {
                if panel
                    .kernel
                    .as_ref()
                    .is_none_or(|(cached, _)| *cached != key)
                {
                    let shader = gpu::compile(&program, gpu::DEFAULT_GPU_WORK_LIMIT)
                        .map_err(|error| error.to_string())?;
                    let kernel =
                        gpu::Kernel::new(gpu_device, shader).map_err(|error| error.to_string())?;
                    panel.kernel = Some((key, kernel));
                }
                let kernel = &panel.kernel.as_ref().unwrap().1;
                let mut samples = kernel
                    .run(gpu_device, queue, std::slice::from_ref(&inputs), &overrides)
                    .map_err(|error| error.to_string())?;
                Ok::<_, String>(samples.pop().unwrap())
            })();
            match outcome {
                Ok(Ok(values)) => {
                    device = Device::Gpu;
                    run = Some(Evaluation {
                        result: Ok(values),
                        work: program.entry().worst_case_cost,
                        trace: vec![],
                        trace_truncated: false,
                    });
                }
                Ok(Err(error)) => {
                    panel.status = error.to_string();
                    return;
                }
                Err(error) if panel.device == Device::Gpu => {
                    panel.status = error;
                    return;
                }
                Err(_) => {}
            }
        }
        let run =
            run.unwrap_or_else(|| cpu::evaluate(&program, &inputs, &overrides, target, options));
        let output_types = program
            .entry()
            .outputs
            .iter()
            .map(|binding| {
                (
                    binding.port,
                    program.entry().values[binding.value.0].ty.clone(),
                )
            })
            .collect();
        panel.latest = Some(Report {
            run,
            inputs,
            params,
            target,
            output_types,
            revision,
            precision: panel.precision,
            device,
        });
    }
}

fn parse(drafts: &BTreeMap<Id, String>, ids: impl Iterator<Item = Id>) -> Result<Inputs, String> {
    ids.filter_map(|id| {
        let text = drafts.get(&id)?.trim();
        (!text.is_empty()).then(|| {
            serde_json::from_str(text)
                .map(|value| (id, value))
                .map_err(|error| format!("Invalid value for {id}: {error}"))
        })
    })
    .collect()
}

fn scope_description(scope: &[cpu::ScopeStep]) -> String {
    scope
        .iter()
        .map(|step| {
            step.iteration.map_or("Group".into(), |iteration| {
                format!("Iteration {}", iteration + 1)
            })
        })
        .collect::<Vec<_>>()
        .join(" › ")
}

pub(super) fn input_default(shape: &PortShape) -> Value {
    match shape {
        PortShape::Boolean => json!(false),
        PortShape::Vector(size) if *size <= 32 => json!(vec![0; *size as usize]),
        PortShape::Matrix { rows, columns } if *rows <= 8 && *columns <= 8 => {
            json!(vec![vec![0; *columns as usize]; *rows as usize])
        }
        PortShape::Typed(ty) => zero(ty),
        _ => json!(0),
    }
}

fn zero(ty: &MathType) -> Value {
    match ty {
        MathType::Bool => json!(false),
        MathType::Complex { .. } => json!([0, 0]),
        MathType::Quaternion { .. } => json!([0, 0, 0, 1]),
        MathType::Record { fields } => Value::Object(
            fields
                .iter()
                .map(|field| (field.name.clone(), zero(&field.ty)))
                .collect(),
        ),
        MathType::Vector { size, .. } => input_default(&PortShape::Vector(*size)),
        MathType::Matrix { rows, columns, .. } => input_default(&PortShape::Matrix {
            rows: *rows,
            columns: *columns,
        }),
        _ => json!(0),
    }
}

fn plain(value: &Constant) -> Value {
    match value {
        Constant::Bool(x) => json!(x),
        Constant::I32(x) => json!(x),
        Constant::I64(x) => json!(x),
        Constant::Fp32(x) => json!(f64::from(*x)),
        Constant::Fp64(x) => json!(x),
        Constant::Aggregate(values) => Value::Array(values.iter().map(plain).collect()),
    }
}

fn typed_json(value: &Constant, ty: &MathType) -> Value {
    match (value, ty) {
        (Constant::Aggregate(values), MathType::Matrix { columns, .. }) => Value::Array(
            values
                .chunks(*columns as usize)
                .map(|row| Value::Array(row.iter().map(plain).collect()))
                .collect(),
        ),
        (Constant::Aggregate(values), MathType::Record { fields }) => Value::Object(
            fields
                .iter()
                .zip(values)
                .map(|(field, value)| (field.name.clone(), typed_json(value, &field.ty)))
                .collect(),
        ),
        _ => plain(value),
    }
}
