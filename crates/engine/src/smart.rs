//! What the "Smart sort" page needs to know about files and rules, without touching anything:
//! which files wait in the folders ([`scan`]) and what the rules already say about each of
//! them ([`Judge`]). A file an active rule moves or deletes is that rule's business; a rule
//! that is off or only simulating still knows where the file belongs, so it gives a
//! suggestion.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use org_actions::plan_rule;
use org_core::{Action, Dictionary, EvalCtx, FileMeta, Prepared, RenderCtx, Rule, Template, WatchedFolder};
use org_fs::{DryFs, Fs};

use crate::FsContent;

/// A folder as a key: lowercase, without the trailing separator.
pub fn folder_key(p: &Path) -> String {
    p.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase()
}

/// A file waiting in one of the folders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    pub path: PathBuf,
    pub size: u64,
    pub modified: i64,
    pub created: i64,
    /// The folder (index in the list given to [`scan`]) it was found through.
    pub source: usize,
}

#[derive(Debug, Default)]
pub struct Scan {
    pub files: Vec<Waiting>,
    /// Folders that cannot be read now (index).
    pub missing: Vec<usize>,
    /// Stopped before the end (too many files, or `keep_going` said so).
    pub capped: bool,
}

/// System and partial files that are never worth sorting.
fn skip_file(path: &Path) -> bool {
    let n = path.file_name().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
    n.starts_with("~$") || n.starts_with('.') || matches!(n.as_str(), "desktop.ini" | "thumbs.db") || crate::is_temp_download(path)
}

/// Lists the files of `folders`. In a folder with subfolders, some subfolders are left alone:
/// - hidden and system ones (`.git`, `$RECYCLE.BIN`);
/// - unpacked programs and projects (a `.dll` or a `.git` inside): taking one file out of
///   them would break them;
/// - those for which `sorted` is true (files were already put there);
/// - another folder of the list, which is listed with its own setting.
pub fn scan(
    fs: &dyn Fs,
    folders: &[WatchedFolder],
    sorted: &dyn Fn(&Path) -> bool,
    keep_going: &dyn Fn(usize) -> bool,
) -> Scan {
    let mut out = Scan::default();
    let roots: HashSet<String> = folders.iter().map(|f| folder_key(&f.path)).collect();
    let mut seen: HashSet<String> = HashSet::new();
    for (source, f) in folders.iter().enumerate() {
        if !seen.insert(folder_key(&f.path)) {
            continue;
        }
        let mut stack = vec![(f.path.clone(), true)];
        while let Some((dir, is_root)) = stack.pop() {
            if !keep_going(out.files.len()) {
                out.capped = true;
                return out;
            }
            let Ok(entries) = fs.list_dir(&dir) else {
                if is_root {
                    out.missing.push(source);
                }
                continue;
            };
            if !is_root && entries.iter().any(|e| whole(&e.path, e.is_dir)) {
                continue;
            }
            for e in entries {
                if e.is_dir {
                    let name = e.path.file_name().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
                    let skip = name.starts_with(['.', '$'])
                        || matches!(name.as_str(), "system volume information" | "node_modules" | "__pycache__")
                        || roots.contains(&folder_key(&e.path))
                        || sorted(&e.path);
                    if f.recursive && !skip {
                        stack.push((e.path, false));
                    }
                    continue;
                }
                if skip_file(&e.path) {
                    continue;
                }
                let Some((st, created)) = e.stat.or_else(|| fs.stat_full(&e.path).ok()) else { continue };
                out.files.push(Waiting { path: e.path, size: st.size, modified: st.modified, created, source });
            }
        }
    }
    out
}

/// A sign that a folder only makes sense whole: an unpacked program or a project.
fn whole(path: &Path, is_dir: bool) -> bool {
    if is_dir {
        return path.file_name().is_some_and(|n| n.eq_ignore_ascii_case(".git"));
    }
    path.extension().is_some_and(|x| x.eq_ignore_ascii_case("dll"))
}

/// The fixed part of a rule's destination: `D:\Acte\{year}` → (`D:\Acte`, not exact).
/// `None` when it starts with a variable.
pub fn fixed_dest(t: &Template) -> Option<(PathBuf, bool)> {
    let src = t.to_source();
    let (text, exact) = match src.find('{') {
        None => (src.as_str(), true),
        Some(i) => (&src[..src[..i].rfind(['\\', '/'])?], false),
    };
    let text = text.trim();
    (!text.is_empty()).then(|| (PathBuf::from(text), exact))
}

