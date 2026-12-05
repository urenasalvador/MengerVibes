// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{BTreeSet, VecDeque};
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicU8, Ordering},
    mpsc::{self, Receiver, TryRecvError},
};

use std::time::{Duration, Instant};

use mengervibes::math_graph::Project;

use crate::{
    GpuViewport,
    graph_render::{CompileOnDevice, Prepared, Recipe},
};

/// How long the render structure must stay unchanged before a new shader is compiled. One gesture
/// (for example connecting a node) can change it twice in a row, and compiling the first revision
/// is wasted when the second one arrives while it compiles (a compile can take over a minute).
const SETTLE: Duration = Duration::from_millis(300);

fn timing_enabled() -> bool {
    std::env::var_os("MENGERVIBES_SHADER_TIMING").is_some()
}

/// Seconds since the first shader log line of this run, for `MENGERVIBES_SHADER_TIMING`.
fn log_clock() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// With `MENGERVIBES_SHADER_TIMING=1`: what differs between two revisions of a project, tree by tree.
fn describe_render_difference(before: &Project, after: &Project) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let ids: BTreeSet<_> = before.trees().keys().chain(after.trees().keys()).copied().collect();
    for id in ids {
        match (before.trees().get(&id), after.trees().get(&id)) {
            (Some(a), Some(b)) if a == b => {}
            (Some(a), Some(b)) => {
                let _ = writeln!(
                    out,
                    "  tree {:?}: nodes {} -> {}, links {} -> {}",
                    a.name,
                    a.nodes.len(),
                    b.nodes.len(),
                    a.links.len(),
                    b.links.len()
                );
                for node in a.nodes.iter().filter(|node| !b.nodes.contains(node)).take(10) {
                    let _ = writeln!(out, "    node only before: {:?} {:?}", node.name, node.id);
                }
                for node in b.nodes.iter().filter(|node| !a.nodes.contains(node)).take(10) {
                    let _ = writeln!(out, "    node only after: {:?} {:?}", node.name, node.id);
                }
                for link in a.links.iter().filter(|link| !b.links.contains(link)).take(10) {
                    let _ = writeln!(out, "    link only before: {link:?}");
                }
                for link in b.links.iter().filter(|link| !a.links.contains(link)).take(10) {
                    let _ = writeln!(out, "    link only after: {link:?}");
                }
                if a.input_values != b.input_values {
                    let _ = writeln!(out, "    node input values differ");
                }
                if a.input_defaults != b.input_defaults {
                    let _ = writeln!(out, "    input defaults differ");
                }
                if a.interface != b.interface {
                    let _ = writeln!(out, "    interface differs");
                }
                if a.parameters != b.parameters {
                    let _ = writeln!(out, "    parameters differ");
                }
            }
            (Some(a), None) => {
                let _ = writeln!(out, "  tree removed: {:?}", a.name);
            }
            (None, Some(b)) => {
                let _ = writeln!(out, "  tree added: {:?}", b.name);
            }
            (None, None) => {}
        }
    }
    if out.is_empty() {
        out.push_str("  (no tree differs)\n");
    }
    out
}

/// Source of the last shader compiled in this run, kept only for `MENGERVIBES_SHADER_TIMING`.
static LAST_COMPILED: std::sync::Mutex<Option<Arc<str>>> = std::sync::Mutex::new(None);

/// With `MENGERVIBES_SHADER_TIMING=1`: prints the first line that differs from the previous compilation.
fn report_source_change(source: &str) {
    fn clip(line: Option<&str>) -> String {
        line.map_or("(end of source)".into(), |text| text.trim().chars().take(160).collect())
    }
    let mut last = LAST_COMPILED.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(previous) = last.as_ref() {
        let (mut before, mut after) = (previous.lines(), source.lines());
        let mut line = 1;
        loop {
            match (before.next(), after.next()) {
                (Some(a), Some(b)) if a == b => line += 1,
                (None, None) => {
                    println!("Shader timing: WGSL identical to the previous compilation");
                    break;
                }
                (a, b) => {
                    println!(
                        "Shader timing: first difference from the previous compilation at line {line}\n  before: {}\n  after:  {}",
                        clip(a),
                        clip(b)
                    );
                    break;
                }
            }
        }
    }
    *last = Some(Arc::from(source));
}

