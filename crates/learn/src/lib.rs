//! Learns where the user puts files. Every file sorted by hand on the "Smart sort" page becomes a
//! sample: a few features of the file (extension, words in its name, the site it was downloaded
//! from, words in its text, a size class) and the folder it went to. A small naive Bayes model
//! built from the samples suggests folders for the files still waiting, with the reason in
//! plain numbers ("9 of 10 files from enel.ro went here"). When the choices are consistent
//! enough, it proposes an ordinary rule the user can read, edit and simulate.
//!
//! Nothing here touches the disk or the network: the app gives the features and keeps the
//! samples (`learn.json`). The model is rebuilt from the samples in a few milliseconds, so
//! forgetting a sample (an undone move) is just leaving it out.

use std::collections::{BTreeMap, HashMap, HashSet};

use org_portable::json::{self, Value};

/// Samples kept; the oldest go first.
pub const MAX_SAMPLES: usize = 2000;
/// Files the user chose to leave where they are.
pub const MAX_IGNORED: usize = 2000;
/// A rule is proposed after this many files with the same feature went to the same folder…
pub const HINT_MIN: u32 = 4;
/// …and at least this share (in percent) of all files with that feature.
pub const HINT_SHARE: u32 = 90;
/// Suggestions below this confidence (percent) are not shown.
pub const MIN_PERCENT: u32 = 15;

/// How much of a file's text is read for words, and how many distinct words are kept.
pub const TEXT_CHARS: usize = 4000;
const TEXT_WORDS: usize = 40;
/// Smoothing of the counts (a feature never seen with a folder is unlikely, not impossible).
const ALPHA: f64 = 0.5;

/// What a feature describes; the token starts with its prefix (`e:pdf`, `h:enel.ro`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// `e:` the extension.
    Ext,
    /// `n:` a word in the file name.
    Name,
    /// `h:` the site the file was downloaded from (or the page that linked it).
    Site,
    /// `c:` a word in the file's text.
    Text,
    /// `s:` a size class (0: under 100 KB … 4: 100 MB and more).
    Size,
}

impl Kind {
    pub fn of(token: &str) -> Option<Kind> {
        Some(match token.get(..2)? {
            "e:" => Kind::Ext,
            "n:" => Kind::Name,
            "h:" => Kind::Site,
            "c:" => Kind::Text,
            "s:" => Kind::Size,
            _ => return None,
        })
    }

    /// How strongly a feature of this kind counts. The site is the best single clue; the text
    /// gives many words, each worth little.
    fn weight(self) -> f64 {
        match self {
            Kind::Site => 2.0,
            Kind::Ext | Kind::Name => 1.0,
            Kind::Size => 0.5,
            Kind::Text => 0.3,
        }
    }

    /// Which feature explains a choice best when two are equally telling.
    fn rank(self) -> u8 {
        match self {
            Kind::Site => 4,
            Kind::Name => 3,
            Kind::Ext => 2,
            Kind::Text => 1,
            Kind::Size => 0,
        }
    }

    /// Can a rule test it? (extension, name, download site)
    pub fn rule_ready(self) -> bool {
        matches!(self, Kind::Ext | Kind::Name | Kind::Site)
    }
}

/// The token without its prefix: `h:enel.ro` → `enel.ro`.
pub fn value_of(token: &str) -> &str {
    token.get(2..).unwrap_or("")
}

/// Lowercase, Romanian diacritics folded (`Factură` → `factura`).
pub fn fold(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'ă' | 'â' | 'á' | 'à' | 'ä' => 'a',
            'î' | 'í' => 'i',
            'ș' | 'ş' => 's',
            'ț' | 'ţ' => 't',
            'é' | 'è' | 'ë' => 'e',
            'ó' | 'ö' | 'ő' => 'o',
            'ú' | 'ü' | 'ű' => 'u',
            c => c,
        })
        .collect()
}

