//! The "To sort" page: files waiting in the sorting folders (Downloads by default) with the
//! folders the user is likely to want, learned from the files sorted here before
//! ([`org_learn`]). A sort is a journaled move (it can be undone, and an undone move is
//! forgotten by the model). Nothing moves without a click.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use org_core::{ContentLoader, FileMeta, Template};
use org_fs::Fs;
use org_journal::{Journal, NewEntry, OpKind, Status};
use org_engine::versions::{old_versions, Listed, Versioned};
use org_learn::{features, norm_dest, rule_hints, value_of, Input, Kind, Memory, Model, Sample};
use org_paths::DataFiles;
use org_portable::json::{self, Value};
use org_store::Store;
use org_sysfs::SysFs;
use tauri::State;

use crate::{int, now_ts, obj, read_settings, s, write_settings, SearchState};

/// Journal entries of sorts made on this page use this "rule".
pub const SORT_RULE: u64 = u64::MAX - 1;
/// Files listed at most (the newest first).
const MAX_FILES: usize = 300;
/// How long the list may spend reading the text of files; the rest get suggestions without it.
const TEXT_BUDGET: Duration = Duration::from_secs(3);
/// Larger files are not read for text.
const MAX_TEXT_SIZE: u64 = 30 * 1024 * 1024;
/// A file changed in the last minute is still arriving (or a rule is about to take it).
const QUIET_SECS: i64 = 60;
const LEARN_FILE: &str = "learn.json";
const FOLDERS_KEY: &str = "sort_folders";

pub fn rule_name(en: bool) -> &'static str {
    if en { "To sort (manual)" } else { "De sortat (manual)" }
}

fn learn_path(files: &DataFiles) -> PathBuf {
    files.dir.join(LEARN_FILE)
}

fn read_memory(files: &DataFiles) -> Memory {
    fs::read_to_string(learn_path(files)).map(|t| Memory::from_json(&t)).unwrap_or_default()
}

fn write_memory(files: &DataFiles, m: &Memory) -> Result<(), String> {
    fs::create_dir_all(&files.dir).map_err(|e| e.to_string())?;
    let path = learn_path(files);
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, m.to_json()).map_err(|e| e.to_string())?;
    fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

/// The sorting folders from the settings; Downloads (`fallback`) until the user chooses.
fn sort_folders(files: &DataFiles, fallback: &str) -> Vec<PathBuf> {
    match read_settings(files).into_iter().find(|(k, _)| k == FOLDERS_KEY) {
        Some((_, Value::Arr(a))) => a
            .into_iter()
            .filter_map(|v| match v {
                Value::Str(p) if !p.trim().is_empty() => Some(PathBuf::from(p.trim())),
                _ => None,
            })
            .collect(),
        _ if !fallback.trim().is_empty() => vec![PathBuf::from(fallback.trim())],
        _ => Vec::new(),
    }
}

#[tauri::command]
pub fn set_sort_folders(paths: Vec<String>, files: State<'_, DataFiles>) -> Result<(), String> {
    let mut seen: Vec<String> = Vec::new();
    for p in paths {
        let p = p.trim().to_string();
        if !p.is_empty() && !seen.iter().any(|x| norm_dest(x) == norm_dest(&p)) {
            seen.push(p);
        }
    }
    write_settings(&files, FOLDERS_KEY, Some(Value::Arr(seen.into_iter().map(Value::Str).collect())))
}

/// The samples whose move still stands (an undone sort teaches nothing).
fn live<'m>(mem: &'m Memory, store: Option<&Store>) -> Vec<&'m Sample> {
    mem.samples
        .iter()
        .filter(|x| !store.is_some_and(|st| st.get(x.id).is_some_and(|e| e.status == Status::Undone)))
        .collect()
}

/// System and partial files that are never worth sorting.
fn skip_name(name: &str) -> bool {
    let n = name.to_lowercase();
    n.starts_with("~$") || n.starts_with('.') || matches!(n.as_str(), "desktop.ini" | "thumbs.db")
}

/// The features of a file; its text only if `read_text`.
fn file_features(fs: &SysFs, path: &Path, size: u64, modified: i64, read_text: bool) -> Vec<String> {
    let stem = path.file_stem().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = path.extension().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default();
    let source = fs.source_url(path);
    let text = if read_text && size <= MAX_TEXT_SIZE {
        let cache = org_engine::TextCache::default();
        let dir = path.parent().unwrap_or(path);
        let meta = FileMeta::new(path, dir, size, modified, modified);
        org_engine::FsContent::new(fs, &cache).load(&meta)
    } else {
        None
    };
    features(&Input { stem: &stem, ext: &ext, source: source.as_deref(), text: text.as_deref(), size })
}

