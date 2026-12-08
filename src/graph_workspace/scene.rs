// SPDX-License-Identifier: GPL-3.0-only

use std::{collections::BTreeMap, path::PathBuf};

use egui::{Color32, Pos2, Rect, Sense, Stroke, Ui, Vec2, pos2, vec2};
use mengervibes::math_graph::{Edit, Id, OutputContract};
use super::GraphWorkspace;
use crate::{App, Camera, hdri};

mod types;
pub(crate) use types::*;

mod editor;
mod model;
mod workspace;

use editor::Pin;

