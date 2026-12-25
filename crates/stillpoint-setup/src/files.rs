//! Records of files with their hashes, and replacing a set of files as one step.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::{Value, json};

use crate::sys::hash_file;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub name: String,
    pub sha256: String,
    pub size: u64,
}

impl Record {
    pub fn of(dir: &Path, name: &str) -> Result<Self, String> {
        let path = dir.join(name);
        let size = fs::metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?.len();
        Ok(Self { name: name.into(), sha256: hash_file(&path)?, size })
    }

    pub fn json(&self) -> Value {
        json!({ "name": self.name, "sha256": self.sha256, "size": self.size })
    }

    /// `None` if the file is there and unchanged.
    pub fn problem(&self, dir: &Path) -> Option<String> {
        if !is_plain_name(&self.name) {
            return Some(format!("unsafe file name in the record: {}", self.name));
        }
        let path = dir.join(&self.name);
        if !path.is_file() {
            return Some(format!("missing: {}", self.name));
        }
        match hash_file(&path) {
            Err(_) => Some(format!("unreadable: {}", self.name)),
            Ok(h) if !h.eq_ignore_ascii_case(&self.sha256) => Some(format!("changed: {}", self.name)),
            Ok(_) => None,
        }
    }
}

/// The files listed in a manifest. Entries that are not complete are left out.
pub fn records(manifest: &Value) -> Vec<Record> {
    let one = |f: &Value| {
        Some(Record {
            name: f["name"].as_str()?.into(),
            sha256: f["sha256"].as_str()?.into(),
            size: f["size"].as_u64().unwrap_or(0),
        })
    };
    manifest["files"].as_array().map(|l| l.iter().filter_map(one).collect()).unwrap_or_default()
}

pub fn problems(dir: &Path, records: &[Record]) -> Vec<String> {
    records.iter().filter_map(|r| r.problem(dir)).collect()
}

/// A name inside the folder: not absolute, no `..`, no drive or stream.
pub fn is_plain_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(':') && !name.starts_with(['\\', '/']) && !name.split(['\\', '/']).any(|p| p == ".." || p.is_empty())
}

pub fn read_json(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

/// Written aside and renamed, so that nobody ever reads half a file.
pub fn write_json(path: &Path, value: &Value) -> Result<(), String> {
    let say = |e: std::io::Error| format!("{}: {e}", path.display());
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(say)?;
    }
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?.replace('\n', "\r\n") + "\r\n";
    fs::write(&tmp, text).and_then(|()| fs::rename(&tmp, path)).map_err(say)
}

/// Copies the content of a file into a new one and compares it. Only the content: a file that an
/// installation creates does not inherit the streams of its source. It never replaces a file, and
/// after a failure it removes only what it created itself.
pub fn copy_checked(from: &Path, to: &Path, sha256: &str) -> Result<(), String> {
    let say = |e: std::io::Error| format!("{}: {e}", to.display());
    let mut source = fs::File::open(from).map_err(|e| format!("{}: {e}", from.display()))?;
    let mut target = fs::File::create_new(to).map_err(say)?;
    let written = std::io::copy(&mut source, &mut target).and_then(|_| target.flush()).and_then(|()| target.sync_all()).map_err(say);
    drop(target);
    let result = written.and_then(|()| match hash_file(to)? {
        h if h == sha256 => Ok(()),
        _ => Err(format!("the copy of {} does not match its source", from.display())),
    });
    if result.is_err() {
        let _ = fs::remove_file(to);
    }
    result
}

fn short_id() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    format!("{:08x}", time ^ std::process::id().rotate_left(16) ^ NEXT.fetch_add(1, Ordering::Relaxed).wrapping_mul(0x9e37_79b9))
}

/// Why replacing failed, and whether the old files are back.
#[derive(Debug)]
pub struct ReplaceError {
    pub cause: String,
    pub restored: bool,
}