fn why_json(w: &Option<org_learn::Why>) -> Value {
    match w {
        Some(w) => obj(vec![
            ("kind", s(kind_name(Kind::of(&w.token)))),
            ("value", s(value_of(&w.token))),
            ("k", int(w.k)),
            ("m", int(w.m)),
        ]),
        None => Value::Null,
    }
}

fn kind_name(k: Option<Kind>) -> &'static str {
    match k {
        Some(Kind::Ext) => "ext",
        Some(Kind::Name) => "name",
        Some(Kind::Site) => "site",
        Some(Kind::Text) => "text",
        Some(Kind::Size) | None => "size",
    }
}

/// Does a rule already do what the hint proposes (same folder, same clue)?
fn covered(rules: &[org_core::Rule], token: &str, dest: &str) -> bool {
    fn has_value(c: &org_core::Condition, v: &str) -> bool {
        match c {
            org_core::Condition::All(x) | org_core::Condition::Any(x) => x.iter().any(|c| has_value(c, v)),
            org_core::Condition::Text { value, .. } => value.trim_start_matches('.').to_lowercase() == v,
            _ => false,
        }
    }
    let v = value_of(token);
    rules.iter().any(|r| {
        has_value(&r.condition, v)
            && r.actions.iter().any(|a| match a {
                org_core::Action::Move { dest: d, .. } | org_core::Action::Copy { dest: d, .. } => {
                    norm_dest(&Template::to_source(d)) == norm_dest(dest)
                }
                _ => false,
            })
    })
}

/// The files waiting to be sorted, with up to three folders each, and one rule worth
/// proposing. `fallback` is the Downloads folder (used until the user picks folders); `limit`
/// lists fewer files (the Home page shows three).
#[tauri::command]
pub async fn unsorted(fallback: String, limit: Option<usize>, files: State<'_, DataFiles>) -> Result<String, String> {
    let folders = sort_folders(&files, &fallback);
    let fs = SysFs;
    let mem = read_memory(&files);
    let store = Store::open(&files.db).ok();
    let samples = live(&mem, store.as_ref());
    let model = Model::train(samples.iter().copied());
    let now = now_ts();

    let mut found: Vec<(PathBuf, u64, i64)> = Vec::new();
    // When each file arrived (the later of created and modified), for telling downloads apart.
    let mut arrived: HashMap<PathBuf, i64> = HashMap::new();
    let mut missing = Vec::new();
    for dir in &folders {
        let Ok(list) = fs.list_dir(dir) else {
            missing.push(s(&dir.to_string_lossy()));
            continue;
        };
        for e in list {
            if e.is_dir || org_engine::is_temp_download(&e.path) {
                continue;
            }
            let name = e.path.file_name().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default();
            if skip_name(&name) {
                continue;
            }
            let Some((st, created)) = e.stat.or_else(|| fs.stat_full(&e.path).ok()) else { continue };
            if st.modified > now - QUIET_SECS || mem.is_ignored(&e.path.to_string_lossy(), st.size, st.modified) {
                continue;
            }
            arrived.insert(e.path.clone(), created.max(st.modified));
            found.push((e.path, st.size, st.modified));
        }
    }
    found.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    let total = found.len();
    let versions = version_groups(&fs, &found, &arrived);
    found.truncate(limit.unwrap_or(MAX_FILES).min(MAX_FILES));

    let mut is_dir: HashMap<String, bool> = HashMap::new();
    let mut dir_ok = |d: &str| *is_dir.entry(norm_dest(d)).or_insert_with(|| Path::new(d).is_dir());
    let started = Instant::now();
    let mut list = Vec::new();
    for (path, size, modified) in &found {
        let read_text = !model.is_empty() && started.elapsed() < TEXT_BUDGET;
        let tokens = if model.is_empty() { Vec::new() } else { file_features(&fs, path, *size, *modified, read_text) };
        let here = path.parent().map(|p| norm_dest(&p.to_string_lossy())).unwrap_or_default();
        let mut usable: HashMap<String, bool> = HashMap::new();
        for (d, _) in model.folders() {
            let ok = norm_dest(&d) != here && dir_ok(&d);
            usable.insert(norm_dest(&d), ok);
        }
        let sugg = model.suggest(&tokens, 3, &|d: &str| usable.get(&norm_dest(d)).copied().unwrap_or(false));
        let site = fs.source_url(path).and_then(|u| u.lines().find_map(org_fs::site_of));
        list.push(obj(vec![
            ("path", s(&path.to_string_lossy())),
            ("name", s(&path.file_name().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default())),
            ("dir", s(&path.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default())),
            ("size", int(*size)),
            ("modified", int(*modified)),
            ("site", site.map_or(Value::Null, |x| s(&x))),
            (
                "suggest",
                Value::Arr(
                    sugg.iter()
                        .map(|x| obj(vec![("dest", s(&x.dest)), ("percent", int(x.percent)), ("why", why_json(&x.why))]))
                        .collect(),
                ),
            ),
        ]));
    }

    // One rule at a time, for a folder that exists and that no rule fills that way already.
    let rules = fs::read_to_string(&files.rules)
        .ok()
        .and_then(|t| org_portable::import(&t).ok())
        .map(|b| b.rules)
        .unwrap_or_default();
    let hint = rule_hints(&mem, &samples)
        .into_iter()
        .find(|h| dir_ok(&h.dest) && !covered(&rules, &h.token, &h.dest))
        .map_or(Value::Null, |h| {
            obj(vec![
                ("token", s(&h.token)),
                ("kind", s(kind_name(Kind::of(&h.token)))),
                ("value", s(value_of(&h.token))),
                ("dest", s(&h.dest)),
                ("k", int(h.k)),
                ("m", int(h.m)),
                ("folders", Value::Arr(h.folders.iter().map(|f| s(f)).collect())),
            ])
        });
    let known: Vec<Value> = model.folders().into_iter().filter(|(d, _)| dir_ok(d)).take(8).map(|(d, _)| s(&d)).collect();

    Ok(json::to_string_pretty(&obj(vec![
        ("folders", Value::Arr(folders.iter().map(|f| s(&f.to_string_lossy())).collect())),
        ("missing", Value::Arr(missing)),
        ("files", Value::Arr(list)),
        ("total", int(total)),
        ("learned", int(samples.len())),
        ("known", Value::Arr(known)),
        ("hint", hint),
        ("versions", versions),
    ])))
}

