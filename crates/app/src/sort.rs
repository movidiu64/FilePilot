//! The "Smart sort" page: the files waiting in the folders the rules watch (plus Downloads and
//! the folders the user adds) that no active rule takes. Each gets the folders the user is
//! likely to want: from a rule that is off or simulating ([`org_engine::smart`]) and from the
//! files sorted here before ([`org_learn`]). A sort is a journaled move (it can be undone, and
//! an undone move is forgotten by the model). Nothing moves without a click.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use org_core::{timefmt::Lang, ContentLoader, EvalCtx, FileMeta, RenderCtx, Rule, Template, Tz, WatchedFolder};
use org_fs::Fs;
use org_journal::{Journal, NewEntry, OpKind, Status};
use org_engine::smart::{clears, folder_key, rule_dests, scan, Judge, Verdict, Waiting};
use org_engine::versions::{old_versions, Listed, Versioned};
use org_learn::{features, norm_dest, rule_hints, value_of, Input, Kind, Memory, Model, Sample};
use org_paths::DataFiles;
use org_portable::json::{self, Value};
use org_store::Store;
use org_sysfs::SysFs;
use tauri::State;

use crate::{disk_rules, int, lang_en, locked, now_ts, obj, offset_at, read_settings, s, write_settings, Gate, SearchState};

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
/// Files looked at in all folders together, and how long listing them may take.
const MAX_SCAN: usize = 20_000;
const SCAN_BUDGET: Duration = Duration::from_secs(4);
/// Larger files are not compared byte by byte only to say "identical copy".
const MAX_COMPARE: u64 = 256 * 1024 * 1024;
const LEARN_FILE: &str = "learn.json";
const FOLDERS_KEY: &str = "smart_folders";

pub fn rule_name(en: bool) -> &'static str {
    if en { "Smart sort" } else { "Sortare smart" }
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

/// A folder of the page.
#[derive(Debug, Clone)]
struct Place {
    path: PathBuf,
    recursive: bool,
    /// Switched off: shown in the list, not looked at.
    on: bool,
    /// Added by the user (it can be removed; the others can only be switched off).
    own: bool,
    downloads: bool,
    /// The rules that watch it.
    rules: Vec<String>,
}

/// The folders of the page: those the active rules watch, Downloads and the user's own, with
/// the user's settings (on/off, subfolders) on top. Subfolders are off until asked for: a rule
/// may watch a whole archive, which is not waiting to be sorted.
fn places(files: &DataFiles, rules: &[Rule], downloads: &str) -> Vec<Place> {
    let mut out: Vec<Place> = Vec::new();
    let mut place = |path: &Path| -> usize {
        let key = folder_key(path);
        if let Some(i) = out.iter().position(|p| folder_key(&p.path) == key) {
            return i;
        }
        out.push(Place { path: path.to_path_buf(), recursive: false, on: true, own: false, downloads: false, rules: Vec::new() });
        out.len() - 1
    };
    let mut marks: Vec<(usize, Option<String>)> = Vec::new();
    if !downloads.trim().is_empty() {
        marks.push((place(Path::new(downloads.trim())), None));
    }
    for r in rules.iter().filter(|r| r.enabled) {
        for w in &r.folders {
            marks.push((place(&w.path), Some(r.name.clone())));
        }
    }
    // Off until the user says otherwise: a folder rules put files in (what is there is sorted
    // already) and one only watched for copies or commands (a backup of the documents).
    let active = || rules.iter().filter(|r| r.enabled);
    let dests: Vec<String> = rule_dests(active()).iter().map(|(d, _)| folder_key(d)).collect();
    let emptied: Vec<String> = active().filter(|r| clears(r)).flat_map(|r| r.folders.iter().map(|w| folder_key(&w.path))).collect();
    for p in &mut out {
        let key = folder_key(&p.path);
        p.on = key == folder_key(Path::new(downloads.trim())) || (emptied.contains(&key) && !dests.contains(&key));
    }
    let saved = match read_settings(files).into_iter().find(|(k, _)| k == FOLDERS_KEY) {
        Some((_, Value::Arr(a))) => a,
        _ => Vec::new(),
    };
    for v in saved {
        let Value::Obj(o) = v else { continue };
        let flag = |k: &str| o.iter().any(|(x, v)| x == k && matches!(v, Value::Bool(true)));
        let Some(path) = o.iter().find_map(|(k, v)| match v {
            Value::Str(p) if k == "path" && !p.trim().is_empty() => Some(PathBuf::from(p.trim())),
            _ => None,
        }) else {
            continue;
        };
        let at = out.iter().position(|p| folder_key(&p.path) == folder_key(&path));
        match at {
            Some(i) => {
                out[i].on = flag("on");
                out[i].recursive = flag("recursive");
            }
            None if flag("own") => out.push(Place {
                path,
                recursive: flag("recursive"),
                on: flag("on"),
                own: true,
                downloads: false,
                rules: Vec::new(),
            }),
            // A folder of a rule that no longer watches it.
            None => {}
        }
    }
    for (i, rule) in marks {
        match rule {
            None => out[i].downloads = true,
            Some(name) if !out[i].rules.contains(&name) => out[i].rules.push(name),
            Some(_) => {}
        }
    }
    out
}

