//! Taking settings and captures along from a portable copy. The originals stay as they are.

use std::fs;
use std::path::{Component, Path, PathBuf};

use stillpoint_core::AppConfig;

use crate::files::copy_checked;
use crate::sys::hash_file;

/// Everything Stillpoint writes into its data folder for itself. The folder `cache` is not in it:
/// it can hold an unfinished recording.
pub const OWN_FILES: [&str; 3] = ["config.toml", "lifecycle.json", "runtime_status.json"];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Copied {
    /// `false` if the installation had settings of its own; then nothing is copied.
    pub settings: bool,
    pub files: usize,
    /// Files that stayed where they are, because another one has the same name.
    pub kept_apart: usize,
}

/// Copies settings, captures, and a save folder inside the data folder. If anything fails, the
/// copies made so far are removed again.
pub fn copy(from: &Path, to: &Path) -> Result<Copied, String> {
    let (source, target) = (from.join("config.toml"), to.join("config.toml"));
    if target.exists() {
        return Ok(Copied::default());
    }
    let (mut config, _) = AppConfig::load_or_default(&source);
    let save = save_folder(&config, from);
    let mut folders = vec![PathBuf::from("captures")];
    let mut rewrite = None;
    match &save {
        Save::Inside(dir, relative) => {
            if !folders.contains(dir) {
                folders.push(dir.clone());
            }
            if !relative {
                rewrite = Some(dir.display().to_string());
            }
        }
        // Outside the data folder it goes on being used where it is. Written relative to the old
        // place, it would point somewhere else from the new one.
        Save::Outside(Some(full)) => rewrite = Some(full.display().to_string()),
        Save::Outside(None) => {}
    }
    let mut made: Vec<PathBuf> = Vec::new();
    let mut done = Copied { settings: source.is_file(), ..Copied::default() };
    let run = || -> Result<(), String> {
        for folder in &folders {
            copy_folder(&from.join(folder), &to.join(folder), &mut made, &mut done)?;
        }
        if done.settings {
            // Last, so that an interrupted copy is repeated.
            if let Some(dir) = rewrite {
                config.save_directory = Some(dir);
                config.save_atomic(&target)?;
            } else {
                copy_file(&source, &target, &mut made)?;
            }
        }
        Ok(())
    };
    let result = run();
    if result.is_err() {
        for path in made.iter().rev() {
            let _ = if path.is_dir() { fs::remove_dir(path) } else { fs::remove_file(path) };
        }
    }
    result.map(|()| done)
}

enum Save {
    /// Relative to the data folder; the flag says whether it is written that way.
    Inside(PathBuf, bool),
    /// With the full path if the setting has to be rewritten.
    Outside(Option<PathBuf>),
}

fn save_folder(config: &AppConfig, data: &Path) -> Save {
    let written = config.save_directory.as_deref().map(str::trim).unwrap_or_default().replace('/', "\\");
    if written.is_empty() {
        return Save::Inside("captures".into(), true);
    }
    let relative = Path::new(&written).is_relative();
    let (Ok(full), Ok(base)) = (std::path::absolute(data.join(&written)), std::path::absolute(data)) else { return Save::Outside(None) };
    let lower = |p: &Path| p.to_string_lossy().trim_end_matches('\\').to_lowercase();
    let inside = lower(&full).strip_prefix(&(lower(&base) + "\\")).map(str::len);
    match inside {
        Some(len) => {
            let text = full.to_string_lossy().trim_end_matches('\\').to_string();
            // Lower-casing can change the length of rare letters; then the folder is used in place.
            match text.len().checked_sub(len).and_then(|at| text.get(at..)) {
                Some(rest) if base.join(rest) == Path::new(&text) => Save::Inside(rest.into(), relative && !written.contains("..")),
                _ => Save::Outside(Some(full)),
            }
        }
        None => Save::Outside(relative.then_some(full)),
    }
}

fn copy_folder(from: &Path, to: &Path, made: &mut Vec<PathBuf>, done: &mut Copied) -> Result<(), String> {
    let say = |e: std::io::Error| format!("{}: {e}", from.display());
    if !from.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(from).map_err(say)? {
        let entry = entry.map_err(say)?;
        let (source, target) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type().map_err(say)?;
        if kind.is_dir() {
            copy_folder(&source, &target, made, done)?;
        } else if kind.is_file() {
            if !target.exists() {
                copy_file(&source, &target, made)?;
                done.files += 1;
            } else if hash_file(&source)? != hash_file(&target)? {
                done.kept_apart += 1;
            }
        }
        // Links are not followed: they could lead anywhere.
    }
    Ok(())
}

fn copy_file(from: &Path, to: &Path, made: &mut Vec<PathBuf>) -> Result<(), String> {
    let parent = to.parent().filter(|p| p.components().any(|c| matches!(c, Component::Normal(_)))).ok_or("no folder")?;
    let new: Vec<PathBuf> = parent.ancestors().take_while(|d| !d.exists()).map(Path::to_path_buf).collect();
    fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    made.extend(new.into_iter().rev());
    copy_checked(from, to, &hash_file(from)?)?;
    made.push(to.into());
    // The date of a capture is part of what the user sees in the folder.
    let time = fs::metadata(from).and_then(|m| m.modified());
    if let Ok(time) = time {
        let _ = fs::File::options().write(true).open(to).and_then(|f| f.set_modified(time));
    }
    Ok(())
}
