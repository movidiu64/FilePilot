use org_learn::*;

fn sample(id: u64, dest: &str, i: Input) -> Sample {
    Sample { id, ts: id as i64, dest: dest.into(), from: "C:\\Users\\o\\Downloads".into(), tokens: features(&i) }
}

const ENEL: &str = "https://cdn.enel.ro/f.pdf\nhttps://www.enel.ro/myenel/facturi";

/// A user who sorted invoices, photos, manuals and installers by hand.
fn history() -> Vec<Sample> {
    let mut v = Vec::new();
    let mut id = 0;
    let mut next = || {
        id += 1;
        id
    };
    for m in ["ianuarie", "februarie", "martie", "aprilie", "mai", "iunie"] {
        let text = format!("Factură fiscală Enel Energie Muntenia, luna {m}, total de plată, cod client");
        v.push(sample(next(), "D:\\Acte\\Facturi\\Enel", Input {
            stem: &format!("Factura_{m}_2026"),
            ext: "pdf",
            source: Some(ENEL),
            text: Some(&text),
            size: 180_000,
        }));
    }
    for n in 0..5 {
        v.push(sample(next(), "D:\\Poze\\Telefon", Input {
            stem: &format!("IMG_2026{n}0512_1430"),
            ext: "jpg",
            size: 3_500_000,
            ..Default::default()
        }));
    }
    for (name, site) in [("manual_masina_spalat", "https://www.bosch-home.com/x"), ("Manual-Router", "https://asus.com/dl"),
        ("instructiuni_manual_cuptor", "https://whirlpool.ro/a"), ("manual utilizare", "https://samsung.com/m")]
    {
        v.push(sample(next(), "D:\\Acte\\Manuale", Input {
            stem: name,
            ext: "pdf",
            source: Some(site),
            text: Some("Manual de utilizare. Instrucțiuni de siguranță. Instalare și întreținere."),
            size: 4_000_000,
        }));
    }
    for name in ["setup_vlc", "Firefox Setup 140", "7z2600-x64"] {
        v.push(sample(next(), "D:\\Kituri", Input { stem: name, ext: "exe", size: 60_000_000, ..Default::default() }));
    }
    v
}

fn all(_: &str) -> bool {
    true
}

#[test]
fn features_of_a_downloaded_invoice() {
    let f = features(&Input {
        stem: "Factură_ENEL-2026_03 (1)",
        ext: ".PDF",
        source: Some(ENEL),
        text: Some("Factură fiscală. Total de plată: 245,30 lei. Factură fiscală"),
        size: 200_000,
    });
    assert_eq!(f, ["e:pdf", "n:factură", "n:enel", "h:enel.ro", "c:factura", "c:fiscala", "c:total", "c:plata", "c:lei", "s:1"]
        .iter()
        .map(|x| x.to_string())
        .filter(|x| x != "c:lei")
        .collect::<Vec<_>>());
    // Digits, one-letter words and noise words say nothing.
    assert_eq!(features(&Input { stem: "copy of 2026 x", ext: "", size: 0, ..Default::default() }), ["s:0"]);
}

#[test]
fn suggests_the_folder_with_the_reason() {
    let h = history();
    let model = Model::train(&h);
    let new_invoice = features(&Input {
        stem: "Factura_iulie_2026",
        ext: "pdf",
        source: Some(ENEL),
        text: Some("Factură fiscală Enel Energie Muntenia, luna iulie, total de plată"),
        size: 175_000,
    });
    let s = model.suggest(&new_invoice, 3, &all);
    assert_eq!(s[0].dest, "D:\\Acte\\Facturi\\Enel");
    assert!(s[0].percent >= 90, "{s:?}");
    let why = s[0].why.as_ref().unwrap();
    assert_eq!((why.k, why.m), (6, 6));
    assert_eq!(why.token, "h:enel.ro", "the site is the clearest of the equally telling clues");

    let photo = features(&Input { stem: "IMG_20261201_0930", ext: "jpg", size: 2_900_000, ..Default::default() });
    let s = model.suggest(&photo, 3, &all);
    assert_eq!(s[0].dest, "D:\\Poze\\Telefon");
    assert_eq!(s[0].why.as_ref().unwrap().token, "n:img");

    // A manual from a site never seen: the name and the text still point to the manuals.
    let manual = features(&Input {
        stem: "Manual_aspirator",
        ext: "pdf",
        source: Some("https://dyson.ro/m.pdf"),
        text: Some("Manual de utilizare. Instrucțiuni de siguranță."),
        size: 3_000_000,
    });
    let s = model.suggest(&manual, 3, &all);
    assert_eq!(s[0].dest, "D:\\Acte\\Manuale", "{s:?}");
}

#[test]
fn no_suggestion_for_files_unlike_anything_sorted() {
    let h = history();
    let model = Model::train(&h);
    let odd = features(&Input { stem: "notite_proiect", ext: "txt", size: 2_000, text: Some("lista de cumparaturi"), ..Default::default() });
    assert_eq!(model.suggest(&odd, 3, &all), []);
    // Only the size in common is no reason either.
    let big = features(&Input { stem: "backup", ext: "zip", size: 60_000_000, ..Default::default() });
    assert_eq!(model.suggest(&big, 3, &all), []);
}