/// Saves the folders as the page shows them: `[{"path", "recursive", "on", "own"}]`.
#[tauri::command]
pub fn set_smart_folders(text: String, files: State<'_, DataFiles>) -> Result<(), String> {
    match json::parse(&text) {
        Ok(v @ Value::Arr(_)) => write_settings(&files, FOLDERS_KEY, Some(v)),
        _ => Err("bad request".into()),
    }
}

/// The samples whose move still stands (an undone sort teaches nothing).
fn live<'m>(mem: &'m Memory, store: Option<&Store>) -> Vec<&'m Sample> {
    mem.samples
        .iter()
        .filter(|x| !store.is_some_and(|st| st.get(x.id).is_some_and(|e| e.status == Status::Undone)))
        .collect()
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
fn covered(rules: &[Rule], token: &str, dest: &str) -> bool {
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

/// Folders where FilePilot has already put files, by hand or by rules: with "subfolders" on,
/// what is inside them is sorted, not waiting.
fn sorted_places(rules: &[Rule], store: Option<&Store>, samples: &[&Sample]) -> HashSet<String> {
    let mut out: HashSet<String> = rule_dests(rules).iter().map(|(d, _)| folder_key(d)).collect();
    out.extend(samples.iter().map(|x| norm_dest(&x.dest)));
    for e in store.map(|st| st.entries_after(0)).unwrap_or_default() {
        if e.status == Status::Done && matches!(e.kind, OpKind::Move | OpKind::Copy | OpKind::Extract) {
            if let Some(d) = &e.dst {
                out.insert(folder_key(if e.kind == OpKind::Extract { d } else { d.parent().unwrap_or(d) }));
            }
        }
    }
    out
}

/// The waiting files, with up to three folders each, the folders they are in, and one rule
/// worth proposing. `downloads` is the Downloads folder; `limit` lists fewer files (the Home
/// page shows three).
#[tauri::command]
pub async fn unsorted(
    downloads: String,
    limit: Option<usize>,
    files: State<'_, DataFiles>,
    gate: State<'_, Gate>,
) -> Result<String, String> {
    let brief = limit.is_some();
    let bundle = disk_rules(&files).unwrap_or_default();
    let hide = locked(&files, &gate);
    // While hidden rules are locked, nothing here may tell they exist: their folders and
    // suggestions are left out (the files they take are still theirs).
    let open: Vec<Rule> = bundle.rules.iter().filter(|r| !hide || !r.hidden).cloned().collect();
    let rules: Vec<Rule> = bundle.rules.into_iter().filter(|r| !hide || !r.hidden || (r.enabled && !r.simulate)).collect();
    let dicts: HashMap<String, org_core::Dictionary> = bundle.dictionaries.into_iter().collect();
    let places = places(&files, &open, &downloads);
    let watched: Vec<(usize, WatchedFolder)> = places
        .iter()
        .enumerate()
        .filter(|(_, p)| p.on)
        .map(|(i, p)| (i, WatchedFolder { path: p.path.clone(), recursive: p.recursive }))
        .collect();

    let fs = SysFs;
    let mem = read_memory(&files);
    let store = Store::open(&files.db).ok();
    let samples = live(&mem, store.as_ref());
    let model = Model::train(samples.iter().copied());
    let now = now_ts();

    // 1. What waits in the folders.
    let sorted = if places.iter().any(|p| p.on && p.recursive) {
        sorted_places(&open, store.as_ref(), &samples)
    } else {
        HashSet::new()
    };
    let started = Instant::now();
    let list: Vec<WatchedFolder> = watched.iter().map(|(_, w)| w.clone()).collect();
    let found = scan(&fs, &list, &|d| sorted.contains(&folder_key(d)), &|n| n < MAX_SCAN && started.elapsed() < SCAN_BUDGET);
    let missing: HashSet<usize> = found.missing.iter().map(|i| watched[*i].0).collect();
    let capped = found.capped;
    let mut waiting: Vec<Waiting> = found
        .files
        .into_iter()
        .filter(|f| f.modified <= now - QUIET_SECS)
        .map(|f| Waiting { source: watched[f.source].0, ..f })
        .collect();
    // Old versions are looked for among all the files: one a rule will take, or one the user
    // left here, may still be the newest or an old one.
    let left_here = |f: &Waiting| mem.is_ignored(&f.path.to_string_lossy(), f.size, f.modified);
    let versions = version_groups(&fs, &waiting, &left_here, !brief);
    waiting.retain(|f| !left_here(f));
    waiting.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.path.cmp(&b.path)));

    // 2. What the rules say about them.
    let budget = if brief { TEXT_BUDGET / 4 } else { TEXT_BUDGET };
    let processed: Vec<HashSet<PathBuf>> = rules
        .iter()
        .map(|r| store.as_ref().and_then(|st| st.processed_paths(r.id).ok()).unwrap_or_default().into_iter().collect())
        .collect();
    let cache = org_engine::TextCache::default();
    let content = org_engine::FsContent::new(&fs, &cache);
    let judge = Judge {
        fs: &fs,
        rules: &rules,
        dicts: &dicts,
        content: &content,
        ctx: &EvalCtx { now, vars: Some(&dicts) },
        rctx: &RenderCtx::new(now, Tz::At(offset_at), if lang_en(&files) { Lang::En } else { Lang::Ro }, &dicts),
        done: &|i, p| processed[i].contains(p),
    };
    let started = Instant::now();
    let mut handled: Vec<(String, u32)> = Vec::new();
    let mut advice: HashMap<PathBuf, (usize, PathBuf)> = HashMap::new();
    waiting.retain(|f| match judge.verdict(f, started.elapsed() < budget) {
        Verdict::Free => true,
        Verdict::Suggested(i, dest) => {
            advice.insert(f.path.clone(), (i, dest));
            true
        }
        Verdict::Handled(i) => {
            let r = &rules[i];
            if !(hide && r.hidden) {
                match handled.iter_mut().find(|(n, _)| *n == r.name) {
                    Some(h) => h.1 += 1,
                    None => handled.push((r.name.clone(), 1)),
                }
            }
            false
        }
    });
    let mut counts = vec![0u32; places.len()];
    for f in &waiting {
        counts[f.source] += 1;
    }
    let total = waiting.len();
    waiting.truncate(limit.unwrap_or(MAX_FILES).min(MAX_FILES));

    // 3. Where they could go.
    let mut is_dir: HashMap<String, bool> = HashMap::new();
    let mut dir_ok = |d: &str| *is_dir.entry(norm_dest(d)).or_insert_with(|| Path::new(d).is_dir());
    let started = Instant::now();
    let mut list = Vec::new();
    for f in &waiting {
        let path = &f.path;
        let read_text = !model.is_empty() && started.elapsed() < budget;
        let tokens = if model.is_empty() { Vec::new() } else { file_features(&fs, path, f.size, f.modified, read_text) };
        let here = path.parent().map(folder_key).unwrap_or_default();
        let mut usable: HashMap<String, bool> = HashMap::new();
        for (d, _) in model.folders() {
            let ok = norm_dest(&d) != here && dir_ok(&d);
            usable.insert(norm_dest(&d), ok);
        }
        let learned = model.suggest(&tokens, 3, &|d: &str| usable.get(&norm_dest(d)).copied().unwrap_or(false));
        // The rule's folder first; the same folder learned from the user only confirms it.
        let mut suggest = Vec::new();
        let by_rule = advice.get(path).map(|(i, d)| (&rules[*i], d));
        if let Some((r, d)) = by_rule {
            let known = learned.iter().find(|x| norm_dest(&x.dest) == folder_key(d));
            suggest.push(obj(vec![
                ("dest", s(&d.to_string_lossy())),
                ("percent", known.map_or(Value::Null, |x| int(x.percent))),
                ("why", known.map_or(Value::Null, |x| why_json(&x.why))),
                ("rule", s(&r.name)),
                ("rule_off", Value::Bool(!r.enabled)),
            ]));
        }
        for x in learned.iter().filter(|x| by_rule.is_none_or(|(_, d)| norm_dest(&x.dest) != folder_key(d))).take(3 - suggest.len()) {
            suggest.push(obj(vec![("dest", s(&x.dest)), ("percent", int(x.percent)), ("why", why_json(&x.why))]));
        }
        let site = fs.source_url(path).and_then(|u| u.lines().find_map(org_fs::site_of));
        list.push(obj(vec![
            ("path", s(&path.to_string_lossy())),
            ("name", s(&path.file_name().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default())),
            ("dir", s(&path.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default())),
            ("folder", int(f.source as u64)),
            ("size", int(f.size)),
            ("modified", int(f.modified)),
            ("site", site.map_or(Value::Null, |x| s(&x))),
            ("suggest", Value::Arr(suggest)),
        ]));
    }

    // 4. One rule at a time, for a folder that exists and that no rule fills that way already.
    let hint = rule_hints(&mem, &samples)
        .into_iter()
        .find(|h| dir_ok(&h.dest) && !covered(&open, &h.token, &h.dest))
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
    let known: Vec<String> = model.folders().into_iter().map(|(d, _)| d).filter(|d| dir_ok(d)).take(8).collect();
    let by_rules: Vec<String> = rule_dests(&open)
        .into_iter()
        .filter(|(_, exact)| *exact)
        .map(|(d, _)| d.to_string_lossy().into_owned())
        .filter(|d| dir_ok(d) && !known.iter().any(|k| norm_dest(k) == norm_dest(d)))
        .take(10)
        .collect();

    Ok(json::to_string_pretty(&obj(vec![
        (
            "folders",
            Value::Arr(
                places
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        obj(vec![
                            ("path", s(&p.path.to_string_lossy())),
                            ("recursive", Value::Bool(p.recursive)),
                            ("on", Value::Bool(p.on)),
                            ("own", Value::Bool(p.own)),
                            ("downloads", Value::Bool(p.downloads)),
                            ("rules", Value::Arr(p.rules.iter().map(|r| s(r)).collect())),
                            ("missing", Value::Bool(missing.contains(&i))),
                            ("count", int(counts[i])),
                        ])
                    })
                    .collect(),
            ),
        ),
        ("files", Value::Arr(list)),
        ("total", int(total)),
        ("capped", Value::Bool(capped)),
        ("handled", Value::Arr(handled.iter().map(|(n, c)| obj(vec![("rule", s(n)), ("count", int(*c))])).collect())),
        ("learned", int(samples.len())),
        ("known", Value::Arr(known.iter().map(|d| s(d)).collect())),
        ("rule_dests", Value::Arr(by_rules.iter().map(|d| s(d)).collect())),
        ("hint", hint),
        ("versions", versions),
    ])))
}

