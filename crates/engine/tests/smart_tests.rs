use std::collections::HashMap;
use std::path::{Path, PathBuf};

use org_core::timefmt::Lang;
use org_core::*;
use org_engine::smart::*;
use org_engine::{FsContent, TextCache};
use org_fs::MemFs;

fn p(s: &str) -> PathBuf {
    PathBuf::from(s)
}

fn folder(path: &str, recursive: bool) -> WatchedFolder {
    WatchedFolder { path: p(path), recursive }
}

fn names(s: &Scan) -> Vec<String> {
    let mut v: Vec<String> = s.files.iter().map(|f| f.path.to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

fn downloads() -> MemFs {
    let mut fs = MemFs::new();
    for f in ["/dl/a.pdf", "/dl/desktop.ini", "/dl/b.crdownload", "/dl/new/c.txt", "/dl/new/deep/d.txt", "/dl/.git/x",
        "/dl/Sorted/e.pdf", "/dl/app/app.exe", "/dl/app/lib.dll", "/dl/app/data/f.txt", "/desk/g.txt"]
    {
        fs.add_file(f, 10, 1);
    }
    fs
}

#[test]
fn subfolders_only_when_asked() {
    let fs = downloads();
    let none = |_: &Path| false;
    assert_eq!(names(&scan(&fs, &[folder("/dl", false)], &none, &|_| true)), ["/dl/a.pdf"]);
    let sorted = |d: &Path| d == Path::new("/dl/Sorted");
    let s = scan(&fs, &[folder("/dl", true), folder("/desk", false)], &sorted, &|_| true);
    // Not: the sorted folder, the unpacked program (with its subfolders), hidden folders.
    assert_eq!(names(&s), ["/desk/g.txt", "/dl/a.pdf", "/dl/new/c.txt", "/dl/new/deep/d.txt"]);
    assert_eq!(s.files.iter().find(|f| f.path == p("/desk/g.txt")).unwrap().source, 1);
}

#[test]
fn a_listed_subfolder_keeps_its_own_setting_and_missing_ones_are_told() {
    let fs = downloads();
    let none = |_: &Path| false;
    let s = scan(&fs, &[folder("/dl", true), folder("/dl/new", false), folder("/gone", true)], &none, &|_| true);
    let c = s.files.iter().find(|f| f.path == p("/dl/new/c.txt")).unwrap();
    assert_eq!(c.source, 1);
    assert!(!names(&s).contains(&"/dl/new/deep/d.txt".to_string()));
    assert_eq!(s.missing, [2]);
    assert!(!s.capped);
    assert!(scan(&fs, &[folder("/dl", true)], &none, &|n| n < 1).capped);
}

fn rule(name: &str, ext: &str, dest: &str) -> Rule {
    Rule {
        id: 1,
        name: name.into(),
        enabled: true,
        hidden: false,
        folders: vec![folder("/dl", false)],
        condition: Condition::All(vec![Condition::Text { field: TextField::Extension, op: TextOp::Is, value: ext.into() }]),
        actions: vec![Action::Move {
            dest: Template::parse(dest).unwrap(),
            conflict: Conflict::Rename,
            keep_structure: false,
            remove_empty: false,
        }],
        continue_after_move: false,
        simulate: false,
    }
}

fn judge(rules: &[Rule], file: &str, done: bool) -> Verdict {
    let mut fs = MemFs::new();
    fs.add_file(file, 10, 1);
    let d = HashMap::new();
    let cache = TextCache::default();
    let content = FsContent::new(&fs, &cache);
    let j = Judge {
        fs: &fs,
        rules,
        dicts: &d,
        content: &content,
        ctx: &EvalCtx { now: 100, vars: Some(&d) },
        rctx: &RenderCtx::new(100, Tz::Fixed(0), Lang::En, &d),
        done: &|_, _| done,
    };
    j.verdict(&Waiting { path: p(file), size: 10, modified: 1, created: 1, source: 0 }, true)
}

#[test]
fn an_active_rule_takes_its_files() {
    let r = [rule("Docs", "pdf", "/docs")];
    assert_eq!(judge(&r, "/dl/a.pdf", false), Verdict::Handled(0));
    assert_eq!(judge(&r, "/dl/a.txt", false), Verdict::Free);
    // The rule does not look in subfolders: the file there is nobody's.
    assert_eq!(judge(&r, "/dl/new/a.pdf", false), Verdict::Free);
    // Restored by the user after the rule moved it: it waits here again.
    assert_eq!(judge(&r, "/dl/a.pdf", true), Verdict::Free);
}

#[test]
fn a_rule_that_is_off_or_simulating_suggests_its_folder() {
    let mut off = rule("Docs", "pdf", "/docs/{ext}");
    off.enabled = false;
    assert_eq!(judge(&[off.clone()], "/dl/a.pdf", false), Verdict::Suggested(0, p("/docs/pdf")));
    let mut sim = rule("Docs", "pdf", "/docs");
    sim.simulate = true;
    assert_eq!(judge(&[sim.clone()], "/dl/a.pdf", false), Verdict::Suggested(0, p("/docs")));
    // An active rule further down still takes the file.
    assert_eq!(judge(&[sim, rule("All", "pdf", "/all")], "/dl/a.pdf", false), Verdict::Handled(1));
}

#[test]
fn a_rule_that_only_copies_leaves_the_file_waiting() {
    let mut r = rule("Backup", "pdf", "/bak");
    r.actions = vec![Action::Copy {
        dest: Template::parse("/bak").unwrap(),
        conflict: Conflict::Overwrite,
        keep_structure: false,
        then_target: false,
    }];
    assert_eq!(judge(&[r], "/dl/a.pdf", false), Verdict::Free);
}

#[test]
fn fixed_part_of_destinations() {
    let f = |t: &str| fixed_dest(&Template::parse(t).unwrap());
    assert_eq!(f("D:\\Acte"), Some((p("D:\\Acte"), true)));
    assert_eq!(f("D:\\Acte\\{ext}"), Some((p("D:\\Acte"), false)));
    assert_eq!(f("{folder}\\x"), None);
    let r = [rule("a", "pdf", "/docs"), rule("b", "txt", "/docs"), rule("c", "jpg", "/img/{ext}")];
    assert_eq!(rule_dests(&r), [(p("/docs"), true), (p("/img"), false)]);
}