/// The folders the rules put files in.
pub fn rule_dests<'r>(rules: impl IntoIterator<Item = &'r Rule>) -> Vec<(PathBuf, bool)> {
    let mut out: Vec<(PathBuf, bool)> = Vec::new();
    for r in rules {
        for a in &r.actions {
            let (Action::Move { dest, .. } | Action::Copy { dest, .. } | Action::Extract { dest, .. }) = a else { continue };
            if let Some(d) = fixed_dest(dest) {
                if !out.iter().any(|x| x.1 == d.1 && folder_key(&x.0) == folder_key(&d.0)) {
                    out.push(d);
                }
            }
        }
    }
    out
}

/// Does the rule take files out of its folders (move, Recycle Bin, delete)?
pub fn clears(rule: &Rule) -> bool {
    rule.actions.iter().any(|a| matches!(a, Action::Move { .. } | Action::Trash { .. } | Action::Delete { .. }))
}

/// What the rules say about a file (rules by index).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// No rule has an opinion.
    Free,
    /// An active rule moves or deletes it (or waits for a confirmation).
    Handled(usize),
    /// A rule that is off, or only simulating, would move it to this folder.
    Suggested(usize, PathBuf),
}

/// Checks files against the rules, on paper.
pub struct Judge<'a> {
    pub fs: &'a dyn Fs,
    pub rules: &'a [Rule],
    pub dicts: &'a HashMap<String, Dictionary>,
    pub content: &'a FsContent<'a>,
    pub ctx: &'a EvalCtx<'a>,
    pub rctx: &'a RenderCtx<'a>,
    /// Has the rule (by index) already worked on this file? One that did and is still here was
    /// restored by the user, so the rule leaves it alone and it waits like any other.
    pub done: &'a dyn Fn(usize, &Path) -> bool,
}

impl Judge<'_> {
    /// `read_text`: rules that look inside files may do so; otherwise they are not asked.
    /// Rules about duplicates are never asked (that means comparing whole folders).
    pub fn verdict(&self, f: &Waiting, read_text: bool) -> Verdict {
        let mut suggested = None;
        for (i, rule) in self.rules.iter().enumerate() {
            let Some(folder) = watching(rule, &f.path) else { continue };
            let reads = rule.condition.uses_content() || rule.renders_content(self.dicts);
            if rule.condition.uses_duplicate() || (reads && !read_text) {
                continue;
            }
            let active = rule.enabled && !rule.simulate;
            if !clears(rule) || (!active && suggested.is_some()) {
                continue;
            }
            let meta = FileMeta::new(&f.path, folder, f.size, f.created, f.modified);
            if !rule.condition.matches(&Prepared::with_content(&meta, self.content), self.ctx) {
                continue;
            }
            if active {
                if (self.done)(i, &f.path) {
                    continue;
                }
                return Verdict::Handled(i);
            }
            let with_text;
            let rctx = if rule.renders_content(self.dicts) {
                with_text = self.content.render_ctx(&meta, self.rctx);
                &with_text
            } else {
                self.rctx
            };
            let plan = plan_rule(&mut DryFs::new(self.fs), rule, &meta, rctx);
            if plan.gone || plan.error.is_some() {
                continue;
            }
            if let Some(dest) = plan.path.parent().filter(|d| f.path.parent() != Some(d)) {
                suggested = Some((i, dest.to_path_buf()));
            }
        }
        suggested.map_or(Verdict::Free, |(i, d)| Verdict::Suggested(i, d))
    }
}

/// The folder through which a rule sees the file (compared without case, like Windows).
fn watching<'r>(rule: &'r Rule, file: &Path) -> Option<&'r PathBuf> {
    let parent = folder_key(file.parent()?);
    rule.folders
        .iter()
        .find(|w| {
            let root = folder_key(&w.path);
            parent == root || (w.recursive && parent.strip_prefix(&root).is_some_and(|rest| rest.starts_with(['\\', '/'])))
        })
        .map(|w| &w.path)
}