/// Words that say nothing about where a file belongs.
const STOP: &[&str] = &[
    "the", "of", "to", "on", "at", "and", "for", "with", "from", "this", "that", "are", "was", "you", "your", "have", "not", "all", "copy", "copie",
    "final", "new", "nou", "noua", "si", "de", "la", "din", "pe", "cu", "in", "un", "una", "o", "sau", "pt", "pentru",
    "este", "sunt", "care", "mai", "prin", "fost", "fi", "ale", "lui", "iar", "dar", "dupa", "catre", "page", "pagina",
    "www", "http", "https", "com",
];

/// The words of a text: letters only (digits split words and are dropped).
fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_alphabetic()).filter(|w| !w.is_empty())
}

/// What the app knows about a file.
#[derive(Debug, Clone, Copy, Default)]
pub struct Input<'a> {
    /// The name without the extension.
    pub stem: &'a str,
    pub ext: &'a str,
    /// Download addresses, one per line ([`org_fs::Fs::source_url`]).
    pub source: Option<&'a str>,
    /// The file's text, if it has any (only the start is used).
    pub text: Option<&'a str>,
    pub size: u64,
}

/// The features of a file, each once, in a stable order.
pub fn features(i: &Input) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |t: String| {
        if !out.contains(&t) {
            out.push(t);
        }
    };
    let ext = fold(i.ext.trim_start_matches('.'));
    if !ext.is_empty() {
        push(format!("e:{ext}"));
    }
    // Name words keep their diacritics: a proposed rule tests the name as written
    // ("factură" in the name), and conditions do not fold diacritics.
    let stem = i.stem.to_lowercase();
    for w in words(&stem) {
        if w.chars().count() >= 2 && !STOP.contains(&w) && !STOP.contains(&fold(w).as_str()) {
            push(format!("n:{w}"));
        }
    }
    for url in i.source.unwrap_or("").lines() {
        if let Some(site) = org_fs::site_of(url.trim()) {
            push(format!("h:{site}"));
        }
    }
    if let Some(text) = i.text {
        let start: String = text.chars().take(TEXT_CHARS).collect();
        let start = fold(&start);
        let mut n = 0;
        for w in words(&start) {
            let len = w.chars().count();
            if !(4..=24).contains(&len) || STOP.contains(&w) {
                continue;
            }
            let t = format!("c:{w}");
            if !out.contains(&t) {
                out.push(t);
                n += 1;
                if n >= TEXT_WORDS {
                    break;
                }
            }
        }
    }
    let class = match i.size {
        s if s < 100 * 1024 => 0,
        s if s < 1024 * 1024 => 1,
        s if s < 10 * 1024 * 1024 => 2,
        s if s < 100 * 1024 * 1024 => 3,
        _ => 4,
    };
    out.push(format!("s:{class}"));
    out
}

/// A file the user sorted: where it went and what it looked like.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sample {
    /// The journal entry of the move (an undone move is left out of the model).
    pub id: u64,
    pub ts: i64,
    /// The folder the file went to.
    pub dest: String,
    /// The folder it came from.
    pub from: String,
    pub tokens: Vec<String>,
}

/// A file left where it is: shown again only if it changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ignored {
    pub path: String,
    pub size: u64,
    pub modified: i64,
}

/// Everything learned, as kept in `learn.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Memory {
    pub samples: Vec<Sample>,
    /// Proposed rules the user turned down (or made): (token, folder).
    pub dismissed: Vec<(String, String)>,
    pub ignored: Vec<Ignored>,
}

fn same_dest(a: &str, b: &str) -> bool {
    norm_dest(a) == norm_dest(b)
}

/// A folder as a key: lowercase, without the trailing separator.
pub fn norm_dest(d: &str) -> String {
    d.trim_end_matches(['\\', '/']).to_lowercase()
}

impl Memory {
    pub fn add(&mut self, s: Sample) {
        self.samples.push(s);
        if self.samples.len() > MAX_SAMPLES {
            let extra = self.samples.len() - MAX_SAMPLES;
            self.samples.drain(..extra);
        }
    }

    pub fn ignore(&mut self, path: &str, size: u64, modified: i64) {
        self.ignored.retain(|x| !x.path.eq_ignore_ascii_case(path));
        self.ignored.push(Ignored { path: path.to_string(), size, modified });
        if self.ignored.len() > MAX_IGNORED {
            let extra = self.ignored.len() - MAX_IGNORED;
            self.ignored.drain(..extra);
        }
    }

