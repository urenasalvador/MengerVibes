// SPDX-License-Identifier: GPL-3.0-only

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crate::math_graph::Project;

use super::{Request, StillRenderer};

pub enum PngTarget<'a> {
    File(&'a Path),
    /// A folder and the name that starts each file: `name_yymmdd_hhmm_12s.png`.
    Directory(&'a Path, &'a str),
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
    let started = Instant::now();
    let image = renderer.render(project, tree, request, cancel, &mut progress)?;
    write_png(image, target, cancel, started.elapsed())
}

pub fn write_png(
    image: image::RgbaImage,
    target: PngTarget<'_>,
    cancel: &AtomicBool,
    elapsed: Duration,
) -> Result<PathBuf, String> {
    check_cancel(cancel)?;
    let directory = match target {
        PngTarget::File(path) => path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
        PngTarget::Directory(path, _) => path,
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
        PngTarget::Directory(path, name) => {
            let stem = format!(
                "{}_{}_{}",
                clean_name(name),
                clock_stamp(),
                duration_label(elapsed)
            );
            for index in 0..1000 {
                let destination = match index {
                    0 => path.join(format!("{stem}.png")),
                    _ => path.join(format!("{stem}_{}.png", index + 1)),
                };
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

/// The name the person typed, without what a file name cannot hold. Empty becomes `render`.
fn clean_name(name: &str) -> String {
    let kept: String = name
        .chars()
        .filter(|c| !c.is_control() && !"\\/:*?\"<>|".contains(*c))
        .take(80)
        .collect();
    let kept = kept.trim().trim_end_matches('.').trim_end();
    if kept.is_empty() { "render".into() } else { kept.into() }
}

/// `45s`, `1m05s` or `1h02m`, rounded to the second.
fn duration_label(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs_f64().round() as u64;
    match (seconds / 3600, seconds / 60 % 60, seconds % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m{s:02}s"),
        (h, m, _) => format!("{h}h{m:02}m"),
    }
}

/// `yymmdd_hhmm` on the clock of the computer; UTC where the system clock cannot be asked.
fn clock_stamp() -> String {
    let [year, month, day, hour, minute] = local_clock().unwrap_or_else(|| {
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        utc_clock(seconds)
    });
    format!("{:02}{month:02}{day:02}_{hour:02}{minute:02}", year % 100)
}

#[cfg(windows)]
fn local_clock() -> Option<[u32; 5]> {
    use windows_sys::Win32::{Foundation::SYSTEMTIME, System::SystemInformation::GetLocalTime};
    // SAFETY: SYSTEMTIME holds only integers, so all zeros is valid, and GetLocalTime fills it.
    let time = unsafe {
        let mut time: SYSTEMTIME = std::mem::zeroed();
        GetLocalTime(&mut time);
        time
    };
    Some([time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute].map(u32::from))
}

#[cfg(not(windows))]
fn local_clock() -> Option<[u32; 5]> {
    None
}

/// Year, month, day, hour and minute in UTC of a time given in seconds since 1970.
fn utc_clock(seconds: u64) -> [u32; 5] {
    let days = (seconds / 86_400) as i64;
    let day_seconds = (seconds % 86_400) as u32;
    // Days since 1970-01-01 to a calendar date (Howard Hinnant's civil_from_days).
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_index + 2) / 5 + 1) as u32;
    let month = if month_index < 10 { month_index + 3 } else { month_index - 9 } as u32;
    let year = (year_of_era + era * 400 + i64::from(month <= 2)) as u32;
    [year, month, day, day_seconds / 3600, day_seconds / 60 % 60]
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Render cancelled".into())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_lose_what_a_file_name_cannot_hold() {
        assert_eq!(clean_name("render"), "render");
        assert_eq!(clean_name("  my scene. "), "my scene");
        assert_eq!(clean_name("a/b\\c:d*e?f\"g<h>i|j"), "abcdefghij");
        assert_eq!(clean_name("../.."), "render");
        assert_eq!(clean_name(""), "render");
        assert_eq!(clean_name(&"x".repeat(200)).len(), 80);
    }

    #[test]
    fn durations_read_as_seconds_minutes_or_hours() {
        assert_eq!(duration_label(Duration::from_millis(400)), "0s");
        assert_eq!(duration_label(Duration::from_secs(45)), "45s");
        assert_eq!(duration_label(Duration::from_secs(65)), "1m05s");
        assert_eq!(duration_label(Duration::from_secs(3725)), "1h02m");
    }

    #[test]
    fn utc_dates_come_out_as_the_calendar_says() {
        assert_eq!(utc_clock(0), [1970, 1, 1, 0, 0]);
        assert_eq!(utc_clock(1_796_235_470), [2026, 12, 2, 18, 17]);
        assert_eq!(utc_clock(951_782_400 - 1), [2000, 2, 28, 23, 59]);
        assert_eq!(utc_clock(951_782_400), [2000, 2, 29, 0, 0]);
        assert_eq!(utc_clock(951_868_800), [2000, 3, 1, 0, 0]);
    }

    #[test]
    fn a_directory_target_names_the_file_after_the_name_the_clock_and_the_time() {
        let directory = tempfile::tempdir().unwrap();
        let image = || image::RgbaImage::new(2, 2);
        let cancel = AtomicBool::new(false);
        let target = PngTarget::Directory(directory.path(), "my scene");
        let first = write_png(image(), PngTarget::Directory(directory.path(), "my scene"), &cancel, Duration::from_secs(65)).unwrap();
        let name = first.file_name().unwrap().to_str().unwrap().to_owned();
        assert!(name.starts_with("my scene_") && name.ends_with("_1m05s.png"), "{name}");
        // The same minute and duration again does not overwrite the first file.
        let second = write_png(image(), target, &cancel, Duration::from_secs(65)).unwrap();
        assert_ne!(first, second);
        assert!(second.file_name().unwrap().to_str().unwrap().ends_with("_1m05s_2.png"));
    }
}