/// Older versions of the same installer among the waiting files (all of them, not only the
/// listed ones). Copies of the newest version count only if their content is the same.
fn version_groups(fs: &SysFs, found: &[(PathBuf, u64, i64)], arrived: &HashMap<PathBuf, i64>) -> Value {
    let listed: Vec<Listed> = found
        .iter()
        .filter(|(p, ..)| {
            let ext = p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
            org_engine::versions::VERSIONED_EXTENSIONS.contains(&ext.as_str())
        })
        .map(|(p, size, modified)| Listed {
            path: p.clone(),
            size: *size,
            // A browser may give a download the server's date; the creation date is when it
            // arrived here. The later of the two is the download's date.
            modified: arrived.get(p).copied().unwrap_or(*modified).max(*modified),
            site: fs.source_url(p).and_then(|u| u.lines().find_map(org_fs::site_of)),
        })
        .collect();
    let file = |v: &Versioned, copy: bool| {
        obj(vec![
            ("path", s(&v.path.to_string_lossy())),
            ("name", s(&v.path.file_name().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default())),
            ("version", s(&v.version)),
            ("size", int(v.size)),
            ("modified", int(v.modified)),
            // An identical copy (otherwise an older download of the same name, by date).
            ("copy", Value::Bool(copy)),
        ])
    };
    let mut out = Vec::new();
    for g in old_versions(&listed) {
        let same = |c: &Versioned| c.size == g.keep.size && fs.same_content(&g.keep.path, &c.path).unwrap_or(false);
        let remove: Vec<Value> = g.copies.iter().map(|c| file(c, same(c))).chain(g.old.iter().map(|o| file(o, false))).collect();
        out.push(obj(vec![("name", s(&g.name)), ("keep", file(&g.keep, false)), ("old", Value::Arr(remove))]));
    }
    Value::Arr(out)
}