    /// Left in place by the user, and unchanged since?
    pub fn is_ignored(&self, path: &str, size: u64, modified: i64) -> bool {
        self.ignored.iter().any(|x| x.size == size && x.modified == modified && x.path.to_lowercase() == path.to_lowercase())
    }

    pub fn dismiss(&mut self, token: &str, dest: &str) {
        if !self.is_dismissed(token, dest) {
            self.dismissed.push((token.to_string(), dest.to_string()));
        }
    }

    pub fn is_dismissed(&self, token: &str, dest: &str) -> bool {
        self.dismissed.iter().any(|(t, d)| t == token && same_dest(d, dest))
    }

    /// Forgets what was learned (the samples and the turned-down rules); ignored files stay.
    pub fn forget(&mut self) {
        self.samples.clear();
        self.dismissed.clear();
    }

    pub fn to_json(&self) -> String {
        let s = |x: &str| Value::Str(x.to_string());
        let obj = |v: Vec<(&str, Value)>| Value::Obj(v.into_iter().map(|(k, v)| (k.to_string(), v)).collect());
        let int = |n: i64| Value::Int(n);
        let samples = self
            .samples
            .iter()
            .map(|x| {
                obj(vec![
                    ("id", int(x.id.min(i64::MAX as u64) as i64)),
                    ("ts", int(x.ts)),
                    ("dest", s(&x.dest)),
                    ("from", s(&x.from)),
                    // One line per sample keeps the file small.
                    ("t", s(&x.tokens.join(" "))),
                ])
            })
            .collect();
        let dismissed = self.dismissed.iter().map(|(t, d)| Value::Arr(vec![s(t), s(d)])).collect();
        let ignored = self
            .ignored
            .iter()
            .map(|x| obj(vec![("path", s(&x.path)), ("size", int(x.size.min(i64::MAX as u64) as i64)), ("modified", int(x.modified))]))
            .collect();
        json::to_string_pretty(&obj(vec![
            ("version", int(1)),
            ("samples", Value::Arr(samples)),
            ("dismissed", Value::Arr(dismissed)),
            ("ignored", Value::Arr(ignored)),
        ]))
    }

    /// Reads `learn.json`; anything unreadable is skipped, a broken file gives an empty memory.
    pub fn from_json(text: &str) -> Memory {
        let Ok(Value::Obj(o)) = json::parse(text) else { return Memory::default() };
        let get = |o: &[(String, Value)], k: &str| o.iter().find(|(x, _)| x == k).map(|(_, v)| v.clone());
        let str_of = |o: &[(String, Value)], k: &str| match get(o, k) {
            Some(Value::Str(x)) => Some(x),
            _ => None,
        };
        let int_of = |o: &[(String, Value)], k: &str| match get(o, k) {
            Some(Value::Int(x)) => Some(x),
            _ => None,
        };
        let mut m = Memory::default();
        if let Some(Value::Arr(a)) = get(&o, "samples") {
            for v in a {
                let Value::Obj(x) = v else { continue };
                let (Some(id), Some(dest), Some(t)) = (int_of(&x, "id"), str_of(&x, "dest"), str_of(&x, "t")) else {
                    continue;
                };
                let tokens: Vec<String> = t.split(' ').filter(|w| Kind::of(w).is_some()).map(str::to_string).collect();
                if dest.is_empty() || tokens.is_empty() || id < 0 {
                    continue;
                }
                m.samples.push(Sample {
                    id: id as u64,
                    ts: int_of(&x, "ts").unwrap_or(0),
                    dest,
                    from: str_of(&x, "from").unwrap_or_default(),
                    tokens,
                });
            }
        }
        if let Some(Value::Arr(a)) = get(&o, "dismissed") {
            for v in a {
                if let Value::Arr(p) = v {
                    if let [Value::Str(t), Value::Str(d)] = p.as_slice() {
                        m.dismissed.push((t.clone(), d.clone()));
                    }
                }
            }
        }
        if let Some(Value::Arr(a)) = get(&o, "ignored") {
            for v in a {
                let Value::Obj(x) = v else { continue };
                if let (Some(path), Some(size), Some(modified)) = (str_of(&x, "path"), int_of(&x, "size"), int_of(&x, "modified")) {
                    m.ignored.push(Ignored { path, size: size.max(0) as u64, modified });
                }
            }
        }
        let keep = m.samples.len().saturating_sub(MAX_SAMPLES);
        m.samples.drain(..keep);
        m
    }
}

