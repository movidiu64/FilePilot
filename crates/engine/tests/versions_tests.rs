use std::path::PathBuf;

use org_engine::versions::{old_versions, Listed, VersionGroup};

fn dl(names: &[&str]) -> Vec<Listed> {
    names
        .iter()
        .enumerate()
        .map(|(i, n)| Listed { path: PathBuf::from(format!("/dl/{n}")), size: 1000 + i as u64, modified: 100 + i as i64, site: None })
        .collect()
}

fn find<'a>(g: &'a [VersionGroup], name: &str) -> &'a VersionGroup {
    g.iter().find(|x| x.name == name).unwrap_or_else(|| panic!("no group {name}: {g:#?}"))
}

fn names(v: &[org_engine::versions::Versioned]) -> Vec<String> {
    v.iter().map(|x| x.path.file_name().unwrap().to_string_lossy().into_owned()).collect()
}

#[test]
fn the_downloads_folder_from_the_screenshot() {
    let g = old_versions(&dl(&[
        "SetupVCD5520 (1).exe", "SetupVCD5520.exe", "OOSU10.exe", "agsetup.exe", "7z2501-x64.exe", "7z2102-x64.exe",
        "7z1900-x64.exe", "NDP47-KB3186500-Web.exe", "tailscale-setup-1.96.3.exe", "rufus-3.17 (1).exe", "rufus-3.17.exe",
        "ChromeSetup.exe", "Docker Desktop Installer.exe-2025.exe", "SiYuan Installer.exe", "pdfelement-pro_setup_full5239.exe",
        "rufus-3.14.exe", "OpenCloud Installer.exe", "rufus-3.13 (1).exe", "rufus-3.13.exe", "rufus-3.6.exe", "rufus-3.10.exe",
    ]));
    let rufus = find(&g, "rufus");
    assert_eq!(rufus.keep.version, "3.17");
    assert_eq!(names(&rufus.old), ["rufus-3.14.exe", "rufus-3.13.exe", "rufus-3.13 (1).exe", "rufus-3.10.exe", "rufus-3.6.exe"]);
    assert_eq!(names(&rufus.copies).len(), 1, "the other 3.17 is a copy, not an old version");
    let z = find(&g, "7z");
    assert_eq!(z.keep.version, "2501");
    assert_eq!(names(&z.old), ["7z2102-x64.exe", "7z1900-x64.exe"]);
    let vcd = find(&g, "SetupVCD5520");
    assert!(vcd.old.is_empty() && vcd.copies.len() == 1);
    assert_eq!(g.len(), 3, "single programs are left alone: {g:#?}");
}

fn at(name: &str, modified: i64, site: Option<&str>) -> Listed {
    Listed { path: PathBuf::from(format!("/dl/{name}")), size: 10, modified, site: site.map(str::to_string) }
}

#[test]
fn downloads_of_the_same_name_keep_the_newest_by_date() {
    // A name without a version: every download gets " (1)", " (2)"; the last one is newest.
    let g = old_versions(&[
        at("ChromeSetup.exe", 100, None),
        at("ChromeSetup (1).exe", 300, None),
        at("ChromeSetup (2).exe", 200, None),
        at("OOSU10.exe", 50, None),
        at("OOSU10 (1).exe", 500, None),
    ]);
    let c = find(&g, "ChromeSetup");
    assert_eq!(c.keep.path, PathBuf::from("/dl/ChromeSetup (1).exe"));
    assert_eq!(names(&c.copies), ["ChromeSetup (2).exe", "ChromeSetup.exe"]);
    // "10" is part of the name, the same in every download: again by date.
    let o = find(&g, "OOSU10");
    assert_eq!(o.keep.path, PathBuf::from("/dl/OOSU10 (1).exe"));
    assert_eq!(names(&o.copies), ["OOSU10.exe"]);
}

#[test]
fn generic_names_need_the_same_site() {
    let g = old_versions(&[at("setup.exe", 100, None), at("setup (1).exe", 200, None)]);
    assert!(g.is_empty(), "two setup.exe of unknown origin may be different programs");
    let g = old_versions(&[at("setup.exe", 100, Some("vendor.com")), at("setup (1).exe", 200, Some("other.org"))]);
    assert!(g.is_empty());
    let g = old_versions(&[at("setup.exe", 100, Some("vendor.com")), at("setup (1).exe", 200, Some("vendor.com"))]);
    assert_eq!(names(&g[0].copies), ["setup.exe"]);
    // A specific name from two different sites is not the same download either.
    let g = old_versions(&[at("Installer Tool.exe", 100, Some("a.com")), at("Installer Tool (1).exe", 200, Some("b.com"))]);
    assert!(g.is_empty());
}

#[test]
fn architectures_are_not_versions() {
    let g = old_versions(&dl(&["7z2501-x64.exe", "7z2501-x86.exe", "app-1.2-arm64.msi", "app-1.2-x64.msi", "tool-win32-2.0.exe", "tool-win64-2.0.exe"]));
    assert!(g.is_empty(), "{g:#?}");
    let g = old_versions(&dl(&["7z2501-x64.exe", "7z2408-x64.exe", "7z2501-x86.exe"]));
    assert_eq!(names(&find(&g, "7z").old), ["7z2408-x64.exe"]);
}

#[test]
fn only_installers_and_images() {
    let g = old_versions(&dl(&["IMG_20261201_0930.jpg", "IMG_20261202_1000.jpg", "Factura_2026_03.pdf", "Factura_2026_04.pdf",
        "backup-1.zip", "backup-2.zip"]));
    assert!(g.is_empty());
    let g = old_versions(&dl(&["ubuntu-24.04.1-desktop-amd64.iso", "ubuntu-22.04.5-desktop-amd64.iso"]));
    let u = find(&g, "ubuntu");
    assert_eq!((u.keep.version.as_str(), u.old[0].version.as_str()), ("24.04.1", "22.04.5"));
}

#[test]
fn different_folders_and_extensions_are_different_programs() {
    let mut f = dl(&["node-v22.1.0-x64.msi", "node-v20.9.0-x64.msi", "node-v18.0.0-x64.exe"]);
    f.push(Listed { path: PathBuf::from("/other/node-v16.0.0-x64.msi"), size: 1, modified: 1, site: None });
    let g = old_versions(&f);
    assert_eq!(g.len(), 1);
    assert_eq!(g[0].name, "node");
    assert_eq!(g[0].keep.version, "22.1.0");
    assert_eq!(names(&g[0].old), ["node-v20.9.0-x64.msi"]);
}

#[test]
fn a_new_download_takes_the_free_name_again() {
    // "ChromeSetup (2).exe" stayed after a cleanup; the next download is "ChromeSetup.exe".
    let g = old_versions(&[at("ChromeSetup (2).exe", 100, None), at("ChromeSetup.exe", 500, None)]);
    assert_eq!(g[0].keep.path, PathBuf::from("/dl/ChromeSetup.exe"));
    assert_eq!(names(&g[0].copies), ["ChromeSetup (2).exe"]);
}
