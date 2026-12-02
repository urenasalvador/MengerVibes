// SPDX-License-Identifier: GPL-3.0-only

use std::{
    ffi::OsString,
    io::{self, BufRead, Read, Write},
    path::PathBuf,
};

use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

use super::{
    Builtin, Catalog, CollisionPolicy, CoreLibrary, Edit, Error, Id, MathCase, NodeTree, Precision,
    Project, ProjectSession,
    cpu::{self, EvaluationOptions, Inputs, ParameterOverrides, Target},
    gpu,
};

const PROTOCOL: &str = "2025-11-25";
const MAX_FRAME: u64 = 2 * 1024 * 1024;
const MAX_EDITS: usize = 128;

pub fn run_cli(args: impl IntoIterator<Item = OsString>) -> Result<(), String> {
    let mut args = args.into_iter();
    let mut input = None;
    let mut output = None;
    while let Some(argument) = args.next() {
        let (flag, path) = (
            argument,
            args.next().ok_or("Expected a file path after the option")?,
        );
        if flag == "--project" && input.is_none() {
            input = Some(PathBuf::from(path));
        } else if flag == "--output" && output.is_none() {
            output = Some(PathBuf::from(path));
        } else {
            return Err("Usage: mengervibes --mcp [--project path] [--output new-path]".into());
        }
    }
    let project = match input {
        Some(path) => Project::open(path).map_err(|error| error.to_string())?,
        None => Project::new("MengerVibes MCP"),
    };
    serve(io::stdin().lock(), io::stdout().lock(), project, output)
        .map_err(|error| error.to_string())
}

/// Local stdio transport. The client can edit the in-memory session. An optional
/// output path chosen by the launcher permits saving a new project copy.
pub fn serve(
    mut reader: impl BufRead,
    mut writer: impl Write,
    project: Project,
    output: Option<PathBuf>,
) -> io::Result<()> {
    let mut server = Server {
        project: ProjectSession::new(project),
        core: CoreLibrary::bundled(),
        output,
        initialized: false,
    };
    let mut line = Vec::new();
    loop {
        line.clear();
        let count = reader
            .by_ref()
            .take(MAX_FRAME + 1)
            .read_until(b'\n', &mut line)?;
        if count == 0 {
            return Ok(());
        }
        if count as u64 > MAX_FRAME {
            send(
                &mut writer,
                &rpc_error(Value::Null, -32600, "Message exceeds transport limit"),
            )?;
            return Ok(());
        }
        let reply = match serde_json::from_slice(&line) {
            Ok(request) => server.request(request),
            Err(_) => Some(rpc_error(Value::Null, -32700, "Invalid JSON")),
        };
        if let Some(reply) = reply {
            send(&mut writer, &reply)?;
        }
    }
}

fn send(writer: &mut impl Write, message: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut *writer, message)?;
    writer.write_all(b"\n")?;
    writer.flush()
}

struct Server {
    project: ProjectSession,
    core: CoreLibrary,
    output: Option<PathBuf>,
    initialized: bool,
}