/// One destination folder and what the files that went there had.
#[derive(Debug, Clone)]
struct Class {
    dest: String,
    docs: u32,
    total: u32,
    counts: HashMap<String, u32>,
}

/// The model built from the samples.
#[derive(Debug, Clone, Default)]
pub struct Model {
    classes: Vec<Class>,
    /// In how many samples each feature appears (all folders together).
    seen: HashMap<String, u32>,
    samples: u32,
}

/// The best reason for a suggestion: `k` of the `m` sorted files with this feature went there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Why {
    pub token: String,
    pub k: u32,
    pub m: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    pub dest: String,
    /// How sure the model is, 0–100.
    pub percent: u32,
    pub why: Option<Why>,
}

impl Model {
    pub fn train<'a>(samples: impl IntoIterator<Item = &'a Sample>) -> Model {
        let mut m = Model::default();
        let mut index: HashMap<String, usize> = HashMap::new();
        for s in samples {
            let key = norm_dest(&s.dest);
            let i = *index.entry(key).or_insert_with(|| {
                m.classes.push(Class { dest: s.dest.clone(), docs: 0, total: 0, counts: HashMap::new() });
                m.classes.len() - 1
            });
            let c = &mut m.classes[i];
            // The newest spelling of the folder is the one shown.
            c.dest.clone_from(&s.dest);
            c.docs += 1;
            let uniq: HashSet<&String> = s.tokens.iter().collect();
            for t in uniq {
                *c.counts.entry(t.clone()).or_default() += 1;
                c.total += 1;
                *m.seen.entry(t.clone()).or_default() += 1;
            }
            m.samples += 1;
        }
        m
    }

    pub fn is_empty(&self) -> bool {
        self.classes.is_empty()
    }

    /// The folders learned so far, the most used first.
    pub fn folders(&self) -> Vec<(String, u32)> {
        let mut v: Vec<(String, u32)> = self.classes.iter().map(|c| (c.dest.clone(), c.docs)).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        v
    }

    /// Up to `max` folders for a file with these features, the most likely first. `usable`
    /// leaves out folders that cannot take the file (gone, or the folder it is in).
    ///
    /// Besides the learned folders there is a "somewhere else" choice: a file that looks like
    /// all sorted files together rather than like one folder goes there, and gets no suggestion.
    pub fn suggest(&self, tokens: &[String], max: usize, usable: &dyn Fn(&str) -> bool) -> Vec<Suggestion> {
        if self.classes.is_empty() || max == 0 {
            return Vec::new();
        }
        let toks: Vec<(&String, f64)> = {
            let mut seen = HashSet::new();
            tokens.iter().filter(|t| seen.insert(*t)).filter_map(|t| Kind::of(t).map(|k| (t, k.weight()))).collect()
        };
        let vocab = self.seen.len() as f64 + 1.0;
        let n = f64::from(self.samples);
        let classes = self.classes.len() as f64 + 1.0;
        let score = |docs: f64, total: f64, count: &dyn Fn(&str) -> f64| {
            let mut s = ((docs + 1.0) / (n + classes)).ln();
            for (t, w) in &toks {
                s += w * ((count(t) + ALPHA) / (total + ALPHA * vocab)).ln();
            }
            s
        };
        let mut scored: Vec<(usize, f64)> = self
            .classes
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let counts = &c.counts;
                (i, score(f64::from(c.docs), f64::from(c.total), &|t| f64::from(counts.get(t).copied().unwrap_or(0))))
            })
            .collect();
        // "Somewhere else" has the features of all sorted files together, with the weight of
        // one file: it wins when the file looks like the general mix and not like one folder.
        let all_total: f64 = self.classes.iter().map(|c| f64::from(c.total)).sum();
        let seen = &self.seen;
        let elsewhere = score(0.0, all_total, &|t| f64::from(seen.get(t).copied().unwrap_or(0)));
        let top = scored.iter().map(|x| x.1).fold(elsewhere, f64::max);
        let sum: f64 = scored.iter().map(|x| (x.1 - top).exp()).sum::<f64>() + (elsewhere - top).exp();
        scored.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut out = Vec::new();
        for (i, s) in scored {
            let c = &self.classes[i];
            let percent = (((s - top).exp() / sum) * 100.0).round() as u32;
            // Only folders the file has something in common with (more than its size).
            let evidence = toks.iter().any(|(t, _)| Kind::of(t) != Some(Kind::Size) && c.counts.contains_key(*t));
            if percent < MIN_PERCENT || !evidence || !usable(&c.dest) {
                continue;
            }
            out.push(Suggestion { dest: c.dest.clone(), percent, why: self.why(c, &toks) });
            if out.len() >= max {
                break;
            }
        }
        out
    }

    fn why(&self, c: &Class, toks: &[(&String, f64)]) -> Option<Why> {
        let mut best: Option<(Why, Kind)> = None;
        for (t, _) in toks {
            let Some(kind) = Kind::of(t) else { continue };
            if kind == Kind::Size {
                continue;
            }
            let k = c.counts.get(*t).copied().unwrap_or(0);
            let m = self.seen.get(*t).copied().unwrap_or(0);
            if k < 2 || m == 0 {
                continue;
            }
            let better = match &best {
                None => true,
                // Higher share first (k/m), then more files, then the clearer kind of clue.
                Some((b, bk)) => {
                    let (l, r) = (u64::from(k) * u64::from(b.m), u64::from(b.k) * u64::from(m));
                    l > r || (l == r && (k > b.k || (k == b.k && kind.rank() > bk.rank())))
                }
            };
            if better {
                best = Some((Why { token: (*t).clone(), k, m }, kind));
            }
        }
        best.map(|(w, _)| w)
    }
}

