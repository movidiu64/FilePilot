//! Older versions of downloaded installers: `rufus-3.14.exe` next to `rufus-3.17.exe`,
//! `7z1900-x64.exe` next to `7z2501-x64.exe`. Files whose names differ only in their numbers
//! form a group; the numbers that change inside the group are the version, compared as
//! numbers (3.10 is newer than 3.6). Architecture words (`x64`, `arm64`, `win32`…) are part
//! of the name, not of the version. Only the names are read here; the caller decides what to
//! do with the old files.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Extensions of installers and disk images; other files (photos, invoices with dates in
/// their names) are never treated as versions.
pub const VERSIONED_EXTENSIONS: &[&str] = &["exe", "msi", "msix", "msixbundle", "appx", "appxbundle", "apk", "iso"];

/// Words that contain digits but name an architecture or platform, not a version.
const ARCH: &[&str] = &["x86_64", "x86-64", "x64", "x86", "x32", "arm64", "aarch64", "amd64", "i386", "i686", "win64", "win32", "64bit", "32bit", "64-bit", "32-bit"];

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Text(String),
    Num(u64, std::ops::Range<usize>),
}

/// The name without a copy suffix (` (1)`, ` - Copy`).
fn base_name(stem: &str) -> &str {
    let s = stem.trim_end();
    let s = s.strip_suffix(" - Copy").or_else(|| s.strip_suffix(" - Copie")).unwrap_or(s);
    if let Some(open) = s.rfind(" (") {
        let inner = &s[open + 2..];
        if let Some(n) = inner.strip_suffix(')') {
            if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) {
                return &s[..open];
            }
        }
    }
    s
}

/// Text and number runs; architecture words stay text.
fn tokens(stem: &str) -> Option<Vec<Tok>> {
    let lower = stem.to_ascii_lowercase();
    let b = lower.as_bytes();
    let mut out: Vec<Tok> = Vec::new();
    let mut text = String::new();
    let mut i = 0;
    while i < b.len() {
        let at_word_start = i == 0 || !b[i - 1].is_ascii_alphabetic();
        if at_word_start {
            if let Some(a) = ARCH.iter().find(|a| lower[i..].starts_with(*a)) {
                let end = i + a.len();
                if end == b.len() || !b[end].is_ascii_alphanumeric() {
                    text.push_str(a);
                    i = end;
                    continue;
                }
            }
        }
        if b[i].is_ascii_digit() {
            let start = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            if !text.is_empty() {
                out.push(Tok::Text(std::mem::take(&mut text)));
            }
            let n: u64 = lower[start..i].parse().ok()?;
            out.push(Tok::Num(n, start..i));
        } else {
            // Keep whole characters (names can have diacritics).
            let ch = lower[i..].chars().next()?;
            text.push(ch);
            i += ch.len_utf8();
        }
    }
    if !text.is_empty() {
        out.push(Tok::Text(text));
    }
    Some(out)
}

fn template(toks: &[Tok]) -> String {
    toks.iter().map(|t| match t {
        Tok::Text(s) => s.as_str(),
        Tok::Num(..) => "#",
    })
    .collect()
}

fn nums(toks: &[Tok]) -> Vec<(u64, std::ops::Range<usize>)> {
    toks.iter()
        .filter_map(|t| match t {
            Tok::Num(n, r) => Some((*n, r.clone())),
            Tok::Text(_) => None,
        })
        .collect()
}

/// A file as listed: path, size, modified time, and the site it was downloaded from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub path: PathBuf,
    pub size: u64,
    pub modified: i64,
    pub site: Option<String>,
}

/// Names that many different programs use: copies of them are only the same program when
/// they came from the same site.
const GENERIC: &[&str] = &["setup", "install", "installer", "download", "update", "app", "program"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Versioned {
    pub path: PathBuf,
    pub size: u64,
    pub modified: i64,
    /// The version as written in the name (`3.14`, `1900`).
    pub version: String,
}

/// One program: the newest file to keep and the others.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionGroup {
    /// The name without the version (`rufus`, `7z`).
    pub name: String,
    pub keep: Versioned,
    /// Older versions, the newest first.
    pub old: Vec<Versioned>,
    /// Earlier downloads of the same name and version (`ChromeSetup (1).exe`,
    /// `rufus-3.17 (2).exe`), older by date: a name without a version number is downloaded
    /// again under the same name, with ` (1)`, ` (2)` added. The newest file is the one kept.
    pub copies: Vec<Versioned>,
}