#[test]
fn folders_that_cannot_take_the_file_are_skipped() {
    let h = history();
    let model = Model::train(&h);
    let photo = features(&Input { stem: "IMG_20261201_0930", ext: "jpg", size: 2_900_000, ..Default::default() });
    let s = model.suggest(&photo, 3, &|d: &str| !d.starts_with("D:\\Poze"));
    assert!(s.iter().all(|x| !x.dest.starts_with("D:\\Poze")));
}

#[test]
fn one_file_sorted_is_a_hint_but_not_yet_a_reason() {
    let h = vec![sample(1, "D:\\Facturi", Input { stem: "factura_digi", ext: "pdf", source: Some("https://digi.ro/f"), size: 90_000, ..Default::default() })];
    let model = Model::train(&h);
    let f = features(&Input { stem: "factura_digi_mai", ext: "pdf", source: Some("https://www.digi.ro/x"), size: 95_000, ..Default::default() });
    let s = model.suggest(&f, 3, &all);
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].why, None);
}

#[test]
fn undone_moves_are_simply_left_out() {
    let h = history();
    let keep: Vec<&Sample> = h.iter().filter(|s| !s.dest.contains("Poze")).collect();
    let model = Model::train(keep.iter().copied());
    assert!(model.folders().iter().all(|(d, _)| !d.contains("Poze")));
    assert_eq!(model.folders()[0], ("D:\\Acte\\Facturi\\Enel".to_string(), 6));
}

#[test]
fn consistent_choices_become_a_rule_hint() {
    let h = history();
    let refs: Vec<&Sample> = h.iter().collect();
    let mut mem = Memory::default();
    let hints = rule_hints(&mem, &refs);
    let first = &hints[0];
    assert_eq!((first.token.as_str(), first.dest.as_str(), first.k, first.m), ("h:enel.ro", "D:\\Acte\\Facturi\\Enel", 6, 6));
    assert_eq!(first.folders, ["C:\\Users\\o\\Downloads"]);
    // Invoices and manuals are both PDFs: "pdf" alone is no rule (6 of 10).
    assert!(hints.iter().all(|x| x.token != "e:pdf"));
    // Fewer than four files: no rule yet (installers: 3).
    assert!(hints.iter().all(|x| x.token != "e:exe"));
    assert!(hints.iter().any(|x| x.token == "e:jpg" && x.dest == "D:\\Poze\\Telefon"));
    // Turned down: not proposed again (the folder is compared without case).
    mem.dismiss("h:enel.ro", "d:\\acte\\facturi\\enel\\");
    assert!(rule_hints(&mem, &refs).iter().all(|x| x.token != "h:enel.ro"));
}

#[test]
fn memory_round_trips_and_stays_small() {
    let mut m = Memory::default();
    for s in history() {
        m.add(s);
    }
    m.dismiss("e:jpg", "D:\\Poze\\Telefon");
    m.ignore("C:\\Users\\o\\Downloads\\a.zip", 10, 100);
    let back = Memory::from_json(&m.to_json());
    assert_eq!(back, m);
    assert!(back.is_ignored("c:\\users\\o\\downloads\\A.ZIP", 10, 100));
    assert!(!back.is_ignored("C:\\Users\\o\\Downloads\\a.zip", 11, 100), "a changed file shows again");
    // Broken text gives an empty memory, not an error.
    assert_eq!(Memory::from_json("{ broken"), Memory::default());
    for i in 0..(MAX_SAMPLES as u64 + 5) {
        m.add(Sample { id: 1000 + i, ts: 0, dest: "D:\\X".into(), from: String::new(), tokens: vec!["e:txt".into()] });
    }
    assert_eq!(m.samples.len(), MAX_SAMPLES);
    assert_eq!(m.samples[0].id, 1005);
    m.forget();
    assert!(m.samples.is_empty() && m.dismissed.is_empty() && m.ignored.len() == 1);
}

#[test]
#[ignore]
fn show_percentages() {
    let h = history();
    let model = Model::train(&h);
    for (stem, ext, src, text, size) in [
        ("Factura_iulie_2026", "pdf", Some(ENEL), Some("Factură fiscală Enel"), 175_000u64),
        ("factura_orange", "pdf", Some("https://orange.ro/f"), Some("Factură fiscală Orange total de plată"), 150_000),
        ("IMG_20261201_0930", "jpg", None, None, 2_900_000),
        ("Screenshot 2026", "png", None, None, 300_000),
        ("Manual_aspirator", "pdf", Some("https://dyson.ro/m.pdf"), Some("Manual de utilizare"), 3_000_000),
        ("raport", "pdf", None, Some("raport anual"), 500_000),
        ("setup_putty", "exe", None, None, 40_000_000),
        ("node-v22-x64", "msi", None, None, 30_000_000),
    ] {
        let f = features(&Input { stem, ext, source: src, text, size });
        println!("{stem}.{ext}: {:?}", model.suggest(&f, 3, &all).iter().map(|s| (s.dest.clone(), s.percent, s.why.clone().map(|w| (w.token, w.k, w.m)))).collect::<Vec<_>>());
    }
}