/// Replaces all files, or none. Every file is first copied beside its target and compared; then
/// the old ones are renamed aside and the new ones into place. Windows allows renaming a running
/// program, so an open editor keeps working. The old files stay until `remove_leftovers`.
pub fn replace(source: &Path, target: &Path, files: &[Record]) -> Result<(), ReplaceError> {
    struct Step {
        target: PathBuf,
        new: PathBuf,
        old: PathBuf,
        old_hash: Option<String>,
        moved: bool,
        placed: bool,
    }
    let mut steps: Vec<Step> = Vec::new();
    let run = |steps: &mut Vec<Step>| -> Result<(), String> {
        for f in files {
            if !is_plain_name(&f.name) {
                return Err(format!("unsafe file name: {}", f.name));
            }
            let at = target.join(&f.name);
            let dir = at.parent().unwrap_or(target);
            fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            let id = short_id();
            let beside = |kind: &str| PathBuf::from(format!("{}.{id}.{kind}", at.display()));
            let old_hash = if at.exists() { Some(hash_file(&at)?) } else { None };
            steps.push(Step { new: beside("new"), old: beside("old"), target: at, old_hash, moved: false, placed: false });
            copy_checked(&source.join(&f.name), &steps[steps.len() - 1].new, &f.sha256)?;
        }
        for s in steps.iter_mut() {
            let say = |e: std::io::Error| format!("{}: {e}", s.target.display());
            if s.old_hash.is_some() {
                fs::rename(&s.target, &s.old).map_err(say)?;
                s.moved = true;
            }
            // Never over a file that appeared meanwhile: rename would replace it.
            if s.target.exists() {
                return Err(format!("{} appeared during the installation", s.target.display()));
            }
            fs::rename(&s.new, &s.target).map_err(say)?;
            s.placed = true;
        }
        match problems(target, files) {
            p if p.is_empty() => Ok(()),
            p => Err(format!("the installed files do not match: {}", p.join("; "))),
        }
    };
    let Err(cause) = run(&mut steps) else { return Ok(()) };
    let mut restored = true;
    for s in &steps {
        let back = || -> Result<(), String> {
            let say = |e: std::io::Error| e.to_string();
            if s.placed && s.target.exists() {
                fs::remove_file(&s.target).map_err(say)?;
            }
            if s.moved {
                fs::rename(&s.old, &s.target).map_err(say)?;
            }
            match &s.old_hash {
                Some(h) if hash_file(&s.target)? != *h => Err("content differs".into()),
                _ => Ok(()),
            }
        };
        restored &= back().is_ok();
        let _ = fs::remove_file(&s.new);
    }
    Err(ReplaceError { cause, restored })
}

/// `name.exe.1a2b3c4d.old` or `.new`, as `replace` and the scripts name them.
fn is_leftover(name: &str) -> bool {
    let mut parts = name.rsplitn(3, '.');
    let (kind, id, rest) = (parts.next(), parts.next(), parts.next());
    matches!(kind, Some("old" | "new"))
        && rest.is_some_and(|r| !r.is_empty())
        && id.is_some_and(|i| i.len() == 8 && i.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// Deletes what an earlier update moved aside. A file still in use stays for the next time.
pub fn remove_leftovers(install_dir: &Path) {
    for dir in [install_dir.to_path_buf(), install_dir.join("tools")] {
        for f in fs::read_dir(&dir).into_iter().flatten().flatten() {
            if f.file_name().to_str().is_some_and(is_leftover) && f.path().is_file() {
                let _ = fs::remove_file(f.path());
            }
        }
    }
}

/// Files that Windows refuses to create. Security software can keep refusing a name after it has
/// removed a file. Only absent files are tried, with an empty one that is deleted at once.
pub fn refused<'a>(dir: &Path, names: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut out = Vec::new();
    for name in names {
        let path = dir.join(name);
        if path.exists() {
            continue;
        }
        let parent = path.parent().unwrap_or(dir);
        let created: Vec<&Path> = parent.ancestors().take_while(|d| !d.exists()).collect();
        let tried = fs::create_dir_all(parent).and_then(|()| fs::File::create_new(&path)).map(drop).and_then(|()| fs::remove_file(&path));
        if tried.is_err() {
            out.push(path.display().to_string());
        }
        for d in created {
            let _ = fs::remove_dir(d); // only if empty
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_leave_the_folder() {
        for good in ["stillpoint.exe", "tools\\status.ps1", "tools/status.ps1"] {
            assert!(is_plain_name(good), "{good}");
        }
        for bad in ["", "..\\x", "a\\..\\..\\x", "C:\\x", "C:x", "\\x", "/x", "x:stream", "a\\\\b"] {
            assert!(!is_plain_name(bad), "{bad}");
        }
    }

    #[test]
    fn only_our_own_leftovers_are_recognised() {
        assert!(is_leftover("stillpoint.exe.0a1b2c3d.old") && is_leftover("README.txt.00000000.new"));
        for other in ["stillpoint.exe", "notes.old", "x.12345678", "a.1234567.old", "a.1234567G.old", "a.ABCDEF12.old", ".0a1b2c3d.old"] {
            assert!(!is_leftover(other), "{other}");
        }
        assert!(is_leftover(&format!("x.{}.old", short_id())));
    }

    #[test]
    fn a_failed_copy_removes_only_what_it_created() {
        let dir = std::env::temp_dir().join(format!("stillpoint-copy-{}", short_id()));
        fs::create_dir_all(&dir).unwrap();
        let (from, to) = (dir.join("from"), dir.join("to"));
        fs::write(&from, "new").unwrap();
        assert!(copy_checked(&from, &to, "another hash").is_err() && !to.exists());
        fs::write(&to, "of somebody else").unwrap();
        assert!(copy_checked(&from, &to, &hash_file(&from).unwrap()).is_err());
        assert_eq!(fs::read_to_string(&to).unwrap(), "of somebody else");
        fs::remove_dir_all(dir).unwrap();
    }
}
