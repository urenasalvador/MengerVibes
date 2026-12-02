// SPDX-License-Identifier: GPL-3.0-only

use std::collections::VecDeque;
use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
    mpsc::{self, Receiver, TryRecvError},
};

use mengervibes::math_graph::Project;

use crate::{
    GpuViewport,
    graph_render::{CompileOnDevice, Prepared, Recipe},
};

#[derive(Default)]
pub(crate) struct Controller {
    requested: Option<Arc<Project>>,
    applied: Option<Arc<Project>>,
    pending: Option<Preparation>,
    cached: VecDeque<(Arc<Project>, Prepared)>,
    pub status: String,
}

struct Preparation {
    revision: Arc<Project>,
    result: Receiver<Result<Candidate, String>>,
    stages: Arc<AtomicU8>,
}

const SHADER_STAGES: [&str; 5] = [
    "Generating WGSL",
    "Validating shader module",
    "Building navigation pipeline",
    "Building progressive pipeline",
    "Building focus pipeline",
];

enum Candidate {
    Shader(Box<Prepared>),
    Parameters(Recipe),
}

impl Controller {
    fn activate(
        &mut self,
        renderer: &mut GpuViewport,
        graph: Option<Prepared>,
        revision: Option<Arc<Project>>,
    ) {
        if let (Some(previous), Some(prepared)) = (self.applied.take(), renderer.graph.take()) {
            self.cached.push_front((previous, prepared));
            self.cached.truncate(4);
        }
        renderer.set_graph(graph);
        self.applied = revision;
    }

    pub fn is_preparing(&self) -> bool {
        self.pending.is_some()
    }

    pub fn shader_progress(&self) -> Option<(&'static str, f32)> {
        self.pending.as_ref().map(|pending| {
            let completed = usize::from(pending.stages.load(Ordering::Relaxed));
            let stage = SHADER_STAGES.get(completed).copied().unwrap_or("Finishing");
            (stage, completed as f32 / SHADER_STAGES.len() as f32)
        })
    }

    pub fn update(
        &mut self,
        project: Option<Arc<Project>>,
        renderer: &mut GpuViewport,
        wake: impl Fn() + Send + 'static,
    ) -> bool {
        let Some(project) = project.filter(|project| project.render_tree().is_some()) else {
            self.requested = None;
            if self.pending.as_ref().is_some_and(|pending| {
                !matches!(pending.result.try_recv(), Err(TryRecvError::Empty))
            }) {
                self.pending = None;
            }
            self.status.clear();
            if renderer.graph.is_some() {
                self.activate(renderer, None, None);
                return true;
            }
            self.applied = None;
            return false;
        };
        let mut changed = false;
        if let Some(pending) = &self.pending {
            let revision = &pending.revision;
            let mut result = match pending.result.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Disconnected) => Err("Graph shader preparation stopped".into()),
                Err(TryRecvError::Empty) => return false,
            };
            let usable = project.has_same_render_graph(revision)
                || (project.has_same_render_structure(revision)
                    && match &mut result {
                        Ok(Candidate::Shader(prepared)) => {
                            prepared.recipe.refresh_parameters(&project).is_some()
                        }
                        Ok(Candidate::Parameters(recipe)) => {
                            recipe.refresh_parameters(&project).is_some()
                        }
                        Err(_) => false,
                    });
            if usable {
                self.requested = Some(project.clone());
                match result {
                    Ok(Candidate::Shader(prepared)) => {
                        self.status = format!("Rendering {}", prepared.recipe.name);
                        self.activate(renderer, Some(*prepared), Some(project.clone()));
                        changed = true;
                    }
                    Ok(Candidate::Parameters(recipe)) => {
                        self.status = format!("Rendering {}", recipe.name);
                        if let Some(graph) = &mut renderer.graph {
                            changed = graph.recipe.parameters.map(f32::to_bits)
                                != recipe.parameters.map(f32::to_bits)
                                || graph.recipe.tree != recipe.tree;
                            graph.recipe = recipe;
                            self.applied = Some(project.clone());
                        } else {
                            // The render tree was cleared while this update was pending.
                            self.requested = None;
                        }
                    }
                    Err(error) => {
                        let current = renderer
                            .graph
                            .as_ref()
                            .map_or("no tree", |graph| graph.recipe.name.as_str());
                        self.status = format!("Rendering {current} · {error}");
                    }
                }
            }
            self.pending = None;
        }
        if self
            .requested
            .as_ref()
            .is_some_and(|item| item.has_same_render_graph(&project))
        {
            return changed;
        }
        if let Some(applied) = &self.applied
            && let Some(graph) = &mut renderer.graph
            && project.has_same_render_structure(applied)
            && let Some(parameters_changed) = graph.recipe.refresh_parameters(&project)
        {
            self.status = format!("Rendering {}", graph.recipe.name);
            self.applied = Some(project.clone());
            self.requested = Some(project);
            return changed || parameters_changed;
        }
        if let Some(index) = self.cached.iter_mut().position(|(revision, graph)| {
            project.has_same_render_structure(revision)
                && graph.recipe.refresh_parameters(&project).is_some()
        }) {
            let (_, graph) = self.cached.remove(index).expect("matched cached shader");
            self.status = format!("Rendering {}", graph.recipe.name);
            self.activate(renderer, Some(graph), Some(project.clone()));
            self.requested = Some(project);
            return true;
        }
        let tree = project.render_tree().unwrap();
        let hardware = CompileOnDevice {
            device: renderer.device.clone(),
            queue: renderer.queue.clone(),
            format: renderer.format,
            layout: renderer.camera_layout.clone(),
            camera: renderer.camera_buffer.clone(),
            background: renderer.fallback_environment.clone(),
            blue_noise: renderer.blue_noise.clone(),
        };
        let current = renderer
            .graph
            .as_ref()
            .map(|graph| graph.recipe.source.clone());
        let (sender, receiver) = mpsc::channel();
        let revision = project.clone();
        let stages = Arc::new(AtomicU8::new(0));
        let completed = stages.clone();
        std::thread::spawn(move || {
            let stage_ready = || {
                completed.fetch_add(1, Ordering::Relaxed);
                wake();
            };
            let result = Recipe::compile(&revision, tree).and_then(|recipe| {
                stage_ready();
                if current.as_ref() == Some(&recipe.source) {
                    Ok(Candidate::Parameters(recipe))
                } else {
                    hardware
                        .prepare(recipe, stage_ready)
                        .map(|value| Candidate::Shader(Box::new(value)))
                }
            });
            let _ = sender.send(result);
            wake();
        });
        self.status = "Preparing graph shader…".into();
        self.requested = Some(project.clone());
        self.pending = Some(Preparation {
            revision: project,
            result: receiver,
            stages,
        });
        changed
    }
}
