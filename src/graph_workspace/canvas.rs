// SPDX-License-Identifier: GPL-3.0-only

use std::{collections::HashMap, sync::Arc};

use egui::{Color32, Pos2, Rect, Stroke, Ui, Vec2, vec2};
use winit::dpi::PhysicalPosition;
use mengervibes::math_graph::{
    Area, Builtin, DistanceGuarantee, Edit, Endpoint, FractalField, Id, Interface, Link, LoopState, MathType,
    Node, NodeKind, NodeLock, NodeTree, NodeView, OutputContract, Parameter, Port, PortShape, Precision, ReferenceField,
};

use super::{GraphWorkspace, ItemAction};

mod types;
pub(in crate::graph_workspace) use types::*;

mod cursor;
mod panels;
mod draw;

mod helpers;
pub(crate) use helpers::demo_tree;
pub(in crate::graph_workspace) use helpers::*;