#[derive(Default)]
pub(crate) struct Controller {
    requested: Option<Arc<Project>>,
    applied: Option<Arc<Project>>,
    pending: Option<Preparation>,
    /// A render structure waiting to stay unchanged for `SETTLE` before it is compiled.
    settling: Option<(Arc<Project>, Instant)>,
    cached: VecDeque<(Arc<Project>, Prepared)>,
    pub status: String,
}

struct Preparation {
    revision: Arc<Project>,
    result: Receiver<Result<Candidate, String>>,
    stages: Arc<AtomicU8>,
    /// `MENGERVIBES_SHADER_TIMING`: the change of the project while compiling was already reported.
    change_logged: std::cell::Cell<bool>,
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
                Err(TryRecvError::Empty) => {
                    if timing_enabled()
                        && !pending.change_logged.get()
                        && !project.has_same_render_graph(revision)
                    {
                        pending.change_logged.set(true);
                        println!(
                            "Shader timing @{:.2}s: the render graph changed while the shader compiles (first seen now); differences:\n{}",
                            log_clock(),
                            describe_render_difference(revision, &project)
                        );
                    }
                    return false;
                }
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
            if !usable && result.is_ok() && timing_enabled() {
                println!(
                    "Shader timing @{:.2}s: finished shader discarded, the render graph changed while it compiled (same graph: {}, same structure: {})",
                    log_clock(),
                    project.has_same_render_graph(revision),
                    project.has_same_render_structure(revision)
                );
            }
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
        if renderer.graph.is_some() {
            let waiting = self
                .settling
                .as_ref()
                .is_some_and(|(seen, _)| seen.has_same_render_graph(&project));
            if !waiting {
                if timing_enabled() {
                    println!(
                        "Shader timing @{:.2}s: render structure change seen, waiting {} ms before compiling",
                        log_clock(),
                        SETTLE.as_millis()
                    );
                }
                self.settling = Some((project.clone(), Instant::now()));
                self.status = "Preparing graph shader…".into();
                // Wake the interface once the wait is over so this update runs again.
                std::thread::spawn(move || {
                    std::thread::sleep(SETTLE + Duration::from_millis(30));
                    wake();
                });
                return changed;
            }
            if self.settling.as_ref().is_some_and(|(_, since)| since.elapsed() < SETTLE) {
                return changed;
            }
        }
        self.settling = None;
        if timing_enabled() {
            println!("Shader timing @{:.2}s: compile started", log_clock());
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
            // MENGERVIBES_SHADER_TIMING=1 prints how long each stage of a shader change takes.
            const STAGE_NAMES: [&str; 5] = [
                "WGSL generated",
                "Shader module created",
                "Main viewport pipeline",
                "Progressive viewport pipeline",
                "Focus pipeline and validation",
            ];
            let timing = timing_enabled();
            let started = std::time::Instant::now();
            let stage_ready = || {
                let index = usize::from(completed.fetch_add(1, Ordering::Relaxed));
                if timing {
                    println!(
                        "Shader timing +{:.2}s: {}",
                        started.elapsed().as_secs_f64(),
                        STAGE_NAMES.get(index).copied().unwrap_or("Stage")
                    );
                }
                wake();
            };
            let result = Recipe::compile(&revision, tree).and_then(|recipe| {
                if timing {
                    println!("Shader timing: WGSL source is {} bytes", recipe.source.len());
                    report_source_change(&recipe.source);
                }
                stage_ready();
                if current.as_ref() == Some(&recipe.source) {
                    Ok(Candidate::Parameters(recipe))
                } else {
                    hardware
                        .prepare(recipe, stage_ready)
                        .map(|value| Candidate::Shader(Box::new(value)))
                }
            });
            if timing {
                println!(
                    "Shader timing +{:.2}s: {}",
                    started.elapsed().as_secs_f64(),
                    if result.is_ok() { "ready" } else { "failed" }
                );
            }
            let _ = sender.send(result);
            wake();
        });
        self.status = "Preparing graph shader…".into();
        self.requested = Some(project.clone());
        self.pending = Some(Preparation {
            revision: project,
            result: receiver,
            stages,
            change_logged: std::cell::Cell::new(false),
        });
        changed
    }
}