/// The version part of a name: the numbers that change in the group, with the dots between
/// them (`3.17` in `rufus-3.17`).
fn version_span(stem: &str, n: &[(u64, std::ops::Range<usize>)], varying: &[usize]) -> (usize, usize) {
    let (Some(&first), Some(&last)) = (varying.first(), varying.last()) else { return (0, 0) };
    let mut a = first;
    while a > 0 && n[a - 1].1.end + 1 == n[a].1.start && stem.as_bytes()[n[a - 1].1.end] == b'.' {
        a -= 1;
    }
    let mut z = last;
    while z + 1 < n.len() && n[z].1.end + 1 == n[z + 1].1.start && stem.as_bytes()[n[z].1.end] == b'.' {
        z += 1;
    }
    (n[a].1.start, n[z].1.end)
}

/// Groups the files of one folder (or several: the folder is part of the group) and returns
/// the groups that have something besides the newest file.
pub fn old_versions(files: &[Listed]) -> Vec<VersionGroup> {
    struct Item<'a> {
        f: &'a Listed,
        stem: String,
        nums: Vec<(u64, std::ops::Range<usize>)>,
    }
    let mut groups: BTreeMap<(PathBuf, String), Vec<Item>> = BTreeMap::new();
    for f in files {
        let ext = f.path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        if !VERSIONED_EXTENSIONS.contains(&ext.as_str()) {
            continue;
        }
        let Some(stem) = f.path.file_stem().map(|s| s.to_string_lossy().into_owned()) else { continue };
        let base = base_name(&stem).to_string();
        let Some(toks) = tokens(&base) else { continue };
        let nums = nums(&toks);
        let tpl = template(&toks);
        // A name needs letters besides its numbers.
        if !tpl.chars().any(char::is_alphabetic) {
            continue;
        }
        let dir = f.path.parent().map(Path::to_path_buf).unwrap_or_default();
        groups.entry((dir, format!("{tpl}.{ext}"))).or_default().push(Item { f, stem: base, nums });
    }
    let mut out = Vec::new();
    for (_, mut items) in groups {
        if items.len() < 2 {
            continue;
        }
        let width = items[0].nums.len();
        let varying: Vec<usize> = (0..width).filter(|&i| items.iter().any(|x| x.nums[i].0 != items[0].nums[i].0)).collect();
        let key = |x: &Item| varying.iter().map(|&i| x.nums[i].0).collect::<Vec<u64>>();
        // Newest version first; for the same version the newest file, then the plain name.
        items.sort_by(|a, b| {
            key(b).cmp(&key(a)).then(b.f.modified.cmp(&a.f.modified)).then(a.f.path.as_os_str().len().cmp(&b.f.path.as_os_str().len()))
        });
        let ver = |x: &Item| {
            let (a, z) = version_span(&x.stem, &x.nums, &varying);
            x.stem[a..z].to_string()
        };
        let kept = &items[0];
        let top = key(kept);
        let display = if varying.is_empty() {
            // Only copies: the whole name is the product.
            kept.stem.clone()
        } else {
            let (a, _) = version_span(&kept.stem, &kept.nums, &varying);
            let name = kept.stem[..a].trim_end_matches(['-', '_', ' ', '.', 'v', 'V']).to_string();
            if name.is_empty() { kept.stem.clone() } else { name }
        };
        let v = |x: &Item| Versioned { path: x.f.path.clone(), size: x.f.size, modified: x.f.modified, version: ver(x) };
        // Another download of the same name: the same program if it came from the same site,
        // or, when a site is unknown, if the name is not one many programs use.
        let generic = GENERIC.contains(&kept.stem.to_lowercase().trim());
        let same_source = |x: &Item| match (&kept.f.site, &x.f.site) {
            (Some(a), Some(b)) => a == b,
            _ => !generic,
        };
        let mut g = VersionGroup { name: display, keep: v(kept), old: Vec::new(), copies: Vec::new() };
        for x in &items[1..] {
            if key(x) != top {
                g.old.push(v(x));
            } else if same_source(x) {
                g.copies.push(v(x));
            }
        }
        if !g.old.is_empty() || !g.copies.is_empty() {
            out.push(g);
        }
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    out
}
