// SPDX-License-Identifier: GPL-3.0-only

use std::{ffi::OsString, path::PathBuf, sync::atomic::AtomicBool};

use mengervibes::render_engine::{CpuDirect, PngTarget, cpu, render_png};

const USAGE: &str = "Usage: mengervibes --render-cpu <project.menger|scene.mvpreset|preset.txt> <output.png> \
[--width PIXELS] [--height PIXELS] [--samples COUNT] [--threads COUNT|auto]";

pub(super) fn run(args: impl IntoIterator<Item = OsString>) -> Result<(), String> {
    let mut args = args.into_iter();
    let input = args.next().ok_or(USAGE)?;
    if input == "--help" || input == "-h" {
        println!("{USAGE}");
        return Ok(());
    }
    let input = PathBuf::from(input);
    let output = PathBuf::from(args.next().ok_or(USAGE)?);
    if !output
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
    {
        return Err("The output file must have a .png extension.".into());
    }
    if output.exists() {
        return Err(format!("Output already exists: {}", output.display()));
    }

    let mut size = [None; 2];
    let mut samples = None;
    let mut threads = None;
    let maximum_threads = cpu::available_threads().min(u32::MAX as usize) as u32;
    while let Some(flag) = args.next() {
        let flag = flag.to_str().ok_or(USAGE)?;
        let value = args
            .next()
            .ok_or_else(|| format!("Missing value for {flag}.\n{USAGE}"))?;
        let value = value
            .to_str()
            .ok_or_else(|| format!("Invalid value for {flag}."))?;
        match flag {
            "--width" => size[0] = Some(number(flag, value, 64, 8192)?),
            "--height" => size[1] = Some(number(flag, value, 64, 8192)?),
            "--samples" => {
                samples = Some(number(flag, value, 1, crate::noise_sampling::MAX_SAMPLES)?)
            }
            "--threads" => {
                threads = Some(if value == "auto" {
                    None
                } else {
                    Some(number(flag, value, 1, maximum_threads)? as usize)
                })
            }
            _ => return Err(format!("Unknown option {flag}.\n{USAGE}")),
        }
    }

    let mut app = crate::App::default();
    let mut workspace = std::mem::take(&mut app.graph_workspace);
    workspace.load_for_render(&mut app, input)?;
    let project = workspace.snapshot().ok_or("No project loaded.")?;
    let size = [
        size[0].unwrap_or(app.output.width),
        size[1].unwrap_or(app.output.height),
    ]
    .map(|side| side.clamp(64, 8192));
    let samples = samples.unwrap_or(app.output.samples);
    let threads = threads.unwrap_or(app.output.cpu_threads);
    let request = app.still_request(size, samples).shared();
    if !app.hdri_status.is_empty() && app.hdri.is_none() {
        eprintln!("{}", app.hdri_status);
    }
    eprintln!(
        "Rendering {} × {} on CPU with {} samples",
        size[0], size[1], samples
    );
    let mut last_progress = None;
    let output = render_png(
        &CpuDirect { threads, ..Default::default() },
        &project,
        &request,
        PngTarget::File(&output),
        &AtomicBool::new(false),
        |fraction| {
            let percent = (100.0 * fraction) as u32;
            if last_progress.is_none_or(|last| percent >= last + 10 || percent == 100 && last < 100)
            {
                last_progress = Some(percent);
                eprintln!("{percent}%");
            }
        },
    )?;
    println!("{}", output.display());
    Ok(())
}

fn number(flag: &str, value: &str, min: u32, max: u32) -> Result<u32, String> {
    value
        .parse()
        .ok()
        .filter(|value| (min..=max).contains(value))
        .ok_or_else(|| format!("{flag} requires an integer from {min} to {max}."))
}

#[cfg(test)]
#[test]
fn legacy_and_saved_project_render_the_same_png_from_the_command_line() {
    let directory = tempfile::tempdir().unwrap();
    let preset = directory.path().join("scene.txt");
    let project = directory.path().join("scene.menger");
    let legacy_png = directory.path().join("legacy.png");
    let project_png = directory.path().join("project.png");
    let mut app = crate::App::default();
    std::fs::write(&preset, app.preset_text()).unwrap();
    let mut workspace = std::mem::take(&mut app.graph_workspace);
    workspace.load_for_render(&mut app, preset.clone()).unwrap();
    workspace
        .scene_preset(&app)
        .unwrap()
        .save_copy(&project)
        .unwrap();
    let args = |input: &std::path::Path, output: &std::path::Path| {
        [
            input.as_os_str().to_owned(),
            output.as_os_str().to_owned(),
            "--width".into(),
            "64".into(),
            "--height".into(),
            "64".into(),
            "--samples".into(),
            "1".into(),
            "--threads".into(),
            "1".into(),
        ]
    };
    run(args(&preset, &legacy_png)).unwrap();
    run(args(&project, &project_png)).unwrap();
    let legacy = image::open(&legacy_png).unwrap().into_rgba8();
    let saved = image::open(&project_png).unwrap().into_rgba8();
    assert_eq!(legacy.dimensions(), (64, 64));
    assert!(legacy.pixels().any(|pixel| pixel != legacy.get_pixel(0, 0)));
    assert_eq!(legacy, saved);
    assert!(
        run(args(&project, &project_png))
            .unwrap_err()
            .contains("already exists")
    );
}