impl Server {
    fn request(&mut self, request: Value) -> Option<Value> {
        let id = request.get("id").cloned();
        let method = request.get("method").and_then(Value::as_str);
        if request.get("jsonrpc") != Some(&json!("2.0"))
            || method.is_none()
            || id
                .as_ref()
                .is_some_and(|id| !id.is_number() && !id.is_string())
        {
            return Some(rpc_error(Value::Null, -32600, "Invalid JSON-RPC request"));
        }
        let method = method.unwrap();
        if method == "notifications/initialized" {
            if let Some(id) = id {
                return Some(rpc_error(id, -32600, "Expected notification"));
            }
            return None;
        }
        let id = id?;
        let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
        let result = match method {
            "initialize" if !self.initialized => {
                let requested = params.get("protocolVersion").and_then(Value::as_str);
                let Some(requested) = requested else {
                    return Some(rpc_error(id, -32602, "Expected protocolVersion"));
                };
                let negotiated = match requested {
                    "2025-03-26" | "2025-06-18" => requested,
                    _ => PROTOCOL,
                };
                self.initialized = true;
                json!({
                    "protocolVersion": negotiated,
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "MengerVibes", "version": env!("CARGO_PKG_VERSION") }
                })
            }
            "ping" => json!({}),
            "tools/list" if self.initialized => json!({"tools": tool_list(self.output.is_some())}),
            "tools/call" if self.initialized => {
                let Some(name) = params.get("name").and_then(Value::as_str) else {
                    return Some(rpc_error(id, -32602, "Expected a tool name"));
                };
                let arguments = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                if !tool_names(self.output.is_some()).contains(&name) {
                    return Some(rpc_error(id, -32602, "Unknown tool"));
                }
                let outcome = self.tool(name, arguments);
                let (data, failed) = match outcome {
                    Ok(data) => (data, false),
                    Err(data) => (data, true),
                };
                json!({"content": [{"type": "text", "text": data.to_string()}], "structuredContent": data, "isError": failed})
            }
            "tools/list" | "tools/call" => {
                return Some(rpc_error(id, -32002, "Initialize the server first"));
            }
            _ => return Some(rpc_error(id, -32601, "Unknown method")),
        };
        Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }

    fn tool(&mut self, name: &str, args: Value) -> Result<Value, Value> {
        let project = self.project.project();
        match name {
            "inspect" => {
                let args: Inspect = decode(args)?;
                if let Some(id) = args.tree {
                    let tree = project
                        .trees()
                        .get(&id)
                        .or_else(|| self.core.trees().get(&id))
                        .ok_or_else(|| domain(Error::MissingTree(id)))?;
                    Ok(json!({ "revision": self.project.revision(), "tree": tree }))
                } else {
                    let entries = |trees: &super::TreeSet| {
                        trees
                            .values()
                            .map(|tree| {
                                json!({
                                    "id": tree.id, "name": tree.name, "contract": tree.contract
                                })
                            })
                            .collect::<Vec<_>>()
                    };
                    Ok(
                        json!({ "revision": self.project.revision(), "project": project.id(),
                        "trees": entries(project.trees()), "core": entries(self.core.trees()),
                        "operations": Builtin::ALL.iter().map(|op| op.opcode()).collect::<Vec<_>>() }),
                    )
                }
            }
            "apply" => {
                let args: Apply = decode(args)?;
                if args.edits.len() > MAX_EDITS {
                    return Err(json!({"message": "Too many edits in one transaction"}));
                }
                let edits = args.edits.into_iter().map(|edit| match edit {
                    Command::PutTree { tree } => Edit::PutTree(tree),
                    Command::RemoveTree { tree } => Edit::RemoveTree(tree),
                    Command::PutCase { tree, case } => Edit::PutCase { tree, case },
                    Command::ImportCore { tree } => Edit::ImportTree {
                        source: Catalog::Core(&self.core),
                        root: tree,
                        collision: CollisionPolicy::Reject,
                    },
                    Command::MakeSingleUser { tree, node } => {
                        Edit::MakeSingleUser { owner: tree, node }
                    }
                    Command::SetNodePosition {
                        tree,
                        node,
                        position,
                    } => Edit::SetNodePosition {
                        tree,
                        node,
                        position,
                    },
                    Command::SelectRenderTree { tree } => Edit::SelectRenderTree(tree),
                });
                let receipt = self
                    .project
                    .transact(args.expected_revision, edits)
                    .map_err(domain)?;
                Ok(json!(receipt))
            }
            "undo" | "redo" => {
                let args: Revision = decode(args)?;
                let changed = if name == "undo" {
                    self.project.undo(args.expected_revision)
                } else {
                    self.project.redo(args.expected_revision)
                };
                Ok(
                    json!({ "revision": self.project.revision(), "changed": changed.map_err(domain)? }),
                )
            }
            "evaluate" => {
                let args: Evaluate = decode(args)?;
                let program = super::lower(project.trees(), args.tree, args.precision)
                    .map_err(diagnostics)?;
                let result = cpu::evaluate(
                    &program,
                    &args.inputs,
                    &args.parameters,
                    args.node.map_or(Target::Outputs, Target::Node),
                    args.limits.options(),
                );
                let failed = result.result.is_err();
                let response = json!({ "revision": self.project.revision(), "evaluation": result });
                if failed { Err(response) } else { Ok(response) }
            }
            "run_case" => {
                let args: RunCase = decode(args)?;
                let run = cpu::run_case(
                    project.trees(),
                    args.tree,
                    args.case,
                    args.precision,
                    args.limits.options(),
                )
                .map_err(|error| match error {
                    cpu::CaseError::Diagnostics(issues) => diagnostics(issues),
                    _ => json!({"message":error.to_string()}),
                })?;
                Ok(
                    json!({ "revision": self.project.revision(), "passed": run.passed(), "result": run }),
                )
            }
            "compile" => {
                let args: Compile = decode(args)?;
                let program = super::lower(project.trees(), args.tree, args.precision)
                    .map_err(diagnostics)?;
                if args.gpu {
                    gpu::compile(&program, gpu::DEFAULT_GPU_WORK_LIMIT)
                        .map_err(|error| json!({"message": error.to_string()}))?;
                }
                Ok(
                    json!({ "revision": self.project.revision(), "scope_count": program.functions().len(),
                    "worst_case_cost": program.entry().worst_case_cost, "validated_wgsl": args.gpu }),
                )
            }
            "save_copy" => {
                let args: Revision = decode(args)?;
                let current = self.project.revision();
                if args.expected_revision != current {
                    return Err(domain(Error::Conflict {
                        expected: args.expected_revision,
                        current,
                    }));
                }
                let output = self
                    .output
                    .as_ref()
                    .ok_or_else(|| json!({"message": "Start with --output to enable saving"}))?;
                project.save_copy(output).map_err(domain)?;
                Ok(json!({ "revision": current, "saved": true }))
            }
            _ => unreachable!(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inspect {
    tree: Option<Id>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Apply {
    expected_revision: u64,
    edits: Vec<Command>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    PutTree {
        tree: NodeTree,
    },
    RemoveTree {
        tree: Id,
    },
    PutCase {
        tree: Id,
        case: MathCase,
    },
    ImportCore {
        tree: Id,
    },
    MakeSingleUser {
        tree: Id,
        node: Id,
    },
    SetNodePosition {
        tree: Id,
        node: Id,
        position: [f32; 2],
    },
    SelectRenderTree {
        tree: Option<Id>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Revision {
    expected_revision: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Evaluate {
    tree: Id,
    node: Option<Id>,
    #[serde(default)]
    precision: Precision,
    #[serde(default)]
    inputs: Inputs,
    #[serde(default)]
    parameters: ParameterOverrides,
    #[serde(default)]
    limits: Limits,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunCase {
    tree: Id,
    case: Id,
    #[serde(default)]
    precision: Precision,
    #[serde(default)]
    limits: Limits,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Compile {
    tree: Id,
    #[serde(default)]
    precision: Precision,
    #[serde(default)]
    gpu: bool,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Limits {
    work: Option<u64>,
    trace: Option<usize>,
}

impl Limits {
    fn options(&self) -> EvaluationOptions {
        EvaluationOptions {
            work_limit: self.work.unwrap_or(1_000_000).min(1_000_000),
            trace_limit: self.trace.unwrap_or(0).min(128),
        }
    }
}

fn decode<T: DeserializeOwned>(value: Value) -> Result<T, Value> {
    serde_json::from_value(value).map_err(|error| json!({ "message": error.to_string() }))
}

fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn diagnostics(issues: Vec<super::Diagnostic>) -> Value {
    json!({"diagnostics": issues})
}

fn domain(error: Error) -> Value {
    match error {
        Error::InvalidGraph(issues) => diagnostics(issues),
        Error::Conflict { expected, current } => {
            json!({"message": "Revision conflict", "expected": expected, "current": current})
        }
        _ => json!({"message": error.to_string()}),
    }
}

const TOOLS: &[&str] = &[
    "inspect",
    "apply",
    "undo",
    "redo",
    "evaluate",
    "run_case",
    "compile",
    "save_copy",
];

fn tool_names(save: bool) -> &'static [&'static str] {
    if save {
        TOOLS
    } else {
        &TOOLS[..TOOLS.len() - 1]
    }
}

fn tool_list(save: bool) -> Vec<Value> {
    let uuid = json!({"type":"string","format":"uuid"});
    let precision = json!({"enum":["fp32","fp64"], "default":"fp32"});
    let revision = json!({"expected_revision":{"type":"integer","minimum":0}});
    let limits = json!({"type":"object","properties":{"work":{"type":"integer","minimum":0,"maximum":1000000},
        "trace":{"type":"integer","minimum":0,"maximum":128}},"additionalProperties":false});
    tool_names(save).iter().map(|name| {
        let (description, properties, required) = match *name {
            "inspect" => ("List project and Core trees or read one complete definition.", json!({"tree":uuid}), json!([])),
            "apply" => ("Apply one atomic edit batch. Kinds: put_tree, remove_tree, put_case, import_core, make_single_user, set_node_position, select_render_tree.",
                json!({"expected_revision":{"type":"integer","minimum":0},
                    "edits":{"type":"array","maxItems":MAX_EDITS,"items":{"type":"object","required":["kind"],
                        "properties":{"kind":{"enum":["put_tree","remove_tree","put_case","import_core","make_single_user","set_node_position","select_render_tree"]}}}}}),
                json!(["expected_revision","edits"])),
            "undo" => ("Undo one committed transaction.", revision.clone(), json!(["expected_revision"])),
            "redo" => ("Redo one undone transaction.", revision.clone(), json!(["expected_revision"])),
            "evaluate" => ("Evaluate a tree or one node on the CPU. Input keys are port IDs; parameter overrides are keyed by tree ID and parameter ID.",
                json!({"tree":uuid,"node":uuid,"precision":precision,"inputs":{"type":"object"},
                    "parameters":{"type":"object"},"limits":limits}), json!(["tree"])),
            "run_case" => ("Run one saved case with its tolerance and precision.",
                json!({"tree":uuid,"case":uuid,"precision":precision,"limits":limits}), json!(["tree","case"])),
            "compile" => ("Validate and lower a tree, optionally validating generated WGSL.",
                json!({"tree":uuid,"precision":precision,"gpu":{"type":"boolean"}}), json!(["tree"])),
            "save_copy" => ("Save a new copy to the output selected when starting the server.", revision.clone(), json!(["expected_revision"])),
            _ => unreachable!(),
        };
        json!({"name":name,"description":description,"inputSchema":{
            "type":"object","properties":properties,"required":required,"additionalProperties":false
        }})
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(id: u32, tool: &str, args: Value) -> Value {
        json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":tool,"arguments":args}})
    }

    #[test]
    fn stdio_applies_evaluates_undoes_and_saves_without_replacing_input_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.menger");
        let core = CoreLibrary::bundled();
        let tree = core.trees().values().next().unwrap();
        let id = tree.id;
        let a = tree.interface.inputs[0].id;
        let b = tree.interface.inputs[1].id;
        let c = tree.interface.outputs[0].id;
        let requests = [
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":PROTOCOL}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
            call(
                3,
                "apply",
                json!({"expected_revision":0,"edits":[{"kind":"import_core","tree":id}]}),
            ),
            call(4, "apply", json!({"expected_revision":0,"edits":[]})),
            call(
                5,
                "apply",
                json!({"expected_revision":1,"edits":[{"kind":"remove_tree","tree":id}]}),
            ),
            call(
                6,
                "evaluate",
                json!({"tree":id,"inputs":{a.to_string():1.5,b.to_string():2.0},"limits":{"trace":8}}),
            ),
            call(7, "compile", json!({"tree":id,"gpu":true})),
            call(8, "save_copy", json!({"expected_revision":1})),
            call(9, "save_copy", json!({"expected_revision":1})),
            call(10, "undo", json!({"expected_revision":1})),
            call(11, "redo", json!({"expected_revision":2})),
        ];
        let input = requests
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let mut replies = Vec::new();
        serve(
            io::Cursor::new(input),
            &mut replies,
            Project::new("Test"),
            Some(path.clone()),
        )
        .unwrap();
        let seen: std::collections::BTreeMap<_, _> = std::str::from_utf8(&replies)
            .unwrap()
            .lines()
            .map(|line| {
                let reply: Value = serde_json::from_str(line).unwrap();
                (reply["id"].as_u64().unwrap(), reply["result"].clone())
            })
            .collect();
        assert_eq!(seen.len(), 11);
        assert_eq!(seen[&1]["protocolVersion"], PROTOCOL);
        assert!(
            seen[&2]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == "save_copy")
        );
        assert_eq!(seen[&3]["structuredContent"]["revision"], 1);
        assert_eq!(seen[&4]["structuredContent"]["current"], 1);
        assert_eq!(seen[&5]["isError"], true);
        assert_eq!(
            seen[&6]["structuredContent"]["evaluation"]["result"]["Ok"][c.to_string()]["value"],
            3.5
        );
        assert_eq!(seen[&7]["structuredContent"]["validated_wgsl"], true);
        assert_eq!(seen[&8]["structuredContent"]["saved"], true);
        assert_eq!(seen[&9]["isError"], true);
        assert_eq!(seen[&10]["structuredContent"]["revision"], 2);
        assert_eq!(seen[&11]["structuredContent"]["revision"], 3);
        assert!(Project::open(path).unwrap().trees().contains_key(&id));
    }
}