/// Sends older versions to the Recycle Bin. `text`: `[{"keep": path, "remove": [paths]}]`.
/// Nothing is removed if the kept file is gone (the newest version always stays). Journaled,
/// so each file can be restored.
#[tauri::command]
pub async fn trash_old_versions(text: String, files: State<'_, DataFiles>, search: State<'_, SearchState>) -> Result<String, String> {
    let v = json::parse(&text).map_err(|e| format!("{e:?}"))?;
    let Value::Arr(items) = v else { return Err("bad request".into()) };
    let path_of = |o: &[(String, Value)], k: &str| {
        o.iter().find_map(|(x, v)| match (x == k, v) {
            (true, Value::Str(p)) => Some(PathBuf::from(p)),
            _ => None,
        })
    };
    let mut store = Store::open(&files.db).map_err(|e| e.to_string())?;
    let mut fs = SysFs;
    let run_id = store.next_run_id();
    let (mut done, mut freed, mut failed) = (0u64, 0u64, Vec::new());
    for it in items {
        let Value::Obj(o) = it else { continue };
        let Some(keep) = path_of(&o, "keep") else { continue };
        if fs.metadata(&keep).is_err() {
            continue;
        }
        let remove: Vec<PathBuf> = match o.iter().find(|(k, _)| k == "remove") {
            Some((_, Value::Arr(a))) => a.iter().filter_map(|x| if let Value::Str(p) = x { Some(PathBuf::from(p)) } else { None }).collect(),
            _ => Vec::new(),
        };
        for r in remove {
            if norm_dest(&r.to_string_lossy()) == norm_dest(&keep.to_string_lossy()) {
                continue;
            }
            let Ok(st) = fs.metadata(&r) else { continue };
            let id = store.begin(NewEntry {
                run_id,
                rule_id: SORT_RULE,
                ts: now_ts(),
                kind: OpKind::Trash,
                src: r.clone(),
                dst: Some(keep.clone()),
                size: st.size,
                mtime: st.modified,
            });
            match fs.trash(&r) {
                Ok(()) => {
                    store.finish(id, Status::Done);
                    done += 1;
                    freed += st.size;
                    search.touch([r.clone()]);
                }
                Err(e) => {
                    store.finish(id, Status::Failed(e.to_string()));
                    failed.push(s(&format!("{}: {e}", r.display())));
                }
            }
        }
    }
    Ok(json::to_string_pretty(&obj(vec![("done", int(done)), ("freed", int(freed)), ("failed", Value::Arr(failed))])))
}

/// Moves a file into `dest` (created if needed; a taken name gets `_2`), journals it and
/// learns from it.
#[tauri::command]
pub async fn sort_file(
    path: String,
    dest: String,
    files: State<'_, DataFiles>,
    search: State<'_, SearchState>,
) -> Result<String, String> {
    let src = PathBuf::from(&path);
    let dest_dir = PathBuf::from(dest.trim());
    if dest.trim().is_empty() || !dest_dir.is_absolute() {
        return Err("bad_dest".into());
    }
    let mut fs = SysFs;
    let (st, _) = fs.stat_full(&src).map_err(|_| "gone".to_string())?;
    if src.parent().map(|p| norm_dest(&p.to_string_lossy())) == Some(norm_dest(&dest_dir.to_string_lossy())) {
        return Err("same_folder".into());
    }
    let Some(name) = src.file_name() else { return Err("gone".into()) };
    // Read before the move: the features are the file as it waited.
    let tokens = file_features(&fs, &src, st.size, st.modified, true);
    fs.create_dir_all(&dest_dir).map_err(|e| e.to_string())?;
    let target = org_fs::unique_path(&fs, &dest_dir.join(name));
    let mut store = Store::open(&files.db).map_err(|e| e.to_string())?;
    let run_id = store.next_run_id();
    let id = store.begin(NewEntry {
        run_id,
        rule_id: SORT_RULE,
        ts: now_ts(),
        kind: OpKind::Move,
        src: src.clone(),
        dst: Some(target.clone()),
        size: st.size,
        mtime: st.modified,
    });
    if let Err(e) = org_fs::move_file(&mut fs, &src, &target) {
        store.finish(id, Status::Failed(e.to_string()));
        return Err(e.to_string());
    }
    store.finish(id, Status::Done);
    search.touch([src.clone(), target.clone()]);
    let mut mem = read_memory(&files);
    mem.add(Sample {
        id,
        ts: now_ts(),
        dest: dest_dir.to_string_lossy().into_owned(),
        from: src.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
        tokens,
    });
    // The move happened; a memory that cannot be written only means one sample less.
    let _ = write_memory(&files, &mem);
    Ok(json::to_string_pretty(&obj(vec![("id", int(id)), ("dst", s(&target.to_string_lossy()))])))
}

/// "Leave it here": the file is not listed again until it changes.
#[tauri::command]
pub fn ignore_file(path: String, files: State<'_, DataFiles>) -> Result<(), String> {
    let st = SysFs.metadata(Path::new(&path)).map_err(|_| "gone".to_string())?;
    let mut mem = read_memory(&files);
    mem.ignore(&path, st.size, st.modified);
    write_memory(&files, &mem)
}

/// The proposed rule was turned down (or made): it is not proposed again.
#[tauri::command]
pub fn dismiss_hint(token: String, dest: String, files: State<'_, DataFiles>) -> Result<(), String> {
    let mut mem = read_memory(&files);
    mem.dismiss(&token, &dest);
    write_memory(&files, &mem)
}

/// Forgets everything learned; files left in place stay ignored.
#[tauri::command]
pub fn forget_learning(files: State<'_, DataFiles>) -> Result<(), String> {
    let mut mem = read_memory(&files);
    mem.forget();
    write_memory(&files, &mem)
}