/// A rule worth proposing: files with `token` went to `dest`, `k` of `m` times.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleHint {
    pub token: String,
    pub dest: String,
    pub k: u32,
    pub m: u32,
    /// The folders the files came from (the rule watches them).
    pub folders: Vec<String>,
}

/// Rules the user's own choices suggest, the best supported first. Only features a rule can
/// test (extension, name word, download site) count; turned-down ones and folders whose name
/// would read as a variable (`{…}`) are left out.
pub fn rule_hints(m: &Memory, samples: &[&Sample]) -> Vec<RuleHint> {
    struct Acc {
        m: u32,
        per: BTreeMap<String, (String, u32, Vec<String>)>,
    }
    let mut by: BTreeMap<&str, Acc> = BTreeMap::new();
    for s in samples {
        let uniq: HashSet<&String> = s.tokens.iter().collect();
        for t in uniq {
            if !Kind::of(t).is_some_and(Kind::rule_ready) {
                continue;
            }
            let a = by.entry(t.as_str()).or_insert_with(|| Acc { m: 0, per: BTreeMap::new() });
            a.m += 1;
            let e = a.per.entry(norm_dest(&s.dest)).or_insert_with(|| (s.dest.clone(), 0, Vec::new()));
            e.0.clone_from(&s.dest);
            e.1 += 1;
            if !s.from.is_empty() && !e.2.iter().any(|f| f.eq_ignore_ascii_case(&s.from)) {
                e.2.push(s.from.clone());
            }
        }
    }
    let mut out = Vec::new();
    for (token, a) in by {
        for (dest, k, folders) in a.per.into_values() {
            if k >= HINT_MIN
                && k * 100 >= a.m * HINT_SHARE
                && !dest.contains(['{', '}'])
                && !folders.is_empty()
                && !m.is_dismissed(token, &dest)
            {
                out.push(RuleHint { token: token.to_string(), dest, k, m: a.m, folders });
            }
        }
    }
    out.sort_by(|a, b| {
        let rank = |h: &RuleHint| Kind::of(&h.token).map_or(0, Kind::rank);
        b.k.cmp(&a.k).then_with(|| rank(b).cmp(&rank(a))).then_with(|| a.token.cmp(&b.token))
    });
    out
}