/// Older versions of the same installer among the waiting files (all of them, not only the
/// listed ones). `left_here`: files the user chose to keep. `compare`: tell identical copies apart by reading them.
fn version_groups(fs: &SysFs, found: &[Waiting], left_here: &dyn Fn(&Waiting) -> bool, compare: bool) -> Value {
    let listed: Vec<Listed> = found
        .iter()
        .filter(|f| {
            let ext = f.path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
            org_engine::versions::VERSIONED_EXTENSIONS.contains(&ext.as_str())
        })
        .map(|f| Listed {
            path: f.path.clone(),
            size: f.size,
            // A browser may give a download the server's date; the creation date is when it
            // arrived here. The later of the two is the download's date.
            modified: f.created.max(f.modified),
            site: fs.source_url(&f.path).and_then(|u| u.lines().find_map(org_fs::site_of)),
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
        let same = |c: &Versioned| {
            compare && c.size == g.keep.size && c.size <= MAX_COMPARE && fs.same_content(&g.keep.path, &c.path).unwrap_or(false)
        };
        let stays = |v: &&Versioned| !found.iter().any(|f| f.path == v.path && left_here(f));
        let copies = g.copies.iter().filter(stays).map(|c| file(c, same(c)));
        let remove: Vec<Value> = copies.chain(g.old.iter().filter(stays).map(|o| file(o, false))).collect();
        if remove.is_empty() {
            continue;
        }
        let folder = found.iter().find(|f| f.path == g.keep.path).map_or(0, |f| f.source);
        out.push(obj(vec![
            ("name", s(&g.name)),
            ("folder", int(folder as u64)),
            ("keep", file(&g.keep, false)),
            ("old", Value::Arr(remove)),
        ]));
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
    Ok(json::to_string_pretty(&obj(vec![
        ("run", int(run_id)),
        ("done", int(done)),
        ("freed", int(freed)),
        ("failed", Value::Arr(failed)),
    ])))
}

/// Moves files into `dest` (created if needed; a taken name gets `_2`), journals them as one
/// run and learns from each. A file that cannot be moved is reported, the others still move.
#[tauri::command]
pub async fn sort_files(
    paths: Vec<String>,
    dest: String,
    files: State<'_, DataFiles>,
    search: State<'_, SearchState>,
) -> Result<String, String> {
    let dest_dir = PathBuf::from(dest.trim());
    if dest.trim().is_empty() || !dest_dir.is_absolute() {
        return Err("bad_dest".into());
    }
    let mut fs = SysFs;
    fs.create_dir_all(&dest_dir).map_err(|e| e.to_string())?;
    let mut store = Store::open(&files.db).map_err(|e| e.to_string())?;
    let run_id = store.next_run_id();
    let mut mem = read_memory(&files);
    let (mut done, mut failed) = (Vec::new(), Vec::new());
    for path in &paths {
        match move_one(&mut fs, &mut store, run_id, Path::new(path), &dest_dir) {
            Ok((sample, target)) => {
                search.touch([PathBuf::from(path), target]);
                mem.add(sample);
                done.push(s(path));
            }
            Err(e) => failed.push(obj(vec![("path", s(path)), ("error", s(&e))])),
        }
    }
    // The moves happened; a memory that cannot be written only means fewer samples.
    let _ = write_memory(&files, &mem);
    Ok(json::to_string_pretty(&obj(vec![("run", int(run_id)), ("done", Value::Arr(done)), ("failed", Value::Arr(failed))])))
}

fn move_one(fs: &mut SysFs, store: &mut Store, run_id: u64, src: &Path, dest_dir: &Path) -> Result<(Sample, PathBuf), String> {
    let (st, _) = fs.stat_full(src).map_err(|_| "gone".to_string())?;
    if src.parent().map(folder_key) == Some(folder_key(dest_dir)) {
        return Err("same_folder".into());
    }
    let Some(name) = src.file_name() else { return Err("gone".into()) };
    // Read before the move: the features are the file as it waited.
    let tokens = file_features(fs, src, st.size, st.modified, true);
    let target = org_fs::unique_path(fs, &dest_dir.join(name));
    let id = store.begin(NewEntry {
        run_id,
        rule_id: SORT_RULE,
        ts: now_ts(),
        kind: OpKind::Move,
        src: src.to_path_buf(),
        dst: Some(target.clone()),
        size: st.size,
        mtime: st.modified,
    });
    if let Err(e) = org_fs::move_file(fs, src, &target) {
        store.finish(id, Status::Failed(e.to_string()));
        return Err(e.to_string());
    }
    store.finish(id, Status::Done);
    let sample = Sample {
        id,
        ts: now_ts(),
        dest: dest_dir.to_string_lossy().into_owned(),
        from: src.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
        tokens,
    };
    Ok((sample, target))
}

/// "Leave it here": the files are not listed again until they change.
#[tauri::command]
pub fn ignore_files(paths: Vec<String>, files: State<'_, DataFiles>) -> Result<(), String> {
    let mut mem = read_memory(&files);
    for p in &paths {
        if let Ok(st) = SysFs.metadata(Path::new(p)) {
            mem.ignore(p, st.size, st.modified);
        }
    }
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
