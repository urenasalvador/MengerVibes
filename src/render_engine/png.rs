// SPDX-License-Identifier: GPL-3.0-only

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::math_graph::Project;

use super::{Request, StillRenderer};

pub enum PngTarget<'a> {
    File(&'a Path),
    Directory(&'a Path),
}

pub fn render_png(
    renderer: &dyn StillRenderer,
    project: &Project,
    request: &Request,
    target: PngTarget<'_>,
    cancel: &AtomicBool,
    mut progress: impl FnMut(f32),
) -> Result<PathBuf, String> {
    let tree = project.render_tree().ok_or("Choose a render tree.")?;
    let image = renderer.render(project, tree, request, cancel, &mut progress)?;
    write_png(image, target, cancel)
}

pub fn write_png(
    image: image::RgbaImage,
    target: PngTarget<'_>,
    cancel: &AtomicBool,
) -> Result<PathBuf, String> {
    check_cancel(cancel)?;
    let directory = match target {
        PngTarget::File(path) => path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
        PngTarget::Directory(path) => path,
    };
    fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    let mut file = tempfile::NamedTempFile::new_in(directory).map_err(|error| error.to_string())?;
    image::DynamicImage::ImageRgba8(image)
        .write_to(&mut file, image::ImageFormat::Png)
        .map_err(|error| error.to_string())?;
    check_cancel(cancel)?;

    match target {
        PngTarget::File(path) => {
            file.persist_noclobber(path)
                .map_err(|error| error.to_string())?;
            Ok(path.to_owned())
        }
        PngTarget::Directory(path) => {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|error| error.to_string())?
                .as_millis();
            for index in 0..1000 {
                let destination = path.join(format!("render_{stamp}_{index}.png"));
                check_cancel(cancel)?;
                match file.persist_noclobber(&destination) {
                    Ok(_) => return Ok(destination),
                    Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                        file = error.file
                    }
                    Err(error) => return Err(error.to_string()),
                }
            }
            Err("Could not allocate an output name".into())
        }
    }
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Render cancelled".into())
    } else {
        Ok(())
    }
}
